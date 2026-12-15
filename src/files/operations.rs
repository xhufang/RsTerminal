use std::collections::HashMap;
use std::ffi::OsString;
use std::future::Future;
use std::io::{self, ErrorKind, Write};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::Mutex;
use std::time::Duration;

use tokio::fs;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};
use tokio::task::spawn_blocking;
use tokio::time::{MissedTickBehavior, interval, timeout};

#[cfg(not(unix))]
use super::path_label;
use super::{
    CLOSE, DOWNLOAD_WINDOW, EOF, HANDLE, Kind, LIMITS_EXTENSION, MAX_LISTING_READS, MAX_PACKET,
    Metadata, PACKET_TIMEOUT, Response, STATUS, Sftp, invalid, join, valid_entry_name,
};

pub(super) const OPEN: u8 = 3;
const READ: u8 = 5;
pub(super) const LSTAT: u8 = 7;
const FSTAT: u8 = 8;
pub(super) const REMOVE: u8 = 13;
pub(super) const REMOVE_DIR: u8 = 15;
const STAT: u8 = 17;
pub(super) const RENAME: u8 = 18;
const DATA: u8 = 103;
pub(super) const ATTRS: u8 = 105;
pub(super) const EXTENDED: u8 = 200;
pub(super) const EXTENDED_REPLY: u8 = 201;
const OPEN_READ: u32 = 1;
pub(super) const DEFAULT_READ_SIZE: u32 = 32 * 1024;
const MAX_PENDING_READS: u32 = 512;
const REFILL_READS: usize = 8;
const WRITE_BUFFER_SIZE: usize = 1024 * 1024;
const DOWNLOAD_WRITE_QUEUE: usize = 4;
const DOWNLOAD_METADATA_BATCH: usize = 32;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

struct ReadRange {
    offset: u64,
    length: u32,
}

struct DownloadWriter {
    blocks: mpsc::Sender<Vec<u8>>,
    recycled: mpsc::Receiver<Vec<u8>>,
    block: Vec<u8>,
    block_size: usize,
}

enum ReadDestination<'a> {
    Download(&'a mut DownloadWriter, &'a Mutex<TransferProgress>),
    Memory {
        bytes: &'a mut Vec<u8>,
        limit: usize,
    },
}

impl DownloadWriter {
    async fn write(&mut self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            if self.block.capacity() == 0 {
                self.block = self
                    .recycled
                    .try_recv()
                    .unwrap_or_else(|_| Vec::with_capacity(self.block_size));
            }
            let length = data.len().min(self.block_size - self.block.len());
            let (head, tail) = data.split_at(length);
            self.block.extend_from_slice(head);
            if self.block.len() == self.block_size {
                self.flush().await?;
            }
            data = tail;
        }
        Ok(())
    }

    async fn flush(&mut self) -> io::Result<()> {
        if !self.block.is_empty() {
            self.blocks
                .send(std::mem::take(&mut self.block))
                .await
                .map_err(|_| {
                    io::Error::new(ErrorKind::BrokenPipe, "The local download writer stopped")
                })?;
        }
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) struct FileItem {
    pub name: Vec<u8>,
    pub kind: Kind,
}

pub(crate) enum FileOperation {
    Delete,
    Rename(Vec<u8>),
    Move(Vec<u8>),
    Download(DownloadDestination),
    Upload(Vec<PathBuf>),
}

#[derive(Clone, Debug)]
pub(crate) enum DownloadDestination {
    SaveAs(PathBuf),
    IntoDirectory(PathBuf),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TransferProgress {
    pub bytes: u64,
    pub total: TransferTotal,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum TransferTotal {
    #[default]
    Calculating,
    Known(u64),
    Unavailable,
}

impl TransferProgress {
    pub(super) fn set_total(&mut self, total: Option<u64>) {
        self.total = total.map_or(TransferTotal::Unavailable, TransferTotal::Known);
    }

    pub(super) fn replace_file_size(&mut self, previous: Option<u64>, current: Option<u64>) {
        if let TransferTotal::Known(total) = self.total {
            self.set_total(
                previous.zip(current).and_then(|(previous, current)| {
                    total.checked_sub(previous)?.checked_add(current)
                }),
            );
        }
    }
}

struct DownloadEntry {
    remote: Vec<u8>,
    local: PathBuf,
    kind: Kind,
    size: Option<u64>,
}

struct DownloadPlan {
    entries: Vec<DownloadEntry>,
    total: Option<u64>,
    skipped: usize,
}

impl DownloadPlan {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            total: Some(0),
            skipped: 0,
        }
    }

    fn push(&mut self, entry: DownloadEntry) {
        if entry.kind != Kind::Directory {
            self.total = self
                .total
                .zip(entry.size)
                .and_then(|(total, size)| total.checked_add(size));
        }
        self.entries.push(entry);
    }
}

pub(crate) async fn perform(
    reader: impl AsyncRead + Unpin,
    writer: impl AsyncWrite + Unpin,
    parent: &[u8],
    items: &[FileItem],
    operation: &FileOperation,
    cancelled: Option<oneshot::Receiver<()>>,
    report: impl FnMut(TransferProgress),
) -> io::Result<String> {
    if !parent.starts_with(b"/")
        || parent.contains(&0)
        || (items.is_empty() && !matches!(operation, FileOperation::Upload(_)))
        || items.iter().any(|item| !valid_entry_name(&item.name))
    {
        return Err(invalid("Invalid remote item path"));
    }
    match operation {
        FileOperation::Rename(name) if items.len() != 1 || !valid_entry_name(name) => {
            return Err(invalid("Choose a single item to rename"));
        }
        FileOperation::Move(directory)
            if !directory.starts_with(b"/") || directory.contains(&0) =>
        {
            return Err(invalid("Invalid remote destination directory"));
        }
        FileOperation::Upload(_)
            if !items.is_empty() && !matches!(items, [item] if item.kind == Kind::Directory) =>
        {
            return Err(invalid("Choose a single remote folder for the upload"));
        }
        _ => {}
    }

    let mut sftp = Sftp::connect(reader, writer).await?;
    let progress = Mutex::new(TransferProgress::default());
    match operation {
        FileOperation::Download(destination) => {
            return report_transfer(
                sftp.download_items(parent, items, destination, &progress),
                &progress,
                report,
            )
            .await;
        }
        FileOperation::Upload(sources) => {
            let selected_folder = items.first().map(|item| join(parent, &item.name));
            let target = selected_folder.as_deref().unwrap_or(parent);
            let cancelled =
                cancelled.ok_or_else(|| invalid("Missing upload cancellation receiver"))?;
            return report_transfer(
                sftp.upload(target, items.is_empty(), sources, cancelled, &progress),
                &progress,
                report,
            )
            .await;
        }
        _ => {}
    }
    for (completed, item) in items.iter().enumerate() {
        let path = join(parent, &item.name);
        let result = match operation {
            FileOperation::Delete => sftp.delete(&path, item.kind).await,
            FileOperation::Rename(name) => sftp.rename(&path, &join(parent, name)).await,
            FileOperation::Move(directory) => {
                sftp.rename(&path, &join(directory, &item.name)).await
            }
            FileOperation::Download(_) | FileOperation::Upload(_) => unreachable!(),
        };
        if let Err(error) = result {
            return if items.len() == 1 {
                Err(error)
            } else {
                Err(io::Error::other(format!(
                    "{completed} of {} items completed · {}: {error}",
                    items.len(),
                    super::path_label(&path),
                )))
            };
        }
    }
    Ok(match (operation, items.len()) {
        (FileOperation::Delete, 1) => "Deleted".into(),
        (FileOperation::Delete, count) => format!("Deleted {count} items"),
        (FileOperation::Move(_), count) if count > 1 => format!("Moved {count} items"),
        _ => "Changes saved".into(),
    })
}

async fn report_transfer(
    transfer: impl Future<Output = io::Result<String>>,
    progress: &Mutex<TransferProgress>,
    mut report: impl FnMut(TransferProgress),
) -> io::Result<String> {
    tokio::pin!(transfer);
    let mut ticks = interval(PROGRESS_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut last_report = TransferProgress::default();
    loop {
        tokio::select! {
            result = &mut transfer => {
                let mut final_progress = *progress.lock().unwrap();
                if result.is_ok() {
                    final_progress.total = TransferTotal::Known(final_progress.bytes);
                }
                report(final_progress);
                return result;
            }
            _ = ticks.tick() => {
                let snapshot = *progress.lock().unwrap();
                if snapshot != last_report {
                    report(snapshot);
                    last_report = snapshot;
                }
            }
        }
    }
}

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin> Sftp<R, W> {
    pub(super) async fn rename(&mut self, path: &[u8], destination: &[u8]) -> io::Result<()> {
        self.request_with_attributes(RENAME, path, &rename_target(destination))
            .await?
            .check_status()
    }

    pub(super) async fn metadata(
        &mut self,
        path: &[u8],
        follow_link: bool,
    ) -> io::Result<Metadata> {
        let request = if follow_link { STAT } else { LSTAT };
        let response = self.request(request, path).await?;
        response.expect(ATTRS)?.attributes(b"")
    }

    pub(super) async fn delete(&mut self, path: &[u8], expected: Kind) -> io::Result<()> {
        let root = path;
        let mut pending = vec![(path.to_vec(), false)];
        while let Some((path, remove_directory)) = pending.pop() {
            if remove_directory {
                self.request(REMOVE_DIR, &path).await?.check_status()?;
                continue;
            }
            let metadata = self.metadata(&path, false).await?;
            let kind = Kind::from_mode(metadata.mode);
            if path.as_slice() == root
                && kind != expected
                && (expected != Kind::Unknown || kind == Kind::Directory)
            {
                return Err(invalid(
                    "The remote item type changed. Refresh the list before deleting it",
                ));
            }
            match kind {
                Kind::Directory => {
                    let entries = self.read_directory(&path).await?;
                    let children = entries
                        .iter()
                        .map(|entry| {
                            if entry.name.contains(&b'\\') {
                                return Err(invalid(
                                    "Cannot safely recurse into a name containing a backslash",
                                ));
                            }
                            Ok((join(&path, &entry.name), false))
                        })
                        .collect::<io::Result<Vec<_>>>()?;
                    pending.push((path, true));
                    pending.extend(children);
                }
                _ => self.request(REMOVE, &path).await?.check_status()?,
            }
        }
        Ok(())
    }

    async fn download_items(
        &mut self,
        parent: &[u8],
        items: &[FileItem],
        destination: &DownloadDestination,
        progress: &Mutex<TransferProgress>,
    ) -> io::Result<String> {
        if let [item] = items {
            return self
                .download(&join(parent, &item.name), destination, progress)
                .await;
        }
        let DownloadDestination::IntoDirectory(directory) = destination else {
            return Err(invalid("Choose a local folder for the selected items"));
        };
        let directory = download_location(directory).await?;
        let mut plan = DownloadPlan::new();
        for items in items.chunks(DOWNLOAD_METADATA_BATCH) {
            let paths: Vec<_> = items.iter().map(|item| join(parent, &item.name)).collect();
            let requests = paths.iter().map(|path| (path.as_slice(), &[][..]));
            let responses = self.request_batch(LSTAT, requests).await?;
            for ((item, path), response) in items.iter().zip(paths).zip(responses) {
                let output = directory.join(local_name(&item.name)?);
                let metadata = response.expect(ATTRS)?.attributes(b"")?;
                let kind = Kind::from_mode(metadata.mode);
                if kind == Kind::Directory {
                    self.plan_directory(&path, &output, &mut plan).await?;
                    continue;
                }
                let size = match kind {
                    Kind::File => metadata.size,
                    Kind::Link => self.download_link_metadata(&path).await?.size,
                    _ => {
                        return Err(invalid(
                            "Only regular files and directories can be downloaded",
                        ));
                    }
                };
                check_download_destination(&output).await?;
                let size = match size {
                    Some(_) => size,
                    None => self.probe_file_size(&path).await?,
                };
                plan.push(DownloadEntry {
                    remote: path,
                    local: output,
                    kind,
                    size,
                });
            }
        }
        let skipped = self.transfer_download_plan(plan, progress).await?;
        let notice = format!(
            "Downloaded {} items to {}",
            items.len(),
            download_path_label(&directory)
        );
        Ok(download_notice(notice, skipped))
    }

    async fn download(
        &mut self,
        path: &[u8],
        destination: &DownloadDestination,
        progress: &Mutex<TransferProgress>,
    ) -> io::Result<String> {
        let (directory, name) = match destination {
            DownloadDestination::IntoDirectory(directory) => {
                let name = path.rsplit(|&byte| byte == b'/').next().unwrap_or_default();
                (directory.as_path(), local_name(name)?)
            }
            DownloadDestination::SaveAs(file) => {
                let (Some(directory), Some(name)) = (file.parent(), file.file_name()) else {
                    return Err(invalid("Choose a name for the local file"));
                };
                (directory, name.to_owned())
            }
        };
        let (directory, metadata) =
            tokio::try_join!(download_location(directory), self.metadata(path, false))?;
        let output = directory.join(name);
        let mut skipped = 0;
        match Kind::from_mode(metadata.mode) {
            Kind::File => {
                if let Some(size) = metadata.size {
                    progress.lock().unwrap().total = TransferTotal::Known(size);
                }
                self.download_file(path, &output, metadata.size, progress)
                    .await?;
            }
            Kind::Link => {
                let target = self.download_link_metadata(path).await?;
                if let Some(size) = target.size {
                    progress.lock().unwrap().total = TransferTotal::Known(size);
                }
                self.download_file(path, &output, target.size, progress)
                    .await?;
            }
            Kind::Directory => {
                if matches!(destination, DownloadDestination::SaveAs(_)) {
                    return Err(invalid("The remote item is now a directory"));
                }
                let mut plan = DownloadPlan::new();
                self.plan_directory(path, &output, &mut plan).await?;
                skipped = self.transfer_download_plan(plan, progress).await?;
            }
            _ => {
                return Err(invalid(
                    "Only regular files and directories can be downloaded",
                ));
            }
        }
        Ok(download_notice(
            format!("Downloaded to {}", download_path_label(&output)),
            skipped,
        ))
    }

    async fn download_link_metadata(&mut self, path: &[u8]) -> io::Result<Metadata> {
        let target = self.metadata(path, true).await?;
        if Kind::from_mode(target.mode) != Kind::File {
            return Err(invalid(
                "Only regular files and directories can be downloaded",
            ));
        }
        Ok(target)
    }

    async fn plan_directory(
        &mut self,
        remote: &[u8],
        local: &Path,
        plan: &mut DownloadPlan,
    ) -> io::Result<()> {
        check_download_destination(local).await?;
        let mut pending = vec![(remote.to_vec(), local.to_owned())];
        plan.push(DownloadEntry {
            remote: remote.to_vec(),
            local: local.to_owned(),
            kind: Kind::Directory,
            size: None,
        });
        while let Some((remote, local)) = pending.pop() {
            for entry in self
                .read_directory_until(&remote, MAX_LISTING_READS, || false)
                .await?
            {
                let remote_child = join(&remote, &entry.name);
                let (kind, mut size) = if entry.kind == Kind::Unknown
                    || (entry.kind == Kind::File && entry.metadata.size.is_none())
                {
                    let metadata = self.metadata(&remote_child, false).await?;
                    (Kind::from_mode(metadata.mode), metadata.size)
                } else {
                    (entry.kind, entry.metadata.size)
                };
                if !matches!(kind, Kind::Directory | Kind::File) {
                    plan.skipped += 1;
                    continue;
                }
                let local_child = local.join(local_name(&entry.name)?);
                if kind == Kind::Directory {
                    pending.push((remote_child.clone(), local_child.clone()));
                } else if size.is_none() {
                    size = self.probe_file_size(&remote_child).await?;
                }
                plan.push(DownloadEntry {
                    remote: remote_child,
                    local: local_child,
                    kind,
                    size,
                });
            }
        }
        Ok(())
    }

    async fn transfer_download_plan(
        &mut self,
        plan: DownloadPlan,
        progress: &Mutex<TransferProgress>,
    ) -> io::Result<usize> {
        progress.lock().unwrap().set_total(plan.total);
        for item in plan.entries {
            let metadata = self.metadata(&item.remote, false).await?;
            if Kind::from_mode(metadata.mode) != item.kind {
                return Err(invalid(
                    "A remote item changed type while preparing the download",
                ));
            }
            if item.kind == Kind::Directory {
                fs::create_dir(&item.local).await?;
            } else {
                let metadata = if item.kind == Kind::Link {
                    self.download_link_metadata(&item.remote).await?
                } else {
                    metadata
                };
                let size = metadata.size.or(item.size);
                progress.lock().unwrap().replace_file_size(item.size, size);
                self.download_file(&item.remote, &item.local, size, progress)
                    .await?;
            }
        }
        Ok(plan.skipped)
    }

    async fn probe_file_size(&mut self, remote: &[u8]) -> io::Result<Option<u64>> {
        let response = self.open_download(remote).await?;
        let handle = response.expect(HANDLE)?.string()?;
        let size = self.file_size(handle).await?;
        self.request(CLOSE, handle).await?.check_status()?;
        Ok(size)
    }

    async fn file_size(&mut self, handle: &[u8]) -> io::Result<Option<u64>> {
        let response = self.request(FSTAT, handle).await?;
        if response.kind == STATUS {
            return Ok(None);
        }
        Ok(response.expect(ATTRS)?.attributes(b"")?.size)
    }

    async fn download_file(
        &mut self,
        remote: &[u8],
        output: &Path,
        size_hint: Option<u64>,
        progress: &Mutex<TransferProgress>,
    ) -> io::Result<()> {
        check_download_destination(output).await?;
        let directory = output
            .parent()
            .ok_or_else(|| invalid("Invalid local destination"))?
            .to_owned();
        let create_file = async move {
            spawn_blocking(move || {
                tempfile::NamedTempFile::new_in(directory).map(|file| file.into_parts())
            })
            .await
            .map_err(io::Error::other)?
        };
        let (response, (file, temporary)) =
            tokio::try_join!(self.open_download(remote), create_file)?;
        let handle = response.expect(HANDLE)?.string()?;
        let needs_size =
            size_hint.is_none() && progress.lock().unwrap().total == TransferTotal::Calculating;
        let size_hint = if needs_size {
            let size = self.file_size(handle).await?;
            progress.lock().unwrap().set_total(size);
            size
        } else {
            size_hint
        };
        let write_capacity = size_hint.map_or(WRITE_BUFFER_SIZE, |size| {
            size.clamp(8 * 1024, WRITE_BUFFER_SIZE as u64) as usize
        });
        let (blocks, mut queued) = mpsc::channel::<Vec<u8>>(DOWNLOAD_WRITE_QUEUE);
        let (recycle, recycled) = mpsc::channel(DOWNLOAD_WRITE_QUEUE);
        let (commit, complete) = oneshot::channel();
        let mut sink = DownloadWriter {
            blocks,
            recycled,
            block: Vec::new(),
            block_size: write_capacity,
        };
        let output = output.to_owned();
        let disk = spawn_blocking(move || -> io::Result<()> {
            let mut file = file;
            let result: io::Result<()> = (|| {
                while let Some(mut block) = queued.blocking_recv() {
                    file.write_all(&block)?;
                    block.clear();
                    let _ = recycle.try_send(block);
                }
                Ok(())
            })();
            drop(file);
            result?;
            // The temporary file is removed if the remote stream fails or is canceled.
            if complete.blocking_recv().is_ok() {
                temporary
                    .persist_noclobber(output)
                    .map_err(|error| error.error)?;
            }
            Ok(())
        });
        let received: io::Result<u64> = async {
            let written = self
                .read_file(
                    handle,
                    size_hint,
                    ReadDestination::Download(&mut sink, progress),
                )
                .await?;
            sink.flush().await?;
            Ok(written)
        }
        .await;
        drop(sink);
        let result: io::Result<u64> = async {
            let written = received?;
            self.request(CLOSE, handle).await?.check_status()?;
            Ok(written)
        }
        .await;
        if result.is_ok() {
            let _ = commit.send(());
        } else {
            drop(commit);
        }
        disk.await.map_err(io::Error::other)??;
        let written = result?;
        progress
            .lock()
            .unwrap()
            .replace_file_size(size_hint, Some(written));
        Ok(())
    }

    async fn open_download(&mut self, path: &[u8]) -> io::Result<Response> {
        let mut options = [0; 8];
        options[..4].copy_from_slice(&OPEN_READ.to_be_bytes());
        if !std::mem::take(&mut self.limits_extension) {
            return self.request_with_attributes(OPEN, path, &options).await;
        }

        // Negotiate the read size in the same round trip as the first OPEN.
        let mut batch = Vec::new();
        let limits_id = self.queue_request(&mut batch, EXTENDED, LIMITS_EXTENSION, &[])?;
        let open_id = self.queue_request(&mut batch, OPEN, path, &options)?;
        let (first, second) = timeout(PACKET_TIMEOUT, async {
            self.writer.write_all(&batch).await?;
            let first = self.receive().await?;
            self.receive().await.map(|second| (first, second))
        })
        .await??;
        let (limits, open) = match (first.id(), second.id()) {
            ids if ids == (limits_id, open_id) => (first, second),
            ids if ids == (open_id, limits_id) => (second, first),
            _ => return Err(invalid("Unexpected SFTP response ID")),
        };
        if limits.kind != STATUS {
            let mut limits = limits.expect(EXTENDED_REPLY)?;
            let max_packet = u64::from_be_bytes(limits.take(8)?.try_into().unwrap());
            let max_read = u64::from_be_bytes(limits.take(8)?.try_into().unwrap());
            let mut read_size = (MAX_PACKET - 9) as u64;
            if max_packet != 0 {
                // Allow for the length, type, request ID and data string length.
                read_size = read_size.min(max_packet.saturating_sub(13));
            }
            if max_read != 0 {
                read_size = read_size.min(max_read);
            }
            if read_size == 0 {
                return Err(invalid("Invalid SFTP read limit"));
            }
            self.download_read_size = read_size as u32;
        }
        Ok(open)
    }

    pub(super) async fn read_file_bytes(
        &mut self,
        path: &[u8],
        size_hint: Option<u64>,
        limit: usize,
    ) -> io::Result<Vec<u8>> {
        let response = self.open_download(path).await?;
        let handle = response.expect(HANDLE)?.string()?;
        let mut bytes = Vec::new();
        let read = self
            .read_file(
                handle,
                size_hint,
                ReadDestination::Memory {
                    bytes: &mut bytes,
                    limit,
                },
            )
            .await;
        let closed = if self.is_synchronized() {
            self.request(CLOSE, handle)
                .await
                .and_then(|response| response.check_status())
        } else {
            Ok(())
        };
        read?;
        closed?;
        Ok(bytes)
    }

    async fn read_file(
        &mut self,
        handle: &[u8],
        mut size_hint: Option<u64>,
        mut destination: ReadDestination<'_>,
    ) -> io::Result<u64> {
        let mut read_size = self.download_read_size;
        let mut probing = !self.download_read_probed
            && read_size > DEFAULT_READ_SIZE
            && size_hint.is_none_or(|size| size >= u64::from(DOWNLOAD_WINDOW));
        let window = match &destination {
            ReadDestination::Download(..) => DOWNLOAD_WINDOW,
            ReadDestination::Memory { .. } => DEFAULT_READ_SIZE * REFILL_READS as u32,
        };
        let read_capacity = |size: u32| (window / size).clamp(1, MAX_PENDING_READS) as usize;
        let mut capacity = if probing { 1 } else { read_capacity(read_size) };
        let refill = |capacity: usize| REFILL_READS.min(capacity);
        let mut pending = HashMap::new();
        let mut ready = HashMap::new();
        let mut batch = Vec::new();
        let mut receive_buffer = Vec::new();
        let mut next_read = 0u64;
        let mut written = 0u64;
        let mut eof: Option<u64> = None;
        let mut retry = None;
        loop {
            if let Some(range) = retry.take() {
                let id = self.queue_read(&mut batch, handle, &range)?;
                pending.insert(id, range);
            }
            // Reordered packets occupy a slot until their bytes can be written.
            let available = capacity - pending.len() - ready.len();
            if eof.is_none() && (available >= refill(capacity) || pending.is_empty()) {
                for _ in 0..available {
                    if size_hint.is_some_and(|size| next_read > size) {
                        break;
                    }
                    // Probe at the hinted size. Only a server EOF ends the download.
                    let length = size_hint
                        .filter(|&size| next_read < size)
                        .map_or(read_size, |size| {
                            (size - next_read).min(read_size as u64) as u32
                        });
                    let range = ReadRange {
                        offset: next_read,
                        length,
                    };
                    next_read = next_read
                        .checked_add(length as u64)
                        .ok_or_else(|| invalid("Remote file is too large"))?;
                    let id = self.queue_read(&mut batch, handle, &range)?;
                    pending.insert(id, range);
                }
            }
            if pending.is_empty() {
                self.synchronized = true;
                return if eof == Some(written) && ready.is_empty() {
                    Ok(written)
                } else {
                    Err(invalid("Incomplete SFTP file download"))
                };
            }
            if !batch.is_empty() {
                self.synchronized = false;
                timeout(PACKET_TIMEOUT, self.writer.write_all(&batch)).await??;
                batch.clear();
            }
            let buffer = std::mem::take(&mut receive_buffer);
            let response = timeout(PACKET_TIMEOUT, self.receive_into(buffer)).await??;
            let mut range = pending
                .remove(&response.id())
                .ok_or_else(|| invalid("Unexpected SFTP response ID"))?;
            if response.kind == STATUS && response.status()?.0 == EOF {
                eof = Some(eof.map_or(range.offset, |end| end.min(range.offset)));
                if written > range.offset {
                    return Err(invalid("SFTP sent file data past EOF"));
                }
                receive_buffer = response.packet;
            } else {
                let length = response.expect(DATA)?.string()?.len();
                if length == 0 || length > range.length as usize {
                    return Err(invalid("Invalid SFTP file data"));
                }
                if probing {
                    // Probe before filling the window because servers can return less data
                    // than the read limit they advertise.
                    let actual = length as u32;
                    if actual < read_size {
                        read_size = actual.max(DEFAULT_READ_SIZE);
                        range.length = actual;
                        next_read = range.offset + u64::from(actual);
                    }
                    if actual == self.download_read_size
                        || (actual >= DEFAULT_READ_SIZE
                            && size_hint.is_some_and(|size| size > next_read))
                    {
                        self.download_read_size = read_size;
                        self.download_read_probed = true;
                    }
                    capacity = read_capacity(read_size);
                    probing = false;
                }
                if size_hint == Some(range.offset) {
                    size_hint = None;
                }
                ready.insert(range.offset, (range.length, response));
            }
            while let Some((length, response)) = ready.remove(&written) {
                let data = response.expect(DATA)?.string()?;
                let end = written + data.len() as u64;
                if eof.is_some_and(|eof| end > eof) {
                    return Err(invalid("SFTP sent file data past EOF"));
                }
                match &mut destination {
                    ReadDestination::Download(file, progress) => {
                        file.write(data).await?;
                        let mut progress = progress.lock().unwrap();
                        progress.bytes = progress.bytes.saturating_add(data.len() as u64);
                    }
                    ReadDestination::Memory { bytes, limit } => {
                        if end > *limit as u64 {
                            // Drain the bounded read window so callers can close and clean up.
                            while !pending.is_empty() {
                                let response = timeout(PACKET_TIMEOUT, self.receive()).await??;
                                if pending.remove(&response.id()).is_none() {
                                    return Err(invalid("Unexpected SFTP response ID"));
                                }
                            }
                            self.synchronized = true;
                            return Err(invalid(
                                "The remote file exceeds the read limit. Use Download to save a copy.",
                            ));
                        }
                        bytes.extend_from_slice(data);
                    }
                }
                receive_buffer = response.packet;
                let range_end = written + length as u64;
                written = end;
                let remaining = eof.map_or(range_end, |eof| eof.min(range_end)) - written;
                if remaining > 0 {
                    // A short DATA packet leaves a gap before the next scheduled range.
                    retry = Some(ReadRange {
                        offset: written,
                        length: remaining as u32,
                    });
                    break;
                }
            }
        }
    }

    fn queue_read(
        &mut self,
        batch: &mut Vec<u8>,
        handle: &[u8],
        range: &ReadRange,
    ) -> io::Result<u32> {
        let mut read = [0; 12];
        read[..8].copy_from_slice(&range.offset.to_be_bytes());
        read[8..].copy_from_slice(&range.length.to_be_bytes());
        self.queue_request(batch, READ, handle, &read)
    }
}

pub(super) fn rename_target(destination: &[u8]) -> Vec<u8> {
    let mut target = Vec::with_capacity(4 + destination.len());
    target.extend_from_slice(&(destination.len() as u32).to_be_bytes());
    target.extend_from_slice(destination);
    target
}

async fn download_location(path: &Path) -> io::Result<PathBuf> {
    let directory = fs::canonicalize(path).await?;
    if !fs::metadata(&directory).await?.is_dir() {
        return Err(invalid("The local destination must be a directory"));
    }
    Ok(directory)
}

fn download_path_label(path: &Path) -> String {
    // Keep the canonical path for I/O. Only drive and UNC paths have a familiar short form.
    let mut label = path.to_string_lossy().into_owned();
    if let Some(Component::Prefix(prefix)) = path.components().next() {
        match prefix.kind() {
            Prefix::VerbatimDisk(_) => label.replace_range(..r"\\?\".len(), ""),
            Prefix::VerbatimUNC(..) => label.replace_range(..r"\\?\UNC\".len(), r"\\"),
            _ => {}
        }
    }
    label
}

fn download_notice(notice: String, skipped: usize) -> String {
    if skipped == 0 {
        notice
    } else {
        format!("{notice} · {skipped} links or special files skipped")
    }
}

async fn check_download_destination(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path).await {
        Ok(_) => Err(io::Error::new(
            ErrorKind::AlreadyExists,
            format!("Local item already exists: {}", download_path_label(path)),
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn local_name(name: &[u8]) -> io::Result<OsString> {
    if !valid_entry_name(name) {
        return Err(invalid("Invalid remote file name"));
    }
    #[cfg(unix)]
    let name = {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(name.to_vec())
    };
    #[cfg(not(unix))]
    let name = {
        let name = std::str::from_utf8(name)
            .map_err(|_| invalid("The local filesystem requires a Unicode name"))?;
        if cfg!(windows) && !valid_windows_name(name) {
            return Err(io::Error::other(format!(
                "Invalid Windows file name: {}",
                path_label(name.as_bytes())
            )));
        }
        OsString::from(name)
    };
    let mut components = Path::new(&name).components();
    if !matches!(components.next(), Some(Component::Normal(component)) if component == name.as_os_str())
        || components.next().is_some()
    {
        return Err(invalid("A remote name cannot be used as a local file name"));
    }
    Ok(name)
}

#[cfg(not(unix))]
pub(crate) fn valid_windows_name(name: &str) -> bool {
    if name.ends_with([' ', '.'])
        || name
            .chars()
            .any(|ch| ch.is_control() || "<>:\"/\\|?*".contains(ch))
    {
        return false;
    }
    let first = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    if matches!(
        first.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return false;
    }
    !first
        .strip_prefix("COM")
        .or_else(|| first.strip_prefix("LPT"))
        .is_some_and(|id| {
            matches!(
                id,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}
