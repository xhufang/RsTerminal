use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio::task::spawn_blocking;
use tokio::time::timeout;
use uuid::Uuid;

use super::operations::{
    ATTRS, EXTENDED, EXTENDED_REPLY, LSTAT, OPEN, REMOVE_DIR, RENAME, rename_target,
};
use super::{
    ATTR_PERMISSIONS, CLOSE, HANDLE, Kind, LIMITS_EXTENSION, MAKE_DIR, MAX_PACKET, NO_SUCH_FILE,
    PACKET_TIMEOUT, Response, STATUS, Sftp, TransferProgress, invalid, join, path_label,
    valid_entry_name,
};

const WRITE: u8 = 6;
pub(super) const OPEN_UPLOAD: u32 = 2 | 8 | 32; // WRITE | CREAT | EXCL
const MAX_BATCH_ITEMS: usize = 32;
const DEFAULT_WRITE_SIZE: usize = 32 * 1024;
const UPLOAD_WINDOW: usize = 16 * 1024 * 1024;
const MAX_PENDING_WRITES: usize = 512;
const LOCAL_READ_SIZE: usize = 1024 * 1024;

fn write_header(offset: u64, length: usize) -> [u8; 12] {
    let mut header = [0; 12];
    header[..8].copy_from_slice(&offset.to_be_bytes());
    header[8..].copy_from_slice(&(length as u32).to_be_bytes());
    header
}

struct UploadFile {
    local: PathBuf,
    relative: Vec<u8>,
    size: u64,
}

struct UploadPlan {
    roots: Vec<Vec<u8>>,
    directories: Vec<Vec<Vec<u8>>>,
    files: Vec<UploadFile>,
    total: Option<u64>,
}

impl UploadPlan {
    async fn read(
        sources: Vec<PathBuf>,
        cancelled: &mut oneshot::Receiver<()>,
    ) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let scan_stop = stop.clone();
        let scan = spawn_blocking(move || Self::scan(sources, &scan_stop));
        tokio::select! {
            _ = cancelled => {
                stop.store(true, Ordering::Relaxed);
                Err(upload_cancelled())
            }
            result = scan => result.map_err(io::Error::other)?,
        }
    }

    fn scan(sources: Vec<PathBuf>, stop: &AtomicBool) -> io::Result<Self> {
        if sources.is_empty() {
            return Err(invalid("Choose files or folders to upload"));
        }
        let mut plan = Self {
            roots: Vec::with_capacity(sources.len()),
            directories: Vec::new(),
            files: Vec::new(),
            total: Some(0),
        };
        let mut roots = HashSet::new();
        let mut pending = Vec::new();
        for path in sources {
            if stop.load(Ordering::Relaxed) {
                return Err(upload_cancelled());
            }
            let name = upload_name(&path)?;
            if !path.is_absolute() || !roots.insert(name.clone()) {
                return Err(invalid("Invalid or duplicate upload source"));
            }
            let metadata =
                fs::symlink_metadata(&path).map_err(|error| local_error(&path, error))?;
            plan.roots.push(name.clone());
            pending.push((path, name, 0usize, metadata));
        }
        pending.reverse();
        while let Some((path, relative, depth, metadata)) = pending.pop() {
            if stop.load(Ordering::Relaxed) {
                return Err(upload_cancelled());
            }
            let scan = || -> io::Result<()> {
                if metadata.is_dir() {
                    for entry in fs::read_dir(&path)? {
                        if stop.load(Ordering::Relaxed) {
                            return Err(upload_cancelled());
                        }
                        let entry = entry?;
                        let child = entry.path();
                        let name = upload_name(&child)?;
                        let metadata = entry
                            .metadata()
                            .map_err(|error| local_error(&child, error))?;
                        pending.push((child, join(&relative, &name), depth + 1, metadata));
                    }
                    if plan.directories.len() <= depth {
                        plan.directories.resize_with(depth + 1, Vec::new);
                    }
                    plan.directories[depth].push(relative);
                } else if metadata.is_file() {
                    let size = metadata.len();
                    plan.total = plan.total.and_then(|total| total.checked_add(size));
                    plan.files.push(UploadFile {
                        local: path.clone(),
                        relative,
                        size,
                    });
                } else {
                    return Err(invalid(
                        "Only regular files and directories can be uploaded",
                    ));
                }
                Ok(())
            };
            scan().map_err(|error| local_error(&path, error))?;
        }
        Ok(plan)
    }
}

fn upload_name(path: &Path) -> io::Result<Vec<u8>> {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| valid_entry_name(name.as_bytes()) && !name.contains('\\'))
        .map(|name| name.as_bytes().to_vec())
        .ok_or_else(|| invalid("The local item has no valid SFTP file name"))
}

struct UploadLimits {
    packet: usize,
    write: usize,
    handles: usize,
}

impl Default for UploadLimits {
    fn default() -> Self {
        Self {
            packet: 34_000,
            write: DEFAULT_WRITE_SIZE,
            handles: MAX_BATCH_ITEMS,
        }
    }
}

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin> Sftp<R, W> {
    pub(super) async fn upload(
        &mut self,
        target: &[u8],
        follow_destination: bool,
        sources: &[PathBuf],
        mut cancelled: oneshot::Receiver<()>,
        progress: &Mutex<TransferProgress>,
    ) -> io::Result<String> {
        let plan = UploadPlan::read(sources.to_vec(), &mut cancelled).await?;
        progress.lock().unwrap().set_total(plan.total);
        if Kind::from_mode(self.metadata(target, follow_destination).await?.mode) != Kind::Directory
        {
            return Err(invalid(
                "The remote upload destination is no longer a directory",
            ));
        }
        for roots in plan.roots.chunks(MAX_BATCH_ITEMS) {
            check_cancelled(&mut cancelled)?;
            let paths: Vec<_> = roots.iter().map(|name| join(target, name)).collect();
            let responses = self.upload_requests(LSTAT, &paths, &[]).await?;
            for (path, response) in paths.iter().zip(responses) {
                if response.kind != STATUS {
                    response.expect(ATTRS)?;
                    return Err(io::Error::new(
                        ErrorKind::AlreadyExists,
                        format!("{} already exists", path_label(path)),
                    ));
                }
                if response.status()?.0 != NO_SUCH_FILE {
                    response.check_status()?;
                    return Err(invalid("Unexpected SFTP status for destination lookup"));
                }
            }
        }
        let limits = self.upload_limits().await?;
        check_cancelled(&mut cancelled)?;
        let staging = join(
            target,
            format!(".rsterminal-upload-{}", Uuid::new_v4()).as_bytes(),
        );
        let mut attributes = [0; 8];
        attributes[..4].copy_from_slice(&ATTR_PERMISSIONS.to_be_bytes());
        attributes[4..].copy_from_slice(&0o700u32.to_be_bytes());
        self.request_with_attributes(MAKE_DIR, &staging, &attributes)
            .await?
            .check_status()?;

        let result = self
            .upload_plan(&staging, &plan, &limits, &mut cancelled, progress)
            .await;
        let result = match result.and_then(|()| check_cancelled(&mut cancelled)) {
            Ok(()) => self.publish_upload(&staging, target, &plan.roots).await,
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            return match self.delete(&staging, Kind::Directory).await {
                Ok(()) => Err(error),
                Err(cleanup) => Err(io::Error::other(format!(
                    "{error}. Could not remove {}: {cleanup}",
                    path_label(&staging)
                ))),
            };
        }
        self.request(REMOVE_DIR, &staging).await?.check_status()?;
        let count = plan.roots.len();
        let unit = if count == 1 { "item" } else { "items" };
        Ok(format!("Uploaded {count} {unit} to {}", path_label(target)))
    }

    async fn publish_upload(
        &mut self,
        staging: &[u8],
        target: &[u8],
        roots: &[Vec<u8>],
    ) -> io::Result<()> {
        let mut completed = 0;
        for batch in roots.chunks(MAX_BATCH_ITEMS) {
            let from: Vec<_> = batch.iter().map(|name| join(staging, name)).collect();
            let to: Vec<_> = batch
                .iter()
                .map(|name| rename_target(&join(target, name)))
                .collect();
            let requests = from
                .iter()
                .zip(&to)
                .map(|(from, to)| (from.as_slice(), to.as_slice()));
            let responses = self.request_batch(RENAME, requests).await?;
            let mut failure = None;
            for (name, response) in batch.iter().zip(responses) {
                match response.check_status() {
                    Ok(()) => completed += 1,
                    Err(error) => {
                        failure.get_or_insert((name, error));
                    }
                }
            }
            if let Some((name, error)) = failure {
                return Err(io::Error::other(format!(
                    "Published {completed} of {} items. {}: {error}",
                    roots.len(),
                    path_label(name)
                )));
            }
        }
        Ok(())
    }

    async fn upload_plan(
        &mut self,
        staging: &[u8],
        plan: &UploadPlan,
        limits: &UploadLimits,
        cancelled: &mut oneshot::Receiver<()>,
        progress: &Mutex<TransferProgress>,
    ) -> io::Result<()> {
        for level in &plan.directories {
            for directories in level.chunks(MAX_BATCH_ITEMS) {
                check_cancelled(cancelled)?;
                let paths: Vec<_> = directories.iter().map(|path| join(staging, path)).collect();
                let responses = self.upload_requests(MAKE_DIR, &paths, &[0; 4]).await?;
                for (path, response) in paths.iter().zip(responses) {
                    response.check_status().map_err(|error| {
                        io::Error::other(format!("{}: {error}", path_label(path)))
                    })?;
                }
            }
        }
        let mut buffers = std::array::from_fn(|_| vec![0; LOCAL_READ_SIZE]);
        let mut packets = Vec::with_capacity(LOCAL_READ_SIZE + 4096);
        for files in plan.files.chunks(limits.handles) {
            check_cancelled(cancelled)?;
            let paths: Vec<_> = files
                .iter()
                .map(|file| join(staging, &file.relative))
                .collect();
            let mut attributes = [0; 8];
            attributes[..4].copy_from_slice(&OPEN_UPLOAD.to_be_bytes());
            let responses = self.upload_requests(OPEN, &paths, &attributes).await?;
            let mut handles = Vec::with_capacity(files.len());
            let mut open_error = None;
            for (file, response) in files.iter().zip(responses) {
                match response
                    .expect(HANDLE)
                    .and_then(|mut payload| payload.string())
                {
                    Ok(handle) => handles.push(handle.to_vec()),
                    Err(error) => {
                        open_error.get_or_insert_with(|| local_error(&file.local, error));
                    }
                }
            }
            let result = if let Some(error) = open_error {
                Err(error)
            } else {
                self.upload_data(
                    files,
                    &handles,
                    limits,
                    cancelled,
                    progress,
                    &mut buffers,
                    &mut packets,
                )
                .await
            };
            let closed = self
                .upload_requests(CLOSE, &handles, &[])
                .await
                .and_then(|responses| {
                    responses
                        .into_iter()
                        .try_for_each(|response| response.check_status())
                });
            result.and(closed)?;
        }
        Ok(())
    }

    async fn upload_limits(&mut self) -> io::Result<UploadLimits> {
        let mut limits = UploadLimits::default();
        if self.limits_extension {
            let response = self.request(EXTENDED, LIMITS_EXTENSION).await?;
            if response.kind != STATUS {
                let mut reply = response.expect(EXTENDED_REPLY)?;
                let mut next = || {
                    reply
                        .take(8)
                        .map(|bytes| u64::from_be_bytes(bytes.try_into().unwrap()))
                };
                let packet = next()?;
                let _read = next()?;
                let write = next()?;
                let handles = next()?;
                limits.packet = nonzero_limit(packet, MAX_PACKET + 4);
                limits.write = nonzero_limit(write, MAX_PACKET);
                limits.handles = nonzero_limit(handles, MAX_BATCH_ITEMS);
            }
        }
        Ok(limits)
    }

    pub(super) async fn write_file_bytes(&mut self, handle: &[u8], bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let limits = self.upload_limits().await?;
        let chunk = limits
            .write
            .min(limits.packet.saturating_sub(25 + handle.len()));
        if chunk == 0 {
            return Err(invalid("Invalid SFTP write limit"));
        }
        const BATCH_BLOCKS: usize = 8;
        let mut offset = 0;
        let mut arguments = Vec::with_capacity(BATCH_BLOCKS);
        for batch in bytes.chunks(chunk * BATCH_BLOCKS) {
            arguments.clear();
            for block in batch.chunks(chunk) {
                let mut packet = Vec::with_capacity(12 + block.len());
                packet.extend_from_slice(&write_header(offset, block.len()));
                packet.extend_from_slice(block);
                arguments.push(packet);
                offset += block.len() as u64;
            }
            for response in self
                .request_batch(
                    WRITE,
                    arguments.iter().map(|packet| (handle, packet.as_slice())),
                )
                .await?
            {
                response.check_status()?;
            }
        }
        Ok(())
    }

    async fn upload_requests(
        &mut self,
        kind: u8,
        values: &[Vec<u8>],
        attributes: &[u8],
    ) -> io::Result<Vec<Response>> {
        self.request_batch(
            kind,
            values.iter().map(|value| (value.as_slice(), attributes)),
        )
        .await
    }

    async fn upload_data(
        &mut self,
        files: &[UploadFile],
        handles: &[Vec<u8>],
        limits: &UploadLimits,
        cancelled: &mut oneshot::Receiver<()>,
        progress: &Mutex<TransferProgress>,
        buffers: &mut [Vec<u8>; 2],
        packets: &mut Vec<u8>,
    ) -> io::Result<()> {
        let longest_handle = handles.iter().map(Vec::len).max().unwrap_or(0);
        // Packet length, type, request ID, handle string, offset and data string length.
        let chunk = limits
            .write
            .min(limits.packet.saturating_sub(25 + longest_handle));
        if chunk == 0 {
            return Err(invalid("Invalid SFTP write limit"));
        }
        let capacity = (UPLOAD_WINDOW / chunk).clamp(1, MAX_PENDING_WRITES);
        let window = &Semaphore::new(capacity);
        let (describe, mut descriptions) = mpsc::unbounded_channel();
        let next_id = &mut self.next_id;
        let writer = &mut self.writer;
        let reader = &mut self.reader;

        let send = async move {
            let [mut data, mut read_ahead] = buffers.each_mut();
            let max_read = data.len().min(capacity * chunk);
            for (file, handle) in files.iter().zip(handles) {
                let result = async {
                    check_cancelled(cancelled)?;
                    let mut local = tokio::fs::File::open(&file.local).await?;
                    let mut offset = 0u64;
                    let read_length = |offset| {
                        file.size.checked_sub(offset).map_or(max_read, |remaining| {
                            remaining.saturating_add(1).min(max_read as u64) as usize
                        })
                    };
                    let mut length = local.read(&mut data[..read_length(0)]).await?;
                    while length != 0 {
                        check_cancelled(cancelled)?;
                        let Ok(permits) = window.acquire_many(length.div_ceil(chunk) as u32).await
                        else {
                            return Ok(());
                        };
                        check_cancelled(cancelled)?;
                        packets.clear();
                        for block in data[..length].chunks(chunk) {
                            let id = *next_id;
                            let header = write_header(offset, block.len());
                            Self::append_packet(
                                packets,
                                WRITE,
                                id,
                                Some(handle),
                                &[&header, block],
                            )?;
                            *next_id = id.wrapping_add(1);
                            offset += block.len() as u64;
                            if describe.send((id, block.len())).is_err() {
                                return Ok(());
                            }
                        }
                        permits.forget();
                        // Finish sending the batch even if reading the next local block fails.
                        let (sent, next) = tokio::join!(
                            timeout(PACKET_TIMEOUT, writer.write_all(packets)),
                            local.read(&mut read_ahead[..read_length(offset)]),
                        );
                        sent??;
                        length = next?;
                        std::mem::swap(&mut data, &mut read_ahead);
                    }
                    progress
                        .lock()
                        .unwrap()
                        .replace_file_size(Some(file.size), Some(offset));
                    Ok(())
                }
                .await;
                result.map_err(|error| local_error(&file.local, error))?;
                if window.is_closed() {
                    break;
                }
            }
            drop(describe);
            Ok(())
        };
        let receive = async {
            let result = async {
                let mut pending = HashMap::with_capacity(capacity);
                let mut packet = Vec::new();
                let mut failure = None;
                loop {
                    if pending.is_empty() {
                        let Some((id, length)) = descriptions.recv().await else {
                            break;
                        };
                        pending.insert(id, length);
                    }
                    let response =
                        timeout(PACKET_TIMEOUT, Self::read_packet(reader, packet)).await??;
                    while let Ok((id, length)) = descriptions.try_recv() {
                        pending.insert(id, length);
                    }
                    let bytes = pending
                        .remove(&response.id())
                        .ok_or_else(|| invalid("Unexpected SFTP write response ID"))?;
                    match response.check_status() {
                        Ok(()) => {
                            let mut progress = progress.lock().unwrap();
                            progress.bytes = progress.bytes.saturating_add(bytes as u64);
                        }
                        Err(error) => {
                            failure.get_or_insert(error);
                            window.close();
                        }
                    }
                    window.add_permits(1);
                    packet = response.packet;
                }
                failure.map_or(Ok(()), Err)
            }
            .await;
            window.close();
            result
        };
        // Read acknowledgements while sending. The SSH channel can apply backpressure in either direction.
        let (sent, received) = tokio::join!(send, receive);
        received.and(sent)
    }
}

fn nonzero_limit(value: u64, maximum: usize) -> usize {
    if value == 0 {
        maximum
    } else {
        value.min(maximum as u64) as usize
    }
}

fn local_error(path: &Path, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

fn check_cancelled(cancelled: &mut oneshot::Receiver<()>) -> io::Result<()> {
    match cancelled.try_recv() {
        Err(oneshot::error::TryRecvError::Empty) => Ok(()),
        _ => Err(upload_cancelled()),
    }
}

fn upload_cancelled() -> io::Error {
    io::Error::new(ErrorKind::Interrupted, "Upload canceled")
}
