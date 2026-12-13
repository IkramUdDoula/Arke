mod content;
mod mailboxes;

use std::cell::Cell;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use imap::types::{Fetch, Flag, Mailbox};
use imap::{Client, Session};
use mail_parser::MessageParser;
use rustls::crypto::ring;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, StreamOwned};
use rustls_platform_verifier::BuilderVerifierExt;

use super::{Account, Action, Content, Error, Folder, Listing, PAGE_SIZE, Query, Summary, Term};
use crate::{LocalStore, SyncProgress};
use mailboxes::{INBOX, Role, resolve_folder, resolve_special, safe_mailbox};

const HEADER_LIMIT: usize = 16 * 1024;
const MESSAGE_LIMIT: usize = 24 * 1024 * 1024;
const LIST_READ_LIMIT: usize = 4 * 1024 * 1024 + 512 * 1024;
const MESSAGE_READ_LIMIT: usize = MESSAGE_LIMIT + 512 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const SESSION_TIMEOUT: Duration = Duration::from_secs(30);
const CANCEL_POLL: Duration = Duration::from_millis(200);
const SYNC_BATCH: u32 = 128;

type CommandBudget = Cell<(Instant, usize)>;

pub(super) struct Download {
    pub summary: Summary,
    pub sender: String,
    pub recipient: String,
    pub size: u32,
}

pub(super) fn list(
    account: &Account,
    password: &str,
    query: &Query,
    cancel: &AtomicBool,
) -> Result<Listing, Error> {
    check_cancel(Some(cancel))?;
    let terms = super::search::parse(&query.search)?;
    let session = connect(account, password, LIST_READ_LIMIT, Some(cancel));
    check_cancel(Some(cancel))?;
    let mut session = session?;
    let result = list_messages(&mut session, query, &terms, cancel);
    check_cancel(Some(cancel))?;
    // The data is already usable if closing the connection fails.
    let _ = session.logout();
    check_cancel(Some(cancel))?;
    result
}

pub(super) fn read(account: &Account, password: &str, summary: &Summary) -> Result<Content, Error> {
    let mut session = connect(account, password, MESSAGE_READ_LIMIT, None)?;
    let result = read_message(&mut session, summary);
    let _ = session.logout();
    result
}

pub(super) fn apply(
    account: &Account,
    password: &str,
    summary: &Summary,
    action: Action,
) -> Result<(), Error> {
    let mut session = connect(account, password, LIST_READ_LIMIT, None)?;
    let result = update_message(&mut session, summary, action);
    let _ = session.logout();
    result
}

fn connect<'a>(
    account: &Account,
    password: &str,
    read_limit: usize,
    cancel: Option<&'a AtomicBool>,
) -> Result<Session<StreamOwned<ClientConnection, LimitedSocket<'a>>>, Error> {
    connect_bounded(account, password, read_limit, cancel, None)
}

fn connect_bounded<'a>(
    account: &Account,
    password: &str,
    read_limit: usize,
    cancel: Option<&'a AtomicBool>,
    command_budget: Option<&'a CommandBudget>,
) -> Result<Session<StreamOwned<ClientConnection, LimitedSocket<'a>>>, Error> {
    check_cancel(cancel)?;
    let name = ServerName::try_from(account.imap_host.clone())
        .map_err(|_invalid_host| Error::InvalidAccount)?;
    let config = ClientConfig::builder_with_provider(Arc::new(ring::default_provider()))
        .with_safe_default_protocol_versions()
        .and_then(BuilderVerifierExt::with_platform_verifier)
        .map_err(|_tls_config| Error::Connect)?
        .with_no_client_auth();
    let connection =
        ClientConnection::new(Arc::new(config), name).map_err(|_tls_config| Error::Connect)?;

    let start = Instant::now();
    let addresses = (account.imap_host.as_str(), account.imap_port)
        .to_socket_addrs()
        .map_err(|_dns_error| Error::Connect)?;
    for address in addresses {
        check_cancel(cancel)?;
        let timeout = CONNECT_TIMEOUT.saturating_sub(start.elapsed());
        if timeout.is_zero() {
            break;
        }
        if let Ok(stream) = TcpStream::connect_timeout(&address, timeout) {
            let socket = LimitedSocket {
                stream,
                deadline: start + SESSION_TIMEOUT,
                remaining: read_limit,
                cancel,
                command_budget,
            };
            return authenticate(
                StreamOwned::new(connection, socket),
                &account.email,
                password,
                cancel,
            );
        }
    }
    Err(Error::Connect)
}

pub(super) fn download(
    store: &mut LocalStore,
    account: &Account,
    password: &str,
    cancel: &AtomicBool,
    mut progress: impl FnMut(SyncProgress),
) -> Result<(), Error> {
    let budget = CommandBudget::new((Instant::now() + SESSION_TIMEOUT, LIST_READ_LIMIT));
    let mut session = connect_bounded(
        account,
        password,
        LIST_READ_LIMIT,
        Some(cancel),
        Some(&budget),
    )?;
    for folder in [Folder::Inbox, Folder::All, Folder::Sent, Folder::Trash] {
        check_cancel(Some(cancel))?;
        reset_budget(&budget, LIST_READ_LIMIT);
        let name = match resolve_folder(&mut session, folder) {
            Ok(name) => name,
            Err(Error::FolderUnavailable) => continue,
            Err(error) => return Err(error),
        };
        download_folder(
            store,
            &mut session,
            folder,
            &name,
            cancel,
            &budget,
            &mut progress,
        )?;
    }
    reset_budget(&budget, LIST_READ_LIMIT);
    let _ = session.logout();
    check_cancel(Some(cancel))
}

fn reset_budget(budget: &CommandBudget, bytes: usize) {
    budget.set((Instant::now() + SESSION_TIMEOUT, bytes));
}

fn download_folder<T: Read + Write>(
    store: &mut LocalStore,
    session: &mut Session<T>,
    folder: Folder,
    name: &str,
    cancel: &AtomicBool,
    budget: &CommandBudget,
    progress: &mut impl FnMut(SyncProgress),
) -> Result<(), Error> {
    reset_budget(budget, LIST_READ_LIMIT);
    let (mailbox, validity) = examine(session, name)?;
    let total = mailbox.exists;
    let scan = store.begin_scan(folder, name, validity)?;
    let mut processed = 0;
    let mut report = |downloaded, complete| {
        progress(SyncProgress {
            folder,
            downloaded,
            total,
            complete,
        })
    };
    report(processed, false);
    let parser = MessageParser::new();
    let attributes =
        format!("(UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[HEADER]<0.{HEADER_LIMIT}>)");
    let mut last = total;
    while last > 0 {
        check_cancel(Some(cancel))?;
        let first = last.saturating_sub(SYNC_BATCH - 1).max(1);
        reset_budget(budget, LIST_READ_LIMIT);
        let fetches = session
            .fetch(format!("{first}:{last}"), &attributes)
            .map_err(|_| Error::Read)?;
        let mut batch = Vec::new();
        for fetch in fetches
            .iter()
            .filter(|fetch| (first..=last).contains(&fetch.message))
        {
            check_cancel(Some(cancel))?;
            let Some(header) = fetch.header() else {
                continue;
            };
            let summary = summarize(&parser, fetch, folder, name, validity).ok_or(Error::Read)?;
            let size = fetch.size.ok_or(Error::Read)?;
            let parsed = parser.parse_headers(&header[..header.len().min(HEADER_LIMIT)]);
            let sender = search_addresses(parsed.as_ref().and_then(|message| message.from()));
            let recipient = search_addresses(parsed.as_ref().and_then(|message| message.to()));
            batch.push(Download {
                summary,
                sender,
                recipient,
                size,
            });
        }
        if batch.len() != (last - first + 1) as usize {
            return Err(Error::Read);
        }
        batch.sort_unstable_by_key(|download| std::cmp::Reverse(download.summary.uid));
        let missing = store.scan_metadata(&scan, &batch)?;
        processed += last - first + 1 - missing.len() as u32;
        for (uid, size) in missing {
            check_cancel(Some(cancel))?;
            if size as usize > MESSAGE_LIMIT {
                store.scan_body(&scan, uid, None)?;
            } else {
                reset_budget(budget, MESSAGE_READ_LIMIT);
                match with_message_body(session, uid, |raw| store.scan_body(&scan, uid, Some(raw)))
                {
                    Err(Error::TooLarge) => store.scan_body(&scan, uid, None)?,
                    result => result?,
                }
            }
            processed += 1;
            if processed % 16 == 0 {
                report(processed, false);
            }
        }
        report(processed, false);
        last = first - 1;
    }
    check_cancel(Some(cancel))?;
    reset_budget(budget, LIST_READ_LIMIT);
    // Appended messages do not move the sequence numbers of the snapshot. They are picked up
    // on the next pass. Shrinking or regenerated mailboxes require another scan before pruning.
    // Duplicate UIDs caused by sequence shifts are also rejected by scan_metadata.
    let (current, current_validity) = examine(session, name)?;
    if current_validity != validity
        || current.exists < total
        || current
            .uid_next
            .zip(mailbox.uid_next)
            .is_some_and(|(now, before)| now < before)
    {
        return Err(Error::Read);
    }
    check_cancel(Some(cancel))?;
    store.finish_scan(&scan, total)?;
    report(processed, true);
    Ok(())
}

fn search_addresses(addresses: Option<mail_parser::AddressList<'_>>) -> String {
    addresses
        .into_iter()
        .flat_map(|addresses| addresses.mailboxes())
        .map(|address| display_address(Some(address)))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn decode_download(raw: &[u8]) -> Result<Content, Error> {
    content::decode(raw)
}

pub(super) fn searchable_body(raw: &[u8]) -> String {
    let Some(message) = MessageParser::new().parse(raw) else {
        return String::new();
    };
    message
        .text_bodies()
        .map(|text| text.replace('\0', ""))
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn authenticate<T: Read + Write>(
    stream: T,
    email: &str,
    password: &str,
    cancel: Option<&AtomicBool>,
) -> Result<Session<T>, Error> {
    check_cancel(cancel)?;
    let mut client = Client::new(stream);
    // The greeting is read over verified TLS before sending the login command.
    let greeting = client
        .read_greeting()
        .map_err(|_connection_error| Error::Connect)?;
    if !greeting
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"* OK "))
    {
        return Err(Error::Connect);
    }
    check_cancel(cancel)?;
    client
        .login(email, password)
        .map_err(|(_server_error, _client)| Error::Authentication)
}

fn check_cancel(cancel: Option<&AtomicBool>) -> Result<(), Error> {
    if is_cancelled(cancel) {
        Err(Error::Read)
    } else {
        Ok(())
    }
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|flag| flag.load(Ordering::Relaxed))
}

fn examine<T: Read + Write>(session: &mut Session<T>, name: &str) -> Result<(Mailbox, u32), Error> {
    let mailbox = session
        .examine(name)
        .map_err(|_mailbox_error| Error::Read)?;
    if !mailbox.is_read_only {
        return Err(Error::Read);
    }
    let validity = mailbox
        .uid_validity
        .filter(|validity| *validity != 0)
        .ok_or(Error::Read)?;
    Ok((mailbox, validity))
}

fn list_messages<T: Read + Write>(
    session: &mut Session<T>,
    query: &Query,
    terms: &[Term],
    cancel: &AtomicBool,
) -> Result<Listing, Error> {
    check_cancel(Some(cancel))?;
    let name = resolve_folder(session, query.folder)?;
    check_cancel(Some(cancel))?;
    let (mailbox, uid_validity) = examine(session, &name)?;
    check_cancel(Some(cancel))?;
    if mailbox.exists == 0 {
        return Ok(Listing {
            messages: Vec::new(),
            total: 0,
        });
    }

    let criteria = search_criteria(session, query, terms)?;
    check_cancel(Some(cancel))?;
    let attributes = format!("(UID FLAGS INTERNALDATE BODY.PEEK[HEADER]<0.{HEADER_LIMIT}>)");
    let start = query.page.saturating_mul(PAGE_SIZE);
    let (total, fetches) = if criteria.is_empty() {
        let end = mailbox.exists.saturating_sub(start);
        let fetches = if end == 0 {
            None
        } else {
            let first = end.saturating_sub(PAGE_SIZE - 1).max(1);
            let fetches = session
                .fetch(format!("{first}:{end}"), &attributes)
                .map_err(|_fetch_error| Error::Read)?;
            Some((Page::Sequence(first..=end), fetches))
        };
        (mailbox.exists, fetches)
    } else {
        let matches = session
            .uid_search(criteria)
            .map_err(|_search_error| Error::Read)?;
        check_cancel(Some(cancel))?;
        let mut matches: Vec<_> = matches.into_iter().filter(|uid| *uid != 0).collect();
        matches.sort_unstable_by(|left, right| right.cmp(left));
        let total = matches.len() as u32;
        let fetches = if start >= total {
            None
        } else {
            let end = start.saturating_add(PAGE_SIZE).min(total);
            let mut ids = matches[start as usize..end as usize].to_vec();
            let set = ids.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
            check_cancel(Some(cancel))?;
            let fetches = session
                .uid_fetch(set, &attributes)
                .map_err(|_fetch_error| Error::Read)?;
            ids.sort_unstable();
            Some((Page::Uid(ids), fetches))
        };
        (total, fetches)
    };

    check_cancel(Some(cancel))?;
    let parser = MessageParser::new();
    let mut messages = Vec::new();
    if let Some((page, fetches)) = &fetches {
        for fetch in fetches.iter().filter(|fetch| page.contains(fetch)) {
            check_cancel(Some(cancel))?;
            if let Some(message) = summarize(&parser, fetch, query.folder, &name, uid_validity) {
                messages.push(message);
            }
        }
    }
    messages.sort_unstable_by_key(|summary| std::cmp::Reverse(summary.uid));
    messages.dedup_by_key(|summary| summary.uid);
    messages.truncate(PAGE_SIZE as usize);
    Ok(Listing { messages, total })
}

enum Page {
    Sequence(RangeInclusive<u32>),
    Uid(Vec<u32>),
}

impl Page {
    fn contains(&self, fetch: &Fetch<'_>) -> bool {
        match self {
            Self::Sequence(range) => range.contains(&fetch.message),
            Self::Uid(ids) => fetch.uid.is_some_and(|uid| ids.binary_search(&uid).is_ok()),
        }
    }
}

fn search_criteria<T: Read + Write>(
    session: &mut Session<T>,
    query: &Query,
    terms: &[Term],
) -> Result<String, Error> {
    let unicode = terms
        .iter()
        .filter_map(Term::text)
        .any(|text| !text.is_ascii());
    let literals = if unicode {
        let capabilities = session
            .capabilities()
            .map_err(|_capability_error| Error::Read)?;
        capabilities.iter().any(|capability| matches!(
            capability,
            imap_proto::Capability::Atom(name)
                if ["LITERAL+", "LITERAL-", "IMAP4rev2"].iter().any(|supported| name.eq_ignore_ascii_case(supported))
        ))
    } else {
        false
    };
    let mut criteria = Vec::new();
    if unicode {
        criteria.push("CHARSET UTF-8".to_owned());
    }
    if query.unread {
        criteria.push("UNSEEN".to_owned());
    }
    if query.folder == Folder::Starred {
        criteria.push("FLAGGED".to_owned());
    }
    criteria.extend(terms.iter().map(|term| match term {
        Term::Any(text) => {
            let text = search_value(text, literals);
            // IMAP OR takes two operands, so nest one OR to match three fields.
            format!("OR FROM {text} OR TO {text} OR SUBJECT {text} BODY {text}")
        }
        Term::From(text) => format!("FROM {}", search_value(text, literals)),
        Term::To(text) => format!("TO {}", search_value(text, literals)),
        Term::Subject(text) => format!("SUBJECT {}", search_value(text, literals)),
        Term::Body(text) => format!("BODY {}", search_value(text, literals)),
        Term::Unread(true) => "UNSEEN".to_owned(),
        Term::Unread(false) => "SEEN".to_owned(),
        Term::Starred(true) => "FLAGGED".to_owned(),
        Term::Starred(false) => "UNFLAGGED".to_owned(),
    }));
    Ok(criteria.join(" "))
}

fn search_value(value: &str, literals: bool) -> String {
    // UTF-8 search terms can be sent as bounded non-synchronizing literals.
    if literals && !value.is_ascii() {
        return format!("{{{}+}}\r\n{value}", value.len());
    }
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn summarize(
    parser: &MessageParser,
    fetch: &Fetch<'_>,
    folder: Folder,
    mailbox: &str,
    uid_validity: u32,
) -> Option<Summary> {
    let uid = fetch.uid.filter(|uid| *uid != 0)?;
    // Unsolicited flag updates don't contain a header.
    let header = fetch.header()?;
    let parsed = parser.parse_headers(&header[..header.len().min(HEADER_LIMIT)]);
    let sender = parsed
        .as_ref()
        .and_then(|message| message.from())
        .and_then(|from| from.first());
    let recipient = parsed
        .as_ref()
        .and_then(|message| message.to())
        .and_then(|addresses| addresses.first());
    let reply_to = parsed
        .as_ref()
        .and_then(|message| message.reply_to())
        .into_iter()
        .flat_map(|addresses| addresses.mailboxes())
        .filter_map(|address| address.address())
        .find(|address| super::login_address(address).is_ok())
        .or_else(|| {
            parsed
                .as_ref()
                .and_then(|message| message.from())
                .into_iter()
                .flat_map(|addresses| addresses.mailboxes())
                .filter_map(|address| address.address())
                .find(|address| super::login_address(address).is_ok())
        })
        .unwrap_or_default();
    let date = parsed
        .as_ref()
        .and_then(|message| message.date())
        .filter(mail_parser::DateTime::is_valid)
        .map_or_else(
            || {
                fetch
                    .internal_date()
                    .map_or_else(String::new, |date| date.to_rfc3339())
            },
            |date| date.to_rfc3339(),
        );

    Some(Summary {
        uid,
        uid_validity,
        folder,
        mailbox: mailbox.to_owned(),
        starred: fetch.flags().contains(&Flag::Flagged),
        sender: display_address(sender),
        reply_to: reply_to.to_owned(),
        recipient: display_address(recipient),
        message_id: parsed
            .as_ref()
            .and_then(|message| message.message_id())
            .filter(|id| clean_message_id(id))
            .map(str::to_owned),
        subject: clean_header(
            parsed
                .as_ref()
                .and_then(|message| message.subject())
                .unwrap_or_default(),
        ),
        date,
        unread: !fetch.flags().contains(&Flag::Seen),
    })
}

fn display_address(mailbox: Option<mail_parser::Mailbox<'_>>) -> String {
    let name = mailbox.and_then(|mailbox| mailbox.name());
    let address = mailbox.and_then(|mailbox| mailbox.address());
    match (name, address) {
        (Some(name), Some(address)) => clean_header(&format!("{name} <{address}>")),
        (Some(name), None) => clean_header(name),
        (None, address) => clean_header(address.unwrap_or_default()),
    }
}

fn clean_message_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 998
        && id.is_ascii()
        && !id
            .chars()
            .any(|ch| ch.is_ascii_control() || ch.is_ascii_whitespace() || matches!(ch, '<' | '>'))
}

fn clean_header(value: &str) -> String {
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|ch| !ch.is_control())
        .take(1024)
        .collect()
}

fn read_message<T: Read + Write>(
    session: &mut Session<T>,
    summary: &Summary,
) -> Result<Content, Error> {
    if !safe_mailbox(&summary.mailbox) {
        return Err(Error::Read);
    }
    let (_, validity) = examine(session, &summary.mailbox)?;
    if validity != summary.uid_validity || summary.uid == 0 {
        return Err(Error::Read);
    }

    let uid = summary.uid.to_string();
    let sizes = session
        .uid_fetch(&uid, "RFC822.SIZE")
        .map_err(|_fetch_error| Error::Read)?;
    let size = sizes
        .iter()
        .filter(|fetch| fetch.uid == Some(summary.uid))
        .find_map(|fetch| fetch.size)
        .ok_or(Error::Read)?;
    if size as usize > MESSAGE_LIMIT {
        return Err(Error::TooLarge);
    }

    with_message_body(session, summary.uid, content::decode)
}

fn with_message_body<T: Read + Write, R>(
    session: &mut Session<T>,
    uid: u32,
    use_body: impl FnOnce(&[u8]) -> Result<R, Error>,
) -> Result<R, Error> {
    // The partial request bounds compliant servers even if RFC822.SIZE was inaccurate.
    let query = format!("BODY.PEEK[]<0.{}>", MESSAGE_LIMIT + 1);
    let messages = session
        .uid_fetch(uid.to_string(), query)
        .map_err(|_fetch_error| Error::Read)?;
    let body = messages
        .iter()
        .filter(|fetch| fetch.uid == Some(uid))
        .find_map(Fetch::body)
        .ok_or(Error::Read)?;
    if body.len() > MESSAGE_LIMIT {
        return Err(Error::TooLarge);
    }
    use_body(body)
}

fn update_message<T: Read + Write>(
    session: &mut Session<T>,
    summary: &Summary,
    action: Action,
) -> Result<(), Error> {
    if !safe_mailbox(&summary.mailbox) || summary.uid == 0 {
        return Err(Error::Update);
    }
    let archive_from_inbox =
        summary.folder == Folder::Inbox && summary.mailbox.eq_ignore_ascii_case(INBOX);
    let destination = match action {
        Action::Star(_) | Action::MarkRead(_) => None,
        Action::Archive if archive_from_inbox => {
            let capabilities = session
                .capabilities()
                .map_err(|_capability_error| Error::Update)?;
            if capabilities.has_str("X-GM-EXT-1") {
                None
            } else {
                Some(resolve_special(session, Role::Archive)?)
            }
        }
        Action::Trash if summary.folder != Folder::Trash => {
            Some(resolve_special(session, Role::Trash)?)
        }
        Action::Restore if summary.folder == Folder::Trash => Some(INBOX.to_owned()),
        _ => return Err(Error::Update),
    };
    let mailbox = session
        .select(&summary.mailbox)
        .map_err(|_mailbox_error| Error::Update)?;
    if mailbox.is_read_only
        || mailbox.uid_validity != Some(summary.uid_validity)
        || summary.uid_validity == 0
    {
        return Err(Error::Update);
    }

    let uid = summary.uid.to_string();
    if let Some(destination) = destination {
        if destination == summary.mailbox {
            return Err(Error::Update);
        }
        // MOVE is atomic on the server and avoids marking or expunging messages ourselves.
        return session
            .uid_mv(uid, destination)
            .map_err(|_move_error| Error::Update);
    }
    let flags = match action {
        Action::Star(true) => "+FLAGS.SILENT (\\Flagged)",
        Action::Star(false) => "-FLAGS.SILENT (\\Flagged)",
        Action::MarkRead(true) => "+FLAGS.SILENT (\\Seen)",
        Action::MarkRead(false) => "-FLAGS.SILENT (\\Seen)",
        // Gmail archives by removing its system Inbox label, regardless of deletion settings.
        Action::Archive => "-X-GM-LABELS (\\Inbox)",
        Action::Trash | Action::Restore => return Err(Error::Update),
    };
    session
        .uid_store(uid, flags)
        .map(|_| ())
        .map_err(|_store_error| Error::Update)
}

struct LimitedSocket<'a> {
    stream: TcpStream,
    deadline: Instant,
    remaining: usize,
    cancel: Option<&'a AtomicBool>,
    command_budget: Option<&'a CommandBudget>,
}

impl LimitedSocket<'_> {
    fn timeout(&self) -> io::Result<Option<Duration>> {
        if is_cancelled(self.cancel) {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        let deadline = self
            .command_budget
            .map_or(self.deadline, |budget| budget.get().0);
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            Err(io::ErrorKind::TimedOut.into())
        } else if self.cancel.is_some() {
            Ok(Some(remaining.min(CANCEL_POLL)))
        } else {
            Ok(Some(remaining))
        }
    }

    fn poll_again(&self, error: &io::Error) -> bool {
        self.cancel.is_some()
            && matches!(
                error.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            )
    }
}

impl Read for LimitedSocket<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let remaining = self
            .command_budget
            .map_or(self.remaining, |budget| budget.get().1);
        if remaining == 0 {
            return Err(io::Error::other("IMAP session read limit reached"));
        }
        let limit = buffer.len().min(remaining);
        loop {
            self.stream.set_read_timeout(self.timeout()?)?;
            match self.stream.read(&mut buffer[..limit]) {
                Err(error) if self.poll_again(&error) => {}
                result => {
                    let read = result?;
                    if let Some(budget) = self.command_budget {
                        budget.set((budget.get().0, remaining - read));
                    } else {
                        self.remaining -= read;
                    }
                    return Ok(read);
                }
            }
        }
    }
}

impl Write for LimitedSocket<'_> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        loop {
            self.stream.set_write_timeout(self.timeout()?)?;
            match self.stream.write(buffer) {
                Err(error) if self.poll_again(&error) => {}
                result => return result,
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

#[cfg(test)]
#[expect(
    clippy::expect_used,
    reason = "Protocol fixtures must satisfy every step"
)]
mod tests {
    use std::io::Cursor;

    use super::*;

    const EXAMINE: &str = concat!(
        "* OK fake mail server ready\r\n",
        "a1 OK Logged in\r\n",
        "* FLAGS (\\Seen)\r\n",
        "* 248 EXISTS\r\n",
        "* OK [UIDVALIDITY 59] Inbox generation\r\n",
        "a2 OK [READ-ONLY] Examine complete\r\n",
    );
    const LOGIN: &str = "* OK fake mail server ready\r\na1 OK Logged in\r\n";
    const SELECT: &str = concat!(
        "* FLAGS (\\Seen \\Flagged)\r\n",
        "* 248 EXISTS\r\n",
        "* OK [UIDVALIDITY 59] Mailbox generation\r\n",
    );

    // Keep the existing protocol fixtures focused on responses while production
    // helpers accept the cancellation flag and parsed search terms.
    fn authenticate<T: Read + Write>(
        stream: T,
        email: &str,
        password: &str,
    ) -> Result<Session<T>, Error> {
        super::authenticate(stream, email, password, None)
    }

    fn list_messages<T: Read + Write>(
        session: &mut Session<T>,
        query: &Query,
    ) -> Result<Listing, Error> {
        let terms = super::super::search::parse(&query.search)?;
        super::list_messages(session, query, &terms, &AtomicBool::new(false))
    }

    #[test]
    fn search_terms_are_combined_as_imap_and_conditions() {
        let mut server = Script::new(LOGIN.to_owned());
        let mut session = authenticate(&mut server, "sample@example.test", "mock secret")
            .expect("fixture should log in");
        let query = Query {
            search: "from:alice subject:\"budget review\" is:unread".into(),
            unread: true,
            ..Query::default()
        };
        let terms = super::super::search::parse(&query.search).expect("query should parse");
        let criteria =
            search_criteria(&mut session, &query, &terms).expect("criteria should build");
        assert_eq!(
            criteria,
            r#"UNSEEN FROM "alice" SUBJECT "budget review" UNSEEN"#
        );
    }

    #[test]
    fn cancellation_stops_before_selecting_a_mailbox() {
        let mut server = Script::new(LOGIN.to_owned());
        let mut session = authenticate(&mut server, "sample@example.test", "mock secret")
            .expect("fixture should log in");
        let cancel = AtomicBool::new(true);
        let terms = super::super::search::parse("").expect("empty query should parse");
        assert!(matches!(
            super::list_messages(&mut session, &Query::default(), &terms, &cancel),
            Err(Error::Read)
        ));
        drop(session);
        assert!(!server.commands().contains("EXAMINE"));
    }

    struct Script {
        replies: Cursor<String>,
        commands: Vec<u8>,
    }

    #[test]
    fn a_new_arrival_does_not_discard_a_completed_historical_download() {
        let raw = "From: sender@example.test\r\nSubject: Receipt\r\nContent-Type: text/plain\r\n\r\nHistoric receipt";
        let header = "From: sender@example.test\r\nSubject: Receipt\r\n\r\n";
        let mut server = Script::new(format!(
            "{LOGIN}* 1 EXISTS\r\n* OK [UIDVALIDITY 59] Generation\r\n* OK [UIDNEXT 702] Next\r\na2 OK [READ-ONLY] Examine complete\r\n\
             * 1 FETCH (UID 701 FLAGS () RFC822.SIZE {0} BODY[HEADER]<0> {{{1}}}\r\n{header})\r\na3 OK Fetch complete\r\n\
             * 1 FETCH (UID 701 BODY[]<0> {{{0}}}\r\n{raw})\r\na4 OK Fetch complete\r\n\
             * 2 EXISTS\r\n* OK [UIDVALIDITY 59] Generation\r\n* OK [UIDNEXT 703] Next\r\na5 OK [READ-ONLY] Examine complete\r\n",
            raw.len(),
            header.len()
        ));
        let mut session = authenticate(&mut server, "reader@example.test", "mock secret")
            .expect("fixture logs in");
        let mut store =
            LocalStore::open(std::path::Path::new(":memory:")).expect("temporary archive");
        let budget = CommandBudget::new((Instant::now() + SESSION_TIMEOUT, LIST_READ_LIMIT));
        download_folder(
            &mut store,
            &mut session,
            Folder::Inbox,
            "INBOX",
            &AtomicBool::new(false),
            &budget,
            &mut |_| {},
        )
        .expect("the original snapshot finishes even with new arrivals");
        assert!(store.is_complete(Folder::Inbox).expect("completed archive"));
        let listing = store.list(&Query::default()).expect("cached listing");
        assert_eq!(listing.total, 1);
        assert_eq!(
            store
                .read(&listing.messages[0])
                .expect("cached content")
                .expect("downloaded")
                .body,
            "Historic receipt"
        );
    }

    impl Script {
        fn new(replies: String) -> Self {
            Self {
                replies: Cursor::new(replies),
                commands: Vec::new(),
            }
        }

        fn commands(&self) -> &str {
            std::str::from_utf8(&self.commands).expect("IMAP commands are UTF-8 in this fixture")
        }
    }

    impl Read for Script {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.replies.read(buf)
        }
    }

    impl Write for Script {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.commands.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn inbox_fetches_bounded_headers_and_decodes_metadata() {
        let header = concat!(
            "From: =?utf-8?Q?Zo=C3=AB?= <sample@example.test>\r\n",
            "Reply-To: Response <reply@example.test>\r\n",
            "To: Ann <ann@example.test>\r\n",
            "Message-ID: <original@example.test>\r\n",
            "Subject: =?windows-1252?Q?Caf=E9?=\r\n",
            "Date: Mon, 07 Dec 2026 20:40:15 +0600\r\n\r\n",
        );
        let mut server = Script::new(format!(
            "{EXAMINE}* 247 FETCH (UID 680 FLAGS (\\Seen) BODY[HEADER]<0> {{{0}}}\r\n{header})\r\n\
             * 248 FETCH (UID 701 FLAGS (\\Flagged) BODY[HEADER]<0> {{{0}}}\r\n{header})\r\n\
             a3 OK Fetch complete\r\n",
            header.len()
        ));
        let mut session = authenticate(&mut server, "sample@example.test", "mock secret")
            .expect("fixture should log in");
        let listing =
            list_messages(&mut session, &Query::default()).expect("fixture should fetch summaries");
        drop(session);

        assert_eq!(listing.total, 248);
        let summaries = listing.messages;
        assert_eq!(summaries.len(), 2);
        assert_eq!(summaries[0].uid, 701);
        assert_eq!(summaries[0].uid_validity, 59);
        assert_eq!(summaries[0].sender, "Zoë <sample@example.test>");
        assert_eq!(summaries[0].reply_to, "reply@example.test");
        assert_eq!(summaries[0].recipient, "Ann <ann@example.test>");
        assert_eq!(
            summaries[0].message_id.as_deref(),
            Some("original@example.test")
        );
        assert!(summaries[0].starred);
        assert_eq!(summaries[0].subject, "Café");
        assert_eq!(summaries[0].date, "2026-12-07T20:40:15+06:00");
        assert!(summaries[0].unread);
        assert!(!summaries[1].unread);
        assert!(server.commands().contains("EXAMINE \"INBOX\""));
        assert!(
            server
                .commands()
                .contains("FETCH 199:248 (UID FLAGS INTERNALDATE BODY.PEEK[HEADER]<0.16384>)")
        );
    }

    fn summary(uid_validity: u32) -> Summary {
        Summary {
            uid: 701,
            uid_validity,
            mailbox: INBOX.into(),
            unread: true,
            ..Summary::default()
        }
    }

    #[test]
    fn rejects_stale_message_identifiers_before_fetching() {
        let mut server = Script::new(EXAMINE.to_owned());
        let mut session = authenticate(&mut server, "sample@example.test", "mock secret")
            .expect("fixture should log in");
        assert_eq!(read_message(&mut session, &summary(58)), Err(Error::Read));
        drop(session);

        assert!(!server.commands().contains("FETCH"));
    }

    #[test]
    fn refuses_large_messages_before_fetching_the_body() {
        let mut server = Script::new(format!(
            "{EXAMINE}* 248 FETCH (UID 701 RFC822.SIZE {})\r\na3 OK Size complete\r\n",
            MESSAGE_LIMIT + 1,
        ));
        let mut session = authenticate(&mut server, "sample@example.test", "mock secret")
            .expect("fixture should log in");
        assert_eq!(
            read_message(&mut session, &summary(59)),
            Err(Error::TooLarge)
        );
        drop(session);

        assert!(!server.commands().contains("BODY"));
    }

    #[test]
    fn reads_by_uid_without_marking_seen_and_decodes_html_as_text() {
        let html = concat!(
            "Content-Type: text/html; charset=utf-8\r\n",
            "Content-Transfer-Encoding: quoted-printable\r\n\r\n",
            "<p>Caf=C3=A9 &amp; tea</p><img src=3D\"https://example.test/pixel\">\r\n",
        );
        let mut server = Script::new(format!(
            "{EXAMINE}* 248 FETCH (UID 701 RFC822.SIZE {0})\r\na3 OK Size complete\r\n\
             * 248 FETCH (UID 701 BODY[]<0> {{{0}}}\r\n{html})\r\na4 OK Body complete\r\n",
            html.len(),
        ));
        let mut session = authenticate(&mut server, "sample@example.test", "mock secret")
            .expect("fixture should log in");
        let body = read_message(&mut session, &summary(59)).expect("fixture should fetch body");
        drop(session);

        assert_eq!(body.body.trim(), "Café & tea");
        assert!(
            server
                .commands()
                .contains("UID FETCH 701 BODY.PEEK[]<0.25165825>")
        );
        assert!(!server.commands().contains("STORE"));
    }

    #[test]
    fn prefers_plain_text_to_html_alternative() {
        let message = concat!(
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/alternative; boundary=fixture\r\n\r\n",
            "--fixture\r\nContent-Type: text/plain\r\n\r\nPlain version\r\n",
            "--fixture\r\nContent-Type: text/html\r\n\r\n<b>HTML version</b>\r\n",
            "--fixture--\r\n",
        );
        assert_eq!(
            content::decode(message.as_bytes()),
            Ok(Content {
                body: "Plain version".into(),
                html: Some("<b>HTML version</b>".into()),
                ..Content::default()
            })
        );
    }

    #[test]
    fn searches_a_localized_folder_and_fetches_the_requested_page() {
        let returned = (1..=52)
            .map(|uid: u32| uid.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        let mut server = Script::new(format!(
            "{LOGIN}* LIST (\\Noselect \\Flagged) \"/\" \"Ignored\"\r\n\
             * LIST (\\Flagged) \"/\" \"[Gmail]/Suivis\"\r\na2 OK LIST complete\r\n\
             {SELECT}a3 OK [READ-ONLY] Examine complete\r\n\
             * SEARCH {returned}\r\na4 OK Search complete\r\n\
             * 2 FETCH (UID 2 FLAGS (\\Flagged) BODY[HEADER]<0> {{2}}\r\n\r\n)\r\n\
             a5 OK Fetch complete\r\n"
        ));
        let mut session = authenticate(&mut server, "sample@example.test", "mock secret")
            .expect("fixture should log in");
        let listing = list_messages(
            &mut session,
            &Query {
                folder: Folder::Starred,
                search: r#""\"hello\"\\there""#.into(),
                unread: true,
                page: 1,
            },
        )
        .expect("fixture should search and fetch one page");
        drop(session);

        assert_eq!(listing.total, 52);
        assert_eq!(listing.messages.len(), 1);
        assert_eq!(listing.messages[0].mailbox, "[Gmail]/Suivis");
        assert_eq!(listing.messages[0].folder, Folder::Starred);
        assert!(server.commands().contains("EXAMINE \"[Gmail]/Suivis\""));
        assert!(server.commands().contains(
            r#"UID SEARCH UNSEEN FLAGGED OR FROM "\"hello\"\\there" OR TO "\"hello\"\\there" OR SUBJECT "\"hello\"\\there" BODY "\"hello\"\\there""#
        ));
        assert!(server.commands().contains("UID FETCH 2,1 (UID FLAGS"));
    }

    #[test]
    fn uses_a_listed_conventional_mailbox_when_special_use_is_unavailable() {
        let mut server = Script::new(format!(
            "{LOGIN}* LIST () \".\" \"INBOX.Sent Items\"\r\na2 OK List complete\r\n\
             a3 BAD Unknown LIST option\r\n* 0 EXISTS\r\n\
             * OK [UIDVALIDITY 59] Mailbox generation\r\na4 OK [READ-ONLY] Examine complete\r\n"
        ));
        let mut session = authenticate(&mut server, "sample@example.test", "mock secret")
            .expect("fixture should log in");
        let listing = list_messages(
            &mut session,
            &Query {
                folder: Folder::Sent,
                ..Query::default()
            },
        )
        .expect("fixture should resolve the listed Sent folder");
        drop(session);

        assert_eq!(listing.total, 0);
        assert!(server.commands().contains("EXAMINE \"INBOX.Sent Items\""));
    }

    #[test]
    fn archives_from_the_gmail_inbox_by_removing_only_the_inbox_label() {
        let mut server = Script::new(format!(
            "{LOGIN}* CAPABILITY IMAP4rev1 X-GM-EXT-1\r\na2 OK Capability complete\r\n\
             {SELECT}a3 OK [READ-WRITE] Select complete\r\na4 OK Store complete\r\n"
        ));
        let mut session = authenticate(&mut server, "sample@example.test", "mock secret")
            .expect("fixture should log in");
        assert_eq!(
            update_message(&mut session, &summary(59), Action::Archive),
            Ok(())
        );
        drop(session);

        assert!(
            server
                .commands()
                .contains("UID STORE 701 -X-GM-LABELS (\\Inbox)")
        );
        assert!(!server.commands().contains("EXPUNGE"));
        assert!(!server.commands().contains("\\Deleted"));
    }

    #[test]
    fn utf8_search_uses_byte_counted_literals() {
        let mut server = Script::new(format!(
            "{EXAMINE}* CAPABILITY IMAP4rev1 LITERAL+\r\na3 OK Capability complete\r\n\
             * SEARCH\r\na4 OK Search complete\r\n"
        ));
        let mut session = authenticate(&mut server, "sample@example.test", "mock secret")
            .expect("fixture should log in");
        let listing = list_messages(
            &mut session,
            &Query {
                search: "Café".into(),
                ..Query::default()
            },
        )
        .expect("fixture should search using UTF-8");
        drop(session);

        assert_eq!(listing.total, 0);
        assert!(
            server
                .commands()
                .contains("UID SEARCH CHARSET UTF-8 OR FROM {5+}\r\nCafé OR TO {5+}\r\nCafé OR SUBJECT {5+}\r\nCafé BODY {5+}\r\nCafé\r\n")
        );
    }

    #[test]
    fn moves_explicitly_to_the_advertised_trash_mailbox() {
        let mut server = Script::new(format!(
            "{LOGIN}* LIST (\\Trash) \"/\" \"[Gmail]/Corbeille\"\r\na2 OK List complete\r\n\
             {SELECT}a3 OK [READ-WRITE] Select complete\r\na4 OK Move complete\r\n"
        ));
        let mut session = authenticate(&mut server, "sample@example.test", "mock secret")
            .expect("fixture should log in");
        assert_eq!(
            update_message(&mut session, &summary(59), Action::Trash),
            Ok(())
        );
        drop(session);

        assert!(
            server
                .commands()
                .contains("UID MOVE 701 \"[Gmail]/Corbeille\"")
        );
        assert!(!server.commands().contains("EXPUNGE"));
    }

    #[test]
    fn refuses_to_update_when_the_exact_mailbox_generation_changed() {
        let mut server = Script::new(format!(
            "{LOGIN}{SELECT}a2 OK [READ-WRITE] Select complete\r\n"
        ));
        let mut session = authenticate(&mut server, "sample@example.test", "mock secret")
            .expect("fixture should log in");
        let original = Summary {
            folder: Folder::Sent,
            mailbox: "[Gmail]/Messages envoy&AOk-s".into(),
            ..summary(58)
        };
        assert_eq!(
            update_message(&mut session, &original, Action::MarkRead(true)),
            Err(Error::Update)
        );
        drop(session);

        assert!(
            server
                .commands()
                .contains("SELECT \"[Gmail]/Messages envoy&AOk-s\"")
        );
        assert!(!server.commands().contains("STORE"));
    }
}
