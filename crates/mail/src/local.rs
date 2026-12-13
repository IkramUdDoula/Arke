use std::path::Path;

use rusqlite::types::Value;
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter,
};

use crate::{Content, Error, Folder, Listing, PAGE_SIZE, Query, Summary, Term, incoming, search};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS archive (id INTEGER PRIMARY KEY CHECK (id = 1), revision INTEGER NOT NULL);
INSERT OR IGNORE INTO archive (id, revision) VALUES (1, 0);
CREATE TABLE IF NOT EXISTS folders (
    folder INTEGER PRIMARY KEY,
    mailbox TEXT NOT NULL,
    validity INTEGER NOT NULL,
    complete INTEGER NOT NULL DEFAULT 0,
    revision INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS messages (
    id INTEGER PRIMARY KEY,
    folder INTEGER NOT NULL,
    mailbox TEXT NOT NULL,
    validity INTEGER NOT NULL,
    uid INTEGER NOT NULL,
    unread INTEGER NOT NULL,
    starred INTEGER NOT NULL,
    summary TEXT NOT NULL,
    sender TEXT NOT NULL,
    recipient TEXT NOT NULL,
    subject TEXT NOT NULL,
    body TEXT NOT NULL DEFAULT '',
    raw BLOB,
    body_status INTEGER NOT NULL DEFAULT 0,
    UNIQUE(folder, mailbox, validity, uid)
);
CREATE INDEX IF NOT EXISTS downloaded_message
ON messages (mailbox, validity, uid, body_status) WHERE body_status != 0;
CREATE VIRTUAL TABLE IF NOT EXISTS mail_search USING fts5(
    sender, recipient, subject, body, content='messages', content_rowid='id', tokenize='trigram'
);
CREATE TRIGGER IF NOT EXISTS mail_search_insert AFTER INSERT ON messages BEGIN
    INSERT INTO mail_search(rowid, sender, recipient, subject, body)
    VALUES (new.id, new.sender, new.recipient, new.subject, new.body);
END;
CREATE TRIGGER IF NOT EXISTS mail_search_delete AFTER DELETE ON messages BEGIN
    INSERT INTO mail_search(mail_search, rowid, sender, recipient, subject, body)
    VALUES ('delete', old.id, old.sender, old.recipient, old.subject, old.body);
END;
CREATE TRIGGER IF NOT EXISTS mail_search_update AFTER UPDATE OF sender, recipient, subject, body ON messages
WHEN old.sender != new.sender OR old.recipient != new.recipient
  OR old.subject != new.subject OR old.body != new.body BEGIN
    INSERT INTO mail_search(mail_search, rowid, sender, recipient, subject, body)
    VALUES ('delete', old.id, old.sender, old.recipient, old.subject, old.body);
    INSERT INTO mail_search(rowid, sender, recipient, subject, body)
    VALUES (new.id, new.sender, new.recipient, new.subject, new.body);
END;
CREATE TEMP TABLE IF NOT EXISTS scanned_uids (uid INTEGER PRIMARY KEY);
";

/// One account's device-local mail archive.
pub struct LocalStore {
    connection: Connection,
}

pub(super) struct Scan {
    folder: i64,
    mailbox: String,
    validity: u32,
    revision: i64,
    archive_revision: i64,
}

impl LocalStore {
    /// Open or create an archive. The caller chooses a separate path for each account.
    pub fn open(path: &Path) -> Result<Self, Error> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent).map_err(|_| Error::Local)?;
        }
        let mut connection = local(Connection::open(path))?;
        local(connection.busy_timeout(std::time::Duration::from_secs(5)))?;
        local(connection.pragma_update(None, "journal_mode", "WAL"))?;
        local(connection.pragma_update(None, "secure_delete", true))?;
        let transaction =
            local(connection.transaction_with_behavior(TransactionBehavior::Immediate))?;
        local(transaction.execute_batch(SCHEMA))?;
        local(transaction.commit())?;
        Ok(Self { connection })
    }

    /// Search and page through the downloaded messages for the selected folder.
    pub fn list(&self, query: &Query) -> Result<Listing, Error> {
        let terms = search::parse(&query.search)?;
        let transaction = local(self.connection.unchecked_transaction())?;
        let folder = selected_folder(&transaction, query.folder)?;
        let mut predicates = String::from(
            " FROM messages AS m JOIN folders AS f
              ON m.folder = f.folder AND m.mailbox = f.mailbox AND m.validity = f.validity
              WHERE m.folder = ?",
        );
        let mut values = vec![Value::from(folder)];
        if query.folder == Folder::Starred {
            predicates.push_str(" AND m.starred = 1");
        }
        if query.unread {
            predicates.push_str(" AND m.unread = 1");
        }
        for term in terms {
            match term {
                Term::Any(text) => add_text(
                    &mut predicates,
                    &mut values,
                    &text,
                    &["sender", "recipient", "subject", "body"],
                ),
                Term::From(text) => add_text(&mut predicates, &mut values, &text, &["sender"]),
                Term::To(text) => add_text(&mut predicates, &mut values, &text, &["recipient"]),
                Term::Subject(text) => add_text(&mut predicates, &mut values, &text, &["subject"]),
                Term::Body(text) => add_text(&mut predicates, &mut values, &text, &["body"]),
                Term::Unread(unread) => {
                    predicates.push_str(" AND m.unread = ?");
                    values.push(Value::from(i64::from(unread)));
                }
                Term::Starred(starred) => {
                    predicates.push_str(" AND m.starred = ?");
                    values.push(Value::from(i64::from(starred)));
                }
            }
        }
        let total: i64 = local(transaction.query_row(
            &format!("SELECT COUNT(*){predicates}"),
            params_from_iter(&values),
            |row| row.get(0),
        ))?;
        values.push(Value::from(i64::from(PAGE_SIZE)));
        values.push(Value::from(i64::from(query.page) * i64::from(PAGE_SIZE)));
        let mut statement = local(transaction.prepare(&format!(
            "SELECT m.summary{predicates} ORDER BY m.uid DESC LIMIT ? OFFSET ?"
        )))?;
        let rows =
            local(statement.query_map(params_from_iter(&values), |row| row.get::<_, String>(0)))?;
        let mut messages = Vec::new();
        for row in rows {
            let mut summary: Summary =
                serde_json::from_str(&local(row)?).map_err(|_| Error::Local)?;
            summary.folder = query.folder;
            messages.push(summary);
        }
        Ok(Listing {
            messages,
            total: u32::try_from(total).unwrap_or(u32::MAX),
        })
    }

    /// Return the original downloaded content for this mailbox generation and UID.
    pub fn read(&self, summary: &Summary) -> Result<Option<Content>, Error> {
        let cached: Option<(i64, Option<Vec<u8>>)> = local(self.connection.query_row(
            "SELECT body_status, raw FROM messages WHERE mailbox = ? AND validity = ? AND uid = ?
             AND body_status != 0 ORDER BY body_status LIMIT 1",
            params![summary.mailbox, summary.uid_validity, summary.uid],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional())?;
        match cached {
            Some((_, Some(raw))) => incoming::decode_download(&raw).map(Some),
            Some((2, None)) => Err(Error::TooLarge),
            Some(_) => Err(Error::Local),
            None => Ok(None),
        }
    }

    /// Whether a successful scan has processed the selected folder.
    pub fn is_complete(&self, folder: Folder) -> Result<bool, Error> {
        let folder = selected_folder(&self.connection, folder)?;
        local(
            self.connection
                .query_row(
                    "SELECT complete FROM folders WHERE folder = ?",
                    [folder],
                    |row| row.get(0),
                )
                .optional(),
        )
        .map(|complete| complete.unwrap_or(false))
    }

    /// Retain remote metadata that has arrived ahead of the background download.
    pub fn upsert_listing(&self, query: &Query, listing: &Listing) -> Result<(), Error> {
        if query.folder == Folder::Starred {
            return Ok(());
        }
        let Some(first) = listing.messages.first() else {
            return Ok(());
        };
        let transaction = local(Transaction::new_unchecked(
            &self.connection,
            TransactionBehavior::Immediate,
        ))?;
        let folder = folder_id(query.folder);
        local(transaction.execute(
            "INSERT OR IGNORE INTO folders (folder, mailbox, validity) VALUES (?, ?, ?)",
            params![folder, first.mailbox, first.uid_validity],
        ))?;
        let matches_active = local(transaction.query_row(
            "SELECT mailbox = ? AND validity = ? FROM folders WHERE folder = ?",
            params![first.mailbox, first.uid_validity, folder],
            |row| row.get::<_, bool>(0),
        ))?;
        if matches_active {
            for summary in &listing.messages {
                save_summary(
                    &transaction,
                    folder,
                    summary,
                    &summary.sender,
                    &summary.recipient,
                    false,
                )?;
            }
        }
        local(transaction.commit())
    }

    /// Invalidate completeness after a server-side update and supersede any overlapping scan.
    pub fn invalidate_message(&self, _summary: &Summary) -> Result<(), Error> {
        local(self.connection.execute(
            "UPDATE folders SET complete = 0, revision = revision + 1",
            [],
        ))?;
        Ok(())
    }

    /// Remove this account's downloaded mail and supersede any in-progress scans.
    pub fn clear(&self) -> Result<(), Error> {
        let transaction = local(Transaction::new_unchecked(
            &self.connection,
            TransactionBehavior::Immediate,
        ))?;
        local(transaction.execute_batch(
            "UPDATE archive SET revision = revision + 1 WHERE id = 1;
             DELETE FROM messages;
             DELETE FROM folders;
             DELETE FROM scanned_uids;",
        ))?;
        local(transaction.commit())
    }

    pub(super) fn begin_scan(
        &mut self,
        folder: Folder,
        mailbox: &str,
        validity: u32,
    ) -> Result<Scan, Error> {
        let folder = folder_id(folder);
        let transaction = local(
            self.connection
                .transaction_with_behavior(TransactionBehavior::Immediate),
        )?;
        local(transaction.execute("DELETE FROM scanned_uids", []))?;
        local(transaction.execute(
            "INSERT INTO folders (folder, mailbox, validity) VALUES (?, ?, ?)
             ON CONFLICT(folder) DO UPDATE SET revision = revision + 1,
                 complete = complete AND mailbox = excluded.mailbox AND validity = excluded.validity",
            params![folder, mailbox, validity],
        ))?;
        let (revision, archive_revision) = local(transaction.query_row(
            "SELECT folders.revision, archive.revision FROM folders CROSS JOIN archive WHERE folder = ?",
            [folder],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ))?;
        local(transaction.commit())?;
        Ok(Scan {
            folder,
            mailbox: mailbox.to_owned(),
            validity,
            revision,
            archive_revision,
        })
    }

    pub(super) fn scan_metadata(
        &mut self,
        scan: &Scan,
        messages: &[incoming::Download],
    ) -> Result<Vec<(u32, u32)>, Error> {
        let transaction = local(
            self.connection
                .transaction_with_behavior(TransactionBehavior::Immediate),
        )?;
        scan.check(&transaction)?;
        let mut missing = Vec::new();
        for download in messages {
            let summary = &download.summary;
            local(transaction.execute("INSERT INTO scanned_uids (uid) VALUES (?)", [summary.uid]))?;
            save_summary(
                &transaction,
                scan.folder,
                summary,
                &download.sender,
                &download.recipient,
                true,
            )?;
            let body_exists = local(transaction.query_row(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE mailbox = ? AND validity = ? AND uid = ? AND body_status != 0)",
                params![scan.mailbox, scan.validity, summary.uid],
                |row| row.get::<_, bool>(0),
            ))?;
            if body_exists {
                // Multiple logical folders can resolve to the same physical mailbox.
                local(transaction.execute(
                    "UPDATE messages AS target SET (raw, body, body_status) = (
                         SELECT raw, body, body_status FROM messages AS source
                         WHERE source.mailbox = target.mailbox AND source.validity = target.validity
                           AND source.uid = target.uid AND source.body_status != 0 LIMIT 1
                     ) WHERE folder = ? AND mailbox = ? AND validity = ? AND uid = ? AND body_status = 0",
                    params![scan.folder, scan.mailbox, scan.validity, summary.uid],
                ))?;
            } else {
                missing.push((summary.uid, download.size));
            }
        }
        local(transaction.commit())?;
        Ok(missing)
    }

    pub(super) fn scan_body(
        &mut self,
        scan: &Scan,
        uid: u32,
        raw: Option<&[u8]>,
    ) -> Result<(), Error> {
        let body = raw
            .map(incoming::searchable_body)
            .unwrap_or_default()
            .to_lowercase();
        let transaction = local(
            self.connection
                .transaction_with_behavior(TransactionBehavior::Immediate),
        )?;
        scan.check(&transaction)?;
        let status = if raw.is_some() { 1 } else { 2 };
        local(transaction.execute(
            "UPDATE messages SET raw = ?, body = ?, body_status = ?
             WHERE mailbox = ? AND validity = ? AND uid = ?",
            params![raw, body, status, scan.mailbox, scan.validity, uid],
        ))?;
        local(transaction.commit())
    }

    pub(super) fn finish_scan(&mut self, scan: &Scan, total: u32) -> Result<(), Error> {
        let transaction = local(
            self.connection
                .transaction_with_behavior(TransactionBehavior::Immediate),
        )?;
        scan.check(&transaction)?;
        let scanned: u32 =
            local(
                transaction.query_row("SELECT COUNT(*) FROM scanned_uids", [], |row| row.get(0)),
            )?;
        if scanned != total {
            return Err(Error::Read);
        }
        let pending: bool = local(transaction.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM messages m JOIN scanned_uids s USING(uid)
                WHERE m.folder = ? AND m.mailbox = ? AND m.validity = ? AND m.body_status = 0
             )",
            params![scan.folder, scan.mailbox, scan.validity],
            |row| row.get(0),
        ))?;
        if pending {
            return Err(Error::Read);
        }
        local(transaction.execute(
            "DELETE FROM messages WHERE folder = ? AND
             (mailbox != ? OR validity != ? OR uid NOT IN (SELECT uid FROM scanned_uids))",
            params![scan.folder, scan.mailbox, scan.validity],
        ))?;
        local(transaction.execute(
            "UPDATE folders SET mailbox = ?, validity = ?, complete = 1 WHERE folder = ?",
            params![scan.mailbox, scan.validity, scan.folder],
        ))?;
        local(transaction.commit())
    }
}

impl Scan {
    fn check(&self, transaction: &Transaction<'_>) -> Result<(), Error> {
        let revision: Option<(i64, i64)> = local(transaction.query_row(
            "SELECT folders.revision, archive.revision FROM folders CROSS JOIN archive WHERE folder = ?",
            [self.folder],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional())?;
        if revision != Some((self.revision, self.archive_revision)) {
            return Err(Error::Read);
        }
        Ok(())
    }
}

fn local<T>(result: rusqlite::Result<T>) -> Result<T, Error> {
    result.map_err(|_| Error::Local)
}

fn folder_id(folder: Folder) -> i64 {
    match folder {
        Folder::Inbox => 0,
        Folder::All => 1,
        Folder::Sent => 2,
        Folder::Trash => 3,
        Folder::Starred => 4,
    }
}

fn selected_folder(connection: &Connection, folder: Folder) -> Result<i64, Error> {
    if folder != Folder::Starred {
        return Ok(folder_id(folder));
    }
    let all = folder_id(Folder::All);
    let has_all: bool = local(connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM folders WHERE folder = ?)",
        [all],
        |row| row.get(0),
    ))?;
    Ok(if has_all {
        all
    } else {
        folder_id(Folder::Inbox)
    })
}

fn save_summary(
    transaction: &Transaction<'_>,
    folder: i64,
    summary: &Summary,
    sender: &str,
    recipient: &str,
    refresh: bool,
) -> Result<(), Error> {
    let summary_json = serde_json::to_string(summary).map_err(|_| Error::Local)?;
    local(transaction.execute(
        "INSERT INTO messages (folder, mailbox, validity, uid, unread, starred, summary, sender, recipient, subject)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(folder, mailbox, validity, uid) DO UPDATE
             SET unread = excluded.unread, starred = excluded.starred, summary = excluded.summary,
                 sender = excluded.sender, recipient = excluded.recipient, subject = excluded.subject
             WHERE ?",
        params![folder, summary.mailbox, summary.uid_validity, summary.uid, summary.unread, summary.starred,
                summary_json, sender.to_lowercase(), recipient.to_lowercase(), summary.subject.to_lowercase(), refresh],
    ))?;
    Ok(())
}

fn add_text(predicates: &mut String, values: &mut Vec<Value>, text: &str, columns: &[&str]) {
    let text = text.to_lowercase();
    if text.chars().take(3).count() == 3 {
        predicates
            .push_str(" AND m.id IN (SELECT rowid FROM mail_search WHERE mail_search MATCH ?)");
        let phrase = text.replace('"', "\"\"");
        let query = format!("{{{}}} : \"{phrase}\"", columns.join(" "));
        values.push(Value::from(query));
    } else {
        // Trigram indexes cannot represent one- and two-character search terms.
        predicates.push_str(" AND (");
        for (position, column) in columns.iter().enumerate() {
            if position != 0 {
                predicates.push_str(" OR ");
            }
            predicates.push_str(&format!("instr(m.{column}, ?) > 0"));
            values.push(Value::from(text.clone()));
        }
        predicates.push(')');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(uid: u32, validity: u32) -> incoming::Download {
        incoming::Download {
            summary: Summary {
                uid,
                uid_validity: validity,
                mailbox: "INBOX".into(),
                sender: "Jane".into(),
                recipient: "Alice".into(),
                subject: "Quarterly review".into(),
                starred: uid == 1,
                unread: uid == 1,
                ..Summary::default()
            },
            sender: "Jane <jane@example.test>".into(),
            recipient: "Alice <alice@example.test>\nBill <bill@example.test>".into(),
            size: 100,
        }
    }

    const RAW: &[u8] = b"Subject: Test\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nAncient Caf\xc3\xa9 record";

    #[test]
    fn searches_old_downloads_across_pages_and_fields() -> Result<(), Error> {
        let mut store = LocalStore::open(Path::new(":memory:"))?;
        let scan = store.begin_scan(Folder::Inbox, "INBOX", 1)?;
        let entries: Vec<_> = (1..=75).map(|uid| message(uid, 1)).collect();
        assert_eq!(store.scan_metadata(&scan, &entries)?.len(), 75);
        store.scan_body(&scan, 1, Some(RAW))?;
        for uid in 2..=75 {
            store.scan_body(&scan, uid, None)?;
        }
        store.finish_scan(&scan, 75)?;

        let inbox = store.list(&Query::default())?;
        assert_eq!(inbox.total, 75);
        assert_eq!(inbox.messages.last().map(|summary| summary.uid), Some(26));
        let matches = store.list(&Query {
            folder: Folder::Starred,
            unread: true,
            search: r#"Café body:ancient to:bill subject:"quarterly review" from:ja"#.into(),
            ..Query::default()
        })?;
        assert_eq!(matches.total, 1);
        assert_eq!(matches.messages[0].uid, 1);
        assert_eq!(
            store
                .read(&matches.messages[0])?
                .map(|content| content.body),
            Some("Ancient Café record".into())
        );
        Ok(())
    }

    #[test]
    fn keeps_old_generation_until_new_scan_finishes() -> Result<(), Error> {
        let mut store = LocalStore::open(Path::new(":memory:"))?;
        let first = store.begin_scan(Folder::Inbox, "INBOX", 1)?;
        store.scan_metadata(&first, &[message(1, 1), message(2, 1)])?;
        store.scan_body(&first, 1, Some(RAW))?;
        store.scan_body(&first, 2, None)?;
        store.finish_scan(&first, 2)?;
        assert!(store.is_complete(Folder::Inbox)?);

        let _refresh = store.begin_scan(Folder::Inbox, "INBOX", 1)?;
        assert!(store.is_complete(Folder::Inbox)?);

        let incomplete = store.begin_scan(Folder::Inbox, "INBOX", 2)?;
        store.scan_metadata(&incomplete, &[message(1, 2)])?;
        store.scan_body(&incomplete, 1, Some(RAW))?;
        assert!(!store.is_complete(Folder::Inbox)?);
        assert_eq!(store.list(&Query::default())?.total, 2);
        assert_eq!(store.finish_scan(&incomplete, 2), Err(Error::Read));

        let retry = store.begin_scan(Folder::Inbox, "INBOX", 2)?;
        assert!(store.scan_metadata(&retry, &[message(1, 2)])?.is_empty());
        store.finish_scan(&retry, 1)?;
        assert_eq!(store.list(&Query::default())?.messages[0].uid_validity, 2);
        assert!(store.read(&message(1, 1).summary)?.is_none());
        Ok(())
    }

    #[test]
    fn clear_rejects_writes_from_an_older_scan() -> Result<(), Error> {
        let mut store = LocalStore::open(Path::new(":memory:"))?;
        let old = store.begin_scan(Folder::Inbox, "INBOX", 1)?;
        store.scan_metadata(&old, &[message(1, 1)])?;
        store.scan_body(&old, 1, Some(RAW))?;
        store.clear()?;

        let current = store.begin_scan(Folder::Inbox, "INBOX", 1)?;
        assert_eq!(store.scan_body(&old, 1, Some(RAW)), Err(Error::Read));
        assert_eq!(store.list(&Query::default())?.total, 0);
        assert!(store.read(&message(1, 1).summary)?.is_none());
        assert_eq!(store.scan_metadata(&current, &[message(1, 1)])?, [(1, 100)]);
        Ok(())
    }
}
