//! Host for native app tabs and the sidebar's external launchers.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{AnyElement, AnyView, App, Context, FocusHandle, Window, div, prelude::*, svg};
use rust_i18n::t;

use super::Workspace;
use super::pages::Owner;
use super::settings_panel::Browse;
use crate::apps::{AppId, NativeApp, supported};
use crate::settings::{SettingsStore, SidebarSection};
use crate::theme;

pub(super) struct AppPage {
    pub(super) app: NativeApp,
    pub(super) owner: Owner,
    pub(super) focus: FocusHandle,
    view: AnyView,
}

impl Workspace {
    pub(super) fn shown_app(&self) -> Option<&AppPage> {
        self.pages.apps.iter().find(|p| self.shows(&p.owner))
    }

    pub(super) fn active_app(&self) -> Option<AppId> {
        self.shown_app().map(|p| AppId::Native(p.app))
    }

    pub(super) fn close_app(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.pages.apps.iter().position(|p| self.shows(&p.owner)) {
            let page = self.pages.apps.remove(ix);
            self.dismiss_page(&page.owner, window, cx);
        }
    }

    pub(super) fn apps_follow_navigation(&mut self, cx: &App) {
        let mut apps = std::mem::take(&mut self.pages.apps);
        apps.retain(|p| self.owner_alive(&p.owner, cx));
        self.pages.apps = apps;
    }

    pub(super) fn open_native_app(
        &mut self,
        app: NativeApp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = self
            .pages
            .apps
            .iter()
            .find(|p| p.app == app)
            .map(|p| p.owner.clone());
        if !self.go_to_page(existing.as_ref(), window, cx) {
            self.open_page_tab(window, cx);
            let owner = self.owner_here(true, cx);
            let (view, focus) = app.create(cx);
            self.pages.apps.push(AppPage {
                app,
                owner,
                view,
                focus,
            });
        }
        if let Some(page) = self.shown_app() {
            window.focus(&page.focus, cx);
        }
        cx.notify();
    }

    pub(super) fn open_app(&mut self, id: AppId, window: &mut Window, cx: &mut Context<Self>) {
        match id {
            AppId::Native(app) => self.open_native_app(app, window, cx),
            AppId::External(path) => {
                if !supported(&path)
                    || !SettingsStore::global(cx)
                        .read(cx)
                        .settings
                        .sidebar_apps
                        .contains(&path)
                {
                    return;
                }
                let shell = Arc::clone(&self.services.shell);
                let view = self.active_view().clone();
                let (tx, rx) = flume::bounded(1);
                crate::explorer::spawn_thread("open-app", move || {
                    let _ = tx.send(shell.open(&path, None));
                });
                cx.spawn(async move |_, cx| {
                    if !matches!(rx.recv_async().await, Ok(Ok(()))) {
                        view.update(cx, |view, cx| {
                            view.notice.text = Some(t!("apps.open_failed").into_owned());
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
        }
    }

    pub(super) fn add_app(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.browse(Browse::SidebarApp, window, cx);
    }

    pub(super) fn pin_app(&self, path: PathBuf, cx: &mut Context<Self>) {
        if !supported(&path) {
            return;
        }
        SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |s| {
                    if !s
                        .sidebar_apps
                        .iter()
                        .any(|old| old.as_os_str().eq_ignore_ascii_case(path.as_os_str()))
                    {
                        s.sidebar_apps.push(path);
                    }
                    s.set_hidden(SidebarSection::Apps, false);
                    if s.is_collapsed(SidebarSection::Apps) {
                        s.toggle_collapsed(SidebarSection::Apps);
                    }
                },
                cx,
            )
        });
    }

    pub(super) fn remove_app(&mut self, id: AppId, cx: &mut Context<Self>) {
        if let AppId::External(path) = id {
            SettingsStore::global(cx).update(cx, |store, cx| {
                store.update(
                    |s| {
                        s.sidebar_apps.retain(|app| app != &path);
                    },
                    cx,
                )
            });
        }
    }

    pub(super) fn render_app(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let page = self.shown_app()?;
        let top_bar = div()
            .h(theme::h_bar())
            .flex_none()
            .flex()
            .items_center()
            .gap(theme::s_8())
            .pr(theme::s_8())
            .children(Self::page_lead(cx))
            .child(
                svg()
                    .path(page.app.icon().path())
                    .size(theme::icon())
                    .text_color(theme::text_muted()),
            )
            .child(div().font_weight(theme::FW_STRONG).child(page.app.title()))
            .child(super::drag_area("app-drag", cx).flex_1().h_full())
            .children(Self::page_caption(window, cx));
        Some(
            div()
                .id("app-page")
                .debug_selector(|| "app-page".to_owned())
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .child(top_bar)
                .children(self.tab_strip_under_bar(window, cx))
                .child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .mr(theme::paper_gap())
                        .mb(theme::paper_gap())
                        .rounded(theme::r_paper())
                        .bg(theme::paper())
                        .shadow(theme::elev_2())
                        .overflow_hidden()
                        .child(page.view.clone()),
                )
                .into_any_element(),
        )
    }
}
