//! Instant header matches, then one authoritative IMAP lookup after typing settles.
//! As in the explorer, the current query generation owns the results on screen.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use arke_mail::Listing;
use gpui::{Context, Task};
use rust_i18n::t;

use super::search_cache::SearchCache;
use super::{MailPage, service};

const TYPE_DELAY: Duration = Duration::from_millis(320);

#[derive(Default)]
pub(super) struct SearchState {
    pub(super) cache: SearchCache,
    /// These are matches among recently seen headers, with no authoritative total yet.
    pub(super) preview: bool,
    delay: Option<Task<()>>,
    cancel: Option<Arc<AtomicBool>>,
}

impl SearchState {
    pub(super) fn stop(&mut self) {
        self.delay = None;
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl Drop for SearchState {
    fn drop(&mut self) {
        self.stop();
    }
}

impl MailPage {
    pub(super) fn search_changed(&mut self, cx: &mut Context<Self>) {
        let text = self.search.read(cx).committed_text();
        let text = text.trim();
        if self.query.search != text {
            self.query.search = text.to_owned();
            self.request_page(0, !text.is_empty(), cx);
        }
        cx.notify();
    }

    /// Pressing Enter skips the timer. Repeated Enter cannot start duplicate requests.
    pub(super) fn submit_search(&mut self, cx: &mut Context<Self>) {
        let text = self.search.read(cx).committed_text();
        let text = text.trim();
        if self.query.search == text && self.refreshing {
            if self.results.delay.is_some() {
                self.start_search(false, cx);
            }
            return;
        }
        self.query.search = text.to_owned();
        self.load_page(0, cx);
    }

    pub(super) fn find_messages(&mut self, debounce: bool, cx: &mut Context<Self>) {
        self.results.stop();
        self.inbox_request += 1;
        self.inbox_error = None;
        if let Some(hit) = self.results.cache.lookup(&self.query) {
            self.messages = hit.messages;
            self.total = hit.total;
            self.refreshing = false;
            self.results.preview = false;
            cx.notify();
            return;
        }

        self.messages = if self.query.page == 0 {
            self.results.cache.preview(&self.query)
        } else {
            Vec::new()
        };
        self.total = 0;
        self.results.preview = !self.messages.is_empty();
        if debounce {
            self.refreshing = true;
            let generation = self.inbox_request;
            self.results.delay = Some(cx.spawn(async move |page, cx| {
                cx.background_executor().timer(TYPE_DELAY).await;
                let _ = page.update(cx, |page, cx| {
                    if generation == page.inbox_request {
                        page.start_search(false, cx);
                    }
                });
            }));
            cx.notify();
        } else {
            self.start_search(false, cx);
        }
    }

    /// Manual refresh always checks the server, including when a cached page is visible.
    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        self.start_search(true, cx);
    }

    pub(super) fn start_search(&mut self, force_remote: bool, cx: &mut Context<Self>) {
        let Some(account) = self.active.clone() else {
            return;
        };
        self.results.stop();
        self.inbox_request += 1;
        let generation = self.inbox_request;
        self.refreshing = true;
        self.inbox_error = None;
        let query = self.query.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        self.results.cancel = Some(Arc::clone(&cancel));
        cx.notify();
        // A dropped tab cancels pending search. Never retain it for blocking network work.
        let (tx, rx) = flume::bounded(1);
        arke_platform::spawn_thread("mail-search", move || {
            if !cancel.load(Ordering::Relaxed) {
                let _ = tx.send(service::list(&account, &query, &cancel, force_remote));
            }
        });
        cx.spawn(async move |page, cx| {
            let result = rx.recv_async().await.map_or_else(
                |_| Err(t!("mail.worker_error").into_owned()),
                |reply| reply.map_err(|err| err.message()),
            );
            let _ = page.update(cx, |page, cx| page.finish_search(generation, result, cx));
        })
        .detach();
    }

    pub(super) fn finish_search(
        &mut self,
        generation: u64,
        result: Result<Listing, String>,
        cx: &mut Context<Self>,
    ) {
        if self.inbox_request != generation {
            return;
        }
        self.results.cancel = None;
        self.refreshing = false;
        match result {
            Ok(listing) => {
                self.results.preview = false;
                self.accept_listing(listing, cx);
            }
            Err(error) => self.inbox_error = Some(error),
        }
        cx.notify();
    }
}
