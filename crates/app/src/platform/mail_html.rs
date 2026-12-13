use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::panic::Location;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use gpui::{
    App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, LayoutId, Pixels, Style,
    Window, point, px,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use webview2_com::Microsoft::Web::WebView2::Win32::{
    ICoreWebView2_10, ICoreWebView2Controller4, ICoreWebView2Settings4,
};
use webview2_com::{
    BasicAuthenticationRequestedEventHandler, NavigationStartingEventHandler, take_pwstr,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{IsWindow, SW_SHOWNORMAL};
use windows::core::{BOOL, Interface, PCWSTR, PWSTR, w};
use wry::dpi::{PhysicalPosition, PhysicalSize};
use wry::http::{Method, Request, Response, StatusCode};
use wry::{
    NewWindowResponse, PermissionResponse, Rect, WebContext, WebView, WebViewBuilder,
    WebViewBuilderExtWindows, WebViewExtWindows,
};

use crate::mail::html::document::{DOCUMENT_PATH, DOCUMENT_URL, HtmlDocument};

pub(crate) struct Surface {
    document: Arc<HtmlDocument>,
    visible: bool,
}

impl Surface {
    pub(crate) fn new(document: Arc<HtmlDocument>, visible: bool) -> Self {
        Self { document, visible }
    }
}

impl Element for Surface {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(ElementId::Name("mail-html-surface".into()))
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style {
            flex_grow: 1.0,
            ..Style::default()
        };
        style.min_size.width = px(0.).into();
        style.min_size.height = px(0.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Window,
        _: &mut App,
    ) -> Self::PrepaintState {
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        // GPUI's test window has no real HWND and must never start browser processes.
        if cfg!(test) {
            return;
        }
        let Some(id) = id else { return };
        let viewport = Bounds::new(point(px(0.), px(0.)), window.viewport_size());
        let visible = bounds
            .intersect(&window.content_mask().bounds)
            .intersect(&viewport);
        let target = if self.visible {
            native_rect(visible, window.scale_factor())
        } else {
            None
        };
        let document = self.document.clone();
        window.with_element_state(id, |state: Option<Rc<Mounted>>, window| {
            let mounted = state
                .filter(|state| Arc::ptr_eq(&state.document, &document))
                .unwrap_or_else(|| {
                    Rc::new(Mounted::new(document, cx.foreground_executor().clone()))
                });
            if target != mounted.target.replace(target) || mounted.webview.borrow().is_none() {
                mounted.schedule(window, cx);
            }
            // Element state is discarded when the reader is unmounted. Its native child is
            // destroyed with it, including when the workspace changes tab or opens a modal.
            ((), mounted)
        });
    }
}

struct Mounted {
    document: Arc<HtmlDocument>,
    target: Cell<Option<Rect>>,
    pending: Cell<bool>,
    webview: RefCell<Option<WebView>>,
    executor: gpui::ForegroundExecutor,
}

impl Mounted {
    fn new(document: Arc<HtmlDocument>, executor: gpui::ForegroundExecutor) -> Self {
        Self {
            document,
            target: Cell::new(None),
            pending: Cell::new(false),
            webview: RefCell::new(None),
            executor,
        }
    }

    fn schedule(self: &Rc<Self>, window: &Window, cx: &mut App) {
        if self.pending.replace(true) {
            return;
        }
        let mounted = Rc::downgrade(self);
        let parent = match HasWindowHandle::window_handle(window) {
            Ok(handle) => NativeParent(handle.as_raw()),
            Err(error) => {
                self.pending.set(false);
                self.document.unavailable.store(true, Ordering::Relaxed);
                log::warn!("Could not get the mail HTML preview parent: {error}");
                return;
            }
        };
        // `defer` still holds GPUI's App borrow. Wry pumps Win32 messages, so
        // native work must run in the task body, outside any App update closure.
        window
            .spawn(cx, async move |cx| {
                let Some(mounted) = mounted.upgrade() else {
                    return;
                };
                let bounds = mounted.target.get();
                let existing = mounted.webview.borrow_mut().take();
                if let Some(webview) = existing {
                    let result = if let Some(bounds) = bounds {
                        webview
                            .set_bounds(bounds)
                            .and_then(|()| webview.set_visible(true))
                    } else {
                        webview.set_visible(false)
                    };
                    if let Err(error) = result {
                        let _ = webview.set_visible(false);
                        log::warn!("Could not resize the mail HTML preview: {error}");
                        mounted.document.unavailable.store(true, Ordering::Relaxed);
                        let _ = cx.update(|window, _| window.refresh());
                    }
                    mounted.webview.replace(Some(webview));
                    mounted.pending.set(false);
                    if bounds != mounted.target.get() {
                        let _ = cx.update(|window, cx| mounted.schedule(window, cx));
                    }
                    return;
                }
                let Some(bounds) = bounds else {
                    mounted.pending.set(false);
                    return;
                };
                let weak = Rc::downgrade(&mounted);
                let document = mounted.document.clone();
                drop(mounted);
                let result = build(&parent, bounds, document);
                let Some(mounted) = weak.upgrade() else {
                    return;
                };
                let applied = mounted.target.get();
                match result {
                    Ok(webview) => {
                        let result = parent.validate().and_then(|()| {
                            if let Some(bounds) = applied {
                                webview
                                    .set_bounds(bounds)
                                    .map_err(|error| error.to_string())?;
                                webview.set_visible(true).map_err(|error| error.to_string())
                            } else {
                                webview
                                    .set_visible(false)
                                    .map_err(|error| error.to_string())
                            }
                        });
                        if let Err(error) = result {
                            log::warn!("Could not show the mail HTML preview: {error}");
                            mounted.document.unavailable.store(true, Ordering::Relaxed);
                            let _ = cx.update(|window, _| window.refresh());
                        } else {
                            mounted.webview.replace(Some(webview));
                        }
                    }
                    Err(error) => {
                        log::warn!("Could not initialize the mail HTML preview: {error}");
                        mounted.document.unavailable.store(true, Ordering::Relaxed);
                        let _ = cx.update(|window, _| window.refresh());
                    }
                }
                mounted.pending.set(false);
                if applied != mounted.target.get()
                    && !mounted.document.unavailable.load(Ordering::Relaxed)
                {
                    let _ = cx.update(|window, cx| mounted.schedule(window, cx));
                }
            })
            .detach();
    }
}

impl Drop for Mounted {
    fn drop(&mut self) {
        if let Some(view) = self.webview.get_mut().take() {
            // COM teardown can dispatch messages too; never destroy under paint's App borrow.
            self.executor
                .spawn(async move {
                    let _ = view.set_visible(false);
                    drop(view);
                })
                .detach();
        }
    }
}

fn native_rect(bounds: Bounds<Pixels>, scale: f32) -> Option<Rect> {
    let scaled = |value: Pixels| f32::from(value) * scale;
    // Round inward so the HWND never covers a pixel of adjoining GPUI controls.
    let x = scaled(bounds.origin.x).ceil() as i32;
    let y = scaled(bounds.origin.y).ceil() as i32;
    let right = scaled(bounds.origin.x + bounds.size.width).floor() as i32;
    let bottom = scaled(bounds.origin.y + bounds.size.height).floor() as i32;
    (right > x && bottom > y).then(|| Rect {
        position: PhysicalPosition::new(x, y).into(),
        size: PhysicalSize::new((right - x) as u32, (bottom - y) as u32).into(),
    })
}

struct NativeParent(RawWindowHandle);

impl HasWindowHandle for NativeParent {
    fn window_handle(
        &self,
    ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        // SAFETY: This wrapper is used only on the owning foreground thread. Build
        // checks that the parent HWND still exists before handing it to Wry.
        Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(self.0) })
    }
}

impl NativeParent {
    fn validate(&self) -> Result<(), String> {
        let RawWindowHandle::Win32(handle) = self.0 else {
            return Err("mail preview requires a Win32 window".into());
        };
        // SAFETY: IsWindow accepts arbitrary HWND values without dereferencing them.
        if unsafe {
            IsWindow(Some(windows::Win32::Foundation::HWND(
                handle.hwnd.get() as *mut _
            )))
        }
        .as_bool()
        {
            Ok(())
        } else {
            Err("mail preview parent window is unavailable".into())
        }
    }
}

fn build(
    window: &NativeParent,
    bounds: Rect,
    document: Arc<HtmlDocument>,
) -> Result<WebView, String> {
    let version = wry::webview_version().map_err(|error| error.to_string())?;
    if version
        .split('.')
        .next()
        .and_then(|major| major.parse::<u32>().ok())
        .is_none_or(|major| major < 101)
    {
        return Err("mail preview requires a WebView2 runtime with private profiles".into());
    }
    window.validate()?;
    let dir = arke_platform::paths::local_dir()
        .ok_or("mail preview data directory is unavailable")?
        .join("mail-renderer");
    let mut context = WebContext::new(Some(dir));
    let content = document.clone();
    let view = WebViewBuilder::new_with_web_context(&mut context)
        .with_bounds(bounds)
        .with_visible(false)
        .with_focused(false)
        .with_incognito(true)
        .with_https_scheme(true)
        .with_theme(wry::Theme::Light)
        .with_javascript_disabled()
        .with_general_autofill_enabled(false)
        .with_devtools(false)
        .with_browser_accelerator_keys(false)
        .with_default_context_menus(false)
        .with_additional_browser_args(
            "--disable-background-networking --disable-features=msWebOOUI,msPdfOOUI --auth-schemes=basic,digest",
        )
        .with_back_forward_navigation_gestures(false)
        .with_hotkeys_zoom(false)
        .with_autoplay(false)
        .with_clipboard(false)
        .with_permission_handler(|_| PermissionResponse::Deny)
        .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
        .with_download_started_handler(|_, _| false)
        .with_custom_protocol("arke-mail".into(), move |_, request| response(&content, &request))
        .build_as_child(window)
        .map_err(|error| error.to_string())?;
    lock_down(&view, document).map_err(|error| error.to_string())?;
    view.load_url(DOCUMENT_URL)
        .map_err(|error| error.to_string())?;
    Ok(view)
}

fn lock_down(view: &WebView, document: Arc<HtmlDocument>) -> windows::core::Result<()> {
    let webview = view.webview();
    // SAFETY: The live WebView is used on its creating STA.
    let settings = unsafe { webview.Settings() }?;
    // SAFETY: These settings belong to the live WebView on its creating STA.
    unsafe { settings.SetIsWebMessageEnabled(false) }?;
    // SAFETY: These settings belong to the live WebView on its creating STA.
    unsafe { settings.SetAreHostObjectsAllowed(false) }?;
    if let Ok(settings) = settings.cast::<ICoreWebView2Settings4>() {
        // SAFETY: These settings belong to the live WebView on its creating STA.
        unsafe { settings.SetIsPasswordAutosaveEnabled(false) }?;
    }
    if let Ok(controller) = view.controller().cast::<ICoreWebView2Controller4>() {
        // SAFETY: The controller belongs to the live WebView on its creating STA.
        unsafe { controller.SetAllowExternalDrop(false) }?;
    }
    let mut token = 0;
    if let Ok(webview) = webview.cast::<ICoreWebView2_10>() {
        let auth = BasicAuthenticationRequestedEventHandler::create(Box::new(|_, args| {
            if let Some(args) = args {
                // SAFETY: The argument is provided by WebView2 for this event invocation.
                unsafe { args.SetCancel(true) }?;
            }
            Ok(())
        }));
        // SAFETY: WebView2 retains the handler. The token pointer is valid for this call.
        unsafe { webview.add_BasicAuthenticationRequested(&auth, &mut token) }?;
    }
    let navigation = NavigationStartingEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else { return Ok(()) };
        let mut uri = PWSTR::null();
        // SAFETY: WebView2 writes a COM-owned string to the provided valid out-pointer.
        unsafe { args.Uri(&mut uri) }?;
        let uri = take_pwstr(uri);
        if uri == DOCUMENT_URL
            || uri
                .strip_prefix(DOCUMENT_URL)
                .is_some_and(|rest| rest.starts_with('#'))
        {
            return Ok(());
        }
        // SAFETY: The argument is provided by WebView2 for this event invocation.
        unsafe { args.SetCancel(true) }?;
        let mut initiated = BOOL(0);
        // SAFETY: The argument and the out-pointer are live for this call.
        unsafe { args.IsUserInitiated(&mut initiated) }?;
        if initiated.as_bool()
            && let Some(external) = document.opened_link(&uri)
        {
            open_external(external);
        }
        Ok(())
    }));
    // SAFETY: WebView2 retains the handler. The token pointer is valid for this call.
    unsafe { webview.add_NavigationStarting(&navigation, &mut token) }?;
    Ok(())
}

fn response(document: &HtmlDocument, request: &Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let uri = request.uri();
    let response = Response::builder()
        .header("Cache-Control", "no-store")
        .header("X-Content-Type-Options", "nosniff")
        .header("X-DNS-Prefetch-Control", "off")
        .header("Referrer-Policy", "no-referrer")
        .header("Content-Security-Policy", document.policy);

    if request.method() == Method::GET
        && uri.scheme_str() == Some("arke-mail")
        && uri
            .authority()
            .is_some_and(|authority| authority.as_str() == "localhost")
        && uri.query().is_none()
    {
        if uri.path() == DOCUMENT_PATH {
            return response
                .header("Content-Type", "text/html; charset=utf-8")
                .body(Cow::Owned(document.markup.as_bytes().to_vec()))
                .expect("static mail response headers");
        }
        if let Some(image) = document.image(uri.path()) {
            return response
                .header("Content-Type", image.mime_type.as_str())
                .body(Cow::Owned(image.bytes.clone()))
                .expect("validated raster MIME type");
        }
    }
    response
        .status(StatusCode::NOT_FOUND)
        .body(Cow::Borrowed(&[] as &[u8]))
        .expect("static mail response headers")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serves_only_exact_message_and_image_routes() {
        let image = arke_mail::InlineImage {
            content_id: "logo".into(),
            mime_type: "image/gif".into(),
            bytes: b"GIF89a".to_vec(),
        };
        let document = HtmlDocument::new("<img src='cid:logo'>", &[image], false);
        let request = |url: &str| Request::builder().uri(url).body(Vec::new()).unwrap();
        let result = response(&document, &request("arke-mail://localhost/message"));
        assert_eq!(result.status(), StatusCode::OK);
        assert_eq!(result.headers()["content-security-policy"], document.policy);
        assert_eq!(result.headers()["cache-control"], "no-store");
        let result = response(&document, &request("arke-mail://localhost/image/0"));
        assert_eq!(result.headers()["content-type"], "image/gif");
        assert_eq!(result.body().as_ref(), b"GIF89a");
        for url in [
            "arke-mail://localhost/link/0",
            "arke-mail://localhost/message?query",
            "arke-mail://not-localhost/message",
            "arke-mail://localhost:443/message",
            "https://localhost/message",
        ] {
            assert_eq!(
                response(&document, &request(url)).status(),
                StatusCode::NOT_FOUND
            );
        }
    }
}

fn open_external(url: &str) {
    let url = arke_core::wide(url);
    let _ = std::thread::Builder::new()
        .name("mail-link".into())
        .spawn(move || {
            // SAFETY: The new thread owns this COM apartment and balances successful init.
            let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
            // SAFETY: The owned URL is NUL-terminated, validated when sanitizing the message,
            // and lives until ShellExecuteW returns. No message content is interpreted as a command.
            let result = unsafe {
                ShellExecuteW(
                    None,
                    w!("open"),
                    PCWSTR(url.as_ptr()),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                )
            };
            if result.0 as isize <= 32 {
                log::warn!("Could not open the mail link in the system handler");
            }
            if initialized {
                // SAFETY: Matched with this thread's successful CoInitializeEx call above.
                unsafe { CoUninitialize() };
            }
        });
}
