//! A focused message view that works beside the results or on its own.
use std::sync::Arc;

use arke_mail::Folder;
use chrono::Local;
use gpui::{ClipboardItem, Context, Div, Window, div, prelude::*, svg};
use rust_i18n::t;

use super::inbox::{avatar, display_name, local_date};
use super::{MailPage, actions, alert, column, from, heading, skeleton, status, subject};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{Button, ButtonSize, ButtonVariant, IconButton};
use crate::theme;
use crate::workspace::tooltip;

impl MailPage {
    pub(super) fn message(&self, window: &Window, cx: &Context<Self>) -> Div {
        let Some(reader) = &self.reader else {
            return column();
        };
        let message = &reader.summary;
        let sender = from(message);
        let display = display_name(&sender);
        let date = local_date(&message.date, Local::now().date_naive(), true);
        let formatted = reader.document.is_some() && !reader.show_plain;
        let document = reader.document.clone();
        let toolbar = div()
            .flex()
            .items_center()
            .flex_wrap()
            .justify_between()
            .flex_none()
            .px(theme::s_12())
            .py(theme::s_8())
            .border_b_1()
            .border_color(theme::line())
            .child(
                IconButton::new(
                    "mail-back",
                    Icon::ArrowLeft,
                    t!("mailbox.back").into_owned(),
                )
                .key_stop()
                .tooltip(tooltip(t!("mailbox.back").into_owned()))
                .on_click(cx.listener(|this, _, window, cx| this.back(window, cx))),
            )
            .when(reader.document.is_some(), |d| {
                d.child(
                    actions()
                        .child(
                            Button::new("mail-show-html", t!("mail_reader.html").into_owned())
                                .variant(if !reader.show_plain {
                                    ButtonVariant::Standard
                                } else {
                                    ButtonVariant::Quiet
                                })
                                .key_stop()
                                .on_click(cx.listener(|page, _, _, cx| {
                                    if let Some(reader) = &mut page.reader {
                                        reader.show_plain = false;
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("mail-show-plain", t!("mail_reader.plain").into_owned())
                                .variant(if reader.show_plain {
                                    ButtonVariant::Standard
                                } else {
                                    ButtonVariant::Quiet
                                })
                                .key_stop()
                                .on_click(cx.listener(|page, _, _, cx| {
                                    if let Some(reader) = &mut page.reader {
                                        reader.show_plain = true;
                                    }
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(
                self.message_actions(message, true, cx).child(
                    IconButton::new("mail-copy", Icon::Copy, t!("mailbox.copy").into_owned())
                        .key_stop()
                        .disabled(reader.body.is_none())
                        .tooltip(tooltip(t!("mailbox.copy").into_owned()))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(reader) = &mut this.reader
                                && let Some(body) = &reader.body
                            {
                                cx.write_to_clipboard(ClipboardItem::new_string(body.to_string()));
                                reader.notice = Some(t!("mailbox.copied").into_owned());
                                cx.notify();
                            }
                        })),
                ),
            );
        let mut header = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme::s_12())
            .child(avatar(&display))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(theme::type_nav_group(div()).child(sender))
                    .when(!message.recipient.is_empty(), |d| {
                        d.child(theme::type_detail(div()).child(format!(
                            "{} {}",
                            t!("mailbox.to"),
                            message.recipient
                        )))
                    }),
            );
        header = header.child(theme::type_detail(div()).child(date));

        let mut content = column()
            .max_w(theme::read_w())
            .child(heading("mail-subject-heading", subject(message)))
            .child(header);
        if let Some(notice) = &reader.notice {
            content = content.child(status("mail-notice", notice.clone()));
        }
        if let Some(error) = &reader.error {
            let retry = message.clone();
            content = content.child(alert("mail-read-error", error)).child(
                actions().child(
                    Button::new("mail-read-retry", t!("mail.retry").into_owned())
                        .icon(Icon::Refresh)
                        .key_stop()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open(retry.clone(), window, cx)
                        })),
                ),
            );
        }
        if let Some(body) = &reader.body {
            if !reader.attachments.is_empty() {
                let mut attachments = div()
                    .id("mail-reader-attachments")
                    .debug_selector(|| "mail-reader-attachments".to_owned())
                    .flex()
                    .flex_col()
                    .gap(theme::s_4())
                    .child(
                        theme::type_card_heading(div())
                            .child(t!("mailbox.attachments").into_owned()),
                    );
                for (ix, file) in reader.attachments.iter().enumerate() {
                    let file = Arc::clone(file);
                    attachments = attachments.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(theme::s_8())
                            .rounded(theme::r_8())
                            .border_1()
                            .border_color(theme::line())
                            .p(theme::s_8())
                            .child(
                                svg()
                                    .path(Icon::Paperclip.path())
                                    .size(theme::icon())
                                    .flex_none()
                                    .text_color(theme::text_muted()),
                            )
                            .child(
                                theme::type_dense(div())
                                    .min_w_0()
                                    .flex_1()
                                    .truncate()
                                    .child(file.name.clone()),
                            )
                            .child(
                                theme::type_detail(div())
                                    .child(arke_core::format::format_size(file.bytes.len() as u64)),
                            )
                            .child(
                                IconButton::new(
                                    ("mail-save-attachment", ix),
                                    Icon::KfDownload,
                                    t!("mailbox.save_as").into_owned(),
                                )
                                .key_stop()
                                .tooltip(tooltip(t!("mailbox.save_as").into_owned()))
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.save_attachment(Arc::clone(&file), cx)
                                    },
                                )),
                            ),
                    );
                }
                content = content.child(attachments);
            }
            content = if formatted {
                if document.as_ref().is_some_and(|doc| doc.has_remote_images())
                    && !reader.remote_images
                {
                    content.child(
                        actions()
                            .child(
                                theme::type_detail(div())
                                    .child(t!("mail_reader.images_hidden").into_owned()),
                            )
                            .child(
                                Button::new(
                                    "mail-load-images",
                                    if reader.rebuilding {
                                        t!("mail_reader.loading").into_owned()
                                    } else {
                                        t!("mail_reader.load_images").into_owned()
                                    },
                                )
                                .disabled(reader.rebuilding)
                                .key_stop()
                                .on_click(cx.listener(|page, _, _, cx| page.load_images(cx))),
                            ),
                    )
                } else {
                    content
                }
            } else if body.trim().is_empty() {
                content
                    .child(theme::type_caption(div()).child(t!("mail.empty_message").into_owned()))
            } else {
                content.child(
                    div()
                        .id("mail-message-body")
                        .debug_selector(|| "mail-message-body".to_owned())
                        .w_full()
                        .min_w_0()
                        .text_size(theme::fs_15())
                        .child(body.clone()),
                )
            };
        } else if reader.error.is_none() {
            content = content.child(
                div()
                    .id("mail-body-loading")
                    .debug_selector(|| "mail-body-loading".to_owned())
                    .a11y_announce(|| Some(t!("mail.loading_message").into_owned()))
                    .child(skeleton::reader()),
            );
        }
        let header = div()
            .id("mail-reader-body")
            .min_h_0()
            .min_w_0()
            .when(formatted, |d| d.max_h(theme::scaled_px(240.)).flex_none())
            .when(!formatted, |d| d.flex_1())
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(
                div()
                    .w_full()
                    .flex()
                    .justify_center()
                    .p(theme::s_20())
                    .child(content),
            );
        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .flex()
            .flex_col()
            .debug_selector(|| "mail-reader".to_owned())
            .child(toolbar)
            .child(header)
            .when(formatted, |d| {
                d.child(
                    div()
                        .id("mail-html-body")
                        .debug_selector(|| "mail-html-body".to_owned())
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .when_some(document, |d, document| {
                            d.child(
                                crate::mail::html::HtmlView::new(document)
                                    .visible(!crate::workspace::tooltips_hidden(window)),
                            )
                        }),
                )
            })
            .when(reader.body.is_some(), |d| {
                d.child(
                    actions()
                        .flex_none()
                        .border_t_1()
                        .border_color(theme::line())
                        .px(theme::s_20())
                        .py(theme::s_12())
                        .child(
                            Button::new("mail-reply", t!("mailbox.reply").into_owned())
                                .size(ButtonSize::Regular)
                                .icon(Icon::Reply)
                                .key_stop()
                                .disabled(
                                    message.reply_to.is_empty() || message.folder == Folder::Sent,
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.respond(false, window, cx)
                                })),
                        )
                        .child(
                            Button::new("mail-forward", t!("mailbox.forward").into_owned())
                                .size(ButtonSize::Regular)
                                .variant(ButtonVariant::Quiet)
                                .icon(Icon::Forward)
                                .key_stop()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.respond(true, window, cx)
                                })),
                        ),
                )
            })
    }
}
