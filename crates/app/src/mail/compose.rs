//! Composition, attachment selection, and plain-text replies and forwards.

use std::path::{Path, PathBuf};

use arke_mail::{Draft, MAX_ATTACHMENTS, Summary};
use gpui::{
    Context, Div, PathPromptOptions, PromptButton, PromptLevel, Role, SharedString, Window, div,
    prelude::*, svg,
};
use rust_i18n::t;

use super::{MailPage, Screen, plain_text};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{Button, ButtonVariant, Card, error_line};
use crate::theme;

/// Leave room before the quote for a reply and keep work on the UI thread bounded.
const QUOTE_BYTES: usize = 16 * 1024;

impl MailPage {
    pub(super) fn compose_form(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let title = t!("mail.compose").into_owned();
        let header = toolbar()
            .child(
                Button::new("mail-back", t!("mail.back").into_owned())
                    .icon(Icon::ArrowLeft)
                    .variant(ButtonVariant::Quiet)
                    .key_stop()
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, window, cx| this.back(window, cx))),
            )
            .child(
                theme::type_window_title(
                    div()
                        .id("mail-compose-heading")
                        .a11y(Role::Heading, title.clone())
                        .aria_level(1),
                )
                .child(title),
            );
        let mut content = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .child(header);
        if self.busy {
            let sending = t!("mail.sending").into_owned();
            return content.child(
                theme::type_detail(
                    div()
                        .id("mail-sending")
                        .a11y_live(Role::Status, sending.clone()),
                )
                .child(sending),
            );
        }

        let address = self
            .active
            .as_ref()
            .map_or("", |account| account.email.as_str());
        let top = toolbar()
            .justify_between()
            .child(
                theme::type_detail(div())
                    .min_w_0()
                    .truncate()
                    .child(t!("mail.from_address", email = address).into_owned()),
            )
            .when(!self.composer.show_copies, |row| {
                row.child(
                    Button::new("mail-show-copies", t!("compose.show_copies").into_owned())
                        .variant(ButtonVariant::Quiet)
                        .key_stop()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.composer.show_copies = true;
                            cx.notify();
                        })),
                )
            });
        let fields = div()
            .p(theme::s_16())
            .flex()
            .flex_col()
            .gap(theme::s_8())
            .child(top)
            .child(self.composer.render(window, cx));
        content = content.child(Card::new().child(fields));
        if !self.composer.attachments.is_empty() {
            content = content.child(self.attachment_list(cx));
        }
        if let Some(error) = &self.form_error {
            let label = SharedString::from(error.clone());
            content = content.child(
                error_line(label.clone())
                    .id("mail-send-error")
                    .a11y_live(Role::Alert, label),
            );
        }
        content.child(self.compose_actions(cx))
    }

    fn compose_actions(&self, cx: &Context<Self>) -> Div {
        let picking = self.composer.picking;
        let can_attach = !picking && self.composer.attachments.len() < MAX_ATTACHMENTS;
        toolbar()
            .child(
                Button::new("mail-send", t!("mail.send").into_owned())
                    .icon(Icon::Send)
                    .variant(ButtonVariant::Primary)
                    .key_stop()
                    .disabled(picking)
                    .on_click(cx.listener(|this, _, window, cx| this.send(window, cx))),
            )
            .child(
                Button::new("mail-attach", t!("compose.attach").into_owned())
                    .icon(Icon::Paperclip)
                    .key_stop()
                    .disabled(!can_attach)
                    .on_click(cx.listener(|this, _, _, cx| this.choose_attachments(cx))),
            )
            .child(div().flex_1())
            .child(
                Button::new("mail-discard", t!("compose.discard").into_owned())
                    .icon(Icon::Trash)
                    .variant(ButtonVariant::QuietDanger)
                    .key_stop()
                    .disabled(picking)
                    .on_click(cx.listener(|this, _, window, cx| this.discard_draft(window, cx))),
            )
    }

    fn attachment_list(&self, cx: &Context<Self>) -> Card {
        Card::new().children(
            self.composer
                .attachments
                .iter()
                .enumerate()
                .map(|(ix, path)| {
                    let name = attachment_name(path);
                    let remove = t!("compose.remove_attachment", name = &name).into_owned();
                    div()
                        .flex()
                        .items_center()
                        .gap(theme::s_8())
                        .px(theme::s_12())
                        .py(theme::s_4())
                        .child(
                            svg()
                                .path(Icon::Paperclip.path())
                                .flex_none()
                                .size(theme::icon())
                                .text_color(theme::text_muted()),
                        )
                        .child(
                            theme::type_dense(div())
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(name),
                        )
                        .child(
                            Button::new(("mail-detach", ix), t!("compose.remove").into_owned())
                                .variant(ButtonVariant::Subtle)
                                .key_stop()
                                .disabled(self.composer.picking)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if !this.busy
                                        && !this.composer.picking
                                        && ix < this.composer.attachments.len()
                                    {
                                        this.composer.attachments.remove(ix);
                                        this.form_error = None;
                                        cx.notify();
                                    }
                                }))
                                .into_div()
                                .a11y(Role::Button, remove),
                        )
                }),
        )
    }

    fn choose_attachments(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.composer.picking || self.composer.attachments.len() >= MAX_ATTACHMENTS
        {
            return;
        }
        self.composer.picking = true;
        let generation = self.composer.generation;
        cx.notify();
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(t!("compose.attach").into_owned().into()),
        });
        cx.spawn(async move |page, cx| {
            let selected = picker.await;
            let _ = page.update(cx, |this, cx| {
                if this.composer.generation != generation {
                    return;
                }
                this.composer.picking = false;
                if this.screen == Screen::Compose && !this.busy {
                    match selected {
                        Ok(Ok(Some(paths))) => {
                            this.form_error =
                                add_attachments(&mut this.composer.attachments, paths).err();
                        }
                        Ok(Ok(None)) => {}
                        _ => this.form_error = Some(t!("compose.picker_failed").into_owned()),
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn discard_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.composer.picking || self.screen != Screen::Compose {
            return;
        }
        let address = self
            .active
            .as_ref()
            .map_or("", |account| account.email.as_str());
        if !self.composer.has_draft(address, cx) {
            self.back(window, cx);
            return;
        }
        let generation = self.composer.generation;
        let wanted = window.prompt(
            PromptLevel::Warning,
            &t!("compose.discard_title"),
            None,
            &[
                PromptButton::cancel(t!("confirm.cancel").into_owned()),
                PromptButton::ok(t!("compose.discard").into_owned()),
            ],
            cx,
        );
        cx.spawn_in(window, async move |page, cx| {
            if let Ok(1) = wanted.await {
                let _ = page.update_in(cx, |this, window, cx| {
                    if this.screen == Screen::Compose
                        && this.composer.generation == generation
                        && !this.busy
                    {
                        this.composer.clear(cx);
                        this.back(window, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn respond(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(account), Some(reader)) = (self.active.clone(), &self.reader) else {
            return;
        };
        let Some(body) = &reader.body else { return };
        if self.busy {
            return;
        }
        let draft = response_draft(&reader.summary, body, forward);
        if !self.composer.has_draft(&account.email, cx) {
            self.start_response(draft, forward, window, cx);
            return;
        }
        let request = self.read_request;
        let wanted = window.prompt(
            PromptLevel::Warning,
            &t!("compose.replace_title"),
            Some(&t!("compose.replace_detail")),
            &[
                PromptButton::cancel(t!("confirm.cancel").into_owned()),
                PromptButton::ok(t!("compose.replace_action").into_owned()),
            ],
            cx,
        );
        cx.spawn_in(window, async move |page, cx| {
            if let Ok(1) = wanted.await {
                let _ = page.update_in(cx, |this, window, cx| {
                    if this.screen == Screen::Read
                        && this.read_request == request
                        && this.active.as_ref() == Some(&account)
                        && !this.busy
                    {
                        this.start_response(draft, forward, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn start_response(
        &mut self,
        draft: Draft,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.compose(window, cx);
        self.composer.load(draft, cx);
        self.composer.focus_response(forward, window, cx);
        cx.notify();
    }
}

fn toolbar() -> Div {
    div().flex().flex_wrap().items_center().gap(theme::s_8())
}

fn attachment_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || t!("compose.attachment").into_owned(),
        |name| clean_line(&name.to_string_lossy()),
    )
}

fn add_attachments(current: &mut Vec<PathBuf>, selected: Vec<PathBuf>) -> Result<(), String> {
    let mut additions = Vec::new();
    for path in selected {
        if !current.contains(&path) && !additions.contains(&path) {
            if current.len() + additions.len() == MAX_ATTACHMENTS {
                return Err(t!("compose.attachment_limit", count = MAX_ATTACHMENTS).into_owned());
            }
            additions.push(path);
        }
    }
    current.extend(additions);
    Ok(())
}

fn clean_line(text: &str) -> String {
    plain_text(text).replace(['\n', '\t'], " ")
}

fn response_draft(message: &Summary, body: &str, forward: bool) -> Draft {
    let sender = clean_line(&message.sender);
    let subject = clean_line(&message.subject);
    let subject = subject.trim();
    let quote = &body[..body.floor_char_boundary(QUOTE_BYTES)];
    let mut text = if forward {
        let recipient = clean_line(&message.recipient);
        let date = clean_line(&message.date);
        format!(
            "\n\n{}\n{}\n{} {recipient}\n{} {date}\n{} {subject}\n\n{quote}",
            t!("compose.forwarded_message"),
            t!("mail.from_address", email = &sender),
            t!("mail.to"),
            t!("compose.date"),
            t!("mail.subject"),
        )
    } else {
        let mut text = format!("\n\n{}", t!("compose.quoted_from", sender = &sender));
        for line in quote.split('\n') {
            text.push_str("\n> ");
            text.push_str(line);
        }
        text
    };
    if quote.len() < body.len() {
        text.push_str("\n\n");
        text.push_str(&t!("compose.quote_shortened"));
    }
    let prefix = if forward { "Fwd:" } else { "Re:" };
    let subject = if subject
        .get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
    {
        subject.to_owned()
    } else {
        format!("{prefix} {subject}")
    };
    Draft {
        to: if forward {
            String::new()
        } else {
            message.reply_to.clone()
        },
        subject: subject[..subject.floor_char_boundary(512)].to_owned(),
        body: text,
        in_reply_to: if forward {
            None
        } else {
            message.message_id.clone()
        },
        ..Draft::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_uses_reply_to_keeps_one_prefix_and_quotes_plain_text() {
        let message = Summary {
            sender: "Example sender <other@example.test>".into(),
            reply_to: "reply@example.test".into(),
            subject: "re: Project".into(),
            message_id: Some("thread@example.test".into()),
            ..Summary::default()
        };
        let draft = response_draft(&message, "one\n\ntwo", false);
        assert_eq!(draft.to, "reply@example.test");
        assert_eq!(draft.subject, "re: Project");
        assert_eq!(draft.in_reply_to, message.message_id);
        assert!(draft.body.ends_with("\n> one\n> \n> two"));
    }

    #[test]
    fn forward_keeps_context_without_a_recipient_or_reply_header() {
        let message = Summary {
            sender: "a@example.test".into(),
            recipient: "b@example.test".into(),
            reply_to: "a@example.test".into(),
            subject: "Project".into(),
            message_id: Some("thread@example.test".into()),
            ..Summary::default()
        };
        let draft = response_draft(&message, "message text", true);
        assert!(draft.to.is_empty());
        assert!(draft.in_reply_to.is_none());
        assert_eq!(draft.subject, "Fwd: Project");
        assert!(draft.body.contains("b@example.test"));
        assert!(draft.body.ends_with("message text"));
    }

    #[test]
    fn attaching_paths_deduplicates_and_keeps_previous_selection_when_full() {
        let mut paths = vec![PathBuf::from("one")];
        assert!(
            add_attachments(&mut paths, vec![PathBuf::from("one"), PathBuf::from("two")]).is_ok()
        );
        assert_eq!(paths, [PathBuf::from("one"), PathBuf::from("two")]);
        let excessive = (0..MAX_ATTACHMENTS)
            .map(|ix| PathBuf::from(ix.to_string()))
            .collect();
        assert!(add_attachments(&mut paths, excessive).is_err());
        assert_eq!(paths.len(), 2);
    }
}
