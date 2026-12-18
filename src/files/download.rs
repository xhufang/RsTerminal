use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{self, ErrorKind, Write};
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::Mutex;

use tokio::fs;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio::task::{JoinHandle, spawn_blocking};

use super::operations::{ATTRS, LSTAT, OPEN, STAT};
#[cfg(not(unix))]
use super::path_label;
use super::read::{OPEN_READ, ReadDestination};
use super::{
    CLOSE, DownloadDestination, FileItem, HANDLE, Kind, MAX_LISTING_READS, OPEN_DIR, READ_DIR,
    Response, STATUS, Sftp, TransferProgress, TransferTotal, invalid, join, valid_entry_name,
};

const FSTAT: u8 = 8;
const MAX_BATCH_ITEMS: usize = 32;
const SMALL_FILE_SIZE: u64 = 128 * 1024;
const WRITE_BUFFER_SIZE: usize = 1024 * 1024;
const DOWNLOAD_WRITE_QUEUE: usize = 4;

struct DownloadEntry {
    remote: Vec<u8>,
    local: PathBuf,
    kind: Kind,
    size: Option<u64>,
}

struct OpenDirectory {
    entry: DownloadEntry,
    handle: Vec<u8>,
    reads: usize,
}

#[derive(Default)]
struct DownloadQueue {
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
    pub(super) async fn download_items(
        &mut self,
        parent: &[u8],
        items: &[FileItem],
        destination: &DownloadDestination,
        progress: &Mutex<TransferProgress>,
    ) -> io::Result<String> {
        let (directory, save_as) = match destination {
            DownloadDestination::IntoDirectory(directory) => (directory.as_path(), None),
            DownloadDestination::SaveAs(file) => {
                if items.len() != 1 {
                    return Err(invalid("Choose a local folder for the selected items"));
                }
                let (Some(directory), Some(name)) = (file.parent(), file.file_name()) else {
                    return Err(invalid("Choose a name for the local file"));
                };
                (directory, Some(name))
            }
        };
        let directory = download_location(directory).await?;
        let mut queue = DownloadQueue::default();
        let mut limit = MAX_BATCH_ITEMS;
        let mut single_path = None;
        // Validate every selected destination before creating any local output.
        for group in items.chunks(MAX_BATCH_ITEMS) {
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
                    for path in &outputs {
                        check_download_destination(path)?;
                    }
                    Ok::<_, io::Error>(outputs)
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
            for ((remote, local), reply) in paths.into_iter().zip(outputs).zip(replies) {
                let metadata = reply.expect(ATTRS)?.attributes(b"")?;
                let kind = Kind::from_mode(metadata.mode);
                if !matches!(kind, Kind::Directory | Kind::File | Kind::Link) {
                    return Err(invalid(
                        "Only regular files and directories can be downloaded",
                    ));
                }
                if kind == Kind::Directory && save_as.is_some() {
                    return Err(invalid("The remote item is now a directory"));
                }
                if items.len() == 1 {
                    single_path = Some(local.clone());
                }
                selected.push(DownloadEntry {
                    remote,
                    local,
                    kind,
                    size: metadata.size,
                });
            }
            // Reject unsupported link targets before starting other selections.
            self.resolve_download_links(&mut selected, progress).await?;
            for entry in selected {
                queue.push(entry);
            }
        }

        let mut active: Vec<OpenDirectory> = Vec::new();
        let directory_limit = limit.saturating_sub(1).clamp(1, MAX_LISTING_READS / 2);
        let mut fresh = queue.directories.is_empty() && queue.files.len() <= limit;
        while !queue.directories.is_empty() || !active.is_empty() || !queue.files.is_empty() {
            // Start walking children before a wide parent listing reaches EOF.
            if active.len() < directory_limit
                && !queue.directories.is_empty()
                && queue.files.is_empty()
            {
                let count = (directory_limit - active.len()).min(queue.directories.len());
                let start = queue.directories.len() - count;
                active.extend(
                    self.open_directories(queue.directories.split_off(start))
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
            self.prepare_download_batch(
                &mut batch,
                fresh,
                &mut queue,
                &mut active,
                read_pages,
                progress,
            )
            .await?;
            fresh = false;
            queue.report(progress, &active, &batch);
            if !batch.is_empty() {
                self.download_batch(&batch, queue.files.is_empty(), progress)
                    .await?;
            }
        }
        let notice = match single_path {
            Some(output) => format!("Downloaded to {}", download_path_label(&output)),
            None => format!(
                "Downloaded {} items to {}",
                items.len(),
                download_path_label(&directory)
            ),
        };
        Ok(download_notice(notice, queue.skipped))
    }

    async fn open_directories(
        &mut self,
        directories: Vec<DownloadEntry>,
    ) -> io::Result<Vec<OpenDirectory>> {
        let requests = directories
            .iter()
            .map(|dir| (dir.remote.as_slice(), &[][..]));
        let replies = self.request_batch(LSTAT, requests).await?;
        for reply in replies {
            check_kind(&reply, Kind::Directory)?;
        }
        let handles = self.open_download_handles(OPEN_DIR, &directories).await?;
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
                    return Err(invalid(
                        "Only regular files and directories can be downloaded",
                    ));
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
            queue.push(DownloadEntry {
                remote: join(&directory.remote, &entry.name),
                local: directory.local.join(local_name(&entry.name)?),
                kind: entry.kind,
                size: entry.metadata.size,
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
    ) -> io::Result<()> {
        let handles = self.open_download_handles(OPEN, files).await?;
        let mut sizes: Vec<_> = files.iter().map(|file| file.size).collect();
        let (mut sink, disk) = DownloadWriter::start(files);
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
                &handles,
                &sizes,
                ReadDestination::Download(&mut sink, progress),
            )
            .await
        }
        .await;
        let close = async {
            if self.is_synchronized() {
                self.close_download_handles(&handles).await?;
            }
            Ok::<_, io::Error>(())
        };
        let flush = async {
            if received.is_ok() {
                for index in 0..files.len() {
                    sink.flush(index).await?;
                }
            }
            Ok::<_, io::Error>(())
        };
        // Overlap the final disk writes with the remote CLOSE round trip.
        let (closed, flushed) = tokio::join!(close, flush);
        if received.is_ok() && closed.is_ok() && flushed.is_ok() {
            let _ = sink.blocks.send(DownloadBlock::Commit).await;
        } else {
            drop(sink);
        }
        disk.await.map_err(io::Error::other)??;
        let written = received?;
        closed?;
        flushed?;
        let mut progress = progress.lock().unwrap();
        for (size, actual) in sizes.into_iter().zip(written) {
            progress.replace_file_size(size, Some(actual));
        }
        Ok(())
    }
}

fn check_kind(response: &Response, expected: Kind) -> io::Result<Option<u64>> {
    let metadata = response.expect(ATTRS)?.attributes(b"")?;
    if Kind::from_mode(metadata.mode) != expected {
        return Err(invalid(
            "A remote item changed type while preparing the download",
        ));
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
    fn start(files: &[DownloadEntry]) -> (Self, JoinHandle<io::Result<()>>) {
        let outputs: Vec<_> = files.iter().map(|file| file.local.clone()).collect();
        let (blocks, mut queued) = mpsc::channel(DOWNLOAD_WRITE_QUEUE);
        let (recycle, recycled) = mpsc::channel(DOWNLOAD_WRITE_QUEUE);
        // A single worker owns all temporary files in a batch. Dropping the
        // transfer without a successful CLOSE never publishes an incomplete file.
        let disk = spawn_blocking(move || {
            let mut temporary = Vec::with_capacity(outputs.len());
            for output in &outputs {
                if queued.is_closed() {
                    return Ok(());
                }
                let parent = output
                    .parent()
                    .ok_or_else(|| invalid("Invalid local destination"))?;
                temporary.push(tempfile::NamedTempFile::new_in(parent)?);
            }
            loop {
                match queued.blocking_recv() {
                    Some(DownloadBlock::Data(index, mut block)) => {
                        temporary[index].write_all(&block)?;
                        block.clear();
                        let _ = recycle.try_send(block);
                    }
                    Some(DownloadBlock::Commit) => break,
                    None => return Ok(()),
                }
            }
            for (file, output) in temporary.into_iter().zip(outputs) {
                // The sender stays alive until this worker finishes, unless the
                // user cancels the download while the batch is being published.
                if queued.is_closed() {
                    break;
                }
                file.into_temp_path()
                    .persist_noclobber(output)
                    .map_err(|error| error.error)?;
            }
            Ok(())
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
                    io::Error::new(ErrorKind::BrokenPipe, "The local download writer stopped")
                })?;
        }
        Ok(())
    }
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

fn check_download_destination(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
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
