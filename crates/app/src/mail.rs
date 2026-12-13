//! Native inbox and account setup for the Email tab.

mod compose;
mod forms;
pub(crate) mod html;
mod mailbox;
mod search;
mod search_cache;
mod service;
mod sync;
mod view;

use gpui::AppContext as _;
use std::sync::Arc;

use arke_mail::{Account, Attachment, Draft, Folder, Query, Summary};
use gpui::{
    Context, Entity, FocusHandle, Focusable, ScrollHandle, SharedString, Subscription, Window,
    point, px,
};
use rust_i18n::t;

use crate::settings::SettingsStore;
use crate::text_input::{InputEvent, TextInput};
use forms::{ComposeFields, SetupFields};

pub(crate) fn init(cx: &mut gpui::App) {
    sync::init(cx);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Inbox,
    Accounts,
    Setup,
    Read,
    Compose,
}

struct Reader {
    summary: Summary,
    body: Option<SharedString>,
    attachments: Vec<Arc<Attachment>>,
    notice: Option<String>,
    error: Option<String>,
    content: Option<Arc<arke_mail::Content>>,
    document: Option<Arc<html::HtmlDocument>>,
    show_plain: bool,
    remote_images: bool,
    rebuilding: bool,
}

struct OpenedMessage {
    content: Arc<arke_mail::Content>,
    document: Option<Arc<html::HtmlDocument>>,
    marked_read: Option<Result<(), String>>,
}

fn read_for_open(
    unread: bool,
    read: impl FnOnce() -> Result<arke_mail::Content, service::Error>,
    mark_read: impl FnOnce() -> Result<(), service::Error>,
) -> Result<OpenedMessage, service::Error> {
    let content = read()?;
    let document = content
        .html
        .as_deref()
        .map(|html| Arc::new(html::HtmlDocument::new(html, &content.inline_images, false)));
    let marked_read = unread.then(|| mark_read().map_err(|error| error.message()));
    Ok(OpenedMessage {
        content: Arc::new(content),
        document,
        marked_read,
    })
}

pub(crate) struct MailPage {
    focus: FocusHandle,
    confirm_focus: FocusHandle,
    scroll: ScrollHandle,
    list_scroll: ScrollHandle,
    search: Entity<TextInput>,
    results: search::SearchState,
    query: Query,
    total: u32,
    updating: bool,
    accounts: Vec<Account>,
    active: Option<Account>,
    screen: Screen,
    messages: Vec<Summary>,
    refreshing: bool,
    inbox_error: Option<String>,
    inbox_request: u64,
    reader: Option<Reader>,
    read_request: u64,
    setup: SetupFields,
    composer: ComposeFields,
    busy: bool,
    confirm_remove: Option<Account>,
    form_error: Option<String>,
    sent: bool,
    sync_revision: u64,
    _sync_changed: Subscription,
    _search_changed: Subscription,
    _accounts_changed: Subscription,
}

impl MailPage {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        let store = SettingsStore::global(cx);
        let accounts = service::accounts(cx);
        let active = accounts.first().cloned();
        let screen = if active.is_some() {
            Screen::Inbox
        } else {
            Screen::Setup
        };
        let search = cx.new(|cx| {
            let mut input = TextInput::new(t!("mailbox.search").into_owned(), cx).key_stop();
            input.set_max_len(200);
            input
        });
        let search_changed = cx.subscribe(&search, |page: &mut Self, _, event, cx| match event {
            InputEvent::Confirm => page.submit_search(cx),
            InputEvent::Cancel => page.clear_search(cx),
            InputEvent::Changed => page.search_changed(cx),
        });
        let mut page = Self {
            focus: cx.focus_handle(),
            confirm_focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            list_scroll: ScrollHandle::new(),
            search,
            results: search::SearchState::default(),
            query: Query::default(),
            total: 0,
            updating: false,
            accounts,
            active,
            screen,
            messages: Vec::new(),
            refreshing: false,
            inbox_error: None,
            inbox_request: 0,
            reader: None,
            read_request: 0,
            setup: SetupFields::new(cx),
            composer: ComposeFields::new(cx),
            busy: false,
            confirm_remove: None,
            form_error: None,
            sent: false,
            sync_revision: 0,
            _sync_changed: cx.observe_global::<sync::Synchronizer>(|this, cx| {
                let revision = this
                    .active
                    .as_ref()
                    .and_then(|a| sync::status(a, cx))
                    .map_or(0, |status| status.completed_revision);
                if revision != this.sync_revision {
                    this.sync_revision = revision;
                    this.results.cache.clear();
                    if matches!(this.screen, Screen::Inbox | Screen::Read) && !this.busy {
                        this.start_search(false, cx);
                    }
                }
                cx.notify();
            }),
            _search_changed: search_changed,
            _accounts_changed: cx.observe(&store, |page, _, cx| page.sync_accounts(cx)),
        };
        page.refresh(cx);
        page
    }

    fn navigate(&mut self, screen: Screen, cx: &mut Context<Self>) {
        self.screen = screen;
        self.form_error = None;
        self.scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.confirm_remove.take().is_some() {
            self.form_error = None;
            cx.notify();
        } else {
            match self.screen {
                Screen::Setup if self.active.is_some() => {
                    self.setup.clear_password(cx);
                    self.navigate(Screen::Accounts, cx);
                }
                Screen::Compose if self.reader.is_some() => {
                    self.navigate(Screen::Read, cx);
                }
                Screen::Accounts | Screen::Read | Screen::Compose => {
                    self.reader = None;
                    self.navigate(Screen::Inbox, cx);
                }
                Screen::Setup | Screen::Inbox => return,
            }
        }
        window.focus(&self.focus, cx);
    }

    fn change_account(&mut self, account: Account, cx: &mut Context<Self>) {
        let changed = self.active.as_ref() != Some(&account);
        self.active = Some(account);
        self.navigate(Screen::Inbox, cx);
        if changed {
            self.reset_mailbox(cx);
            self.refresh(cx);
        }
    }

    /// Account metadata is shared by all Email views. A removed account cannot keep an inbox or
    /// a draft open in another view, and an old fetch must not paint over its replacement.
    fn sync_accounts(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let accounts = service::accounts(cx);
        if self.accounts == accounts {
            return;
        }
        for old in &self.accounts {
            if !accounts
                .iter()
                .any(|account| account.email.eq_ignore_ascii_case(&old.email))
            {
                self.composer.forget(&old.email, cx);
            }
        }
        self.accounts = accounts;
        let active = self.active.as_ref().and_then(|old| {
            self.accounts
                .iter()
                .find(|account| account.email.eq_ignore_ascii_case(&old.email))
        });
        if self.active.as_ref() != active || (active.is_none() && !self.accounts.is_empty()) {
            let next = active.or_else(|| self.accounts.first()).cloned();
            self.active = None;
            self.reset_mailbox(cx);
            self.confirm_remove = None;
            self.setup.clear_password(cx);
            if let Some(next) = next {
                self.change_account(next, cx);
            } else {
                self.setup.load(None, cx);
                self.navigate(Screen::Setup, cx);
            }
        }
        cx.notify();
    }

    fn open(&mut self, summary: Summary, window: &mut Window, cx: &mut Context<Self>) {
        let Some(account) = self.active.clone() else {
            return;
        };
        self.read_request += 1;
        let request = self.read_request;
        self.reader = Some(Reader {
            summary: summary.clone(),
            body: None,
            attachments: Vec::new(),
            notice: None,
            error: None,
            content: None,
            document: None,
            show_plain: false,
            remote_images: false,
            rebuilding: false,
        });
        self.navigate(Screen::Read, cx);
        window.focus(&self.focus, cx);
        let original = account.clone();
        let target = summary.clone();
        run(
            cx,
            move || {
                read_for_open(
                    summary.unread,
                    || service::read(&account, &summary),
                    || service::apply(&account, &summary, arke_mail::Action::MarkRead(true)),
                )
            },
            move |this, result, cx| {
                if this.finish_open(&original, &target, request, result, cx) {
                    sync::sync_now(&original, cx);
                    this.refresh(cx);
                }
            },
        );
    }

    /// Content belongs to its reader generation; confirmed flags still apply to the
    /// original account's matching row if the user has opened another message.
    fn finish_open(
        &mut self,
        account: &Account,
        target: &Summary,
        request: u64,
        result: Result<OpenedMessage, String>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.active.as_ref() != Some(account) {
            return false;
        }
        let confirmed = result
            .as_ref()
            .is_ok_and(|opened| matches!(opened.marked_read, Some(Ok(()))));
        if confirmed {
            self.results.stop();
            self.inbox_request += 1;
            self.results.cache.clear();
            self.results.preview = false;
            self.refreshing = false;
            self.patch_listing_preserving_reader(target, arke_mail::Action::MarkRead(true), cx);
        }
        if request == self.read_request
            && let Some(reader) = &mut self.reader
            && mailbox::same_message(&reader.summary, target)
        {
            match result {
                Ok(OpenedMessage {
                    content,
                    document,
                    marked_read,
                }) => {
                    reader.body = Some(plain_text(&content.body).into());
                    reader.document = document;
                    reader.attachments =
                        content.attachments.iter().cloned().map(Arc::new).collect();
                    reader.content = Some(content);
                    reader.error = marked_read.and_then(Result::err);
                }
                Err(error) => reader.error = Some(error),
            }
        }
        cx.notify();
        confirmed
    }

    fn edit_account(
        &mut self,
        account: Option<&Account>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.setup.load(account, cx);
        self.navigate(Screen::Setup, cx);
        window.focus(&self.setup.first_focus(cx), cx);
    }

    fn load_images(&mut self, cx: &mut Context<Self>) {
        let Some(reader) = &mut self.reader else {
            return;
        };
        if reader.rebuilding {
            return;
        }
        let Some(content) = reader.content.clone() else {
            return;
        };
        reader.rebuilding = true;
        let request = self.read_request;
        run(
            cx,
            move || {
                Ok(content.html.as_deref().map(|html| {
                    Arc::new(html::HtmlDocument::new(html, &content.inline_images, true))
                }))
            },
            move |page, result, cx| {
                if request == page.read_request
                    && let Some(reader) = &mut page.reader
                {
                    reader.rebuilding = false;
                    if let Ok(document) = result {
                        reader.document = document;
                        reader.remote_images = true;
                        reader.show_plain = false;
                    }
                    cx.notify();
                }
            },
        );
        cx.notify();
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let (account, password) = match self.setup.connection(cx) {
            Ok(connection) => connection,
            Err(error) => {
                self.form_error = Some(error);
                cx.notify();
                return;
            }
        };
        if !self.setup.editing()
            && self
                .accounts
                .iter()
                .any(|saved| saved.email.eq_ignore_ascii_case(&account.email))
        {
            self.form_error = Some(t!("mail.duplicate_account").into_owned());
            cx.notify();
            return;
        }
        self.setup.clear_password(cx);
        self.busy = true;
        self.form_error = None;
        window.focus(&self.focus, cx);
        cx.notify();
        let connecting = account.clone();
        run(
            cx,
            move || service::connect(&connecting, &password),
            move |this, result, cx| {
                this.busy = false;
                match result {
                    Ok(listing) => {
                        service::save_account(account.clone(), cx);
                        sync::sync_now(&account, cx);
                        this.accounts = service::accounts(cx);
                        this.active = Some(account);
                        this.reset_mailbox(cx);
                        this.accept_listing(listing, cx);
                        this.navigate(Screen::Inbox, cx);
                    }
                    Err(error) => this.form_error = Some(error),
                }
                cx.notify();
            },
        );
    }

    fn remove(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(account) = self.confirm_remove.clone() else {
            return;
        };
        self.results.stop();
        self.inbox_request += 1;
        self.read_request += 1;
        self.busy = true;
        self.form_error = None;
        sync::pause(&account, cx);
        cx.notify();
        let removing = account.clone();
        run(
            cx,
            move || service::forget_password(&removing),
            move |this, result, cx| {
                this.busy = false;
                match result {
                    Ok(()) => {
                        service::forget_account(&account, cx);
                        this.accounts = service::accounts(cx);
                        this.composer.forget(&account.email, cx);
                        this.confirm_remove = None;
                        this.active = None;
                        this.reset_mailbox(cx);
                        if let Some(next) = this.accounts.first().cloned() {
                            this.change_account(next, cx);
                        } else {
                            this.setup.load(None, cx);
                            this.navigate(Screen::Setup, cx);
                        }
                    }
                    Err(error) => {
                        sync::sync_now(&account, cx);
                        this.form_error = Some(error);
                    }
                }
                cx.notify();
            },
        );
    }

    fn compose(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(account) = &self.active else { return };
        self.composer.for_account(&account.email, cx);
        self.sent = false;
        self.navigate(Screen::Compose, cx);
        window.focus(&self.composer.first_focus(cx), cx);
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(account) = self.active.clone() else {
            return;
        };
        let draft: Draft = self.composer.draft(cx);
        if [&draft.to, &draft.cc, &draft.bcc]
            .iter()
            .all(|field| field.trim().is_empty())
        {
            self.form_error = Some(t!("mail.invalid_recipient").into_owned());
            cx.notify();
            return;
        }
        self.busy = true;
        self.form_error = None;
        window.focus(&self.focus, cx);
        cx.notify();
        run(
            cx,
            move || service::send(&account, &draft),
            move |this, result, cx| {
                this.busy = false;
                match result {
                    Ok(()) => {
                        this.composer.clear(cx);
                        this.results.cache.clear();
                        this.reader = None;
                        this.sent = true;
                        this.navigate(Screen::Inbox, cx);
                        if matches!(this.query.folder, Folder::Sent | Folder::All) {
                            this.refresh(cx);
                        }
                    }
                    Err(error) => this.form_error = Some(error),
                }
                cx.notify();
            },
        );
    }
}

impl Focusable for MailPage {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

/// IMAP, SMTP and the native credential store are blocking. Keep the entity until the callback
/// has committed any associated settings change, even if the Email window closes meanwhile.
fn run<T: Send + 'static>(
    cx: &Context<MailPage>,
    work: impl FnOnce() -> Result<T, service::Error> + Send + 'static,
    finish: impl FnOnce(&mut MailPage, Result<T, String>, &mut Context<MailPage>) + 'static,
) {
    let (tx, rx) = flume::bounded(1);
    arke_platform::spawn_thread("mail", move || {
        let _ = tx.send(work());
    });
    let page = cx.entity();
    cx.spawn(async move |_, cx| {
        let result = rx.recv_async().await.map_or_else(
            |_| Err(t!("mail.worker_error").into_owned()),
            |result| result.map_err(|error| error.message()),
        );
        page.update(cx, |page, cx| {
            finish(page, result, cx);
            page.sync_accounts(cx);
        });
    })
    .detach();
}

/// Render decoded mail as inert text. Preserve normal paragraph and directional characters while
/// dropping control codes that aren't useful for formatting a message.
fn plain_text(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

#[cfg(test)]
mod tests;
