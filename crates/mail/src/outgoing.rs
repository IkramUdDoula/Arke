use std::fs::{self, File};
use std::io::Read as _;
use std::path::Path;
use std::time::Duration;

use lettre::Message;
use lettre::message::header::{Bcc, Cc, ContentType, To};
use lettre::message::{Attachment, Mailbox, Mailboxes, MultiPart, SinglePart};
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{SmtpConnection, TlsParameters};
use lettre::transport::smtp::extension::ClientId;

use super::{Account, Draft, Error, MAX_ATTACHMENTS, login_address};

const SMTP_TIMEOUT: Duration = Duration::from_secs(15);
const BODY_LIMIT: usize = 1024 * 1024;
const SUBJECT_LIMIT: usize = 1024;
const RECIPIENT_LIMIT: usize = 50;
const RECIPIENT_INPUT_LIMIT: usize = RECIPIENT_LIMIT * 256;
// Leave space under common SMTP size limits for the body and base64 expansion.
const ATTACHMENT_BYTES: u64 = 16 * 1024 * 1024;

pub(super) fn send(account: &Account, password: &str, draft: &Draft) -> Result<(), Error> {
    let message = build_message(account, draft)?;
    let mut connection = connect(account)?;
    let credentials = Credentials::new(account.email.clone(), password.to_owned());
    let auth = connection
        .auth(&[Mechanism::Plain, Mechanism::Login], &credentials)
        .map_err(|_auth_error| Error::Authentication)?;
    if !auth.has_code(235) {
        return Err(Error::Authentication);
    }
    let submission = connection
        .send(message.envelope(), &message.formatted())
        .map_err(|_send_error| Error::Send)?;
    if !submission.has_code(250) {
        return Err(Error::Send);
    }
    // The server has accepted the message, so a failed QUIT must not invite a retry.
    let _ = connection.quit();
    Ok(())
}

fn connect(account: &Account) -> Result<SmtpConnection, Error> {
    let tls = TlsParameters::new(account.smtp_host.clone()).map_err(|_tls_error| Error::Connect)?;
    let hello = ClientId::default();
    let mut connection = SmtpConnection::connect(
        (account.smtp_host.as_str(), account.smtp_port),
        Some(SMTP_TIMEOUT),
        &hello,
        (!account.starttls).then_some(&tls),
        None,
    )
    .map_err(|_connection_error| Error::Connect)?;
    if account.starttls {
        if !connection.can_starttls() {
            return Err(Error::Connect);
        }
        connection
            .starttls(&tls, &hello)
            .map_err(|_tls_error| Error::Connect)?;
    }
    if !connection.is_encrypted() {
        return Err(Error::Connect);
    }
    Ok(connection)
}

fn build_message(account: &Account, draft: &Draft) -> Result<Message, Error> {
    if draft.subject.len() > SUBJECT_LIMIT
        || draft.body.len() > BODY_LIMIT
        || draft.attachments.len() > MAX_ATTACHMENTS
    {
        return Err(Error::TooLarge);
    }
    if draft.subject.chars().any(char::is_control) {
        return Err(Error::Send);
    }
    let to = addresses(&draft.to)?;
    let cc = addresses(&draft.cc)?;
    let bcc = addresses(&draft.bcc)?;
    let total = to.len() + cc.len() + bcc.len();
    if total == 0 {
        return Err(Error::InvalidRecipient);
    }
    if total > RECIPIENT_LIMIT {
        return Err(Error::TooLarge);
    }

    let mut message = Message::builder()
        .from(Mailbox::new(None, login_address(&account.email)?))
        .subject(draft.subject.as_str())
        .message_id(None);
    if !to.is_empty() {
        message = message.header(To::from(Mailboxes::from(to)));
    }
    if !cc.is_empty() {
        message = message.header(Cc::from(Mailboxes::from(cc)));
    }
    // Lettre derives the SMTP envelope before dropping Bcc from the transmitted headers.
    if !bcc.is_empty() {
        message = message.header(Bcc::from(Mailboxes::from(bcc)));
    }
    if let Some(id) = draft.in_reply_to.as_deref().and_then(reply_id) {
        message = message.references(id.clone()).in_reply_to(id);
    }

    let body = SinglePart::plain(draft.body.clone());
    if draft.attachments.is_empty() {
        return message.singlepart(body).map_err(|_| Error::Send);
    }
    let content_type = ContentType::parse("application/octet-stream").map_err(|_| Error::Send)?;
    let mut parts = MultiPart::mixed().singlepart(body);
    let mut remaining = ATTACHMENT_BYTES;
    for path in &draft.attachments {
        let part = file_part(path, &content_type, &mut remaining)?;
        parts = parts.singlepart(part);
    }
    message.multipart(parts).map_err(|_| Error::Send)
}

fn addresses(input: &str) -> Result<Vec<Mailbox>, Error> {
    if input.len() > RECIPIENT_INPUT_LIMIT {
        return Err(Error::TooLarge);
    }
    if input.chars().any(char::is_control) {
        return Err(Error::InvalidRecipient);
    }
    if input.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mailboxes: Mailboxes = input.parse().map_err(|_| Error::InvalidRecipient)?;
    Ok(mailboxes.into_iter().collect())
}

// The incoming parser may have removed the angle brackets. Only serialize one plain ID and
// silently omit an unusable threading hint from received mail.
fn reply_id(input: &str) -> Option<String> {
    let input = input.trim();
    let id = input
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(input);
    if id.len() > 254
        || id
            .bytes()
            .any(|byte| !byte.is_ascii_graphic() || matches!(byte, b'<' | b'>'))
    {
        return None;
    }
    login_address(id).ok()?;
    Some(format!("<{id}>"))
}

fn file_part(
    path: &Path,
    content_type: &ContentType,
    remaining: &mut u64,
) -> Result<SinglePart, Error> {
    let name = path.file_name().ok_or(Error::Attachment)?.to_string_lossy();
    if name.is_empty() || name.chars().any(char::is_control) {
        return Err(Error::Attachment);
    }
    let selected = fs::symlink_metadata(path).map_err(|_| Error::Attachment)?;
    if !selected.is_file() {
        return Err(Error::Attachment);
    }
    // Check the opened file as well. The per-file reader still has a byte limit if it grows.
    let file = File::open(path).map_err(|_| Error::Attachment)?;
    let metadata = file.metadata().map_err(|_| Error::Attachment)?;
    if !metadata.is_file() {
        return Err(Error::Attachment);
    }
    if metadata.len() > *remaining {
        return Err(Error::TooLarge);
    }
    let mut bytes = Vec::new();
    let actual = file
        .take(*remaining + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Error::Attachment)? as u64;
    *remaining = remaining.checked_sub(actual).ok_or(Error::TooLarge)?;
    Ok(Attachment::new(name.into_owned()).body(bytes, content_type.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[expect(
        clippy::expect_used,
        reason = "The fixture represents a valid mail submission"
    )]
    fn encodes_a_plain_text_message_to_multiple_recipients() {
        let account = crate::tests::account();
        let draft = Draft {
            to: "\"Sample, Ann\" <ann@example.test>, bob@example.test".into(),
            cc: "copy@example.test".into(),
            bcc: "hidden@example.test".into(),
            subject: "Résumé".into(),
            body: "Café".into(),
            in_reply_to: Some("original@example.test".into()),
            ..Draft::default()
        };
        let message = build_message(&account, &draft).expect("fixture should make a valid message");
        assert_eq!(message.envelope().to().len(), 4);
        let wire = message.formatted();
        let parsed = mail_parser::MessageParser::new()
            .parse(&wire)
            .expect("wire message should parse");
        assert!(parsed.cc().is_some());
        assert!(parsed.bcc().is_none());
        assert!(parsed.in_reply_to().is_some());
        assert!(!String::from_utf8_lossy(&wire).contains("hidden@example.test"));
        assert_eq!(parsed.subject(), Some("Résumé"));
        assert_eq!(
            parsed.body_text(0).as_deref().map(str::trim_end),
            Some("Café")
        );
    }

    #[test]
    #[expect(
        clippy::expect_used,
        reason = "The test needs a private temporary attachment fixture"
    )]
    fn attaches_a_file_by_basename_and_rejects_directories() {
        let dir = tempfile::tempdir().expect("create attachment fixture directory");
        let path = dir.path().join("agenda.txt");
        std::fs::write(&path, b"agenda").expect("write attachment fixture");
        let mut draft = Draft {
            bcc: "reader@example.test".into(),
            attachments: vec![path],
            body: "See attached".into(),
            ..Draft::default()
        };
        let account = crate::tests::account();
        let result = build_message(&account, &draft).expect("fixture should make a MIME message");
        assert_eq!(result.envelope().to().len(), 1);
        let wire = result.formatted();
        let wire = String::from_utf8_lossy(&wire);
        assert!(wire.contains("multipart/mixed"));
        assert!(wire.contains("agenda.txt"));
        assert!(!wire.contains(dir.path().to_string_lossy().as_ref()));
        assert!(!wire.contains("reader@example.test"));

        draft.attachments = vec![dir.path().to_owned()];
        assert_eq!(
            build_message(&account, &draft).err(),
            Some(Error::Attachment)
        );
    }

    #[test]
    fn rejects_line_breaks_in_user_supplied_headers() {
        let account = crate::tests::account();
        let mut draft = Draft {
            to: "ann@example.test\r\nBcc: other@example.test".into(),
            ..Draft::default()
        };
        assert_eq!(
            build_message(&account, &draft).err(),
            Some(Error::InvalidRecipient)
        );

        draft.to = "ann@example.test".into();
        draft.subject = "Hello\r\nBcc: other@example.test".into();
        assert_eq!(build_message(&account, &draft).err(), Some(Error::Send));
    }

    #[test]
    fn applies_one_limit_across_all_three_recipient_fields() {
        let addresses = (0..=RECIPIENT_LIMIT)
            .map(|n| format!("reader{n}@example.test"))
            .collect::<Vec<_>>();
        let draft = Draft {
            to: addresses[..20].join(", "),
            cc: addresses[20..40].join(", "),
            bcc: addresses[40..].join(", "),
            ..Draft::default()
        };
        assert_eq!(
            build_message(&crate::tests::account(), &draft).err(),
            Some(Error::TooLarge)
        );
    }

    #[test]
    fn validates_reply_ids_before_building_headers() {
        assert_eq!(
            reply_id("id.123@example.test").as_deref(),
            Some("<id.123@example.test>")
        );
        assert_eq!(
            reply_id("<id.123@example.test>").as_deref(),
            Some("<id.123@example.test>")
        );
        assert_eq!(
            reply_id("<id@example.test>\r\nBcc: victim@example.test"),
            None
        );
    }
}
