use crate::i18n::{tr, tr_format};
use crate::ssh::network_timeout;

use std::io::{self, ErrorKind};
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::timeout;

mod conflict;
mod download;
mod editor;
mod operations;
mod read;
mod upload;
pub(crate) use conflict::{
    Conflict, ConflictChoice, DestinationChange, TransferPath, TransferRequest,
};
#[cfg(windows)]
pub(crate) use download::{local_path_label, valid_windows_name};
pub(crate) use editor::{
    MAX_EDIT_BYTES, RemoteFile, RemoteFileOperation, RemoteFileResult, edit_remote_file,
    validate_editor_text,
};
pub(crate) use operations::{
    DownloadDestination, FileItem, FileNotice, FileOperation, TransferProgress, TransferTotal,
    perform,
};

pub(crate) const ROOT: &[u8] = b"/";
pub(crate) const DOWNLOAD_WINDOW: u32 = 16 * 1024 * 1024;

pub(crate) fn directory_mode(value: &str) -> Option<u32> {
    let value = value.trim();
    if !(3..=4).contains(&value.len()) || !value.bytes().all(|digit| (b'0'..=b'7').contains(&digit))
    {
        return None;
    }
    u32::from_str_radix(value, 8).ok()
}

pub(crate) fn join(directory: &[u8], name: &[u8]) -> Vec<u8> {
    if directory.ends_with(b"/") {
        [directory, name].concat()
    } else {
        [directory, b"/", name].concat()
    }
}

pub(crate) fn parent(path: &[u8]) -> Option<&[u8]> {
    if path == ROOT {
        return None;
    }
    path.iter()
        .rposition(|&byte| byte == b'/')
        .map(|index| &path[..index.max(1)])
}

pub(crate) fn path_label(path: &[u8]) -> String {
    String::from_utf8_lossy(path).replace(char::is_control, "�")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Kind {
    Directory,
    Link,
    File,
    BlockDevice,
    CharacterDevice,
    Pipe,
    Socket,
    Unknown,
}

impl Kind {
    fn from_mode(mode: Option<u32>) -> Self {
        match mode.unwrap_or_default() & 0o170000 {
            0o040000 => Self::Directory,
            0o120000 => Self::Link,
            0o100000 => Self::File,
            0o060000 => Self::BlockDevice,
            0o020000 => Self::CharacterDevice,
            0o010000 => Self::Pipe,
            0o140000 => Self::Socket,
            _ => Self::Unknown,
        }
    }

    pub fn can_open(self) -> bool {
        matches!(self, Self::Directory | Self::Link)
    }
}

#[derive(Debug)]
pub(crate) struct Entry {
    pub name: Vec<u8>,
    pub kind: Kind,
    pub metadata: Metadata,
    pub labels: OnceLock<Box<EntryLabels>>,
}

#[derive(Debug)]
pub(crate) struct EntryLabels {
    pub name: String,
    pub modified: Option<String>,
    pub size: Option<String>,
    pub permissions: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Metadata {
    pub size: Option<u64>,
    pub modified: Option<u32>,
    pub mode: Option<u32>,
    pub owner: Option<String>,
    ownership: Option<(u32, u32)>,
    has_extended_attributes: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FileSort {
    Name,
    Modified,
    Size,
    Type,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct ListingOptions {
    pub show_hidden: bool,
    pub folders_first: bool,
    pub sort_by: FileSort,
}

impl Default for ListingOptions {
    fn default() -> Self {
        Self {
            show_hidden: true,
            folders_first: true,
            sort_by: FileSort::Name,
        }
    }
}

#[derive(Debug)]
pub(crate) struct Listing {
    pub path: Vec<u8>,
    // Only the row index changes when preferences change. Keep the complete
    // directory and its lazily formatted labels without another SFTP request.
    entries: Arc<Vec<Entry>>,
    rows: Vec<usize>,
    options: ListingOptions,
}

impl Listing {
    fn new(
        path: Vec<u8>,
        entries: Arc<Vec<Entry>>,
        options: ListingOptions,
        reveal: Option<usize>,
    ) -> Self {
        let mut rows: Vec<_> = (0..entries.len())
            .filter(|&index| {
                options.show_hidden
                    || reveal == Some(index)
                    || !entries[index].name.starts_with(b".")
            })
            .collect();
        rows.sort_unstable_by(|&a, &b| {
            let (left, right) = (&entries[a], &entries[b]);
            let folder = |entry: &Entry| options.folders_first && entry.kind == Kind::Directory;
            folder(right)
                .cmp(&folder(left))
                .then_with(|| match options.sort_by {
                    FileSort::Name => std::cmp::Ordering::Equal,
                    FileSort::Modified => right.metadata.modified.cmp(&left.metadata.modified),
                    FileSort::Size => right.metadata.size.cmp(&left.metadata.size),
                    FileSort::Type => left.kind.cmp(&right.kind),
                })
                .then_with(|| left.name.cmp(&right.name))
        });
        Self {
            path,
            entries,
            rows,
            options,
        }
    }

    pub fn apply_options(self: &mut Arc<Self>, options: ListingOptions, reveal: Option<usize>) {
        if self.options != options {
            *self = Arc::new(Self::new(
                self.path.clone(),
                self.entries.clone(),
                options,
                reveal,
            ));
        }
    }

    pub fn row_for(&self, entry: usize) -> Option<usize> {
        self.rows.iter().position(|&index| index == entry)
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn has_hidden_entries(&self) -> bool {
        self.rows.len() < self.entries.len()
    }

    pub fn get(&self, row: usize) -> Option<&Entry> {
        self.rows.get(row).map(|&index| &self.entries[index])
    }
}

impl std::ops::Index<usize> for Listing {
    type Output = Entry;

    fn index(&self, row: usize) -> &Self::Output {
        &self.entries[self.rows[row]]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LinkOperation {
    Open,
    Reveal,
    Download,
    CopyPath,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LinkResolution {
    Exact,
    LsOperand { follow_link: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LinkRequest {
    pub operation: LinkOperation,
    pub resolution: LinkResolution,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum RevealReason {
    Requested,
    TooLarge,
    NonText,
}

#[derive(Debug, Clone)]
pub(crate) enum BrowseResult {
    Directory {
        listing: Arc<Listing>,
        // Raw entry index, stable even if settings change while a request is in flight.
        reveal: Option<(usize, RevealReason)>,
    },
    File {
        path: Vec<u8>,
        file: RemoteFile,
    },
    Download(Vec<u8>),
    ResolvedPath(Vec<u8>),
}

// SFTP version 3.
const VERSION: u32 = 3;
const LIMITS_EXTENSION: &[u8] = b"limits@openssh.com";
const INIT: u8 = 1;
const VERSION_REPLY: u8 = 2;
const CLOSE: u8 = 4;
const OPEN_DIR: u8 = 11;
const READ_DIR: u8 = 12;
const MAKE_DIR: u8 = 14;
const REAL_PATH: u8 = 16;
const STATUS: u8 = 101;
const HANDLE: u8 = 102;
const NAME: u8 = 104;
const OK: u32 = 0;
const EOF: u32 = 1;
const NO_SUCH_FILE: u32 = 2;
const MAX_PACKET: usize = 256 * 1024;
const ATTR_PERMISSIONS: u32 = 4;
const MAX_LISTING_READS: usize = 16;

fn valid_entry_name(name: &[u8]) -> bool {
    !name.is_empty() && !matches!(name, b"." | b"..") && !name.contains(&b'/') && !name.contains(&0)
}

pub(crate) async fn create_directory(
    reader: impl AsyncRead + Unpin,
    writer: impl AsyncWrite + Unpin,
    path: &[u8],
    mode: u32,
) -> io::Result<()> {
    let mut sftp = Sftp::connect(reader, writer).await?;
    let mut attributes = [0; 8];
    attributes[..4].copy_from_slice(&ATTR_PERMISSIONS.to_be_bytes());
    attributes[4..].copy_from_slice(&mode.to_be_bytes());
    sftp.request_with_attributes(MAKE_DIR, path, &attributes)
        .await?
        .check_status()
}

pub(crate) struct Sftp<R, W> {
    reader: R,
    writer: W,
    next_id: u32,
    limits_extension: bool,
    posix_rename: bool,
    download_read_size: u32,
    download_read_probed: bool,
    home: Option<Vec<u8>>,
    synchronized: bool,
}

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin> Sftp<R, W> {
    pub fn is_synchronized(&self) -> bool {
        self.synchronized
    }

    pub async fn list(
        &mut self,
        path: &[u8],
        link: Option<LinkRequest>,
        restore: bool,
        options: ListingOptions,
        mut cancelled: impl FnMut() -> bool,
    ) -> io::Result<Option<BrowseResult>> {
        if cancelled() {
            return Ok(None);
        }
        let mut path = if let Some(relative) = path.strip_prefix(b"~") {
            let home = self.home_directory().await?;
            match relative.strip_prefix(ROOT) {
                Some(relative) if !relative.is_empty() => join(home, relative),
                _ => home.to_vec(),
            }
        } else {
            path.to_vec()
        };
        while path.len() > 1 && path.last() == Some(&b'/') {
            path.pop();
        }
        if let Some(LinkResolution::LsOperand { follow_link }) = link.map(|link| link.resolution) {
            if cancelled() {
                return Ok(None);
            }
            // For "ls foo", only a directory operand makes the printed "foo" a child.
            // Use its original name before real_path can replace a symlink with its target.
            match Kind::from_mode(self.metadata(&path, follow_link).await?.mode) {
                Kind::Directory => {
                    let name = path.rsplit(|&byte| byte == b'/').next().unwrap_or_default();
                    path = join(&path, name);
                }
                Kind::Unknown => {
                    return Err(invalid(tr("Cannot determine the type of the ls operand")));
                }
                _ => {}
            }
        }
        let operation = link.map(|link| link.operation);
        if matches!(
            operation,
            Some(LinkOperation::Open | LinkOperation::Download)
        ) || path
            .split(|&byte| byte == b'/')
            .any(|part| matches!(part, b"." | b".."))
        {
            if cancelled() {
                return Ok(None);
            }
            // Resolve dot components on the server. For reveal/copy, keep the
            // last entry intact so ./link selects the symlink itself.
            let name = path.rsplit(|&byte| byte == b'/').next().unwrap_or_default();
            path = if matches!(
                operation,
                Some(LinkOperation::Reveal | LinkOperation::CopyPath)
            ) && valid_entry_name(name)
                && let Some(directory) = parent(&path)
            {
                join(&self.real_path(directory).await?, name)
            } else {
                self.real_path(&path).await?
            };
        }
        let mut reveal_name = None;
        if let Some(operation) = operation {
            if cancelled() {
                return Ok(None);
            }
            let reason = match operation {
                LinkOperation::CopyPath => return Ok(Some(BrowseResult::ResolvedPath(path))),
                // Locate the named entry itself, including directories and symbolic links.
                LinkOperation::Reveal => (path != ROOT).then_some(RevealReason::Requested),
                LinkOperation::Download => {
                    if Kind::from_mode(self.metadata(&path, false).await?.mode) != Kind::File {
                        return Err(invalid(tr(
                            "Only regular files can be downloaded from a terminal link",
                        )));
                    }
                    return Ok(Some(BrowseResult::Download(path)));
                }
                LinkOperation::Open => {
                    let metadata = self.metadata(&path, false).await?;
                    if cancelled() {
                        return Ok(None);
                    }
                    match Kind::from_mode(metadata.mode) {
                        Kind::Directory => None,
                        Kind::File => match self.read_link_file(&path, &metadata).await? {
                            editor::LinkFile::Text(file) => {
                                return Ok(Some(BrowseResult::File { path, file }));
                            }
                            editor::LinkFile::Reveal(reason) => Some(reason),
                        },
                        _ => {
                            return Err(invalid(tr(
                                "Only directories and regular files can be opened",
                            )));
                        }
                    }
                }
            };
            if let Some(reason) = reason {
                let directory =
                    parent(&path).ok_or_else(|| invalid(tr("Invalid remote file path")))?;
                let name = path.rsplit(|&byte| byte == b'/').next().unwrap_or_default();
                reveal_name = Some((name.to_vec(), reason));
                path = directory.to_vec();
            }
        }
        let listing = self
            .read_directory_until(&path, MAX_LISTING_READS, &mut cancelled)
            .await;
        let entries = match listing {
            Err(error)
                if restore
                    && link.is_none()
                    && error.kind() == ErrorKind::NotFound
                    && self.is_synchronized()
                    && !cancelled() =>
            {
                // A vanished directory should not strand the file panel after
                // reconnect. Ordinary navigation still reports missing paths.
                path = self.home_directory().await?.to_vec();
                self.read_directory_until(&path, MAX_LISTING_READS, &mut cancelled)
                    .await?
            }
            result => result?,
        };
        if cancelled() {
            return Ok(None);
        }
        let reveal = reveal_name
            .map(|(name, reason)| {
                entries
                    .iter()
                    .position(|entry| entry.name == name)
                    .map(|index| (index, reason))
                    .ok_or_else(|| invalid(tr("The file is no longer in this directory")))
            })
            .transpose()?;
        Ok(Some(BrowseResult::Directory {
            listing: Arc::new(Listing::new(
                path,
                Arc::new(entries),
                options,
                reveal.map(|(index, _)| index),
            )),
            reveal,
        }))
    }

    async fn home_directory(&mut self) -> io::Result<&[u8]> {
        if self.home.is_none() {
            self.home = Some(self.real_path(b".").await?);
        }
        Ok(self.home.as_deref().unwrap())
    }

    async fn real_path(&mut self, path: &[u8]) -> io::Result<Vec<u8>> {
        let response = self.request(REAL_PATH, path).await?;
        let mut names = response.expect(NAME)?;
        if names.number()? != 1 {
            return Err(invalid(tr("Server did not return a single SFTP path")));
        }
        let resolved = names.string()?;
        if !resolved.starts_with(ROOT) || resolved.contains(&0) {
            return Err(invalid(tr("Server did not return an absolute SFTP path")));
        }
        Ok(resolved.to_vec())
    }

    async fn read_directory(&mut self, path: &[u8]) -> io::Result<Vec<Entry>> {
        self.read_directory_until(path, 1, || false).await
    }

    async fn read_directory_until(
        &mut self,
        path: &[u8],
        max_reads: usize,
        mut cancelled: impl FnMut() -> bool,
    ) -> io::Result<Vec<Entry>> {
        if cancelled() {
            return Ok(Vec::new());
        }
        let opened = self.request(OPEN_DIR, path).await?;
        let handle = opened
            .expect(HANDLE)
            .and_then(|mut payload| payload.string());
        if let Err(error) = &handle
            && error.kind() == ErrorKind::InvalidData
        {
            self.synchronized = false;
        }
        let handle = handle?;
        let entries = self
            .read_directory_pages(handle, max_reads, cancelled)
            .await;
        if !self.synchronized {
            return entries;
        }
        let closed = self
            .request(CLOSE, handle)
            .await
            .and_then(|response| response.check_status());
        if closed.is_err() {
            self.synchronized = false;
        }
        let entries = entries?;
        closed?;
        Ok(entries)
    }

    async fn read_directory_pages(
        &mut self,
        handle: &[u8],
        max_reads: usize,
        mut cancelled: impl FnMut() -> bool,
    ) -> io::Result<Vec<Entry>> {
        let mut entries = Vec::new();
        let mut request = Vec::new();
        let mut packet = Vec::new();
        let mut replies: [Option<Response>; MAX_LISTING_READS] = std::array::from_fn(|_| None);
        let mut reads = max_reads.min(2);
        let mut finished = None;

        while finished.is_none() && !cancelled() {
            request.clear();
            let first_id = self.next_id;
            for _ in 0..reads {
                self.queue_request(&mut request, READ_DIR, handle, &[])?;
            }
            self.synchronized = false;
            timeout(network_timeout(), self.writer.write_all(&request)).await??;

            // Drain the whole batch before reusing the stream, even after EOF or cancellation.
            // Consume replies in request order so a reordered EOF cannot hide an earlier page.
            let mut next_page = 0;
            for _ in 0..reads {
                let response = timeout(network_timeout(), self.receive_into(packet)).await??;
                let index = response.id().wrapping_sub(first_id) as usize;
                if !(next_page..reads).contains(&index) || replies[index].is_some() {
                    return Err(invalid(tr("Unexpected SFTP directory response ID")));
                }
                replies[index] = Some(response);
                packet = Vec::new();
                while next_page < reads
                    && let Some(response) = replies[next_page].take()
                {
                    if finished.is_none() && !cancelled() {
                        match response.append_directory_entries(&mut entries) {
                            Ok(true) => {}
                            Ok(false) => finished = Some(Ok(())),
                            Err(error) => finished = Some(Err(error)),
                        }
                    }
                    packet = response.packet;
                    next_page += 1;
                }
            }
            self.synchronized = true;
            reads = (reads * 2).min(max_reads);
        }
        finished.unwrap_or(Ok(()))?;
        Ok(entries)
    }

    pub async fn connect(reader: R, writer: W) -> io::Result<Self> {
        let mut sftp = Self {
            reader,
            writer,
            next_id: 1,
            limits_extension: false,
            posix_rename: false,
            download_read_size: read::DEFAULT_READ_SIZE,
            download_read_probed: false,
            home: None,
            synchronized: true,
        };
        let version = timeout(network_timeout(), async {
            let mut init = Vec::with_capacity(9);
            Self::append_packet(&mut init, INIT, VERSION, None, &[])?;
            sftp.writer.write_all(&init).await?;
            sftp.receive().await
        })
        .await??;
        if version.kind != VERSION_REPLY || version.id() != VERSION {
            return Err(invalid(tr("Server does not support SFTP version 3")));
        }
        let mut extensions = version.expect(VERSION_REPLY)?;
        while let Ok(name) = extensions.string() {
            let Ok(version) = extensions.string() else {
                break;
            };
            if name == LIMITS_EXTENSION && version == b"1" {
                sftp.limits_extension = true;
            } else if name == editor::POSIX_RENAME && version == b"1" {
                sftp.posix_rename = true;
            }
        }
        Ok(sftp)
    }

    fn append_packet(
        packet: &mut Vec<u8>,
        kind: u8,
        number: u32,
        value: Option<&[u8]>,
        payload: &[&[u8]],
    ) -> io::Result<()> {
        let length = 5
            + value.map_or(0, |value| 4 + value.len())
            + payload.iter().map(|part| part.len()).sum::<usize>();
        if length > MAX_PACKET {
            return Err(invalid(tr("SFTP request exceeds the packet size limit")));
        }
        packet.reserve(4 + length);
        packet.extend_from_slice(&(length as u32).to_be_bytes());
        packet.push(kind);
        packet.extend_from_slice(&number.to_be_bytes());
        if let Some(value) = value {
            packet.extend_from_slice(&(value.len() as u32).to_be_bytes());
            packet.extend_from_slice(value);
        }
        for part in payload {
            packet.extend_from_slice(part);
        }
        Ok(())
    }

    fn queue_request(
        &mut self,
        batch: &mut Vec<u8>,
        kind: u8,
        value: &[u8],
        attributes: &[u8],
    ) -> io::Result<u32> {
        let id = self.next_id;
        Self::append_packet(batch, kind, id, Some(value), &[attributes])?;
        self.next_id = id.wrapping_add(1);
        Ok(id)
    }

    async fn receive(&mut self) -> io::Result<Response> {
        self.receive_into(Vec::new()).await
    }

    async fn receive_into(&mut self, packet: Vec<u8>) -> io::Result<Response> {
        Self::read_packet(&mut self.reader, packet).await
    }

    async fn read_packet(reader: &mut R, mut packet: Vec<u8>) -> io::Result<Response> {
        let length = reader.read_u32().await? as usize;
        if !(5..=MAX_PACKET).contains(&length) {
            return Err(invalid(tr("Invalid SFTP packet length")));
        }
        packet.resize(length, 0);
        reader.read_exact(&mut packet).await?;
        Ok(Response {
            kind: packet[0],
            packet,
        })
    }

    async fn request(&mut self, kind: u8, value: &[u8]) -> io::Result<Response> {
        self.request_with_attributes(kind, value, &[]).await
    }

    async fn request_batch<'a>(
        &mut self,
        kind: u8,
        requests: impl ExactSizeIterator<Item = (&'a [u8], &'a [u8])>,
    ) -> io::Result<Vec<Response>> {
        self.request_group(requests.map(|(value, attributes)| (kind, value, attributes)))
            .await
    }

    async fn request_group<'a>(
        &mut self,
        requests: impl Iterator<Item = (u8, &'a [u8], &'a [u8])>,
    ) -> io::Result<Vec<Response>> {
        let first = self.next_id;
        let mut packets = Vec::new();
        let mut count = 0;
        for (kind, value, attributes) in requests {
            self.queue_request(&mut packets, kind, value, attributes)?;
            count += 1;
        }
        if count == 0 {
            return Ok(Vec::new());
        }
        self.synchronized = false;
        timeout(network_timeout(), self.writer.write_all(&packets)).await??;
        let mut replies: Vec<_> = std::iter::repeat_with(|| None).take(count).collect();
        for _ in 0..count {
            let response = timeout(network_timeout(), self.receive()).await??;
            let index = response.id().wrapping_sub(first) as usize;
            let slot = replies
                .get_mut(index)
                .filter(|slot| slot.is_none())
                .ok_or_else(|| invalid(tr("Unexpected SFTP batch response ID")))?;
            *slot = Some(response);
        }
        self.synchronized = true;
        replies
            .into_iter()
            .map(|reply| reply.ok_or_else(|| invalid(tr("Missing SFTP batch response"))))
            .collect()
    }

    async fn request_with_attributes(
        &mut self,
        kind: u8,
        value: &[u8],
        attributes: &[u8],
    ) -> io::Result<Response> {
        let mut request = Vec::new();
        let id = self.queue_request(&mut request, kind, value, attributes)?;
        self.synchronized = false;
        let response = timeout(network_timeout(), async {
            self.writer.write_all(&request).await?;
            self.receive().await
        })
        .await??;
        if response.id() != id {
            return Err(invalid(tr("Unexpected SFTP response ID")));
        }
        self.synchronized = true;
        Ok(response)
    }
}

struct Response {
    kind: u8,
    packet: Vec<u8>,
}

impl Response {
    fn append_directory_entries(&self, entries: &mut Vec<Entry>) -> io::Result<bool> {
        if self.kind == STATUS && self.status()?.0 == EOF {
            return Ok(false);
        }
        let mut names = self.expect(NAME)?;
        let count = names.number()?;
        for _ in 0..count {
            let name = names.string()?;
            let longname = names.string()?;
            let metadata = names.attributes(longname)?;
            if valid_entry_name(name) {
                entries.push(Entry {
                    name: name.to_vec(),
                    kind: Kind::from_mode(metadata.mode),
                    metadata,
                    labels: OnceLock::new(),
                });
            }
        }
        Ok(true)
    }

    fn id(&self) -> u32 {
        u32::from_be_bytes(self.packet[1..5].try_into().unwrap())
    }

    fn expect(&self, kind: u8) -> io::Result<Payload<'_>> {
        if self.kind == kind {
            return Ok(Payload(&self.packet[5..]));
        }
        if self.kind == STATUS {
            self.check_status()?;
        }
        Err(invalid(tr("Unexpected SFTP response")))
    }

    fn status(&self) -> io::Result<(u32, &[u8])> {
        if self.kind != STATUS {
            return Err(invalid(tr("Expected an SFTP status response")));
        }
        let mut payload = Payload(&self.packet[5..]);
        let code = payload.number()?;
        Ok((code, payload.string()?))
    }

    fn check_status(&self) -> io::Result<()> {
        let (code, message) = self.status()?;
        if code == OK {
            return Ok(());
        }
        if code == 3 {
            let reason = if message.is_empty()
                || message == b"Failure"
                || message.eq_ignore_ascii_case(b"Permission denied")
            {
                tr("Permission denied").to_owned()
            } else {
                tr_format!("Permission denied: {}", "权限不足：{}", path_label(message))
            };
            return Err(io::Error::new(ErrorKind::PermissionDenied, reason));
        }
        let (kind, reason) = match code {
            NO_SUCH_FILE => (ErrorKind::NotFound, tr("No such file or directory")),
            8 => (ErrorKind::Other, tr("Operation not supported")),
            _ => (ErrorKind::Other, tr("SFTP operation failed")),
        };
        if message.is_empty() || message == b"Failure" {
            return Err(io::Error::new(kind, reason));
        }
        Err(io::Error::new(kind, path_label(message)))
    }
}

struct Payload<'a>(&'a [u8]);

impl<'a> Payload<'a> {
    fn take(&mut self, length: usize) -> io::Result<&'a [u8]> {
        let (bytes, remaining) = self
            .0
            .split_at_checked(length)
            .ok_or_else(|| invalid(tr("Incomplete SFTP response")))?;
        self.0 = remaining;
        Ok(bytes)
    }

    fn number(&mut self) -> io::Result<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn string(&mut self) -> io::Result<&'a [u8]> {
        let length = self.number()? as usize;
        self.take(length)
    }

    fn attributes(&mut self, longname: &[u8]) -> io::Result<Metadata> {
        const SIZE: u32 = 1;
        const UID_GID: u32 = 2;
        const TIMES: u32 = 8;
        const EXTENDED: u32 = 0x8000_0000;

        let flags = self.number()?;
        let size = if flags & SIZE != 0 {
            Some(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
        } else {
            None
        };
        let ownership = if flags & UID_GID != 0 {
            Some((self.number()?, self.number()?))
        } else {
            None
        };
        let mode = (flags & ATTR_PERMISSIONS != 0)
            .then(|| self.number())
            .transpose()?;
        let modified = if flags & TIMES != 0 {
            self.take(4)?; // Access time
            Some(self.number()?)
        } else {
            None
        };
        let mut has_extended_attributes = false;
        if flags & EXTENDED != 0 {
            let count = self.number()?;
            has_extended_attributes = count != 0;
            for _ in 0..count {
                self.string()?;
                self.string()?;
            }
        }
        let owner = owner_name(longname).or_else(|| ownership.map(|(uid, _)| format!("UID {uid}")));
        Ok(Metadata {
            size,
            modified,
            mode,
            owner,
            ownership,
            has_extended_attributes,
        })
    }
}

fn owner_name(longname: &[u8]) -> Option<String> {
    // SFTP v3 attributes contain only the numeric ID. Recognize the owner name
    // in the Unix-style long listing used by servers such as OpenSSH.
    let mut fields = longname
        .split(u8::is_ascii_whitespace)
        .filter(|field| !field.is_empty());
    let mode = fields.next()?;
    let mode = match mode {
        [mode @ .., b'+' | b'@' | b'.'] => mode,
        _ => mode,
    };
    let (kind, permissions) = mode.split_first()?;
    if !b"-dlbcps?".contains(kind)
        || permissions.len() != 9
        || !permissions.iter().all(|byte| b"rwxstST-".contains(byte))
        || !fields.next()?.iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let owner = fields.next()?;
    fields.next()?; // Group
    let size = fields.next()?;
    if !size.iter().all(u8::is_ascii_digit) || owner.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(path_label(owner))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message)
}
