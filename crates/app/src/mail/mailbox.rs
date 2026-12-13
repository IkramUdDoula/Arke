//! Server-side filtering, paging and explicit changes to messages.
use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;

use arke_mail::{Action, Attachment, Folder, Listing, PAGE_SIZE, Query, Summary};
use gpui::{App, Context, Window};
use rust_i18n::t;

use super::{MailPage, Screen, run, service};

pub(super) fn same_message(a: &Summary, b: &Summary) -> bool {
    (a.uid, a.uid_validity, &a.mailbox) == (b.uid, b.uid_validity, &b.mailbox)
}

impl MailPage {
    pub(super) fn reset_mailbox(&mut self, cx: &mut Context<Self>) {
        self.results = Default::default();
        self.sync_revision = 0;
        self.query = Query::default();
        self.search.update(cx, |field, cx| field.set_text("", cx));
        self.messages.clear();
        self.total = 0;
        self.sent = false;
        self.inbox_request += 1;
        self.read_request += 1;
        self.reader = None;
        self.refreshing = false;
        self.inbox_error = None;
        self.list_scroll.set_offset(Default::default());
    }

    pub(super) fn show_folder(&mut self, folder: Folder, cx: &mut Context<Self>) {
        self.search.update(cx, |field, cx| field.set_text("", cx));
        self.query = Query {
            folder,
            ..Query::default()
        };
        self.load_page(0, cx);
    }

    pub(super) fn clear_search(&mut self, cx: &mut Context<Self>) {
        self.search.update(cx, |field, cx| field.set_text("", cx));
        if !self.query.search.is_empty() {
            self.submit_search(cx);
        }
        cx.notify();
    }

    pub(super) fn load_page(&mut self, page: u32, cx: &mut Context<Self>) {
        self.request_page(page, false, cx);
    }

    pub(super) fn request_page(&mut self, page: u32, debounce: bool, cx: &mut Context<Self>) {
        self.query.page = page;
        self.reader = None;
        self.read_request += 1;
        self.sent = false;
        self.list_scroll.set_offset(Default::default());
        self.navigate(Screen::Inbox, cx);
        self.find_messages(debounce, cx);
    }

    pub(super) fn accept_listing(&mut self, listing: Listing, cx: &mut Context<Self>) {
        self.total = listing.total;
        let last_page = self.total.saturating_sub(1) / PAGE_SIZE;
        if self.query.page > last_page {
            self.load_page(last_page, cx);
            return;
        }
        self.results.cache.store(&self.query, &listing);
        if let Some(reader) = &mut self.reader
            && let Some(fresh) = listing
                .messages
                .iter()
                .find(|m| same_message(m, &reader.summary))
        {
            reader.summary = fresh.clone();
        }
        self.messages = listing.messages;
    }

    pub(super) fn update_message(
        &mut self,
        message: Summary,
        action: Action,
        cx: &mut Context<Self>,
    ) {
        if self.updating || self.refreshing || self.results.preview {
            return;
        }
        let Some(account) = self.active.clone() else {
            return;
        };
        self.updating = true;
        self.sent = false;
        self.inbox_error = None;
        let original = account.clone();
        let target = message.clone();
        cx.notify();
        run(
            cx,
            move || service::apply(&account, &message, action),
            move |this, result, cx| {
                this.updating = false;
                if this.active.as_ref() == Some(&original) {
                    match result {
                        Ok(()) => {
                            super::sync::sync_now(&original, cx);
                            this.results.cache.clear();
                            if this.patch_listing(&target, action, cx) || this.refreshing {
                                this.refresh(cx);
                            }
                        }
                        Err(error) => this.inbox_error = Some(error),
                    }
                }
                cx.notify();
            },
        );
    }

    /// Apply confirmed server results to the row and preview together. Refill a page when
    /// a move or a filter removes a row, or if the user switched folders in the meantime.
    pub(super) fn patch_listing(
        &mut self,
        target: &Summary,
        action: Action,
        cx: &mut Context<Self>,
    ) -> bool {
        self.patch_listing_inner(target, action, false, cx)
    }

    pub(super) fn patch_listing_preserving_reader(
        &mut self,
        target: &Summary,
        action: Action,
        cx: &mut Context<Self>,
    ) -> bool {
        self.patch_listing_inner(target, action, true, cx)
    }

    fn patch_listing_inner(
        &mut self,
        target: &Summary,
        action: Action,
        preserve_reader: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let disappears = match action {
            Action::Star(starred) => self.query.folder == Folder::Starred && !starred,
            Action::MarkRead(read) => {
                read && (self.query.unread
                    || arke_mail::search_terms(&self.query.search)
                        .contains(&arke_mail::Term::Unread(true)))
            }
            Action::Trash | Action::Archive | Action::Restore => true,
        };
        let patch = |summary: &mut Summary| match action {
            Action::Star(starred) => summary.starred = starred,
            Action::MarkRead(read) => summary.unread = !read,
            _ => {}
        };
        if let Some(reader) = &mut self.reader
            && same_message(&reader.summary, target)
        {
            if disappears && !preserve_reader {
                self.reader = None;
                self.read_request += 1;
                if self.screen == Screen::Read {
                    self.navigate(Screen::Inbox, cx);
                }
            } else {
                patch(&mut reader.summary);
            }
        }
        let Some(ix) = self.messages.iter().position(|m| same_message(m, target)) else {
            return true;
        };
        if disappears {
            self.messages.remove(ix);
            self.total = self.total.saturating_sub(1);
            if self.messages.is_empty() {
                self.query.page = self.query.page.saturating_sub(1);
            }
        } else {
            patch(&mut self.messages[ix]);
        }
        disappears
    }

    pub(super) fn save_attachment(&self, attachment: Arc<Attachment>, cx: &Context<Self>) {
        let home = std::env::home_dir().unwrap_or_default();
        let name = if arke_core::path::validate_file_name(&attachment.name).is_ok() {
            &attachment.name
        } else {
            "attachment"
        };
        let dialog = cx.prompt_for_new_path(&home, Some(name));
        let request = self.read_request;
        cx.spawn(async move |page, cx| {
            let ok = match dialog.await {
                Ok(Ok(Some(path))) => {
                    cx.background_executor()
                        .spawn(async move { save_new(&path, &attachment.bytes).is_ok() })
                        .await
                }
                Ok(Ok(None)) => return,
                _ => false,
            };
            let _ = page.update(cx, |page, cx| {
                if request == page.read_request
                    && let Some(reader) = &mut page.reader
                {
                    reader.notice = Some(
                        if ok {
                            t!("mailbox.saved")
                        } else {
                            t!("mailbox.save_error")
                        }
                        .into_owned(),
                    );
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use gpui::Focusable as _;
        self.search.update(cx, super::TextInput::select_all_text);
        window.focus(&self.search.focus_handle(cx), cx);
        cx.notify();
    }

    pub(super) fn has_draft(&self, cx: &App) -> bool {
        self.active
            .as_ref()
            .is_some_and(|account| self.composer.has_draft(&account.email, cx))
    }
}

// The dialog chooses the path. Never overwrite a local file or follow an existing symlink.
fn save_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = std::fs::File::create_new(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    #[test]
    fn saving_attachments_never_overwrites_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("example.txt");
        super::save_new(&path, b"one").unwrap();
        assert!(super::save_new(&path, b"two").is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"one");
    }
}
