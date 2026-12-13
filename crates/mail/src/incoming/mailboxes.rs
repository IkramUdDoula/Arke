use std::io::{Read, Write};

use imap::Session;
use imap::types::Names;
use imap_proto::NameAttribute;

use crate::{Error, Folder};

pub(super) const INBOX: &str = "INBOX";

pub(super) fn resolve_folder<T: Read + Write>(
    session: &mut Session<T>,
    folder: Folder,
) -> Result<String, Error> {
    match folder {
        Folder::Inbox => Ok(INBOX.to_owned()),
        Folder::Starred => {
            let names = list_mailboxes(session, Role::Starred)?;
            Ok(special_name(&names, Role::Starred)
                .or_else(|| special_name(&names, Role::All))
                .or_else(|| conventional_name(&names, Role::Starred))
                .or_else(|| conventional_name(&names, Role::All))
                .unwrap_or(INBOX)
                .to_owned())
        }
        Folder::Sent => resolve_special(session, Role::Sent),
        Folder::All => resolve_special(session, Role::All),
        Folder::Trash => resolve_special(session, Role::Trash),
    }
}

#[derive(Clone, Copy)]
pub(super) enum Role {
    Starred,
    Sent,
    All,
    Trash,
    Archive,
}

pub(super) fn resolve_special<T: Read + Write>(
    session: &mut Session<T>,
    role: Role,
) -> Result<String, Error> {
    let names = list_mailboxes(session, role)?;
    special_name(&names, role)
        .or_else(|| conventional_name(&names, role))
        .map(str::to_owned)
        .ok_or(Error::FolderUnavailable)
}

fn list_mailboxes<T: Read + Write>(session: &mut Session<T>, role: Role) -> Result<Names, Error> {
    // Gmail returns special-use flags on plain LIST. Other providers can require RETURN.
    let names = session
        .list(None, Some("\"*\""))
        .map_err(|_list_error| Error::Read)?;
    if special_name(&names, role).is_some() {
        return Ok(names);
    }
    match session.list(None, Some("\"*\" RETURN (SPECIAL-USE)")) {
        Ok(with_roles) if special_name(&with_roles, role).is_some() => Ok(with_roles),
        Ok(_) | Err(imap::Error::Bad(_) | imap::Error::No(_)) => Ok(names),
        Err(_list_error) => Err(Error::Read),
    }
}

fn special_name(names: &Names, role: Role) -> Option<&str> {
    let flag = match role {
        Role::Starred => NameAttribute::Flagged,
        Role::Sent => NameAttribute::Sent,
        Role::All => NameAttribute::All,
        Role::Trash => NameAttribute::Trash,
        Role::Archive => NameAttribute::Archive,
    };
    names
        .iter()
        .filter(|name| selectable(name))
        .find(|name| name.attributes().contains(&flag))
        .map(imap::types::Name::name)
}

fn conventional_name(names: &Names, role: Role) -> Option<&str> {
    let choices: &[&str] = match role {
        Role::Starred => &["Starred"],
        Role::Sent => &["Sent", "Sent Items", "Sent Mail"],
        Role::All => &["All Mail"],
        Role::Trash => &["Trash", "Deleted Items", "Bin"],
        Role::Archive => &["Archive", "Archives"],
    };
    names
        .iter()
        .filter(|name| selectable(name) && !name.name().eq_ignore_ascii_case(INBOX))
        .find(|name| {
            let path = name.name();
            let short_name = name
                .delimiter()
                .and_then(|delimiter| path.split_once(delimiter))
                .filter(|(namespace, _)| {
                    [INBOX, "[Gmail]", "[GoogleMail]", "[Google Mail]"]
                        .iter()
                        .any(|known| namespace.eq_ignore_ascii_case(known))
                })
                .map_or(path, |(_, short_name)| short_name);
            choices
                .iter()
                .any(|choice| short_name.eq_ignore_ascii_case(choice))
        })
        .map(imap::types::Name::name)
}

fn selectable(name: &imap::types::Name<'_>) -> bool {
    safe_mailbox(name.name())
        && !name.attributes().contains(&NameAttribute::NoSelect)
        && !name.attributes().iter().any(|flag| {
            matches!(
                flag,
                NameAttribute::Extension(value) if value.eq_ignore_ascii_case("\\NonExistent")
            )
        })
}

pub(super) fn safe_mailbox(name: &str) -> bool {
    !name.is_empty() && name.len() <= 4096 && !name.chars().any(char::is_control)
}
