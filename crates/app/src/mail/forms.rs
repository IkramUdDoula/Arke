use std::collections::HashMap;
use std::path::PathBuf;

use arke_mail::{Account, Draft};
use gpui::{
    App, Context, Div, Entity, FocusHandle, Focusable as _, SharedString, Window, div, prelude::*,
};
use rust_i18n::t;

use super::MailPage;
use crate::components::{field, field_frame};
use crate::text_input::TextInput;
use crate::theme;

const IMAP_GMAIL: &str = "imap.gmail.com";
const SMTP_GMAIL: &str = "smtp.gmail.com";
const IMAP_TLS_PORT: u16 = 993;
const SMTP_TLS_PORT: u16 = 465;
const RECIPIENT_CHARS: usize = 50 * 256;
pub(super) const MESSAGE_CHARS: usize = 64 * 1024;

pub(super) struct SetupFields {
    email: Entity<TextInput>,
    password: Entity<TextInput>,
    editing: Option<String>,
}

impl SetupFields {
    pub(super) fn new(cx: &mut Context<MailPage>) -> Self {
        let mut fields = Self {
            email: input(cx, 254),
            password: cx.new(|cx| {
                let mut password = TextInput::new("", cx).key_stop();
                password.set_max_len(1024);
                password.set_masked(true, cx);
                password
            }),
            editing: None,
        };
        fields.load(None, cx);
        fields
    }

    pub(super) fn load(&mut self, account: Option<&Account>, cx: &mut App) {
        self.clear_password(cx);
        self.editing = account.map(|a| a.email.clone());
        set(&self.email, account.map_or("", |a| &a.email), cx);
    }

    pub(super) fn clear_password(&self, cx: &mut App) {
        set(&self.password, "", cx);
    }

    pub(super) const fn editing(&self) -> bool {
        self.editing.is_some()
    }

    pub(super) fn first_focus(&self, cx: &App) -> FocusHandle {
        if self.editing() {
            &self.password
        } else {
            &self.email
        }
        .focus_handle(cx)
    }

    pub(super) fn connection(&self, cx: &App) -> Result<(Account, String), String> {
        let email = address(self.email.read(cx).text())
            .ok_or_else(|| t!("mail.invalid_address").into_owned())?;
        let password = self.password.read(cx).text();
        let password = password.replace(' ', "");
        if password.is_empty() {
            return Err(t!("mail.password_required").into_owned());
        }
        if password.chars().count() != 16 {
            return Err(t!("mail.invalid_app_password").into_owned());
        }
        Ok((
            Account {
                email: email.into(),
                imap_host: IMAP_GMAIL.into(),
                imap_port: IMAP_TLS_PORT,
                smtp_host: SMTP_GMAIL.into(),
                smtp_port: SMTP_TLS_PORT,
                starttls: false,
            },
            password,
        ))
    }

    pub(super) fn render(&self, window: &Window, cx: &mut Context<MailPage>) -> Div {
        let password_label = t!("mail.app_password");
        let email_label = t!("mail.address").into_owned();
        fields()
            .child(labeled(
                email_label,
                self.editing.as_ref().map_or_else(
                    || field(&self.email, window, cx),
                    |email| {
                        field_frame(false)
                            .text_color(theme::text_muted())
                            .child(email.clone())
                    },
                ),
            ))
            .child(labeled(
                password_label.into_owned(),
                field(&self.password, window, cx),
            ))
            .child(theme::type_caption(div()).child(t!("mail.gmail_hint").into_owned()))
    }
}

pub(super) struct ComposeFields {
    to: Entity<TextInput>,
    cc: Entity<TextInput>,
    bcc: Entity<TextInput>,
    subject: Entity<TextInput>,
    body: Entity<TextInput>,
    owner: String,
    drafts: HashMap<String, Draft>,
    in_reply_to: Option<String>,
    pub(super) attachments: Vec<PathBuf>,
    pub(super) show_copies: bool,
    pub(super) picking: bool,
    pub(super) generation: u64,
}

impl ComposeFields {
    pub(super) fn new(cx: &mut Context<MailPage>) -> Self {
        let body = cx.new(|cx| {
            let mut body = TextInput::new("", cx).key_stop().multiline();
            body.set_max_len(MESSAGE_CHARS);
            body
        });
        Self {
            to: input(cx, RECIPIENT_CHARS),
            cc: input(cx, RECIPIENT_CHARS),
            bcc: input(cx, RECIPIENT_CHARS),
            subject: input(cx, 512),
            body,
            owner: String::new(),
            drafts: HashMap::new(),
            in_reply_to: None,
            attachments: Vec::new(),
            show_copies: false,
            picking: false,
            generation: 0,
        }
    }

    pub(super) fn first_focus(&self, cx: &App) -> FocusHandle {
        self.to.focus_handle(cx)
    }

    pub(super) fn draft(&self, cx: &App) -> Draft {
        Draft {
            to: self.to.read(cx).text().to_owned(),
            cc: self.cc.read(cx).text().to_owned(),
            bcc: self.bcc.read(cx).text().to_owned(),
            subject: self.subject.read(cx).text().to_owned(),
            body: self.body.read(cx).text().to_owned(),
            in_reply_to: self.in_reply_to.clone(),
            attachments: self.attachments.clone(),
        }
    }

    pub(super) fn has_draft(&self, email: &str, cx: &App) -> bool {
        if self.owner.eq_ignore_ascii_case(email) {
            self.in_reply_to.is_some()
                || !self.attachments.is_empty()
                || [&self.to, &self.cc, &self.bcc, &self.subject, &self.body]
                    .into_iter()
                    .any(|field| !field.read(cx).text().is_empty())
        } else {
            self.drafts.contains_key(&email.to_ascii_lowercase())
        }
    }

    pub(super) fn focus_response(&self, forward: bool, window: &mut Window, cx: &mut App) {
        self.body.update(cx, |body, cx| body.select_range(0..0, cx));
        if forward || self.to.read(cx).text().is_empty() {
            window.focus(&self.to.focus_handle(cx), cx);
        } else {
            window.focus(&self.body.focus_handle(cx), cx);
        }
    }

    pub(super) fn for_account(&mut self, email: &str, cx: &mut App) {
        if self.owner.eq_ignore_ascii_case(email) {
            return;
        }
        if !self.owner.is_empty() && self.has_draft(&self.owner, cx) {
            let draft = self.draft(cx);
            self.drafts.insert(std::mem::take(&mut self.owner), draft);
        }
        self.owner = email.to_ascii_lowercase();
        let draft = self.drafts.remove(&self.owner).unwrap_or_default();
        self.load(draft, cx);
    }

    pub(super) fn forget(&mut self, email: &str, cx: &mut App) {
        self.drafts.remove(&email.to_ascii_lowercase());
        if self.owner.eq_ignore_ascii_case(email) {
            self.owner.clear();
            self.clear(cx);
        }
    }

    pub(super) fn clear(&mut self, cx: &mut App) {
        self.load(Draft::default(), cx);
    }

    pub(super) fn load(&mut self, draft: Draft, cx: &mut App) {
        self.generation += 1;
        self.picking = false;
        self.show_copies = !draft.cc.is_empty() || !draft.bcc.is_empty();
        self.in_reply_to = draft.in_reply_to;
        self.attachments = draft.attachments;
        set(&self.to, draft.to, cx);
        set(&self.cc, draft.cc, cx);
        set(&self.bcc, draft.bcc, cx);
        set(&self.subject, draft.subject, cx);
        set(&self.body, draft.body, cx);
    }

    pub(super) fn render(&self, window: &Window, cx: &App) -> Div {
        let height =
            (window.viewport_size().height * 0.38).clamp(theme::h_ctl() * 6., theme::h_ctl() * 12.);
        div()
            .flex()
            .flex_col()
            .gap(theme::s_8())
            .child(compose_line(
                t!("mail.to").into_owned(),
                field(&self.to, window, cx),
            ))
            .when(self.show_copies, |d| {
                d.child(compose_line(
                    t!("compose.cc").into_owned(),
                    field(&self.cc, window, cx),
                ))
                .child(compose_line(
                    t!("compose.bcc").into_owned(),
                    field(&self.bcc, window, cx),
                ))
            })
            .child(
                theme::type_caption(div())
                    .ml(theme::h_ctl() * 2.5 + theme::s_8())
                    .child(t!("compose.recipients_hint").into_owned()),
            )
            .child(compose_line(
                t!("mail.subject").into_owned(),
                field(&self.subject, window, cx),
            ))
            .child(labeled(
                t!("mail.message").into_owned(),
                field_frame(self.body.focus_handle(cx).is_focused(window))
                    .h(height)
                    .py(theme::s_8())
                    .items_stretch()
                    .debug_selector(|| "mail-compose-body".to_owned())
                    .child(self.body.clone()),
            ))
    }
}

fn compose_line(label: String, input: Div) -> Div {
    div()
        .flex()
        .items_center()
        .gap(theme::s_8())
        .child(
            div()
                .w(theme::h_ctl() * 2.5)
                .flex_none()
                .child(crate::net_dialog::label(label)),
        )
        .child(input.flex_1().min_w_0())
        .when(crate::a11y::active(), |d| {
            d.child(crate::a11y::end_label_scope())
        })
}

fn labeled(label: String, field: Div) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(theme::s_4())
        .child(crate::net_dialog::label(label))
        .child(field)
        .when(crate::a11y::active(), |d| {
            d.child(crate::a11y::end_label_scope())
        })
}

fn fields() -> Div {
    div().flex().flex_col().gap(theme::s_12())
}

fn input(cx: &mut App, max: usize) -> Entity<TextInput> {
    cx.new(|cx| {
        let mut input = TextInput::new("", cx).key_stop();
        input.set_max_len(max);
        input
    })
}

fn set(input: &Entity<TextInput>, text: impl Into<SharedString>, cx: &mut App) {
    input.update(cx, |input, cx| input.set_text(text, cx));
}

pub(super) fn supported_account(account: &Account) -> bool {
    let host = |value: &str| value.trim_end_matches('.').to_ascii_lowercase();
    host(&account.imap_host) == IMAP_GMAIL
        && account.imap_port == IMAP_TLS_PORT
        && host(&account.smtp_host) == SMTP_GMAIL
        && ((account.smtp_port == SMTP_TLS_PORT && !account.starttls)
            || (account.smtp_port == 587 && account.starttls))
}

fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// The account field accepts one bare address for authentication.
fn address(text: &str) -> Option<&str> {
    let text = text.trim();
    let (name, host) = text.rsplit_once('@')?;
    let valid_name = !name.is_empty()
        && name.len() <= 64
        && name.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-/=?^_`{|}~".contains(&b))
        });
    (valid_name && valid_host(host) && text.len() <= 254).then_some(text)
}

#[cfg(test)]
mod tests {
    #[gpui::test]
    fn account_drafts_restore_copies_and_attachment_paths(cx: &mut gpui::TestAppContext) {
        let (page, cx) = cx.add_window_view(|_, cx| super::MailPage::new(cx));
        page.update(cx, |page, cx| {
            let composer = &mut page.composer;
            let first = "one@example.test";
            let second = "two@example.test";
            let file = std::path::PathBuf::from("agenda.txt");
            composer.for_account(first, cx);
            composer.load(
                arke_mail::Draft {
                    cc: "copy@example.test".into(),
                    bcc: "blind@example.test".into(),
                    attachments: vec![file.clone()],
                    ..arke_mail::Draft::default()
                },
                cx,
            );
            composer.for_account(second, cx);
            assert!(!composer.has_draft(second, cx));
            assert!(composer.has_draft(first, cx));
            composer.for_account(first, cx);
            let draft = composer.draft(cx);
            assert_eq!(draft.cc, "copy@example.test");
            assert_eq!(draft.bcc, "blind@example.test");
            assert_eq!(draft.attachments, [file]);
            assert!(composer.show_copies);
            composer.clear(cx);
            assert!(!composer.has_draft(first, cx));
        });
    }

    #[gpui::test]
    fn gmail_checks_the_app_password_before_connecting(cx: &mut gpui::TestAppContext) {
        let (page, cx) = cx.add_window_view(|_, cx| super::MailPage::new(cx));
        page.update(cx, |page, cx| {
            let setup = &page.setup;
            super::set(&setup.email, "reader@example.test", cx);
            super::set(&setup.password, "short", cx);
            assert_eq!(
                setup.connection(cx).unwrap_err(),
                rust_i18n::t!("mail.invalid_app_password")
            );
            super::set(&setup.password, "abcd efgh ijkl mnop", cx);
            let (account, password) = setup.connection(cx).unwrap();
            assert_eq!(password, "abcdefghijklmnop");
            assert_eq!(account.imap_host, super::IMAP_GMAIL);
            assert_eq!(account.smtp_host, super::SMTP_GMAIL);
        });
    }

    #[test]
    fn address_is_one_bare_mailbox() {
        assert_eq!(
            super::address(" Alice+tag@example.org "),
            Some("Alice+tag@example.org")
        );
        for invalid in [
            "not an email",
            "a@",
            "a..b@test.org",
            "a@test.org, b@test.org",
            "Alice <a@test.org>",
            "a@bad_domain",
            "a\nb@host",
        ] {
            assert_eq!(super::address(invalid), None);
        }
    }

    #[test]
    fn only_gmail_endpoints_are_supported_including_workspace_addresses() {
        let gmail = arke_mail::Account {
            email: "reader@workspace.example".into(),
            imap_host: "imap.gmail.com".into(),
            imap_port: 993,
            smtp_host: "smtp.gmail.com".into(),
            smtp_port: 465,
            starttls: false,
        };
        assert!(super::supported_account(&gmail));
        assert!(super::supported_account(&arke_mail::Account {
            smtp_port: 587,
            starttls: true,
            ..gmail.clone()
        }));
        assert!(!super::supported_account(&arke_mail::Account {
            imap_host: "imap.example.test".into(),
            ..gmail.clone()
        }));
        assert!(!super::supported_account(&arke_mail::Account {
            smtp_host: "smtp.example.test".into(),
            ..gmail.clone()
        }));
        assert!(!super::supported_account(&arke_mail::Account {
            smtp_port: 587,
            starttls: false,
            ..gmail
        }));
    }
}
