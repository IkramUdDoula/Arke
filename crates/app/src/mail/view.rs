use gpui::{
    AnyElement, Context, Div, KeyDownEvent, Render, Role, SharedString, Window, div, prelude::*,
    svg,
};
use rust_i18n::t;

use super::{MailPage, Screen, Summary};

mod inbox;
mod reader;
mod skeleton;
use crate::a11y::A11yExt as _;
use crate::assets::Icon;
use crate::components::{Button, ButtonVariant, Card, Dialog, DialogButtons, error_line};

use crate::theme;

impl Render for MailPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mailbox = matches!(self.screen, Screen::Inbox | Screen::Read);
        crate::keynav::set_view(Some(if self.screen == Screen::Inbox {
            self.list_scroll.clone()
        } else {
            self.scroll.clone()
        }));
        let body = match self.screen {
            Screen::Inbox | Screen::Read => self.mailbox(window, cx),
            Screen::Accounts => self.account_list(cx),
            Screen::Setup => self.setup_form(window, cx),
            Screen::Compose => self.compose_form(window, cx),
        };
        let body = if mailbox {
            body.into_any_element()
        } else {
            let width = if self.screen == Screen::Compose {
                880.
            } else {
                576.
            };
            div()
                .id("mail-scroll")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .child(
                    div()
                        .w_full()
                        .min_h_full()
                        .flex()
                        .justify_center()
                        .p(theme::s_20())
                        .child(body.max_w(theme::scaled_px(width))),
                )
                .into_any_element()
        };
        div()
            .id("mail-page")
            .key_context("MailPage")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .relative()
            .size_full()
            .min_h_0()
            .min_w_0()
            .bg(theme::paper())
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .child(body)
            .children(self.remove_dialog(cx))
    }
}

impl MailPage {
    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if key.modifiers.control
            && !key.modifiers.alt
            && !key.modifiers.shift
            && key.key.as_str() == "f"
            && matches!(self.screen, Screen::Inbox | Screen::Read)
        {
            self.focus_search(window, cx);
            cx.stop_propagation();
            return;
        }
        if key.modifiers.control || key.modifiers.alt || key.modifiers.platform {
            return;
        }
        match (key.key.as_str(), key.modifiers.shift) {
            ("escape", false) => self.back(window, cx),
            ("tab", shift) if self.confirm_remove.is_none() => {
                if shift {
                    crate::keynav::prev(window, cx);
                } else {
                    crate::keynav::next(window, cx);
                }
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    fn account_list(&self, cx: &mut Context<Self>) -> Div {
        let active = self.active.as_ref();
        let accounts =
            Card::new().children(self.accounts.iter().enumerate().map(|(ix, account)| {
                let current = active
                    .is_some_and(|current| current.email.eq_ignore_ascii_case(&account.email));
                let account = account.clone();
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(theme::s_8())
                    .p(theme::s_8())
                    .child(
                        Button::new(("mail-select-account", ix), account.email.clone())
                            .icon(if current { Icon::Check } else { Icon::KfUser })
                            .variant(if current {
                                ButtonVariant::Standard
                            } else {
                                ButtonVariant::Quiet
                            })
                            .key_stop()
                            .max_w_full()
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.change_account(account.clone(), cx);
                                window.focus(&this.focus, cx);
                            })),
                    )
            }));
        column()
            .child(self.subheading(t!("mail.accounts").into_owned(), cx))
            .child(accounts)
            .child(
                actions()
                    .child(
                        Button::new("mail-add-account", t!("mail.add_account").into_owned())
                            .variant(ButtonVariant::Primary)
                            .icon(Icon::Plus)
                            .key_stop()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.edit_account(None, window, cx)
                            })),
                    )
                    .when_some(active, |d, account| {
                        let edit = account.clone();
                        let remove = account.clone();
                        d.child(
                            Button::new(
                                "mail-edit-account",
                                t!("mail.account_settings").into_owned(),
                            )
                            .key_stop()
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.edit_account(Some(&edit), window, cx)
                                },
                            )),
                        )
                        .child(
                            Button::new(
                                "mail-remove-account",
                                t!("mail.remove_account").into_owned(),
                            )
                            .variant(ButtonVariant::QuietDanger)
                            .key_stop()
                            .on_click(cx.listener(
                                move |this, _, window, cx| {
                                    this.confirm_remove = Some(remove.clone());
                                    this.form_error = None;
                                    window.focus(&this.confirm_focus, cx);
                                    cx.notify();
                                },
                            )),
                        )
                    }),
            )
    }

    fn setup_form(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let title = if self.setup.editing() {
            t!("mail.account_settings")
        } else {
            t!("mail.add_account")
        };
        let title = title.into_owned();
        let section = if self.active.is_some() {
            self.subheading(title, cx)
        } else {
            div().child(heading("mail-section-heading", title))
        };
        let content = column().child(section);
        if self.busy {
            return content.child(status(
                "mail-connecting",
                t!("mail.connecting").into_owned(),
            ));
        }
        content
            .child(Card::new().child(self.setup.render(window, cx).p(theme::s_16())))
            .children(
                self.form_error
                    .as_deref()
                    .map(|error| alert("mail-form-error", error)),
            )
            .child(
                actions().child(
                    Button::new("mail-connect", t!("mail.connect").into_owned())
                        .variant(ButtonVariant::Primary)
                        .key_stop()
                        .on_click(cx.listener(|this, _, window, cx| this.connect(window, cx))),
                ),
            )
    }

    fn remove_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let account = self.confirm_remove.as_ref()?;
        let message = t!("mail.remove_explain", email = &account.email).into_owned();
        Some(
            Dialog::new("mail-remove-dialog", t!("mail.remove_account").into_owned())
                .alert(true)
                .message(message)
                .focus_scope(&self.confirm_focus)
                .on_dismiss(
                    cx.listener(|this, _: &gpui::MouseDownEvent, window, cx| this.back(window, cx)),
                )
                .children(
                    self.form_error
                        .as_deref()
                        .map(|error| alert("mail-remove-error", error)),
                )
                .buttons(
                    DialogButtons::new(
                        Button::new("mail-remove-cancel", t!("confirm.cancel").into_owned())
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, window, cx| this.back(window, cx))),
                        Button::new(
                            "mail-remove-confirm",
                            if self.busy {
                                t!("mail.removing")
                            } else {
                                t!("mail.remove_account")
                            }
                            .into_owned(),
                        )
                        .disabled(self.busy)
                        .on_click(cx.listener(|this, _, _, cx| this.remove(cx))),
                    )
                    .danger(true),
                )
                .into_any_element(),
        )
    }

    fn subheading(&self, title: String, cx: &Context<Self>) -> Div {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(theme::s_12())
            .child(self.back_link(cx))
            .child(heading("mail-section-heading", title))
    }

    fn back_link(&self, cx: &Context<Self>) -> Div {
        actions().child(
            Button::new("mail-back", t!("mail.back").into_owned())
                .icon(Icon::ArrowLeft)
                .variant(ButtonVariant::Quiet)
                .key_stop()
                .disabled(self.busy)
                .on_click(cx.listener(|this, _, window, cx| this.back(window, cx))),
        )
    }
}

fn heading(id: &'static str, title: String) -> impl IntoElement {
    theme::type_window_title(
        div()
            .id(id)
            .a11y(Role::Heading, title.clone())
            .aria_level(1),
    )
    .child(title)
}

fn column() -> Div {
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(theme::s_16())
}

fn actions() -> Div {
    div().flex().flex_wrap().items_center().gap(theme::s_8())
}

fn status(id: &'static str, text: String) -> impl IntoElement + use<> {
    theme::type_detail(div().id(id).a11y_live(Role::Status, text.clone())).child(text)
}

fn alert(id: &'static str, text: &str) -> impl IntoElement + use<> {
    let text = SharedString::from(text.to_owned());
    error_line(text.clone())
        .id(id)
        .debug_selector(move || id.to_owned())
        .a11y_live(Role::Alert, text)
}

fn empty(icon: Icon, text: String) -> Div {
    div()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(theme::s_12())
        .py(theme::s_32())
        .child(
            svg()
                .path(icon.path())
                .size(theme::icon_empty())
                .text_color(theme::text_subtle()),
        )
        .child(
            theme::type_dialog_title(div())
                .text_color(theme::text_muted())
                .child(text),
        )
}

fn from(summary: &Summary) -> String {
    if summary.sender.trim().is_empty() {
        t!("mail.unknown_sender").into_owned()
    } else {
        super::plain_text(&summary.sender)
    }
}

fn subject(summary: &Summary) -> String {
    if summary.subject.trim().is_empty() {
        t!("mail.no_subject").into_owned()
    } else {
        super::plain_text(&summary.subject)
    }
}
