//! A bounded, session-only cache of summaries for instant mailbox search previews.

use std::cmp::Reverse;
use std::collections::HashSet;
use std::time::{Duration, Instant};

use arke_core::filter::{FieldMatch, filter_fields};
use arke_mail::{Folder, Listing, PAGE_SIZE, Query, Summary, Term, search_terms};

const MAX_PAGES: usize = 10;
const ROWS_PER_PAGE: usize = PAGE_SIZE as usize;
const EXACT_TTL: Duration = Duration::from_secs(30);
const WORD_FIELDS: &[FieldMatch] = &[FieldMatch::Words; 3];

struct Page {
    query: Query,
    listing: Listing,
    stored: Instant,
    used: u64,
}

/// The active account's recent pages. Larger mail content never enters this cache.
#[derive(Default)]
pub(super) struct SearchCache {
    /// Latest server listing first, independent of lookups that touch the LRU clock.
    pages: Vec<Page>,
    clock: u64,
}

impl SearchCache {
    pub(super) fn clear(&mut self) {
        self.pages.clear();
        self.clock = 0;
    }

    pub(super) fn store(&mut self, query: &Query, listing: &Listing) {
        let current = listing.messages.first();
        let empty_folder = plain_first_page(query) && listing.total == 0;
        self.pages.retain(|old| {
            old.query != *query
                && !(empty_folder && old.query.folder == query.folder)
                && !current.is_some_and(|fresh| {
                    old.listing.messages.iter().any(|cached| {
                        cached.mailbox == fresh.mailbox && cached.uid_validity != fresh.uid_validity
                    })
                })
        });
        self.clock += 1;
        self.pages.insert(
            0,
            Page {
                query: query.clone(),
                listing: Listing {
                    messages: listing
                        .messages
                        .iter()
                        .take(ROWS_PER_PAGE)
                        .cloned()
                        .collect(),
                    total: listing.total,
                },
                stored: Instant::now(),
                used: self.clock,
            },
        );
        if self.pages.len() > MAX_PAGES {
            let oldest = self
                .pages
                .iter()
                .enumerate()
                // Preserve the first ordinary page so clearing a search can restore it promptly.
                .min_by_key(|(_, page)| (plain_first_page(&page.query), page.used));
            if let Some((index, _)) = oldest {
                self.pages.remove(index);
            }
        }
    }

    /// A fresh exact server result. It expires 30 seconds after the result was stored.
    pub(super) fn lookup(&mut self, query: &Query) -> Option<Listing> {
        self.lookup_at(query, Instant::now())
    }

    fn lookup_at(&mut self, query: &Query, now: Instant) -> Option<Listing> {
        let page = self.pages.iter_mut().find(|page| page.query == *query)?;
        if now.saturating_duration_since(page.stored) >= EXACT_TTL {
            return None;
        }
        self.clock += 1;
        page.used = self.clock;
        Some(page.listing.clone())
    }

    /// Provisional results from summaries we have already seen in this folder.
    pub(super) fn preview(&self, query: &Query) -> Vec<Summary> {
        let terms = search_terms(&query.search);
        if (terms.is_empty() && !query.search.trim().is_empty())
            || terms.iter().any(|term| matches!(term, Term::Body(_)))
        {
            return Vec::new();
        }
        let mut seen = HashSet::new();
        let mut candidates: Vec<_> = self
            .pages
            .iter()
            .filter(|page| page.query.folder == query.folder)
            .flat_map(|page| &page.listing.messages)
            // Prefer newer metadata even if a changed flag will exclude that message below.
            .filter(|&message| {
                seen.insert((message.mailbox.as_str(), message.uid_validity, message.uid))
            })
            .filter(|message| !query.unread || message.unread)
            .filter(|message| query.folder != Folder::Starred || message.starred)
            .collect();
        for term in &terms {
            match term {
                Term::Unread(wanted) => candidates.retain(|message| message.unread == *wanted),
                Term::Starred(wanted) => candidates.retain(|message| message.starred == *wanted),
                Term::From(text) => match_text(&mut candidates, text, |m| [&m.sender, "", ""]),
                Term::To(text) => match_text(&mut candidates, text, |m| [&m.recipient, "", ""]),
                Term::Subject(text) => match_text(&mut candidates, text, |m| [&m.subject, "", ""]),
                Term::Any(text) => {
                    match_text(&mut candidates, text, |m| {
                        [&m.sender, &m.recipient, &m.subject]
                    });
                }
                Term::Body(_) => return Vec::new(),
            }
            if candidates.is_empty() {
                return Vec::new();
            }
        }
        // UIDs increase within a mailbox generation, as in the server listing.
        candidates.sort_by_key(|message| Reverse(message.uid));
        candidates
            .into_iter()
            .take(ROWS_PER_PAGE)
            .cloned()
            .collect()
    }
}

fn plain_first_page(query: &Query) -> bool {
    query.page == 0 && !query.unread && query.search.trim().is_empty()
}

fn match_text<'a>(
    candidates: &mut Vec<&'a Summary>,
    text: &str,
    fields: impl Fn(&'a Summary) -> [&'a str; 3],
) {
    let rows: Vec<_> = candidates.iter().copied().map(fields).collect();
    // `search_terms` has already split the query. Spaces remaining inside a term are literal.
    let pattern = text.replace(' ', "\\ ");
    let Some(matched) = filter_fields(&rows, WORD_FIELDS, &pattern) else {
        return;
    };
    let mut keep = matched.into_iter().peekable();
    let mut index = 0;
    candidates.retain(|_| {
        let found = keep.next_if_eq(&index).is_some();
        index += 1;
        found
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(uid: u32, generation: u32, subject: &str) -> Summary {
        Summary {
            mailbox: "INBOX".into(),
            uid,
            uid_validity: generation,
            subject: subject.into(),
            ..Summary::default()
        }
    }

    fn listing(messages: Vec<Summary>) -> Listing {
        Listing {
            total: u32::try_from(messages.len()).unwrap_or(u32::MAX),
            messages,
        }
    }

    fn search(text: &str) -> Query {
        Query {
            search: text.into(),
            ..Query::default()
        }
    }

    fn uids(messages: Vec<Summary>) -> Vec<u32> {
        messages.into_iter().map(|message| message.uid).collect()
    }

    #[test]
    fn exact_lookup_expires_even_after_access_and_clear_drops_preview_data() {
        let mut cache = SearchCache::default();
        let query = Query::default();
        cache.store(&query, &listing(vec![message(1, 1, "Report")]));
        let stored = cache.pages[0].stored;
        assert!(cache.lookup(&query).is_some());
        assert!(
            cache
                .lookup_at(&query, stored + EXACT_TTL - Duration::from_secs(1))
                .is_some()
        );
        assert!(cache.lookup_at(&query, stored + EXACT_TTL).is_none());
        assert_eq!(uids(cache.preview(&search("report"))), [1]);
        cache.clear();
        assert!(cache.lookup(&query).is_none());
        assert!(cache.preview(&query).is_empty());
    }

    #[test]
    fn keeping_ordinary_first_pages_still_bounds_cached_and_preview_rows() {
        let mut cache = SearchCache::default();
        let first = Query::default();
        let hit = search("repeat");
        let oldest = search("oldest");
        let ordinary = listing(
            (1..=PAGE_SIZE)
                .map(|uid| message(uid, 1, "Report"))
                .collect(),
        );
        cache.store(&first, &ordinary);
        cache.store(&hit, &ordinary);
        cache.store(&oldest, &ordinary);
        for n in 3..MAX_PAGES {
            cache.store(&search(&n.to_string()), &ordinary);
        }
        assert!(cache.lookup(&hit).is_some());
        let oversize = listing(
            (1..=PAGE_SIZE + 7)
                .map(|uid| message(uid + 100, 1, "Report"))
                .collect(),
        );
        cache.store(&search("fresh"), &oversize);
        assert!(cache.lookup(&oldest).is_none());
        assert!(cache.lookup(&first).is_some());
        assert!(cache.lookup(&hit).is_some());
        assert_eq!(cache.pages.len(), MAX_PAGES);
        assert!(
            cache
                .pages
                .iter()
                .all(|page| page.listing.messages.len() <= ROWS_PER_PAGE)
        );
        let matches = uids(cache.preview(&search("report")));
        assert_eq!(matches.len(), ROWS_PER_PAGE);
        assert!(matches.windows(2).all(|pair| pair[0] > pair[1]));
    }

    #[test]
    fn fresh_flags_win_and_a_new_mailbox_generation_evicts_old_pages() {
        let mut cache = SearchCache::default();
        let old = Listing {
            total: 2,
            messages: vec![
                Summary {
                    unread: true,
                    ..message(8, 4, "Report")
                },
                message(5, 4, "Old only"),
            ],
        };
        cache.store(&Query::default(), &old);
        let recent = search("report");
        cache.store(&recent, &listing(vec![message(8, 4, "Report")]));
        // Touching a page affects eviction only. The later server snapshot drives its flags.
        assert!(cache.lookup(&Query::default()).is_some());
        assert_eq!(uids(cache.preview(&recent)), [8]);
        assert!(
            cache
                .preview(&Query {
                    unread: true,
                    ..recent.clone()
                })
                .is_empty()
        );

        cache.store(&recent, &listing(vec![message(3, 5, "Report")]));
        assert!(cache.lookup(&Query::default()).is_none());
        assert_eq!(uids(cache.preview(&Query::default())), [3]);
    }

    #[test]
    fn only_an_empty_ordinary_first_page_invalidates_other_pages() {
        let mut cache = SearchCache::default();
        let first = Query::default();
        let recent = search("report");
        let other = search("other");
        let previous = listing(vec![message(4, 1, "Report")]);
        let empty = listing(Vec::new());
        cache.store(&first, &previous);
        cache.store(&recent, &previous);
        cache.store(&other, &empty);
        assert_eq!(uids(cache.preview(&recent)), [4]);
        cache.store(&first, &empty);
        assert!(cache.lookup(&recent).is_none());
        assert!(cache.preview(&recent).is_empty());
    }

    #[test]
    fn preview_uses_unicode_words_phrases_and_operators_only_in_the_selected_folder() {
        let mut cache = SearchCache::default();
        let direct = Summary {
            sender: "Márta <marta@example.test>".into(),
            recipient: "Cáio".into(),
            unread: true,
            starred: true,
            ..message(7, 1, "Budget Plan")
        };
        let spread = Summary {
            sender: "Marta".into(),
            recipient: "Caio".into(),
            ..message(9, 1, "Budget revisions for the Plan")
        };
        cache.store(&Query::default(), &listing(vec![direct.clone(), spread]));
        let sent = Query {
            folder: Folder::Sent,
            ..Query::default()
        };
        cache.store(
            &sent,
            &listing(vec![Summary {
                uid: 10,
                mailbox: "Sent".into(),
                folder: Folder::Sent,
                ..direct
            }]),
        );
        assert_eq!(uids(cache.preview(&search("MARTA budget caio"))), [9, 7]);
        assert_eq!(
            uids(cache.preview(&search(
                "from:marta to:caio subject:\"budget plan\" is:unread is:starred"
            ))),
            [7]
        );
        assert!(cache.preview(&search("body:report")).is_empty());
        assert!(cache.preview(&search("subject:marta")).is_empty());
        assert!(cache.preview(&search("unmatched")).is_empty());
        assert!(cache.preview(&search(&"report ".repeat(100))).is_empty());
        assert_eq!(uids(cache.preview(&sent)), [10]);
    }
}
