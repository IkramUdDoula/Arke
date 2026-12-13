//! IMAP mailbox access and authenticated SMTP submission.

mod incoming;
mod local;
mod outgoing;
mod sync;

pub use local::LocalStore;
pub use sync::SyncProgress;
mod search;

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};

use lettre::Address;
use rustls::pki_types::ServerName;
use serde::{Deserialize, Serialize};

pub use search::{Term, search_terms};

/// Connection settings for one mail account.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    /// The email address to use as the login and the outbound sender.
    pub email: String,
    /// IMAP server hostname, without a scheme or port.
    pub imap_host: String,
    /// IMAP port for implicit TLS.
    pub imap_port: u16,
    /// SMTP server hostname, without a scheme or port.
    pub smtp_host: String,
    /// Outgoing message submission port.
    pub smtp_port: u16,
    /// Require STARTTLS before SMTP authentication. Otherwise use implicit TLS.
    pub starttls: bool,
}

/// A mailbox in the mail sidebar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Folder {
    /// The account's inbox.
    #[default]
    Inbox,
    /// Messages carrying the IMAP Flagged flag.
    Starred,
    /// Sent messages.
    Sent,
    /// All mail, including archived messages.
    All,
    /// Messages in the trash mailbox.
    Trash,
}

/// Number of messages requested per page.
pub const PAGE_SIZE: u32 = 50;

/// Maximum number of files in one outgoing draft.
pub const MAX_ATTACHMENTS: usize = 20;

/// Filters and pagination for a mailbox listing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Query {
    /// Mailbox to open.
    pub folder: Folder,
    /// Match a substring of the sender or subject.
    pub search: String,
    /// Show only unread messages.
    pub unread: bool,
    /// Zero-based page index, with the latest messages first.
    pub page: u32,
}

/// One page of mailbox results.
#[derive(Clone, Debug)]
pub struct Listing {
    /// Summaries for the requested page.
    pub messages: Vec<Summary>,
    /// Number of matching messages before pagination.
    pub total: u32,
}

/// An explicit change to one message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Set or clear the Flagged flag.
    Star(bool),
    /// Set or clear the Seen flag.
    MarkRead(bool),
    /// Move a message out of the inbox into the archive.
    Archive,
    /// Move the message into the trash.
    Trash,
    /// Move the message from the trash to the inbox.
    Restore,
}

/// Metadata for one message in a mailbox.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Summary {
    /// The message identifier within one generation of the mailbox.
    pub uid: u32,
    /// The mailbox generation in which the message identifier is valid.
    pub uid_validity: u32,
    /// The folder where the message identifier was obtained.
    pub folder: Folder,
    /// The exact server mailbox paired with this UID and UIDVALIDITY.
    pub mailbox: String,
    /// The server reported the Flagged flag.
    pub starred: bool,
    /// Decoded From field for display.
    pub sender: String,
    /// The first deliverable Reply-To address, or a From address.
    pub reply_to: String,
    /// The first To mailbox for display.
    pub recipient: String,
    /// The original Message-ID, without angle brackets.
    pub message_id: Option<String>,
    /// Decoded Subject field.
    pub subject: String,
    /// RFC 3339 date, or an empty string if unavailable.
    pub date: String,
    /// The server did not report the Seen flag.
    pub unread: bool,
}

/// Message bodies and their downloadable MIME attachments.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Content {
    /// The decoded text body, truncated if needed for display.
    pub body: String,
    /// The decoded HTML body, if present and within the display size limit.
    #[serde(default)]
    pub html: Option<String>,
    /// Raster images embedded with Content-ID references in the HTML body.
    #[serde(default)]
    pub inline_images: Vec<InlineImage>,
    /// Decoded file attachments, in message order.
    pub attachments: Vec<Attachment>,
}

/// A MIME image available to resolve an HTML `cid:` reference.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineImage {
    /// Content-ID without enclosing angle brackets.
    pub content_id: String,
    /// The lower-case MIME type declared for the raster image.
    pub mime_type: String,
    /// The transfer-decoded image bytes.
    pub bytes: Vec<u8>,
}

/// One downloadable file from a message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// A display-safe suggested filename.
    pub name: String,
    /// The decoded contents of the attachment.
    pub bytes: Vec<u8>,
}

/// A new plain-text message.
#[derive(Clone, Default)]
pub struct Draft {
    /// Recipient mailboxes, separated by commas.
    pub to: String,
    /// Carbon-copy recipient mailboxes, separated by commas.
    pub cc: String,
    /// Blind carbon-copy recipient mailboxes, separated by commas.
    pub bcc: String,
    /// Subject of the message.
    pub subject: String,
    /// Plain-text message content.
    pub body: String,
    /// The original Message-ID when composing a reply, without angle brackets.
    pub in_reply_to: Option<String>,
    /// Local files explicitly chosen for this draft.
    pub attachments: Vec<std::path::PathBuf>,
}

/// A mail failure without credentials, message content, or server response data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// Local mail storage could not be read or updated.
    #[error("Could not access local mail storage")]
    Local,
    /// The account settings are invalid.
    #[error("Invalid mail account settings")]
    InvalidAccount,
    /// One or more recipients are invalid.
    #[error("Invalid mail recipient")]
    InvalidRecipient,
    /// The server connection or TLS handshake failed.
    #[error("Could not connect securely to the mail server")]
    Connect,
    /// The server could not authenticate the account.
    #[error("The mail server could not authenticate the account")]
    Authentication,
    /// Mailbox access or message retrieval failed.
    #[error("Could not retrieve mail")]
    Read,
    /// The server did not supply a usable mailbox for the requested folder.
    #[error("This mail folder is unavailable")]
    FolderUnavailable,
    /// The requested mailbox update failed.
    #[error("Could not update the message")]
    Update,
    /// The message exceeds a transport limit.
    #[error("The message is too large")]
    TooLarge,
    /// The SMTP submission failed.
    #[error("Could not submit the message")]
    Send,
    /// A chosen attachment could not be read or used.
    #[error("Could not attach the selected file")]
    Attachment,
}

/// Check the account settings without connecting to a server.
pub fn validate(account: &Account) -> Result<(), Error> {
    login_address(&account.email)?;
    for (host, port) in [
        (&account.imap_host, account.imap_port),
        (&account.smtp_host, account.smtp_port),
    ] {
        if port == 0 || host.len() > 253 || ServerName::try_from(host.as_str()).is_err() {
            return Err(Error::InvalidAccount);
        }
    }
    Ok(())
}

/// Fetch metadata for the latest inbox messages using a read-only IMAP session.
pub fn inbox(account: &Account, password: &str) -> Result<Vec<Summary>, Error> {
    Ok(list(account, password, &Query::default())?.messages)
}

/// Fetch a page of mailbox metadata without changing message state.
pub fn list(account: &Account, password: &str, query: &Query) -> Result<Listing, Error> {
    list_cancellable(account, password, query, &AtomicBool::new(false))
}

/// Fetch a page, returning `Error::Read` when cancellation supersedes this request.
pub fn list_cancellable(
    account: &Account,
    password: &str,
    query: &Query,
    cancel: &AtomicBool,
) -> Result<Listing, Error> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Read);
    }
    validate(account)?;
    validate_password(password)?;
    let password = server_password(&account.imap_host, "imap.gmail.com", password);
    incoming::list(account, &password, query, cancel)
}

/// Open a message from its current mailbox generation without changing its flags.
pub fn read(account: &Account, password: &str, summary: &Summary) -> Result<Content, Error> {
    validate(account)?;
    validate_password(password)?;
    let password = server_password(&account.imap_host, "imap.gmail.com", password);
    incoming::read(account, &password, summary)
}

/// Apply an explicit message action in the mailbox where the message was listed.
pub fn apply(
    account: &Account,
    password: &str,
    summary: &Summary,
    action: Action,
) -> Result<(), Error> {
    validate(account)?;
    validate_password(password)?;
    let password = server_password(&account.imap_host, "imap.gmail.com", password);
    incoming::apply(account, &password, summary, action)
}

/// Submit a plain-text message over TLS to the configured SMTP server.
pub fn send(account: &Account, password: &str, draft: &Draft) -> Result<(), Error> {
    validate(account)?;
    validate_password(password)?;
    let password = server_password(&account.smtp_host, "smtp.gmail.com", password);
    outgoing::send(account, &password, draft)
}

fn login_address(email: &str) -> Result<Address, Error> {
    if email.len() > 254 || email.chars().any(char::is_control) {
        return Err(Error::InvalidAccount);
    }
    // Keep the IMAP login and SMTP envelope address identical.
    email
        .parse()
        .map_err(|_invalid_address| Error::InvalidAccount)
}

fn validate_password(password: &str) -> Result<(), Error> {
    if password.is_empty() || password.len() > 4096 || password.contains(['\r', '\n', '\0']) {
        return Err(Error::Authentication);
    }
    Ok(())
}

fn server_password<'a>(host: &str, gmail_host: &str, password: &'a str) -> Cow<'a, str> {
    // Gmail displays its 16-character app password as four groups.
    if host.trim_end_matches('.').eq_ignore_ascii_case(gmail_host)
        && password.len() == 19
        && password
            .split(' ')
            .all(|group| group.len() == 4 && group.bytes().all(|byte| byte.is_ascii_alphanumeric()))
    {
        Cow::Owned(password.replace(' ', ""))
    } else {
        Cow::Borrowed(password)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn account() -> Account {
        Account {
            email: "user@example.test".into(),
            imap_host: "imap.example.test".into(),
            imap_port: 993,
            smtp_host: "smtp.example.test".into(),
            smtp_port: 587,
            starttls: true,
        }
    }

    #[test]
    fn validates_settings_without_connecting() {
        let valid = account();
        assert_eq!(validate(&valid), Ok(()));
        for invalid in [
            Account {
                email: "User <user@example.test>".into(),
                ..valid.clone()
            },
            Account {
                imap_host: "https://example.test".into(),
                ..valid.clone()
            },
            Account {
                smtp_port: 0,
                ..valid
            },
        ] {
            assert_eq!(validate(&invalid), Err(Error::InvalidAccount));
        }
    }

    #[test]
    fn accepts_grouped_app_passwords_for_gmail() {
        let grouped = "abcd efgh ijkl mnop";
        assert_eq!(
            server_password("imap.gmail.com", "imap.gmail.com", grouped),
            "abcdefghijklmnop"
        );
        assert_eq!(
            server_password("imap.example.test", "imap.gmail.com", grouped),
            grouped
        );
    }
}
