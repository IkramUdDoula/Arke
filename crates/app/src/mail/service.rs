//! The UI keeps only account settings. Mail I/O and keyring access run together on workers.

use arke_mail::{Account, Action, Content, Draft, Error as MailError, Listing, Query, Summary};
use gpui::App;
use rust_i18n::t;
use sha2::{Digest, Sha256};

use crate::platform::sys::SystemSecrets;
use crate::settings::SettingsStore;

#[derive(Debug)]
pub(super) enum Error {
    Mail(MailError),
    MissingPassword,
    Keyring,
}

impl From<MailError> for Error {
    fn from(value: MailError) -> Self {
        Self::Mail(value)
    }
}

impl Error {
    pub(super) fn message(&self) -> String {
        match self {
            Self::MissingPassword => t!("apps.password_missing"),
            Self::Keyring => t!("apps.keyring_failed"),
            Self::Mail(MailError::InvalidAccount) => t!("apps.invalid_account"),
            Self::Mail(MailError::InvalidRecipient) => t!("apps.invalid_recipient"),
            Self::Mail(MailError::Connect) => t!("apps.connect_failed"),
            Self::Mail(MailError::Authentication) => t!("apps.auth_failed"),
            Self::Mail(MailError::Read) => t!("apps.read_failed"),
            Self::Mail(MailError::TooLarge) => t!("apps.too_large"),
            Self::Mail(MailError::Send) => t!("apps.send_failed"),
            Self::Mail(MailError::Update) => t!("mailbox.update_error"),
            Self::Mail(MailError::FolderUnavailable) => t!("mailbox.folder_error"),
            Self::Mail(MailError::Attachment) => t!("mailbox.attachment_error"),
            Self::Mail(MailError::Local) => t!("mail_sync.storage_error"),
        }
        .into_owned()
    }
}

pub(super) fn accounts(cx: &App) -> Vec<Account> {
    SettingsStore::try_global(cx)
        .map(|store| {
            store
                .read(cx)
                .settings
                .mail_accounts
                .iter()
                .filter(|account| super::forms::supported_account(account))
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn save_account(account: Account, cx: &mut App) {
    let previous = accounts(cx)
        .into_iter()
        .find(|a| a.email.eq_ignore_ascii_case(&account.email));
    if let Some(old) = previous
        && key(&old) != key(&account)
    {
        crate::explorer::spawn_thread("mail-forget", move || {
            let _ = forget_password(&old);
        });
    }
    SettingsStore::global(cx).update(cx, |store, cx| {
        store.update(
            |s| {
                s.mail_accounts
                    .retain(|a| !a.email.eq_ignore_ascii_case(&account.email));
                s.mail_accounts.insert(0, account);
            },
            cx,
        )
    });
}

pub(super) fn forget_account(account: &Account, cx: &mut App) {
    SettingsStore::global(cx).update(cx, |store, cx| {
        store.update(
            |s| {
                s.mail_accounts.retain(|a| a != account);
            },
            cx,
        )
    });
}

/// Bind a saved password to both typed endpoints, including TLS mode. Editing settings.json
/// must never allow an existing credential to be sent to a different server.
pub(super) fn key(account: &Account) -> String {
    let mut hash = Sha256::new();
    for value in [&account.email, &account.imap_host, &account.smtp_host] {
        hash.update((value.len() as u64).to_le_bytes());
        hash.update(value.as_bytes());
    }
    hash.update(account.imap_port.to_le_bytes());
    hash.update(account.smtp_port.to_le_bytes());
    hash.update([u8::from(account.starttls)]);
    arke_core::format::hex(&hash.finalize())
}

fn password(account: &Account) -> Result<String, Error> {
    SystemSecrets
        .mail_password(&key(account), &account.email)
        .ok_or(Error::MissingPassword)
}

pub(super) fn forget_password(account: &Account) -> Result<(), Error> {
    clear_archive(account)?;
    SystemSecrets
        .forget_mail_password(&key(account), &account.email)
        .then_some(())
        .ok_or(Error::Keyring)
}

pub(super) fn connect(account: &Account, password: &str) -> Result<Listing, Error> {
    if !super::forms::supported_account(account) {
        return Err(Error::Mail(MailError::InvalidAccount));
    }
    let messages = arke_mail::list(account, password, &Query::default())?;
    if !SystemSecrets.save_mail_password(&key(account), &account.email, password) {
        return Err(Error::Keyring);
    }
    Ok(messages)
}

pub(super) fn list(
    account: &Account,
    query: &Query,
    cancel: &std::sync::atomic::AtomicBool,
    force_remote: bool,
) -> Result<Listing, Error> {
    let query = effective_query(query);
    let local = archive(account).ok();
    if !force_remote
        && let Some(store) = &local
        && store.is_complete(query.folder).unwrap_or(false)
    {
        return Ok(store.list(&query)?);
    }
    let listing = arke_mail::list_cancellable(account, &password(account)?, &query, cancel);
    match listing {
        Ok(listing) => {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(MailError::Read.into());
            }
            if let Some(store) = local {
                let _ = store.upsert_listing(&query, &listing);
            }
            Ok(listing)
        }
        Err(error) => {
            if let Some(store) = local
                && store.is_complete(query.folder).unwrap_or(false)
            {
                return Ok(store.list(&query)?);
            }
            Err(error.into())
        }
    }
}

pub(super) fn apply(account: &Account, summary: &Summary, action: Action) -> Result<(), Error> {
    arke_mail::apply(account, &password(account)?, summary, action)?;
    if let Ok(store) = archive(account) {
        let _ = store.invalidate_message(summary);
    }
    Ok(())
}

pub(super) fn read(account: &Account, summary: &Summary) -> Result<Content, Error> {
    if let Ok(store) = archive(account)
        && let Some(content) = store.read(summary)?
    {
        return Ok(content);
    }
    Ok(arke_mail::read(account, &password(account)?, summary)?)
}

/// Inbox search follows Gmail's scope, including archived and sent messages.
pub(super) fn effective_query(query: &Query) -> Query {
    let mut query = query.clone();
    if query.folder == arke_mail::Folder::Inbox && !query.search.trim().is_empty() {
        query.folder = arke_mail::Folder::All;
    }
    query
}

pub(super) fn archive(account: &Account) -> Result<arke_mail::LocalStore, Error> {
    let root = arke_platform::paths::local_dir().ok_or(Error::Mail(MailError::Local))?;
    Ok(arke_mail::LocalStore::open(
        &root.join("mail").join(key(account)).join("mail.sqlite"),
    )?)
}

pub(super) fn synchronize(
    account: &Account,
    cancel: &std::sync::atomic::AtomicBool,
    progress: impl FnMut(arke_mail::SyncProgress),
) -> Result<(), Error> {
    let password = password(account)?;
    archive(account)?.sync(account, &password, cancel, progress)?;
    Ok(())
}

pub(super) fn clear_archive(account: &Account) -> Result<(), Error> {
    archive(account)?.clear()?;
    Ok(())
}

pub(super) fn send(account: &Account, draft: &Draft) -> Result<(), Error> {
    Ok(arke_mail::send(account, &password(account)?, draft)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{Settings, export_json, parse_export};

    #[test]
    fn searching_inbox_includes_archived_history_and_other_folders_keep_their_scope() {
        let search = Query {
            search: "old receipt".into(),
            ..Query::default()
        };
        assert_eq!(effective_query(&search).folder, arke_mail::Folder::All);
        assert_eq!(
            effective_query(&Query::default()).folder,
            arke_mail::Folder::Inbox
        );
        for folder in [
            arke_mail::Folder::Sent,
            arke_mail::Folder::Starred,
            arke_mail::Folder::Trash,
        ] {
            assert_eq!(
                effective_query(&Query {
                    folder,
                    ..search.clone()
                })
                .folder,
                folder
            );
        }
    }

    fn account() -> Account {
        Account {
            email: "reader@example.test".into(),
            imap_host: "imap.example.test".into(),
            imap_port: 993,
            smtp_host: "smtp.example.test".into(),
            smtp_port: 465,
            starttls: false,
        }
    }

    #[test]
    fn saved_password_is_bound_to_both_servers_and_the_login() {
        let a = account();
        let original = key(&a);
        for other in [
            Account {
                email: "other@example.test".into(),
                ..a.clone()
            },
            Account {
                smtp_host: "other.example.test".into(),
                ..a.clone()
            },
            Account {
                smtp_port: 587,
                ..a.clone()
            },
            Account {
                imap_host: "other.example.test".into(),
                ..a.clone()
            },
            Account {
                imap_port: 123,
                ..a.clone()
            },
            Account {
                starttls: true,
                ..a
            },
        ] {
            assert_ne!(key(&other), original);
        }
    }

    #[test]
    fn accounts_and_launchers_are_local_and_survive_a_settings_import() {
        let saved = Settings {
            mail_accounts: vec![account()],
            sidebar_apps: vec![r"C:\Tools\Example.exe".into()],
            ..Settings::default()
        };
        let json = serde_json::to_string(&saved).unwrap();
        assert!(!json.contains("password"));
        let restored: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.mail_accounts, saved.mail_accounts);
        assert_eq!(restored.sidebar_apps, saved.sidebar_apps);
        let exported = export_json(&saved).unwrap();
        let backup = parse_export(&exported).unwrap();
        assert!(backup.mail_accounts.is_empty() && backup.sidebar_apps.is_empty());
        let merged = saved.imported(backup);
        assert_eq!(merged.mail_accounts, saved.mail_accounts);
        assert_eq!(merged.sidebar_apps, saved.sidebar_apps);
    }
}
