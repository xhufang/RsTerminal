use crate::i18n::{tr, tr_format};

use std::borrow::Cow;
use std::collections::{HashSet, VecDeque};
use std::ffi::OsString;
use std::future::Future;
use std::io::{self, ErrorKind, Write};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::Mutex;

use tokio::fs;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinHandle, spawn_blocking};

use super::conflict::{
    ConflictChoice, Conflicts, DestinationChange, FileInfo, TransferItems, TransferPath,
};
use super::operations::{ATTRS, LSTAT, OPEN, STAT};
#[cfg(not(unix))]
use super::path_label;
use super::read::{OPEN_READ, ReadDestination};
use super::{
    CLOSE, DownloadDestination, FileItem, FileNotice, HANDLE, Kind, MAX_LISTING_READS, OPEN_DIR,
    READ_DIR, Response, STATUS, Sftp, TransferProgress, TransferTotal, invalid, join,
    valid_entry_name,
};

const FSTAT: u8 = 8;
const MAX_BATCH_ITEMS: usize = 32;
const SMALL_FILE_SIZE: u64 = 128 * 1024;
const WRITE_BUFFER_SIZE: usize = 1024 * 1024;
const DOWNLOAD_WRITE_QUEUE: usize = 4;

fn download_cancelled() -> io::Error {
    io::Error::new(ErrorKind::Interrupted, tr("Download canceled"))
}

struct DownloadControl(Option<oneshot::Receiver<()>>);

impl DownloadControl {
    async fn cancelled(&mut self) {
        if let Some(signal) = &mut self.0 {
            let _ = signal.await;
            self.0 = None;
        }
    }

    // Interrupt network and preparation work, never detach a blocking writer.
    async fn run<T>(&mut self, operation: impl Future<Output = io::Result<T>>) -> io::Result<T> {
        tokio::select! {
            biased;
            _ = self.cancelled() => Err(download_cancelled()),
            result = operation => result,
        }
    }
}

struct DownloadEntry {
    root: usize,
    remote: Vec<u8>,
    local: PathBuf,
    kind: Kind,
    size: Option<u64>,
    replace: Option<LocalVersion>,
}

struct OpenDirectory {
    entry: DownloadEntry,
    handle: Vec<u8>,
    reads: usize,
}

struct DownloadPlan {
    queue: DownloadQueue,
    limit: usize,
    had_conflict: bool,
    count: Option<usize>,
    destination: String,
    skipped: usize,
}

#[derive(Default)]
struct DownloadQueue {
    items: TransferItems,
    directories: Vec<DownloadEntry>,
    files: VecDeque<DownloadEntry>,
    found: usize,
    skipped: usize,
}

impl DownloadQueue {
    fn push(&mut self, entry: DownloadEntry) {
        if entry.kind == Kind::Directory {
            self.directories.push(entry);
        } else {
            self.found += 1;
            self.files.push_back(entry);
        }
    }

    fn take_files(&mut self, available: usize) -> Vec<DownloadEntry> {
        if available == 0 || self.files.is_empty() {
            return Vec::new();
        }
        // Keep a full disk buffer and the entire network window for large files.
        let count = self
            .files
            .iter()
            .take(available)
            .take_while(|file| file.size.is_none_or(|size| size <= SMALL_FILE_SIZE))
            .count()
            .max(1);
        self.files.drain(..count).collect()
    }

    fn report(
        &self,
        progress: &Mutex<TransferProgress>,
        active: &[OpenDirectory],
        batch: &[DownloadEntry],
    ) {
        let mut progress = progress.lock().unwrap();
        if !active.is_empty() || !self.directories.is_empty() {
            progress.total = TransferTotal::Scanning(self.found);
        } else if matches!(
            progress.total,
            TransferTotal::Scanning(_) | TransferTotal::Calculating
        ) || (self.files.is_empty() && progress.total == TransferTotal::Unavailable)
        {
            let total = batch
                .iter()
                .chain(&self.files)
                .try_fold(progress.bytes, |sum, file| sum.checked_add(file.size?));
            progress.set_total(total);
        }
    }
}

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin> Sftp<R, W> {
    async fn plan_download(
        &mut self,
        parent: &[u8],
        items: &[FileItem],
        destination: &DownloadDestination,
        progress: &Mutex<TransferProgress>,
        conflicts: &mut Conflicts<'_>,
    ) -> io::Result<DownloadPlan> {
        let (directory, save_as) = match destination {
            DownloadDestination::IntoDirectory(directory) => (directory.as_path(), None),
            DownloadDestination::SaveAs(file) => {
                if items.len() != 1 {
                    return Err(invalid(tr("Choose a local folder for the selected items")));
                }
                let (Some(directory), Some(name)) = (file.parent(), file.file_name()) else {
                    return Err(invalid(tr("Choose a name for the local file")));
                };
                (directory, Some(name))
            }
        };
        let directory = download_location(directory).await?;
        let mut queue = DownloadQueue {
            items: conflicts.items.clone(),
            ..DownloadQueue::default()
        };
        let mut limit = MAX_BATCH_ITEMS;
        let mut single_path = None;
        let mut skipped = 0;
        let mut had_conflict = false;
        let mut reserved = HashSet::new();
        for item in items {
            let name = match save_as {
                Some(name) => name.to_owned(),
                None => local_name(&item.name)?,
            };
            if !reserved.insert(name_key(&name)) {
                return Err(invalid(tr(
                    "Multiple remote items map to the same local name",
                )));
            }
        }
        // Validate every selected destination before creating any local output.
        for (batch, group) in items.chunks(MAX_BATCH_ITEMS).enumerate() {
            let paths: Vec<_> = group.iter().map(|item| join(parent, &item.name)).collect();
            let outputs = group
                .iter()
                .map(|item| {
                    let name = match save_as {
                        Some(name) => name.to_owned(),
                        None => local_name(&item.name)?,
                    };
                    Ok(directory.join(name))
                })
                .collect::<io::Result<Vec<_>>>()?;
            let check = async move {
                spawn_blocking(move || {
                    outputs
                        .into_iter()
                        .map(|path| Ok((existing_file(&path)?, path)))
                        .collect::<io::Result<Vec<_>>>()
                })
                .await
                .map_err(io::Error::other)?
            };
            let lookup = self.request_with_read_limits(
                paths.iter().map(|path| (LSTAT, path.as_slice(), &[][..])),
            );
            let (outputs, (handles, replies)) = tokio::try_join!(check, lookup)?;
            limit = limit.min(handles);
            let mut selected = Vec::with_capacity(group.len());
            for (offset, ((remote, (existing, mut local)), reply)) in
                paths.into_iter().zip(outputs).zip(replies).enumerate()
            {
                let index = batch * MAX_BATCH_ITEMS + offset;
                let metadata = reply.expect(ATTRS)?.attributes(b"")?;
                let kind = Kind::from_mode(metadata.mode);
                if !matches!(kind, Kind::Directory | Kind::File | Kind::Link) {
                    return Err(invalid(tr(
                        "Only regular files and directories can be downloaded",
                    )));
                }
                if kind == Kind::Directory && save_as.is_some() {
                    return Err(invalid(tr("The remote item is now a directory")));
                }
                let mut replace = None;
                if let Some(existing) = existing {
                    had_conflict = true;
                    let version = LocalVersion::read(&existing);
                    let blocked = if kind != Kind::File || version.is_none() {
                        Some(tr(
                            "Only writable regular files with known modification times can be replaced.",
                        ))
                    } else {
                        None
                    };
                    let choice = conflicts
                        .choose(
                            local_path_label(&local).into_owned(),
                            FileInfo::remote(&metadata),
                            FileInfo::local(&existing),
                            blocked,
                        )
                        .await?;
                    match choice {
                        ConflictChoice::Skip => {
                            conflicts.record(index, DestinationChange::Skipped);
                            skipped += 1;
                            continue;
                        }
                        ConflictChoice::Replace => replace = version,
                        ConflictChoice::KeepBoth => {
                            local = unused_path(&local, kind, &mut reserved, conflicts).await?;
                            let output = local_path_label(&local).into_owned();
                            conflicts.record(index, DestinationChange::Renamed(output));
                        }
                    }
                }
                if items.len() == 1 {
                    single_path = Some(local.clone());
                }
                selected.push(DownloadEntry {
                    root: index,
                    remote,
                    local,
                    kind,
                    size: metadata.size,
                    replace,
                });
            }
            // Reject unsupported link targets before starting other selections.
            self.resolve_download_links(&mut selected, progress).await?;
            for entry in selected {
                queue.push(entry);
            }
        }

        conflicts.report_destinations();
        Ok(DownloadPlan {
            queue,
            limit,
            had_conflict,
            count: single_path.is_none().then_some(items.len() - skipped),
            destination: local_path_label(single_path.as_deref().unwrap_or(&directory))
                .into_owned(),
            skipped,
        })
    }

    pub(super) async fn download_items(
        &mut self,
        parent: &[u8],
        items: &[FileItem],
        destination: &DownloadDestination,
        cancelled: oneshot::Receiver<()>,
        progress: &Mutex<TransferProgress>,
        conflicts: &mut Conflicts<'_>,
    ) -> io::Result<FileNotice> {
        let mut control = DownloadControl(Some(cancelled));
        let DownloadPlan {
            mut queue,
            limit,
            had_conflict,
            count,
            destination,
            skipped,
        } = control
            .run(self.plan_download(parent, items, destination, progress, conflicts))
            .await?;
        let mut active: Vec<OpenDirectory> = Vec::new();
        let directory_limit = limit.saturating_sub(1).clamp(1, MAX_LISTING_READS / 2);
        // A conflict prompt can leave the initial remote metadata stale.
        let mut fresh = !had_conflict && queue.directories.is_empty() && queue.files.len() <= limit;
        while !queue.directories.is_empty() || !active.is_empty() || !queue.files.is_empty() {
            // Start walking children before a wide parent listing reaches EOF.
            if active.len() < directory_limit
                && !queue.directories.is_empty()
                && queue.files.is_empty()
            {
                let count = (directory_limit - active.len()).min(queue.directories.len());
                let start = queue.directories.len() - count;
                active.extend(
                    self.open_directories(queue.directories.split_off(start), &mut control)
                        .await?,
                );
                let max_reads = MAX_LISTING_READS / active.len();
                for dir in &mut active {
                    dir.reads = dir.reads.min(max_reads);
                }
            }
            // Leave space for at least one file unless the server allows only one
            // handle. In that case finish the directory before opening its files.
            let mut batch = queue.take_files(limit - active.len());
            let read_pages = queue.files.is_empty() || active.len() == limit;
            control
                .run(self.prepare_download_batch(
                    &mut batch,
                    fresh,
                    &mut queue,
                    &mut active,
                    read_pages,
                    progress,
                ))
                .await?;
            fresh = false;
            queue.report(progress, &active, &batch);
            if !batch.is_empty() {
                self.download_batch(
                    &batch,
                    queue.files.is_empty(),
                    progress,
                    &mut control,
                    &queue.items,
                )
                .await?;
            }
        }
        Ok(FileNotice::Downloaded {
            count,
            destination,
            skipped,
            special: queue.skipped,
        })
    }

    async fn open_directories(
        &mut self,
        directories: Vec<DownloadEntry>,
        control: &mut DownloadControl,
    ) -> io::Result<Vec<OpenDirectory>> {
        let requests = directories
            .iter()
            .map(|dir| (dir.remote.as_slice(), &[][..]));
        let replies = control.run(self.request_batch(LSTAT, requests)).await?;
        for reply in replies {
            check_kind(&reply, Kind::Directory)?;
        }
        let handles = control
            .run(self.open_download_handles(OPEN_DIR, &directories))
            .await?;
        let result = spawn_blocking(move || {
            for dir in &directories {
                std::fs::create_dir(&dir.local)?;
            }
            Ok::<_, io::Error>(directories)
        })
        .await
        .map_err(io::Error::other)?;
        let directories = match result {
            Ok(directories) => directories,
            Err(error) => {
                let _ = self.close_download_handles(&handles).await;
                return Err(error);
            }
        };
        Ok(directories
            .into_iter()
            .zip(handles)
            .map(|(entry, handle)| OpenDirectory {
                entry,
                handle,
                reads: 2,
            })
            .collect())
    }

    async fn prepare_download_batch(
        &mut self,
        files: &mut [DownloadEntry],
        fresh: bool,
        queue: &mut DownloadQueue,
        active: &mut Vec<OpenDirectory>,
        read_pages: bool,
        progress: &Mutex<TransferProgress>,
    ) -> io::Result<()> {
        // Fetch the next pages alongside the last batch's pre-open checks. Once
        // a page group fills the queue, stop scanning until its files drain.
        let lookups = files
            .iter()
            .filter(|_| !fresh)
            .map(|file| (LSTAT, file.remote.as_slice(), &[][..]));
        let pages = active.iter().filter(|_| read_pages).flat_map(|dir| {
            std::iter::repeat_n((READ_DIR, dir.handle.as_slice(), &[][..]), dir.reads)
        });
        let mut replies = self.request_group(lookups.chain(pages)).await?.into_iter();
        if !fresh {
            for file in files.iter_mut() {
                let reply = replies.next().unwrap();
                let size = check_kind(&reply, file.kind)?;
                if file.kind == Kind::File && size.is_some() && size != file.size {
                    progress.lock().unwrap().replace_file_size(file.size, size);
                    file.size = size;
                }
            }
            self.resolve_download_links(files, progress).await?;
        }
        if read_pages && !active.is_empty() {
            let mut closed = Vec::new();
            let max_reads = MAX_LISTING_READS / active.len();
            for dir in active.iter_mut() {
                let mut entries = Vec::new();
                for reply in replies.by_ref().take(dir.reads) {
                    if dir.reads != 0 && !reply.append_directory_entries(&mut entries)? {
                        dir.reads = 0;
                    }
                }
                self.queue_children(&dir.entry, entries, queue).await?;
                if dir.reads == 0 {
                    queue.items.finish(dir.entry.root);
                    closed.push(std::mem::take(&mut dir.handle));
                } else {
                    dir.reads = (dir.reads * 2).min(max_reads);
                }
            }
            active.retain(|dir| dir.reads != 0);
            self.close_download_handles(&closed).await?;
        }
        Ok(())
    }

    // Only explicitly selected links may be followed. Descendants are skipped.
    async fn resolve_download_links(
        &mut self,
        files: &mut [DownloadEntry],
        progress: &Mutex<TransferProgress>,
    ) -> io::Result<()> {
        let links: Vec<_> = files
            .iter_mut()
            .filter(|file| file.kind == Kind::Link)
            .collect();
        if !links.is_empty() {
            let requests = links.iter().map(|file| (file.remote.as_slice(), &[][..]));
            let replies = self.request_batch(STAT, requests).await?;
            for (link, reply) in links.into_iter().zip(replies) {
                let metadata = reply.expect(ATTRS)?.attributes(b"")?;
                if Kind::from_mode(metadata.mode) != Kind::File {
                    return Err(invalid(tr(
                        "Only regular files and directories can be downloaded",
                    )));
                }
                progress
                    .lock()
                    .unwrap()
                    .replace_file_size(link.size, metadata.size);
                link.size = metadata.size;
            }
        }
        Ok(())
    }

    async fn queue_children(
        &mut self,
        directory: &DownloadEntry,
        mut entries: Vec<super::Entry>,
        queue: &mut DownloadQueue,
    ) -> io::Result<()> {
        let mut unknown: Vec<_> = entries
            .iter_mut()
            .filter(|entry| entry.kind == Kind::Unknown)
            .collect();
        for group in unknown.chunks_mut(MAX_BATCH_ITEMS) {
            let paths: Vec<_> = group
                .iter()
                .map(|entry| join(&directory.remote, &entry.name))
                .collect();
            let requests = paths.iter().map(|path| (path.as_slice(), &[][..]));
            let replies = self.request_batch(LSTAT, requests).await?;
            for (entry, reply) in group.iter_mut().zip(replies) {
                let metadata = reply.expect(ATTRS)?.attributes(b"")?;
                entry.kind = Kind::from_mode(metadata.mode);
                entry.metadata = metadata;
            }
        }
        for entry in entries {
            if !matches!(entry.kind, Kind::Directory | Kind::File) {
                queue.skipped += 1;
                continue;
            }
            queue.items.add_child(directory.root);
            queue.push(DownloadEntry {
                root: directory.root,
                remote: join(&directory.remote, &entry.name),
                local: directory.local.join(local_name(&entry.name)?),
                kind: entry.kind,
                size: entry.metadata.size,
                replace: None,
            });
        }
        Ok(())
    }

    async fn open_download_handles(
        &mut self,
        kind: u8,
        entries: &[DownloadEntry],
    ) -> io::Result<Vec<Vec<u8>>> {
        let options = if kind == OPEN {
            OPEN_READ.as_slice()
        } else {
            &[]
        };
        let requests = entries
            .iter()
            .map(|entry| (entry.remote.as_slice(), options));
        let responses = self.request_batch(kind, requests).await?;
        let mut handles = Vec::with_capacity(entries.len());
        let mut failure = None;
        for (entry, response) in entries.iter().zip(responses) {
            match response
                .expect(HANDLE)
                .and_then(|mut payload| payload.string())
            {
                Ok(handle) => handles.push(handle.to_vec()),
                Err(error) => {
                    failure.get_or_insert_with(|| {
                        io::Error::new(
                            error.kind(),
                            format!("{}: {error}", super::path_label(&entry.remote)),
                        )
                    });
                }
            }
        }
        if let Some(error) = failure {
            let _ = self.close_download_handles(&handles).await;
            return Err(error);
        }
        Ok(handles)
    }

    async fn close_download_handles(&mut self, handles: &[Vec<u8>]) -> io::Result<()> {
        let requests = handles.iter().map(|handle| (handle.as_slice(), &[][..]));
        for response in self.request_batch(CLOSE, requests).await? {
            response.check_status()?;
        }
        Ok(())
    }

    async fn download_batch(
        &mut self,
        files: &[DownloadEntry],
        last_files: bool,
        progress: &Mutex<TransferProgress>,
        control: &mut DownloadControl,
        items: &TransferItems,
    ) -> io::Result<()> {
        let handles = control.run(self.open_download_handles(OPEN, files)).await?;
        let mut sizes: Vec<_> = files.iter().map(|file| file.size).collect();
        let (mut sink, mut disk) = DownloadWriter::start(files, items.clone());
        let staged = control
            .run(self.stage_download_batch(&handles, &mut sizes, last_files, progress, &mut sink))
            .await;
        let written = match staged {
            Ok(written) => written,
            Err(error) => {
                drop(sink);
                disk.await.map_err(io::Error::other)??;
                return Err(error);
            }
        };
        // Closing the queue stops the next publication. If the last rename
        // already finished, its successful result wins over late cancellation.
        let result = tokio::select! {
            result = &mut disk => result,
            _ = control.cancelled() => {
                drop(sink);
                disk.await
            }
        };
        if !result.map_err(io::Error::other)?? {
            return Err(download_cancelled());
        }
        let mut progress = progress.lock().unwrap();
        for (size, actual) in sizes.into_iter().zip(written) {
            progress.replace_file_size(size, Some(actual));
        }
        Ok(())
    }

    async fn stage_download_batch(
        &mut self,
        handles: &[Vec<u8>],
        sizes: &mut [Option<u64>],
        last_files: bool,
        progress: &Mutex<TransferProgress>,
        sink: &mut DownloadWriter,
    ) -> io::Result<Vec<u64>> {
        let received = async {
            // Reuse the open file handles for any sizes missing from LSTAT.
            let missing: Vec<_> = sizes
                .iter()
                .enumerate()
                .filter_map(|(index, size)| size.is_none().then_some(index))
                .collect();
            if !missing.is_empty() {
                let requests = missing
                    .iter()
                    .map(|&index| (handles[index].as_slice(), &[][..]));
                let replies = self.request_batch(FSTAT, requests).await?;
                for (index, reply) in missing.into_iter().zip(replies) {
                    if reply.kind != STATUS {
                        sizes[index] = reply.expect(ATTRS)?.attributes(b"")?.size;
                    }
                }
                let mut progress = progress.lock().unwrap();
                if last_files && progress.total == TransferTotal::Unavailable {
                    let total = sizes
                        .iter()
                        .try_fold(progress.bytes, |sum, size| sum.checked_add((*size)?));
                    progress.set_total(total);
                }
            }
            self.read_files(
                handles,
                sizes,
                ReadDestination::Download(&mut *sink, progress),
            )
            .await
        }
        .await;
        let close = async {
            if self.is_synchronized() {
                self.close_download_handles(handles).await?;
            }
            Ok::<_, io::Error>(())
        };
        let flush = async {
            if received.is_ok() {
                for index in 0..handles.len() {
                    sink.flush(index).await?;
                }
            }
            Ok::<_, io::Error>(())
        };
        // Overlap the final disk writes with the remote CLOSE round trip.
        let (closed, flushed) = tokio::join!(close, flush);
        let written = received?;
        closed?;
        flushed?;
        sink.blocks
            .send(DownloadBlock::Commit)
            .await
            .map_err(|_| io::Error::other(tr("The local download writer stopped")))?;
        Ok(written)
    }
}

fn check_kind(response: &Response, expected: Kind) -> io::Result<Option<u64>> {
    let metadata = response.expect(ATTRS)?.attributes(b"")?;
    if Kind::from_mode(metadata.mode) != expected {
        return Err(invalid(tr(
            "A remote item changed type while preparing the download",
        )));
    }
    Ok(metadata.size)
}

enum DownloadBlock {
    Data(usize, Vec<u8>),
    Commit,
}

pub(super) struct DownloadWriter {
    blocks: mpsc::Sender<DownloadBlock>,
    recycled: mpsc::Receiver<Vec<u8>>,
    partial: Vec<Vec<u8>>,
    block_size: usize,
}

impl DownloadWriter {
    fn start(
        files: &[DownloadEntry],
        items: TransferItems,
    ) -> (Self, JoinHandle<io::Result<bool>>) {
        let outputs: Vec<_> = files
            .iter()
            .map(|file| (file.local.clone(), file.replace, file.root))
            .collect();
        let (blocks, mut queued) = mpsc::channel(DOWNLOAD_WRITE_QUEUE);
        let (recycle, recycled) = mpsc::channel(DOWNLOAD_WRITE_QUEUE);
        // A single worker owns all temporary files in a batch. Dropping the
        // transfer without a successful CLOSE never publishes an incomplete file.
        let disk = spawn_blocking(move || {
            let mut temporary = Vec::with_capacity(outputs.len());
            for (output, _, _) in &outputs {
                if queued.is_closed() {
                    return Ok(false);
                }
                let parent = output
                    .parent()
                    .ok_or_else(|| invalid(tr("Invalid local destination")))?;
                temporary.push(tempfile::NamedTempFile::new_in(parent)?);
            }
            loop {
                match queued.blocking_recv() {
                    Some(DownloadBlock::Data(index, mut block)) => {
                        if queued.is_closed() {
                            return Ok(false);
                        }
                        temporary[index].write_all(&block)?;
                        block.clear();
                        let _ = recycle.try_send(block);
                    }
                    Some(DownloadBlock::Commit) => break,
                    None => return Ok(false),
                }
            }
            for (file, (output, replace, root)) in temporary.into_iter().zip(outputs) {
                let temporary = file.into_temp_path();
                if let Some(version) = replace {
                    let current = std::fs::symlink_metadata(&output)?;
                    if LocalVersion::read(&current) != Some(version) {
                        return Err(io::Error::other(tr_format!(
                            "Local file changed before replacement: {}",
                            "替换前本地文件已发生变化：{}",
                            local_path_label(&output)
                        )));
                    }
                }
                if queued.is_closed() {
                    return Ok(false);
                }
                if replace.is_some() {
                    temporary.persist(output).map_err(|error| error.error)?;
                } else {
                    temporary
                        .persist_noclobber(output)
                        .map_err(|error| error.error)?;
                }
                items.finish(root);
            }
            Ok(true)
        });
        let capacity = WRITE_BUFFER_SIZE / files.len();
        let block_size = files
            .iter()
            .map(|file| {
                file.size
                    .unwrap_or(capacity as u64)
                    .clamp(8192, capacity as u64) as usize
            })
            .max()
            .unwrap_or(capacity);
        let writer = Self {
            blocks,
            recycled,
            partial: vec![Vec::new(); files.len()],
            block_size,
        };
        (writer, disk)
    }

    pub(super) async fn write(&mut self, index: usize, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let block = &mut self.partial[index];
            if block.capacity() == 0 {
                *block = self
                    .recycled
                    .try_recv()
                    .unwrap_or_else(|_| Vec::with_capacity(self.block_size));
            }
            let length = data.len().min(self.block_size - block.len());
            let (head, tail) = data.split_at(length);
            block.extend_from_slice(head);
            if block.len() == self.block_size {
                self.flush(index).await?;
            }
            data = tail;
        }
        Ok(())
    }

    async fn flush(&mut self, index: usize) -> io::Result<()> {
        if !self.partial[index].is_empty() {
            self.blocks
                .send(DownloadBlock::Data(
                    index,
                    std::mem::take(&mut self.partial[index]),
                ))
                .await
                .map_err(|_| {
                    io::Error::new(
                        ErrorKind::BrokenPipe,
                        tr("The local download writer stopped"),
                    )
                })?;
        }
        Ok(())
    }
}

async fn download_location(path: &Path) -> io::Result<PathBuf> {
    let directory = fs::canonicalize(path).await?;
    if !fs::metadata(&directory).await?.is_dir() {
        return Err(invalid(tr("The local destination must be a directory")));
    }
    Ok(directory)
}

pub(crate) fn local_path_label(path: &Path) -> Cow<'_, str> {
    // Match canonical drive and UNC paths to their picker forms without changing I/O paths.
    let mut label = path.to_string_lossy();
    if let Some(Component::Prefix(prefix)) = path.components().next() {
        match prefix.kind() {
            Prefix::VerbatimDisk(_) => label.to_mut().replace_range(..r"\\?\".len(), ""),
            Prefix::VerbatimUNC(..) => label.to_mut().replace_range(..r"\\?\UNC\".len(), r"\\"),
            _ => {}
        }
    }
    label
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct LocalVersion {
    size: u64,
    modified: std::time::SystemTime,
    created: Option<std::time::SystemTime>,
}

impl LocalVersion {
    fn read(metadata: &std::fs::Metadata) -> Option<Self> {
        if !metadata.is_file() || metadata.permissions().readonly() {
            return None;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if metadata.file_attributes() & 0x400 != 0 {
                return None; // FILE_ATTRIBUTE_REPARSE_POINT
            }
        }
        Some(Self {
            size: metadata.len(),
            modified: metadata.modified().ok()?,
            created: metadata.created().ok(),
        })
    }
}

fn existing_file(path: &Path) -> io::Result<Option<std::fs::Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn name_key(name: &std::ffi::OsStr) -> OsString {
    if cfg!(windows) {
        name.to_string_lossy().to_lowercase().into()
    } else {
        name.to_owned()
    }
}

async fn unused_path(
    path: &Path,
    kind: Kind,
    reserved: &mut HashSet<OsString>,
    conflicts: &Conflicts<'_>,
) -> io::Result<PathBuf> {
    let directory = kind == Kind::Directory;
    let stem = if directory {
        path.file_name()
    } else {
        path.file_stem()
    }
    .ok_or_else(|| invalid(tr("Invalid local file name")))?;
    for number in 1..=10_000 {
        let mut name = stem.to_owned();
        name.push(format!(" ({number})"));
        if !directory && let Some(extension) = path.extension() {
            name.push(".");
            name.push(extension);
        }
        let key = name_key(&name);
        if reserved.contains(&key) {
            continue;
        }
        let candidate = path.with_file_name(name);
        let available = async {
            match fs::symlink_metadata(&candidate).await {
                Ok(_) => Ok(false),
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(true),
                Err(error) => Err(error),
            }
        };
        if conflicts
            .reserve(TransferPath::Local(candidate.clone()), available)
            .await?
        {
            reserved.insert(key);
            return Ok(candidate);
        }
    }
    Err(invalid(tr("Could not find an available local file name")))
}

fn local_name(name: &[u8]) -> io::Result<OsString> {
    if !valid_entry_name(name) {
        return Err(invalid(tr("Invalid remote file name")));
    }
    #[cfg(unix)]
    let name = {
        use std::os::unix::ffi::OsStringExt;
        OsString::from_vec(name.to_vec())
    };
    #[cfg(not(unix))]
    let name = {
        let name = std::str::from_utf8(name)
            .map_err(|_| invalid(tr("The local filesystem requires a Unicode name")))?;
        if cfg!(windows) && !valid_windows_name(name) {
            return Err(io::Error::other(tr_format!(
                "Invalid Windows file name: {}",
                "Windows 文件名无效：{}",
                path_label(name.as_bytes())
            )));
        }
        OsString::from(name)
    };
    let mut components = Path::new(&name).components();
    if !matches!(components.next(), Some(Component::Normal(component)) if component == name.as_os_str())
        || components.next().is_some()
    {
        return Err(invalid(tr(
            "A remote name cannot be used as a local file name",
        )));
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
