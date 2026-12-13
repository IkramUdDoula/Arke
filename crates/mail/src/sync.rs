use std::sync::atomic::AtomicBool;

use crate::{Account, Error, Folder, LocalStore, incoming};

/// Progress through one folder's current synchronization pass.
#[derive(Clone, Debug)]
pub struct SyncProgress {
    /// Folder currently being synchronized.
    pub folder: Folder,
    /// Messages processed, including previously cached and oversized messages.
    pub downloaded: u32,
    /// Number of messages observed when the pass began.
    pub total: u32,
    /// Whether the scanned snapshot was committed.
    pub complete: bool,
}

impl LocalStore {
    /// Refresh local mail and resume downloading missing messages for this account.
    pub fn sync(
        &mut self,
        account: &Account,
        password: &str,
        cancel: &AtomicBool,
        progress: impl FnMut(SyncProgress),
    ) -> Result<(), Error> {
        crate::validate(account)?;
        crate::validate_password(password)?;
        let password = crate::server_password(&account.imap_host, "imap.gmail.com", password);
        incoming::download(self, account, &password, cancel, progress)
    }
}
