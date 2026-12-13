# Apps in the sidebar

Click **Email** to open the native mail client in its own Arke tab. Click it again to return to the same tab. To pin another program, click **+** beside **Apps** and select a Windows executable or shortcut. For example, choose a Slack shortcut from your desktop. Adding an app saves its location and clicking it launches the installed program. Right-click the row and choose **Remove from Apps** to unpin it. This leaves the program installed.

Click the Apps heading to collapse the section. Use the heading’s context menu or the layout editor to move or hide it.

## Connect a mailbox

Arke supports Gmail and Google Workspace mailboxes hosted by Gmail. Enter your full address and a 16-character [Google app password](https://support.google.com/accounts/answer/185833?hl=en). Spaces between groups are optional. Google requires two-step verification for app passwords. Some managed accounts disable them. Custom mail servers are not supported.

**Connect** verifies the incoming connection and loads the first page of messages. The outgoing connection is used when you send. Choose the account icon beside **Compose** to add, switch, update or remove accounts. Removing an account disconnects it from Arke, removes its stored password, and deletes its downloaded local mail. Messages stay on the server.

## Find and organize messages

Switch between Gmail’s **Inbox**, **Starred**, **Sent**, **All mail** and **Trash**.

Arke periodically downloads full raw messages into a local SQLite archive, separately for each account, while Arke is open, even when the Email tab is closed. It checks for new mail about five minutes after the previous sync finishes, resumes interrupted downloads, and downloads the full message history rather than only the 50 messages currently shown. Use **Sync now** to request a sync. The archive is stored in your Windows profile with its normal user permissions; Arke does not encrypt downloaded mail.

Press **Ctrl+F** to search, then press **Enter**. Inbox searches include **All mail**, covering archived and sent messages. Search in another folder to limit results to that folder. Once a folder has finished downloading, Arke searches its local archive, including message bodies. Until then, it searches Gmail directly. The first download can take time for large mailboxes. A full search requires a connection until that download completes. Use the arrows beside **Refresh** to page through 50 results at a time.

Search supports quoted phrases and `from:`, `to:`, `subject:` and `body:` fields, plus `is:unread`, `is:read`, `is:starred` and `is:unstarred`. Unqualified words match the sender, recipients, subject or body. As you type, recently loaded headers can provide a quick preview while the full search runs. When a list has no rows yet, skeleton rows indicate loading. During refresh, existing rows stay visible with a slim progress indicator in the toolbar.

Open a message to read it beside the list in a wide window or in a full-width reader in a smaller window. **Esc** returns to the list. Opening an unread message marks it read on the server after its content loads. In an Unread filter or search, it leaves the list while staying open in the reader. If updating the read status fails, the message stays unread and the reader shows an error alongside its content. Use the star or the controls that appear on hover, or the reader toolbar, to update it on the server. Archiving removes the Inbox label on Gmail. Trash moves mail into the server’s trash folder. Open Trash and choose **Move to Inbox** to restore it before the provider purges it.

Messages open in a formatted HTML view when available, including tables, styles and inline images embedded in the message. Remote images are blocked by default; use the load images button to request them. A plain-text switch and plain-text fallback are available. Arke downloads messages up to 24 MiB including attachments; larger messages have searchable metadata, but their bodies are not downloaded. The reader displays up to 1 MiB of message content, with inline images capped at 12 MiB. The download button beside an attachment asks for a new file location. Existing files are never replaced.

## Write and reply

**Compose**, **Reply** and **Forward** open the plain-text editor. Separate recipients with commas, reveal **Cc** and **Bcc** when needed, and attach up to 20 files totaling 16 MiB. A reply uses the sender’s Reply-To address when available and includes the original message ID for threading. A forward quotes the message text. To include an original attachment, save it and attach it to the forward. Sent mail appears when the provider files it automatically. Arke does not upload a second copy.

Account settings and launcher paths stay on this computer and are excluded from exported settings. On Windows, passwords go to Credential Manager under an `Arke:mail:` entry tied to the account and server settings. **Back** keeps one draft per account in memory. Select **Resume draft** to continue it. Closing the Email tab discards unfinished drafts.

## Adding a native tool

Register a variant, label, icon and GPUI view factory in [apps.rs](../crates/app/src/apps.rs). The [workspace host](../crates/app/src/workspace/apps.rs) handles tab ownership, activation, focus and cleanup. A new tool supplies its own view state and background services. The email transport lives in [arke-mail](../crates/mail/src/lib.rs) and has no dependency on GPUI. External launcher entries need no new Rust code.
