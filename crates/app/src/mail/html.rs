//! Renders sanitized mail in the reader's native HTML viewport.

pub(crate) mod document;
#[cfg(test)]
mod tests;

use gpui::{IntoElement, ParentElement as _, RenderOnce, Styled as _, div};
use std::sync::Arc;

pub(super) use document::HtmlDocument;

#[derive(IntoElement)]
pub(super) struct HtmlView {
    document: Arc<HtmlDocument>,
    visible: bool,
}

impl HtmlView {
    pub(super) fn new(document: Arc<HtmlDocument>) -> Self {
        Self {
            document,
            visible: true,
        }
    }

    pub(super) fn visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }
}

impl RenderOnce for HtmlView {
    fn render(self, _: &mut gpui::Window, _: &mut gpui::App) -> impl IntoElement {
        let container = div().flex().flex_col().flex_1().min_h_0().min_w_0();
        if !cfg!(windows) || self.document.is_unavailable() {
            return container
                .p(crate::theme::s_12())
                .child(rust_i18n::t!("mail.html_unavailable").into_owned());
        }
        #[cfg(windows)]
        let container = container.child(crate::platform::mail_html::Surface::new(
            self.document,
            self.visible,
        ));
        container
    }
}
