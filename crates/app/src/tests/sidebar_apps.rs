//! Exercise both kinds of sidebar entry without opening a real program or contacting a mail server.

use super::*;
#[cfg(windows)]
use crate::settings::SettingsStore;
use gpui::{Modifiers, MouseButton, px, size};

fn window(cx: &mut TestAppContext) -> (Entity<Workspace>, Arc<FakeShell>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\example", vec![]);
    let shell = Arc::new(FakeShell::default());
    let (ws, cx) = setup_workspace_with(cx, fs, Arc::clone(&shell), r"C:\example");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "folder", loaded(r"C:\example"));
    cx.simulate_resize(size(px(1200.), px(900.)));
    cx.run_until_parked();
    (ws, shell, cx)
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let point = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing {selector}"))
        .center();
    cx.simulate_mouse_down(point, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(point, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn email_owns_one_tab_and_leaves_the_folder_intact(cx: &mut TestAppContext) {
    let (ws, shell, cx) = window(cx);
    let count = |cx: &mut VisualTestContext| ws.update(cx, |ws, _| ws.tab_views().count());
    let before = count(cx);
    click(cx, "app-row-0");
    assert!(cx.debug_bounds("app-page").is_some());
    assert_eq!(count(cx), before + 1);
    assert_eq!(
        ws.update(cx, |ws, cx| ws.window_title(cx)),
        format!("{} - Arke", t!("apps.email"))
    );
    cx.dispatch_action(crate::workspace::PrevTab);
    cx.run_until_parked();
    assert!(cx.debug_bounds("app-page").is_none());
    click(cx, "app-row-0");
    assert!(cx.debug_bounds("app-page").is_some());
    assert_eq!(count(cx), before + 1, "reuse the existing inbox");
    cx.dispatch_action(crate::workspace::CloseTab);
    cx.run_until_parked();
    assert_eq!(count(cx), before);
    assert!(cx.debug_bounds("app-page").is_none());
    assert!(shell.opened.lock().is_empty());
}

#[cfg(windows)]
#[gpui::test]
fn pick_launch_and_remove_an_external_app(cx: &mut TestAppContext) {
    let (_ws, shell, cx) = window(cx);
    let path = PathBuf::from(r"C:\Apps\Chat.exe");
    let apps = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            SettingsStore::global(cx)
                .read(cx)
                .settings
                .sidebar_apps
                .clone()
        })
    };
    shell.picks.lock().push(Some(path.clone()));
    click(cx, "add-app");
    let deadline = Instant::now() + Duration::from_secs(20);
    while apps(cx).is_empty() {
        assert!(Instant::now() < deadline, "picker did not add the app");
        std::thread::sleep(Duration::from_millis(10));
        cx.run_until_parked();
    }
    assert_eq!(apps(cx), [path.clone()]);
    assert!(shell.opened.lock().is_empty(), "adding must not launch");
    click(cx, "app-row-1");
    while shell.opened.lock().is_empty() {
        assert!(Instant::now() < deadline, "app was not launched");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(*shell.opened.lock(), [path]);
    side_menus::right_click(cx, "app-row-1");
    side_menus::pick(cx, &t!("apps.remove"));
    assert!(apps(cx).is_empty());
    assert!(cx.debug_bounds("app-row-1").is_none());
    assert!(cx.debug_bounds("app-row-0").is_some());
}
