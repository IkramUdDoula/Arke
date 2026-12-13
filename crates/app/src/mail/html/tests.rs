//! The real browser stays off in headless tests; verify that the native reader mounts and leaves
//! cleanly as the user switches between formatted and plain text views.
use std::sync::Arc;

use gpui::{TestAppContext, px, size};

use crate::mail::{MailPage, Screen};

#[gpui::test]
fn formatting_controls_keep_the_plain_message_and_reply_available(cx: &mut TestAppContext) {
    let (page, cx) = cx.add_window_view(|_, cx| MailPage::new(cx));
    cx.simulate_resize(size(px(1500.), px(900.)));
    page.update(cx, |page, cx| {
        let content = Arc::new(arke_mail::Content {
            body: "Your receipt".into(),
            html: Some("<table><tr><td>Your receipt</td></tr></table><img src='https://example.invalid/logo'>".into()),
            ..arke_mail::Content::default()
        });
        let document = Arc::new(super::HtmlDocument::new(content.html.as_deref().unwrap(), &[], false));
        page.reader = Some(crate::mail::Reader {
            summary: arke_mail::Summary {uid: 1,mailbox:"INBOX".into(),reply_to:"a@example.test".into(),subject:"Receipt".into(),..arke_mail::Summary::default()},
            body: Some(content.body.clone().into()),
            attachments: Vec::new(),
            notice: None,
            error: None,
            content: Some(content),
            document: Some(document),
            show_plain: false,
            remote_images: false,
            rebuilding: false,
        });
        page.navigate(Screen::Read,cx);
    });
    cx.run_until_parked();
    let body = cx.debug_bounds("mail-html-body").unwrap();
    assert!(body.size.height > px(200.) && body.size.width > px(200.));
    assert!(cx.debug_bounds("mail-load-images").is_some());
    let at = cx.debug_bounds("mail-show-plain").unwrap().center();
    cx.simulate_click(at, gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("mail-html-body").is_none());
    assert!(cx.debug_bounds("mail-reply").is_some());
    let at = cx.debug_bounds("mail-show-html").unwrap().center();
    cx.simulate_click(at, gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("mail-html-body").is_some());
    assert!(!page.update(cx, |page, _| page.reader.as_ref().unwrap().remote_images));
}
