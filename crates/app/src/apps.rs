//! Sidebar applications. Native tools own an Arke tab, while user-picked programs run
//! through the same shell as the file list. Register new built-ins here, outside the sidebar.

use std::path::{Path, PathBuf};

use gpui::{AnyView, App, AppContext as _, FocusHandle, Focusable as _};
use rust_i18n::t;

use crate::assets::Icon;
use crate::settings::SettingsStore;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeApp {
    Email,
}

impl NativeApp {
    const ALL: &[Self] = &[Self::Email];

    pub(crate) fn title(self) -> String {
        match self {
            Self::Email => t!("apps.email").into_owned(),
        }
    }

    pub(crate) const fn icon(self) -> Icon {
        match self {
            Self::Email => Icon::Mail,
        }
    }

    /// The workspace hosts the view without needing to know the app's state or commands.
    pub(crate) fn create(self, cx: &mut App) -> (AnyView, FocusHandle) {
        match self {
            Self::Email => {
                let view = cx.new(crate::mail::MailPage::new);
                let focus = view.focus_handle(cx);
                (view.into(), focus)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum AppId {
    Native(NativeApp),
    External(PathBuf),
}

pub(crate) struct AppEntry {
    pub(crate) id: AppId,
    pub(crate) label: String,
    pub(crate) icon: Icon,
}

pub(crate) fn entries(cx: &App) -> Vec<AppEntry> {
    let mut apps = NativeApp::ALL
        .iter()
        .map(|&app| AppEntry {
            id: AppId::Native(app),
            label: app.title(),
            icon: app.icon(),
        })
        .collect::<Vec<_>>();
    if let Some(store) = SettingsStore::try_global(cx) {
        for path in &store.read(cx).settings.sidebar_apps {
            if supported(path)
                && let Some(label) = path.file_stem()
            {
                apps.push(AppEntry {
                    id: AppId::External(path.clone()),
                    label: label.to_string_lossy().into_owned(),
                    icon: Icon::ViewGrid,
                });
            }
        }
    }
    apps
}

/// Only a picked local program or shortcut, never command lines, URLs, or network paths.
pub(crate) fn supported(path: &Path) -> bool {
    if !path.is_absolute() || path.file_stem().is_none() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
            && path.extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("lnk")
            })
    }
    #[cfg(not(windows))]
    {
        path.extension()
            .is_some_and(|ext| ext == "desktop" || ext == "AppImage")
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn sidebar_launchers_are_paths_not_commands() {
        assert!(supported(Path::new(r"C:\Apps\Example.EXE")));
        assert!(supported(Path::new(r"D:\My Apps\Slack.lnk")));
        for text in [
            r"\\server\example.exe",
            r"run.exe",
            "https://example.org",
            r"C:\run.exe --flag",
            r"C:\temp\run.bat",
        ] {
            assert!(!supported(Path::new(text)), "{text}");
        }
    }
}
