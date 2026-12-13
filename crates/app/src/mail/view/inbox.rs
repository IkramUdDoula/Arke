//! Mailbox chrome stays in place while the message list and reader scroll independently.
use arke_mail::{Action, Folder, PAGE_SIZE, Summary};
use chrono::{DateTime, Datelike as _, Local, NaiveDate};
use gpui::{
    AnyElement, ClickEvent, Context, Div, Focusable as _, Role, SharedString, Window, div,
    prelude::*, relative, svg,
};
use rust_i18n::t;

use super::{MailPage, Screen, alert, empty, from, heading, skeleton, status, subject};
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{
    Button, ButtonSize, ButtonVariant, IconButton, IconButtonSize, search_frame,
};
use crate::keynav::KeyStop as _;
use crate::mail::mailbox::same_message;
use crate::theme;
use crate::workspace::tooltip;

const FOLDERS: [(Folder, Icon, &str); 5] = [
    (Folder::Inbox, Icon::Inbox, "mail-inbox"),
    (Folder::Starred, Icon::Star, "mail-starred"),
    (Folder::Sent, Icon::Send, "mail-sent-folder"),
    (Folder::All, Icon::Archive, "mail-all"),
    (Folder::Trash, Icon::Trash, "mail-trash"),
];

fn title(folder: Folder) -> String {
    match folder {
        Folder::Inbox => t!("mail.inbox"),
        Folder::Starred => t!("mailbox.starred"),
        Folder::Sent => t!("mailbox.sent"),
        Folder::All => t!("mailbox.all"),
        Folder::Trash => t!("mailbox.trash"),
    }
    .into_owned()
}

impl MailPage {
    pub(super) fn mailbox(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let room = window.viewport_size().width - theme::sidebar_width();
        let reading = self.screen == Screen::Read;
        let split = reading && room >= theme::scaled_px(1000.);
        let compact = room < theme::scaled_px(940.);
        let small = room < theme::scaled_px(650.);
        let mut body = div()
            .size_full()
            .flex()
            .flex_col()
            .min_h_0()
            .min_w_0()
            .child(self.toolbar(window, compact, small, cx))
            .child(self.navigation(compact, small, cx))
            .child(self.sync_status(cx));
        let busy_status = if self.updating {
            Some(t!("mailbox.updating").into_owned())
        } else if self.refreshing {
            Some(t!("mail.loading_inbox").into_owned())
        } else {
            None
        };
        let notice = if let Some(error) = &self.inbox_error {
            Some(alert("mail-inbox-error", error).into_any_element())
        } else if self.sent {
            Some(status("mail-sent", t!("mail.sent").into_owned()).into_any_element())
        } else {
            None
        };
        if let Some(notice) = notice {
            body = body.child(
                div()
                    .px(theme::s_20())
                    .py(theme::s_6())
                    .flex_none()
                    .child(notice),
            );
        }
        let mut panes = div().flex().flex_1().min_h_0().min_w_0();
        if !reading || split {
            let stacked = split || room < theme::scaled_px(720.);
            let list = div()
                .id("mail-results")
                .debug_selector(|| "mail-results".into())
                .h_full()
                .min_h_0()
                .min_w_0()
                .when(split, |d| {
                    d.w(relative(0.37))
                        .max_w(theme::scaled_px(520.))
                        .flex_none()
                        .border_r_1()
                        .border_color(theme::line())
                })
                .when(!split, |d| d.flex_1())
                .overflow_y_scroll()
                .track_scroll(&self.list_scroll);
            let today = Local::now().date_naive();
            let list = if self.messages.is_empty() && self.refreshing && self.inbox_error.is_none()
            {
                list.child(skeleton::list(stacked))
            } else if self.messages.is_empty() && !self.refreshing && self.inbox_error.is_none() {
                let text = if !self.query.search.is_empty() || self.query.unread {
                    t!("mailbox.no_results")
                } else if self.query.folder == Folder::Inbox {
                    t!("mail.empty_inbox")
                } else {
                    t!("mailbox.empty")
                };
                list.child(empty(Icon::Inbox, text.into_owned()))
            } else {
                list.children(
                    self.messages
                        .iter()
                        .map(|m| self.row(m, stacked, today, cx)),
                )
            };
            panes = panes.child(list);
        }
        if reading {
            panes = panes.child(self.message(window, cx));
        }
        body.child(panes).child(
            div()
                .id("mail-loading-announcement")
                .absolute()
                .top_0()
                .left_0()
                .size_0()
                .a11y_announce(move || busy_status),
        )
    }

    fn toolbar(&self, window: &Window, compact: bool, small: bool, cx: &Context<Self>) -> Div {
        let email = self
            .active
            .as_ref()
            .map_or("", |a| a.email.as_str())
            .to_owned();
        let typed = !self.search.read(cx).text().is_empty() || !self.query.search.is_empty();
        let focused = self.search.focus_handle(cx).is_focused(window);
        let search = search_frame(focused, typed)
            .debug_selector(|| "mail-search".to_owned())
            .h(theme::scaled_px(38.))
            .flex_1()
            .min_w_0()
            .when(!small, |d| d.max_w(theme::scaled_px(680.)))
            .child(
                IconButton::new(
                    "mail-search-submit",
                    Icon::Search,
                    t!("mailbox.open_search").into_owned(),
                )
                .size(IconButtonSize::Compact)
                .tooltip(tooltip(t!("mailbox.search_hint").into_owned()))
                .on_click(cx.listener(|this, _, window, cx| {
                    if this.search.read(cx).text().is_empty() {
                        this.focus_search(window, cx);
                    } else {
                        this.submit_search(cx);
                    }
                })),
            )
            .child(self.search.clone())
            .when(typed, |d| {
                d.child(
                    IconButton::new(
                        "mail-clear",
                        Icon::Close,
                        t!("mailbox.clear_search").into_owned(),
                    )
                    .key_stop()
                    .size(IconButtonSize::Compact)
                    .tooltip(tooltip(t!("mailbox.clear_search").into_owned()))
                    .on_click(cx.listener(|this, _, _, cx| this.clear_search(cx))),
                )
            });
        let identity = div()
            .flex()
            .flex_col()
            .min_w_0()
            .when(small, |d| d.flex_1())
            .when(!small, |d| {
                d.w(theme::scaled_px(if compact { 170. } else { 254. }))
            })
            .child(heading(
                "mail-inbox-heading",
                if self.query.search.is_empty() {
                    title(self.query.folder)
                } else {
                    t!("mail_sync.search_results").into_owned()
                },
            ))
            .child(theme::type_detail(div()).truncate().child(email.clone()));
        let accounts = IconButton::new(
            "mail-accounts",
            Icon::KfUser,
            t!("mail.accounts").into_owned(),
        )
        .key_stop()
        .tooltip(tooltip(format!("{}\n{email}", t!("mail.accounts"))))
        .on_click(cx.listener(|this, _, window, cx| {
            this.navigate(Screen::Accounts, cx);
            window.focus(&this.focus, cx);
        }));
        let label = if self.has_draft(cx) {
            t!("mailbox.draft")
        } else {
            t!("mailbox.compose")
        };
        let compose = Button::new("mail-compose", label.into_owned())
            .icon(Icon::Rename)
            .variant(ButtonVariant::Primary)
            .size(ButtonSize::Regular)
            .key_stop()
            .on_click(cx.listener(|this, _, window, cx| {
                this.reader = None;
                this.compose(window, cx);
            }));
        let mut top = div()
            .flex()
            .items_center()
            .gap(theme::s_12())
            .child(identity);
        let mut header = div()
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .flex_none()
            .px(if small { theme::s_12() } else { theme::s_20() })
            .pt(theme::s_16())
            .pb(theme::s_8());
        if small {
            header = header
                .child(top.child(compose).child(accounts))
                .child(div().flex().child(search));
        } else {
            top = top
                .child(div().flex_1().min_w_0().flex().child(search))
                .child(compose)
                .child(accounts);
            header = header.child(top);
        }
        header
            .relative()
            .children(skeleton::toolbar_progress(self.refreshing || self.updating))
    }

    fn sync_status(&self, cx: &Context<Self>) -> Div {
        let status = self
            .active
            .as_ref()
            .and_then(|a| crate::mail::sync::status(a, cx));
        let running = status.as_ref().is_some_and(|s| s.running);
        let label = if let Some(progress) = status
            .as_ref()
            .filter(|s| s.running)
            .and_then(|s| s.progress.as_ref())
        {
            t!(
                "mail_sync.syncing",
                folder = title(progress.folder),
                done = progress.downloaded,
                total = progress.total
            )
            .into_owned()
        } else if status.as_ref().is_some_and(|s| s.error) {
            t!("mail_sync.failed").into_owned()
        } else if status.as_ref().is_some_and(|s| s.progress.is_some()) && !running {
            t!("mail_sync.ready").into_owned()
        } else {
            t!("mail_sync.pending").into_owned()
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(theme::s_8())
            .px(theme::s_16())
            .h(theme::h_ctl())
            .border_b_1()
            .border_color(theme::line())
            .debug_selector(|| "mail-sync-status".to_owned())
            .child(theme::type_detail(div()).min_w_0().truncate().child(label))
            .when(
                !self.query.search.is_empty() && self.query.folder == Folder::Inbox,
                |d| d.child(theme::type_detail(div()).child(t!("mail_sync.all_mail").into_owned())),
            )
            .child(
                Button::new("mail-sync-now", t!("mail_sync.sync_now").into_owned())
                    .variant(ButtonVariant::Subtle)
                    .icon(Icon::Refresh)
                    .disabled(running)
                    .key_stop()
                    .on_click(cx.listener(|page, _, _, cx| {
                        if let Some(account) = &page.active {
                            crate::mail::sync::sync_now(account, cx);
                        }
                    })),
            )
    }

    fn navigation(&self, compact: bool, small: bool, cx: &Context<Self>) -> Div {
        let mut nav = div().flex().items_center().min_w_0().gap(theme::s_2());
        for (folder, icon, id) in FOLDERS {
            let active = folder == self.query.folder;
            let label = title(folder);
            nav = nav.child(
                div()
                    .id(id)
                    .a11y_button(label.clone())
                    .aria_selected(active)
                    .key_stop()
                    .debug_selector(move || id.to_owned())
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .h(theme::scaled_px(42.))
                    .px(if compact { theme::s_8() } else { theme::s_12() })
                    .gap(theme::s_8())
                    .cursor_pointer()
                    .text_size(theme::fs_13())
                    .border_b_2()
                    .border_color(if active {
                        theme::signal()
                    } else {
                        theme::clear()
                    })
                    .text_color(if active {
                        theme::text()
                    } else {
                        theme::text_muted()
                    })
                    .when(active, |d| d.font_weight(theme::FW_STRONG))
                    .focus_visible(|s| s.bg(theme::wash_strong()))
                    .hover(|s| s.bg(theme::wash()))
                    .tooltip(tooltip(label.clone()))
                    .child(
                        svg()
                            .path(icon.path())
                            .size(theme::icon())
                            .text_color(if active {
                                theme::signal()
                            } else {
                                theme::text_muted()
                            }),
                    )
                    .when(!compact || (active && !small), |d| d.child(label))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.show_folder(folder, cx);
                        window.focus(&this.focus, cx);
                    })),
            );
        }
        let unread = self.query.unread;
        let filter = IconButton::new("mail-unread", Icon::Mail, t!("mailbox.unread").into_owned())
            .key_stop()
            .selected(unread)
            .tooltip(tooltip(t!("mailbox.unread").into_owned()))
            .on_click(cx.listener(|this, _, _, cx| {
                this.query.unread = !this.query.unread;
                this.load_page(0, cx);
            }));
        let mut controls = div().flex().items_center().gap(theme::s_4());
        if compact {
            controls = controls.child(filter);
        } else {
            controls = controls.child(
                Button::new("mail-unread", t!("mailbox.unread").into_owned())
                    .variant(if unread {
                        ButtonVariant::Standard
                    } else {
                        ButtonVariant::Quiet
                    })
                    .icon(if unread { Icon::Check } else { Icon::Mail })
                    .key_stop()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.query.unread = !this.query.unread;
                        this.load_page(0, cx);
                    })),
            );
        }
        let first = self.query.page * PAGE_SIZE;
        let last = first + u32::try_from(self.messages.len()).unwrap_or_default();
        let range = t!(
            "mailbox.range",
            first = first + 1,
            last = last,
            total = self.total
        )
        .into_owned();
        controls = controls
            .child(
                IconButton::new(
                    "mail-refresh",
                    Icon::Refresh,
                    t!("menu.refresh").into_owned(),
                )
                .key_stop()
                .disabled(self.refreshing || self.updating)
                .tooltip(tooltip(t!("menu.refresh").into_owned()))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.sent = false;
                    this.refresh(cx);
                })),
            )
            .when(!self.messages.is_empty() && !small, |d| {
                d.child(
                    theme::type_detail(div())
                        .px(theme::s_8())
                        .child(if self.results.preview {
                            t!("mailbox.preview").into_owned()
                        } else {
                            range
                        }),
                )
            })
            .child(
                IconButton::new(
                    "mail-prev",
                    Icon::ArrowLeft,
                    t!("mailbox.previous").into_owned(),
                )
                .key_stop()
                .disabled(first == 0 || self.refreshing || self.results.preview)
                .tooltip(tooltip(t!("mailbox.previous").into_owned()))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.load_page(this.query.page.saturating_sub(1), cx)
                })),
            )
            .child(
                IconButton::new(
                    "mail-next",
                    Icon::ArrowRight,
                    t!("mailbox.next").into_owned(),
                )
                .key_stop()
                .disabled(
                    last >= self.total
                        || self.refreshing
                        || self.results.preview
                        || self.messages.is_empty(),
                )
                .tooltip(tooltip(t!("mailbox.next").into_owned()))
                .on_click(cx.listener(|this, _, _, cx| this.load_page(this.query.page + 1, cx))),
            );
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .justify_between()
            .px(if small { theme::s_4() } else { theme::s_12() })
            .border_b_1()
            .border_color(theme::line())
            .child(nav)
            .child(controls)
    }

    fn row(
        &self,
        message: &Summary,
        stacked: bool,
        today: NaiveDate,
        cx: &Context<Self>,
    ) -> AnyElement {
        let full = if message.folder == Folder::Sent && !message.recipient.is_empty() {
            message.recipient.clone()
        } else {
            from(message)
        };
        let sender = display_name(&full);
        let subject = subject(message);
        let date = local_date(&message.date, today, false);
        let selected = self
            .reader
            .as_ref()
            .is_some_and(|r| same_message(&r.summary, message));
        let name = if message.unread {
            t!("mail.unread_row", sender = &sender, subject = &subject).into_owned()
        } else {
            format!("{sender}, {subject}")
        };
        let unread = message.unread;
        let uid = message.uid;
        let mut person = div()
            .min_w_0()
            .truncate()
            .text_size(theme::fs_14())
            .when(unread, |d| d.font_weight(theme::FW_STRONG))
            .child(sender.clone());
        let mut topic = div()
            .min_w_0()
            .truncate()
            .when(unread, |d| d.font_weight(theme::FW_STRONG))
            .when(!unread, |d| d.text_color(theme::text_muted()))
            .child(subject);
        let timestamp = theme::type_detail(div())
            .flex_none()
            .when(unread, |d| {
                d.font_weight(theme::FW_STRONG).text_color(theme::text())
            })
            .child(date);
        let group = SharedString::from(format!("mail-row-{uid}"));
        let mut text = div().flex_1().min_w_0().flex().gap(theme::s_12());
        if stacked {
            person = person.flex_1();
            topic = topic.text_size(theme::fs_13());
            text = text
                .flex_col()
                .gap(theme::s_2())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(theme::s_8())
                        .child(person)
                        .child(timestamp),
                )
                .child(topic);
        } else {
            person = person
                .w(relative(0.22))
                .max_w(theme::scaled_px(304.))
                .flex_none();
            text = text
                .items_center()
                .child(person)
                .child(topic.flex_1())
                .child(
                    div()
                        .w(theme::scaled_px(106.))
                        .flex_none()
                        .flex()
                        .justify_end()
                        .group_hover(group.clone(), gpui::Styled::invisible)
                        .child(timestamp),
                );
        }
        let open = message.clone();
        let clickable = div()
            .id(("mail-message", u64::from(uid)))
            .debug_selector(move || format!("mail-message-{uid}"))
            .a11y(Role::Button, name)
            .key_stop()
            .cursor_pointer()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .h_full()
            .gap(theme::s_12())
            .focus_visible(|s| s.bg(theme::wash_strong()))
            .tooltip(tooltip(full))
            .child(avatar(&sender))
            .child(text)
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.open(open.clone(), window, cx)
            }));
        let mut row = div()
            .id(("mail-row", u64::from(uid)))
            .group(group.clone())
            .w_full()
            .flex()
            .relative()
            .items_center()
            .gap(theme::s_8())
            .h(theme::scaled_px(if stacked { 64. } else { 52. }))
            .px(theme::s_12())
            .border_b_1()
            .border_color(theme::line())
            .when(selected, |d| d.bg(theme::signal_wash()))
            .when(!selected && unread, |d| d.bg(theme::card()))
            .hover(|s| s.bg(theme::wash()))
            .child(
                div()
                    .size(theme::s_6())
                    .flex_none()
                    .rounded(theme::R_FULL)
                    .when(unread, |d| d.bg(theme::signal())),
            )
            .child(self.action_button(message, Action::Star(!message.starred), false, cx))
            .child(clickable);
        if !stacked {
            row = row.child(
                self.message_actions(message, false, cx)
                    .absolute()
                    .right(theme::s_12())
                    .invisible()
                    .group_hover(group, gpui::Styled::visible),
            );
        }
        row.into_any_element()
    }

    pub(super) fn message_actions(
        &self,
        message: &Summary,
        reader: bool,
        cx: &Context<Self>,
    ) -> Div {
        let mut buttons = div().flex().items_center().gap(theme::s_4());
        if reader {
            buttons = buttons.child(self.action_button(
                message,
                Action::Star(!message.starred),
                true,
                cx,
            ));
        }
        buttons = buttons.child(self.action_button(
            message,
            Action::MarkRead(message.unread),
            reader,
            cx,
        ));
        if message.folder == Folder::Inbox {
            buttons = buttons.child(self.action_button(message, Action::Archive, reader, cx));
        }
        let action = if message.folder == Folder::Trash {
            Action::Restore
        } else {
            Action::Trash
        };
        buttons.child(self.action_button(message, action, reader, cx))
    }

    fn action_button(
        &self,
        message: &Summary,
        action: Action,
        reader: bool,
        cx: &Context<Self>,
    ) -> IconButton {
        let (key, icon, label) = match action {
            Action::Star(true) => ("star", Icon::Star, t!("mailbox.star")),
            Action::Star(false) => ("star", Icon::StarFilled, t!("mailbox.unstar")),
            Action::MarkRead(true) => ("read", Icon::MailOpen, t!("mailbox.mark_read")),
            Action::MarkRead(false) => ("read", Icon::Mail, t!("mailbox.mark_unread")),
            Action::Archive => ("archive", Icon::Archive, t!("mailbox.archive")),
            Action::Trash => ("trash", Icon::Trash, t!("mailbox.move_trash")),
            Action::Restore => ("restore", Icon::Restore, t!("mailbox.restore")),
        };
        let id = if reader {
            format!("mail-reader-{key}")
        } else {
            format!("mail-{key}-{}", message.uid)
        };
        let label = label.into_owned();
        let message = message.clone();
        let button = IconButton::new(SharedString::from(id.clone()), icon, label.clone())
            .selector(id)
            .size(if reader {
                IconButtonSize::Large
            } else {
                IconButtonSize::Medium
            })
            .disabled(self.updating || self.refreshing || self.results.preview)
            .danger(action == Action::Trash)
            .tooltip(tooltip(label))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.update_message(message.clone(), action, cx);
            }));
        let button = if reader { button.key_stop() } else { button };
        if action == Action::Star(false) {
            button.icon_color(theme::signal())
        } else {
            button
        }
    }
}

pub(super) fn display_name(sender: &str) -> String {
    let text = sender.trim();
    if let Some((name, address)) = text.rsplit_once('<')
        && address.ends_with('>')
    {
        let name = name.trim().trim_matches('"');
        if !name.is_empty() {
            return name.to_owned();
        }
        return address.trim_end_matches('>').to_owned();
    }
    text.to_owned()
}

pub(super) fn avatar(name: &str) -> Div {
    const TINTS: [Icon; 7] = [
        Icon::KfDesktop,
        Icon::KfDocuments,
        Icon::KfMusic,
        Icon::KfDownload,
        Icon::KfVideos,
        Icon::KfHome,
        Icon::KfPictures,
    ];
    let hash = name.bytes().fold(0usize, |n, b| {
        n.wrapping_mul(31).wrapping_add(usize::from(b))
    });
    let (ink, fill) = theme::place_tint(TINTS[hash % TINTS.len()])
        .unwrap_or_else(|| (theme::signal(), theme::signal_wash()));
    let initial = name
        .chars()
        .find(|c| c.is_alphanumeric())
        .unwrap_or('?')
        .to_uppercase()
        .to_string();
    div()
        .size(theme::s_32())
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::R_FULL)
        .bg(fill)
        .text_color(ink)
        .font_weight(theme::FW_STRONG)
        .text_size(theme::fs_14())
        .child(initial)
}

pub(super) fn local_date(raw: &str, today: NaiveDate, full: bool) -> String {
    let Ok(parsed) = DateTime::parse_from_rfc3339(raw) else {
        return String::new();
    };
    let time = parsed.with_timezone(&Local);
    let date = time.date_naive();
    if full {
        time.format("%b %-d, %Y · %H:%M").to_string()
    } else if date == today {
        time.format("%H:%M").to_string()
    } else if Some(date) == today.pred_opt() {
        t!("mailbox.yesterday").into_owned()
    } else if date.year() == today.year() {
        time.format("%b %-d").to_string()
    } else {
        time.format("%b %-d, %Y").to_string()
    }
}
