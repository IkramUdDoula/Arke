use gpui::{Modifiers, TestAppContext, VisualTestContext};

use super::{Account, MailPage, Screen};

#[test]
fn message_view_preserves_paragraphs_and_removes_control_codes() {
    assert_eq!(
        super::plain_text("one\r\n\r\ntwo\rthree\t\0\u{001b}"),
        "one\n\ntwo\nthree\t"
    );
}

fn click(cx: &mut VisualTestContext, id: &'static str) {
    let bounds = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("{id} should be visible"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn gmail_only_setup_rejects_invalid_email(cx: &mut TestAppContext) {
    let (page, cx) = cx.add_window_view(|_, cx| MailPage::new(cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("mail-custom").is_none());
    assert!(cx.debug_bounds("mail-server-host").is_none());
    click(cx, "mail-connect");
    page.update(cx, |page, _| {
        assert!(!page.busy);
        assert!(page.screen == Screen::Setup);
        assert!(page.form_error.is_some());
    });
}

#[gpui::test]
fn compose_accepts_paragraphs_and_keeps_each_accounts_draft(cx: &mut TestAppContext) {
    cx.update(crate::text_input::bind_keys);
    let (page, cx) = cx.add_window_view(|_, cx| MailPage::new(cx));
    let pick = |cx: &mut VisualTestContext, email: &str| {
        page.update(cx, |page, cx| {
            // Seed the selected sender without launching an inbox request.
            page.active = Some(Account {
                email: email.to_owned(),
                imap_host: "imap.example.test".into(),
                imap_port: 993,
                smtp_host: "smtp.example.test".into(),
                smtp_port: 465,
                starttls: false,
            });
            page.navigate(Screen::Inbox, cx);
        });
        cx.run_until_parked();
        click(cx, "mail-compose");
    };
    pick(cx, "a@example.test");
    click(cx, "mail-compose-body");
    cx.simulate_input("First line");
    cx.simulate_keystrokes("enter");
    cx.simulate_input("Second line");
    let body =
        |cx: &mut VisualTestContext| page.update(cx, |page, cx| page.composer.draft(cx).body);
    assert_eq!(body(cx), "First line\nSecond line");
    click(cx, "mail-send");
    assert!(page.update(cx, |page, _| page.form_error.is_some() && !page.busy));
    assert_eq!(body(cx), "First line\nSecond line");
    pick(cx, "b@example.test");
    assert!(body(cx).is_empty());
    pick(cx, "a@example.test");
    assert_eq!(body(cx), "First line\nSecond line");
}

fn fixture() -> super::Summary {
    super::Summary {
        uid: 33,
        uid_validity: 1,
        mailbox: "INBOX".into(),
        sender: "Ada Example <ada@example.test>".into(),
        recipient: "reader@example.test".into(),
        reply_to: "reply@example.test".into(),
        message_id: Some("original@example.test".into()),
        subject: "The new project".into(),
        date: "2026-12-10T14:30:00+06:00".into(),
        unread: true,
        ..super::Summary::default()
    }
}

fn show_message(page: &mut MailPage, cx: &mut gpui::Context<MailPage>) {
    page.active = Some(Account {
        email: "reader@example.test".into(),
        imap_host: "imap.example.test".into(),
        imap_port: 993,
        smtp_host: "smtp.example.test".into(),
        smtp_port: 465,
        starttls: false,
    });
    page.messages = vec![fixture()];
    page.total = 1;
    page.reader = Some(super::Reader {
        summary: fixture(),
        body: Some("A message to read".into()),
        attachments: Vec::new(),
        notice: None,
        error: None,
        content: None,
        document: None,
        show_plain: false,
        remote_images: false,
        rebuilding: false,
    });
    page.navigate(Screen::Read, cx);
}

#[gpui::test]
fn wide_reader_keeps_a_list_and_narrow_reader_replies_in_place(cx: &mut TestAppContext) {
    use gpui::{px, size};
    let (page, cx) = cx.add_window_view(|_, cx| MailPage::new(cx));
    cx.simulate_resize(size(px(1620.), px(840.)));
    page.update(cx, show_message);
    cx.run_until_parked();
    let list = cx.debug_bounds("mail-results").unwrap();
    let reader = cx.debug_bounds("mail-reader").unwrap();
    assert!(list.right() <= reader.left());
    assert!(reader.size.width > list.size.width);
    assert!(cx.debug_bounds("mail-message-33").is_some());
    assert!(cx.debug_bounds("mail-reader-archive").is_some());
    assert!(cx.debug_bounds("mail-reader-trash").is_some());
    cx.simulate_resize(size(px(780.), px(660.)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("mail-results").is_none());
    assert!(cx.debug_bounds("mail-reader").is_some());
    click(cx, "mail-reply");
    page.update(cx, |page, cx| {
        assert!(page.screen == Screen::Compose);
        let draft = page.composer.draft(cx);
        assert_eq!(draft.to, "reply@example.test");
        assert_eq!(draft.subject, "Re: The new project");
        assert_eq!(draft.in_reply_to, fixture().message_id);
    });
    click(cx, "mail-show-copies");
    assert!(page.update(cx, |page, _| page.composer.show_copies));
    click(cx, "mail-back");
    assert!(cx.debug_bounds("mail-reader").is_some());
    click(cx, "mail-back");
    assert!(cx.debug_bounds("mail-results").is_some());
    assert!(cx.debug_bounds("mail-reader").is_none());
    assert!(page.update(cx, |page, cx| page.has_draft(cx)));
}

#[gpui::test]
fn mailbox_updates_are_scoped_and_reflected_in_both_panes(cx: &mut TestAppContext) {
    use arke_mail::Action;
    let (page, cx) = cx.add_window_view(|_, cx| MailPage::new(cx));
    page.update(cx, |page, cx| {
        show_message(page, cx);
        let mut stale = fixture();
        stale.mailbox = "Sent".into();
        page.patch_listing(&stale, Action::Trash, cx);
        assert_eq!(page.messages.len(), 1);
        assert!(!page.patch_listing(&fixture(), Action::Star(true), cx));
        assert!(page.messages[0].starred);
        assert!(page.reader.as_ref().unwrap().summary.starred);
        assert!(!page.patch_listing(&fixture(), Action::MarkRead(true), cx));
        assert!(!page.messages[0].unread);
        assert!(!page.reader.as_ref().unwrap().summary.unread);
        assert!(page.patch_listing(&fixture(), Action::Archive, cx));
        assert!(page.reader.is_none() && page.messages.is_empty());
        assert!(page.screen == Screen::Inbox);
        assert_eq!(page.total, 0);
    });
}

#[gpui::test]
fn mailbox_header_stays_in_view_as_results_scroll(cx: &mut TestAppContext) {
    use gpui::{point, px, size};
    let (page, cx) = cx.add_window_view(|_, cx| MailPage::new(cx));
    cx.simulate_resize(size(px(1500.), px(720.)));
    page.update(cx, |page, cx| {
        show_message(page, cx);
        page.reader = None;
        page.messages = (1..=50)
            .map(|uid| super::Summary { uid, ..fixture() })
            .collect();
        page.total = 187;
        page.navigate(Screen::Inbox, cx);
    });
    cx.run_until_parked();
    let bar = cx.debug_bounds("mail-search").unwrap();
    let list = cx.debug_bounds("mail-results").unwrap();
    assert!(bar.size.width > px(320.));
    assert!(list.size.width > px(1400.) && list.top() >= bar.bottom());
    let row = cx.debug_bounds("mail-message-1").unwrap();
    page.update(cx, |page, cx| {
        page.list_scroll.set_offset(point(px(0.), px(-250.)));
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds("mail-search").unwrap(), bar);
    assert!(
        cx.debug_bounds("mail-message-1")
            .is_none_or(|m| m.top() < row.top())
    );
}

#[gpui::test]
fn loading_placeholders_keep_existing_results_visible(cx: &mut TestAppContext) {
    use gpui::{px, size};
    let (page, cx) = cx.add_window_view(|_, cx| MailPage::new(cx));
    cx.simulate_resize(size(px(1560.), px(780.)));
    page.update(cx, |page, cx| {
        page.refreshing = true;
        page.navigate(Screen::Inbox, cx);
    });
    cx.run_until_parked();
    let search = cx.debug_bounds("mail-search").unwrap();
    assert!(cx.debug_bounds("mail-list-skeleton").is_some());
    page.update(cx, |page, cx| {
        show_message(page, cx);
        page.reader.as_mut().unwrap().body = None;
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds("mail-search").unwrap(), search);
    assert!(cx.debug_bounds("mail-message-33").is_some());
    assert!(cx.debug_bounds("mail-list-skeleton").is_none());
    assert!(cx.debug_bounds("mail-reader-skeleton").is_some());
    page.update(cx, |page, cx| {
        page.refreshing = false;
        page.reader.as_mut().unwrap().body = Some("Loaded".into());
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("mail-reader-skeleton").is_none());
    assert!(cx.debug_bounds("mail-reply").is_some());
}

#[gpui::test]
fn search_previews_headers_and_clear_cancels_stale_work(cx: &mut TestAppContext) {
    use arke_mail::Listing;
    use gpui::{px, size};
    cx.update(crate::text_input::bind_keys);
    let (page, cx) = cx.add_window_view(|_, cx| MailPage::new(cx));
    cx.simulate_resize(size(px(1520.), px(800.)));
    page.update(cx, |page, cx| {
        page.navigate(Screen::Inbox, cx);
        let unrelated = super::Summary {
            uid: 34,
            sender: "Lou <lou@example.test>".into(),
            subject: "Other subject".into(),
            ..fixture()
        };
        page.accept_listing(
            Listing {
                messages: vec![unrelated, fixture()],
                total: 94,
            },
            cx,
        );
    });
    cx.run_until_parked();
    click(cx, "mail-search");
    cx.simulate_input("ada");
    cx.run_until_parked();
    let earlier = page.update(cx, |page, _| {
        assert_eq!(page.query.search, "ada");
        assert!(page.results.preview && page.refreshing);
        assert_eq!(page.messages.len(), 1);
        assert_eq!(page.messages[0].uid, 33);
        page.inbox_request
    });
    cx.simulate_input(" subject:project");
    cx.run_until_parked();
    let latest = page.update(cx, |page, cx| {
        assert_eq!(page.query.search, "ada subject:project");
        assert!(page.inbox_request > earlier);
        page.finish_search(earlier, Err("Superseded".into()), cx);
        assert!(page.inbox_error.is_none() && page.refreshing);
        page.inbox_request
    });
    click(cx, "mail-clear");
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(500));
    cx.run_until_parked();
    page.update(cx, |page, cx| {
        page.finish_search(
            latest,
            Ok(Listing {
                messages: vec![],
                total: 0,
            }),
            cx,
        );
        assert!(!page.results.preview && !page.refreshing);
        assert_eq!(page.total, 94);
        assert_eq!(page.messages.len(), 2);
        assert!(page.query.search.is_empty());
        page.reset_mailbox(cx);
        assert!(page.results.cache.lookup(&page.query).is_none());
    });
}
