use crate::i18n::{tr, tr_format};

use std::io;
use std::sync::Arc;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::oneshot;
use uuid::Uuid;

use super::operations::{ATTRS, EXTENDED, LSTAT, OPEN, REMOVE, rename_target};
use super::upload::OPEN_UPLOAD;
use super::{
    ATTR_PERMISSIONS, CLOSE, HANDLE, Kind, Metadata, NO_SUCH_FILE, RevealReason, STATUS, Sftp,
    invalid, join, parent, path_label, valid_entry_name,
};

pub(super) const POSIX_RENAME: &[u8] = b"posix-rename@openssh.com";
const ATTR_UID_GID: u32 = 2;
const OPEN_WRITE: u32 = 2;
const SETSTAT: u8 = 9;
pub(crate) const MAX_EDIT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileVersion {
    modified: Option<u32>,
    mode: u32,
    ownership: Option<(u32, u32)>,
    has_extended_attributes: bool,
}

impl FileVersion {
    fn from_metadata(metadata: &Metadata) -> io::Result<Self> {
        let mode = metadata
            .mode
            .filter(|&mode| Kind::from_mode(Some(mode)) == Kind::File)
            .ok_or_else(|| invalid(tr("Only regular remote files can be opened in the editor")))?;
        Ok(Self {
            modified: metadata.modified,
            mode,
            ownership: metadata.ownership,
            has_extended_attributes: metadata.has_extended_attributes,
        })
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct RemoteFile {
    pub bytes: Arc<[u8]>,
    version: FileVersion,
}

impl std::fmt::Debug for RemoteFile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RemoteFile")
            .field("size", &self.bytes.len())
            .field("version", &self.version)
            .finish()
    }
}

pub(crate) enum RemoteFileOperation {
    Read,
    Save {
        original: RemoteFile,
        bytes: Arc<[u8]>,
        backup: bool,
    },
}

#[derive(Debug, Clone)]
pub(crate) enum RemoteFileResult {
    Opened(RemoteFile),
    Saved { backup: Option<Vec<u8>> },
    SaveUnconfirmed { backup: Option<Vec<u8>> },
}

pub(crate) fn validate_editor_text(bytes: &[u8]) -> Result<&str, &'static str> {
    let text =
        std::str::from_utf8(bytes).map_err(|_| tr("The editor supports UTF-8 text only."))?;
    if bytes.iter().any(|&byte| {
        byte.is_ascii_control() && !matches!(byte, b'\n' | b'\r' | b'\t' | 0x0c | 0x1b)
    }) {
        return Err(tr("The text contains unsupported control characters."));
    }
    Ok(text)
}

pub(crate) async fn edit_remote_file(
    reader: impl AsyncRead + Unpin,
    writer: impl AsyncWrite + Unpin,
    path: &[u8],
    operation: &RemoteFileOperation,
    cancelled: Option<oneshot::Receiver<()>>,
) -> io::Result<RemoteFileResult> {
    let directory = parent(path).ok_or_else(|| invalid(tr("Invalid remote file path")))?;
    let name = path.rsplit(|&byte| byte == b'/').next().unwrap_or_default();
    if !path.starts_with(b"/") || path.contains(&0) || !valid_entry_name(name) {
        return Err(invalid(tr("Invalid remote file path")));
    }
    let mut sftp = Sftp::connect(reader, writer).await?;
    match operation {
        RemoteFileOperation::Read => sftp
            .read_for_editor(path)
            .await
            .map(RemoteFileResult::Opened),
        RemoteFileOperation::Save {
            original,
            bytes,
            backup,
        } => {
            let cancelled = cancelled
                .ok_or_else(|| invalid(tr("Missing editor save cancellation receiver")))?;
            sftp.save_from_editor(directory, path, original, bytes, *backup, cancelled)
                .await
        }
    }
}

fn size_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::FileTooLarge,
        tr("The editor supports files up to 2 MiB. Use Download for larger files."),
    )
}

pub(super) enum LinkFile {
    Text(RemoteFile),
    Reveal(RevealReason),
}

fn non_text_extension(path: &[u8]) -> bool {
    let name = path.rsplit(|&b| b == b'/').next().unwrap_or_default();
    let Some(dot) = name.iter().rposition(|&b| b == b'.') else {
        return false;
    };
    let extension = &name[dot + 1..];
    [
        "zip", "jar", "war", "ear", "apk", "tar", "gz", "tgz", "bz2", "xz", "zst", "7z", "rar",
        "pdf", "png", "jpg", "jpeg", "gif", "bmp", "webp", "ico", "tif", "tiff", "avif", "heic",
        "svg", "svgz", "class", "exe", "dll", "so", "bin", "doc", "docx", "xls", "xlsx", "ppt",
        "pptx",
    ]
    .iter()
    .any(|ext| extension.eq_ignore_ascii_case(ext.as_bytes()))
}

fn conflict() -> io::Error {
    io::Error::other(tr(
        "Save conflict. The remote file changed or could not be verified. Your edits were kept.",
    ))
}

fn check_save_cancelled(cancelled: &mut oneshot::Receiver<()>) -> io::Result<()> {
    if matches!(
        cancelled.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            tr("Remote file save canceled"),
        ))
    }
}

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin> Sftp<R, W> {
    pub(super) async fn read_link_file(
        &mut self,
        path: &[u8],
        metadata: &Metadata,
    ) -> io::Result<LinkFile> {
        if metadata
            .size
            .is_some_and(|size| size > MAX_EDIT_BYTES as u64)
        {
            return Ok(LinkFile::Reveal(RevealReason::TooLarge));
        }
        if non_text_extension(path) {
            return Ok(LinkFile::Reveal(RevealReason::NonText));
        }
        // Keep the verified bytes and version for the editor. Unknown-size files
        // are still subject to the streaming limit when the server omits SIZE.
        let file = match self.read_editor_contents(path, metadata).await {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::FileTooLarge => {
                return Ok(LinkFile::Reveal(RevealReason::TooLarge));
            }
            Err(error) => return Err(error),
        };
        if file.bytes.starts_with(b"%PDF-") || validate_editor_text(&file.bytes).is_err() {
            return Ok(LinkFile::Reveal(RevealReason::NonText));
        }
        Ok(LinkFile::Text(file))
    }

    async fn read_for_editor(&mut self, path: &[u8]) -> io::Result<RemoteFile> {
        let metadata = self.metadata(path, false).await?;
        self.read_editor_contents(path, &metadata).await
    }

    async fn read_editor_contents(
        &mut self,
        path: &[u8],
        metadata: &Metadata,
    ) -> io::Result<RemoteFile> {
        let version = FileVersion::from_metadata(metadata)?;
        if metadata
            .size
            .is_some_and(|size| size > MAX_EDIT_BYTES as u64)
        {
            return Err(size_error());
        }
        let bytes = self
            .read_file_bytes(path, metadata.size, MAX_EDIT_BYTES)
            .await?;
        let current = self.metadata(path, false).await?;
        if FileVersion::from_metadata(&current)? != version
            || metadata.size.is_some_and(|size| size != bytes.len() as u64)
            || current.size.is_some_and(|size| size != bytes.len() as u64)
        {
            return Err(invalid(tr(
                "The remote file changed while it was being read",
            )));
        }
        Ok(RemoteFile {
            bytes: bytes.into(),
            version,
        })
    }

    async fn close_editor_handle(&mut self, handle: &[u8]) -> io::Result<()> {
        if self.is_synchronized() {
            self.request(CLOSE, handle).await?.check_status()?;
        }
        Ok(())
    }

    async fn save_from_editor(
        &mut self,
        directory: &[u8],
        path: &[u8],
        original: &RemoteFile,
        bytes: &[u8],
        backup: bool,
        mut cancelled: oneshot::Receiver<()>,
    ) -> io::Result<RemoteFileResult> {
        check_save_cancelled(&mut cancelled)?;
        if bytes.len() > MAX_EDIT_BYTES {
            return Err(size_error());
        }
        validate_editor_text(bytes).map_err(invalid)?;
        if !self.posix_rename {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                tr(
                    "This SFTP server does not advertise atomic file replacement. Your edits were kept.",
                ),
            ));
        }
        if original.version.has_extended_attributes {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                tr(
                    "The remote file has extended attributes that SFTP cannot safely preserve. Your edits were kept.",
                ),
            ));
        }
        let metadata = self.metadata(path, false).await.map_err(|_| conflict())?;
        if FileVersion::from_metadata(&metadata).map_err(|_| conflict())? != original.version
            || metadata
                .size
                .is_some_and(|size| size != original.bytes.len() as u64)
        {
            return Err(conflict());
        }
        // Replacement should respect the original file's write permission as well.
        self.check_write_access(path).await?;
        check_save_cancelled(&mut cancelled)?;

        let temporary = self
            .stage_editor_file(directory, bytes, &original.version, &mut cancelled)
            .await?;
        let result = self
            .commit_editor_file(
                directory,
                path,
                &temporary,
                original,
                backup,
                &mut cancelled,
            )
            .await;
        if result.is_err() {
            self.remove_editor_temporary(&temporary).await;
        }
        result
    }

    pub(super) async fn check_write_access(&mut self, path: &[u8]) -> io::Result<()> {
        let mut access = [0; 8];
        access[..4].copy_from_slice(&OPEN_WRITE.to_be_bytes());
        let response = self.request_with_attributes(OPEN, path, &access).await?;
        self.close_editor_handle(response.expect(HANDLE)?.string()?)
            .await
    }

    async fn stage_editor_file(
        &mut self,
        directory: &[u8],
        bytes: &[u8],
        version: &FileVersion,
        cancelled: &mut oneshot::Receiver<()>,
    ) -> io::Result<Vec<u8>> {
        check_save_cancelled(cancelled)?;
        let temporary = join(
            directory,
            format!(".rsterminal-{}.tmp", Uuid::new_v4()).as_bytes(),
        );
        let mut options = [0; 12];
        options[..4].copy_from_slice(&OPEN_UPLOAD.to_be_bytes());
        options[4..8].copy_from_slice(&ATTR_PERMISSIONS.to_be_bytes());
        options[8..].copy_from_slice(&0o600u32.to_be_bytes());
        let response = self
            .request_with_attributes(OPEN, &temporary, &options)
            .await?;
        let handle = response.expect(HANDLE)?.string()?;
        let result = self
            .prepare_editor_file(&temporary, handle, bytes, version, cancelled)
            .await;
        if let Err(error) = result {
            self.remove_editor_temporary(&temporary).await;
            return Err(error);
        }
        Ok(temporary)
    }

    async fn remove_editor_temporary(&mut self, temporary: &[u8]) {
        if self.is_synchronized() {
            let _ = self.request(REMOVE, temporary).await;
        }
    }

    async fn prepare_editor_file(
        &mut self,
        temporary: &[u8],
        handle: &[u8],
        bytes: &[u8],
        original: &FileVersion,
        cancelled: &mut oneshot::Receiver<()>,
    ) -> io::Result<()> {
        let written = self.write_file_bytes(handle, bytes).await;
        let closed = self.close_editor_handle(handle).await;
        written?;
        closed?;
        check_save_cancelled(cancelled)?;

        self.preserve_file_attributes(temporary, original.mode, original.ownership)
            .await
    }

    pub(super) async fn preserve_file_attributes(
        &mut self,
        temporary: &[u8],
        mode: u32,
        ownership: Option<(u32, u32)>,
    ) -> io::Result<()> {
        let temporary_metadata = self.metadata(temporary, false).await?;
        if let Some((uid, gid)) = ownership
            && temporary_metadata.ownership != Some((uid, gid))
        {
            let mut attributes = [0; 12];
            attributes[..4].copy_from_slice(&ATTR_UID_GID.to_be_bytes());
            attributes[4..8].copy_from_slice(&uid.to_be_bytes());
            attributes[8..].copy_from_slice(&gid.to_be_bytes());
            self.request_with_attributes(SETSTAT, temporary, &attributes)
                .await?
                .check_status()?;
        }
        let mut attributes = [0; 8];
        attributes[..4].copy_from_slice(&ATTR_PERMISSIONS.to_be_bytes());
        attributes[4..].copy_from_slice(&(mode & 0o7777).to_be_bytes());
        self.request_with_attributes(SETSTAT, temporary, &attributes)
            .await?
            .check_status()?;
        let version = FileVersion::from_metadata(&self.metadata(temporary, false).await?)?;
        if version.mode != mode || ownership.is_some_and(|owner| version.ownership != Some(owner)) {
            return Err(invalid(tr(
                "Could not preserve the remote file permissions and ownership",
            )));
        }
        Ok(())
    }

    async fn commit_editor_file(
        &mut self,
        directory: &[u8],
        path: &[u8],
        temporary: &[u8],
        original: &RemoteFile,
        backup: bool,
        cancelled: &mut oneshot::Receiver<()>,
    ) -> io::Result<RemoteFileResult> {
        let backup = if backup {
            let staged = self
                .stage_editor_file(directory, &original.bytes, &original.version, cancelled)
                .await?;
            let result = self.publish_editor_backup(path, &staged, cancelled).await;
            if result.is_err() {
                self.remove_editor_temporary(&staged).await;
            }
            Some(result?)
        } else {
            None
        };
        // SFTP offers an atomic rename but no conditional rename. Check the
        // original contents on this channel immediately before requesting it.
        if self.read_for_editor(path).await.map_err(|_| conflict())? != *original {
            return Err(conflict());
        }
        let mut arguments = rename_target(temporary);
        arguments.extend_from_slice(&rename_target(path));
        check_save_cancelled(cancelled)?;
        match self
            .request_with_attributes(EXTENDED, POSIX_RENAME, &arguments)
            .await
        {
            Ok(response) if response.status().is_err() => {
                self.remove_editor_temporary(temporary).await;
                Ok(RemoteFileResult::SaveUnconfirmed { backup })
            }
            Ok(response) => {
                response.check_status()?;
                Ok(RemoteFileResult::Saved { backup })
            }
            Err(_) if !self.is_synchronized() => Ok(RemoteFileResult::SaveUnconfirmed { backup }),
            Err(error) => Err(error),
        }
    }

    async fn publish_editor_backup(
        &mut self,
        path: &[u8],
        staged: &[u8],
        cancelled: &mut oneshot::Receiver<()>,
    ) -> io::Result<Vec<u8>> {
        let mut backup = path.to_vec();
        backup.extend_from_slice(b"-bak");
        let prefix_len = backup.len();
        for suffix in 0..=u64::MAX {
            check_save_cancelled(cancelled)?;
            backup.truncate(prefix_len);
            if suffix != 0 {
                backup.extend_from_slice(suffix.to_string().as_bytes());
            }
            if self.backup_path_exists(&backup).await? {
                continue;
            }
            check_save_cancelled(cancelled)?;
            match self.rename(staged, &backup).await {
                Ok(()) => return Ok(backup),
                Err(error) if !self.is_synchronized() => {
                    return Err(io::Error::other(tr_format!(
                        "Could not confirm the backup. Check {} on the server. {error}",
                        "无法确认备份结果。请检查服务器上的 {}。{error}",
                        path_label(&backup),
                    )));
                }
                Err(error) => {
                    // Another writer may have claimed this name since LSTAT.
                    if !self.backup_path_exists(&backup).await? {
                        return Err(error);
                    }
                }
            }
        }
        Err(invalid(tr("Could not find an unused backup name")))
    }

    async fn backup_path_exists(&mut self, path: &[u8]) -> io::Result<bool> {
        let response = self.request(LSTAT, path).await?;
        if response.kind == STATUS && response.status()?.0 == NO_SUCH_FILE {
            return Ok(false);
        }
        response.expect(ATTRS)?;
        Ok(true)
    }
}
