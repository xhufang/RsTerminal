use crate::i18n::{tr, tr_format};

use std::collections::HashSet;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::oneshot;
use tokio::task::spawn_blocking;
use uuid::Uuid;

use super::conflict::{
    ConflictChoice, Conflicts, DestinationChange, FileInfo, TransferItems, TransferPath,
    numbered_name,
};
use super::editor::POSIX_RENAME;
use super::operations::{
    ATTRS, EXTENDED, EXTENDED_REPLY, LSTAT, REMOVE, REMOVE_DIR, RENAME, STAT, rename_target,
};
use super::{
    ATTR_PERMISSIONS, FileNotice, Kind, LIMITS_EXTENSION, MAKE_DIR, MAX_LISTING_READS, MAX_PACKET,
    Metadata, NO_SUCH_FILE, Response, STATUS, Sftp, TransferProgress, invalid, join, path_label,
    valid_entry_name,
};

mod pipeline;

const WRITE: u8 = 6;
pub(super) const OPEN_UPLOAD: u32 = 2 | 8 | 32; // WRITE | CREAT | EXCL
const MAX_BATCH_ITEMS: usize = 32;
const DEFAULT_WRITE_SIZE: usize = 32 * 1024;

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

struct UploadRoot {
    index: usize,
    name: Vec<u8>,
    destination: Vec<u8>,
    directory: bool,
    info: FileInfo,
    replace: Option<Metadata>,
}

struct UploadPlan {
    roots: Vec<UploadRoot>,
    directories: Vec<Vec<Vec<u8>>>,
    files: Vec<UploadFile>,
    total: Option<u64>,
}

impl UploadPlan {
    fn scan(sources: Vec<PathBuf>, stop: &AtomicBool) -> io::Result<Self> {
        if sources.is_empty() {
            return Err(invalid(tr("Choose files or folders to upload")));
        }
        let mut plan = Self {
            roots: Vec::with_capacity(sources.len()),
            directories: Vec::new(),
            files: Vec::new(),
            total: Some(0),
        };
        let mut roots = HashSet::new();
        let mut pending = Vec::new();
        for (index, path) in sources.into_iter().enumerate() {
            if stop.load(Ordering::Relaxed) {
                return Err(upload_cancelled());
            }
            let name = upload_name(&path)?;
            if !path.is_absolute() || !roots.insert(name.clone()) {
                return Err(invalid(tr("Invalid or duplicate upload source")));
            }
            let metadata =
                fs::symlink_metadata(&path).map_err(|error| local_error(&path, error))?;
            plan.roots.push(UploadRoot {
                index,
                name: name.clone(),
                destination: name.clone(),
                directory: metadata.is_dir(),
                info: FileInfo::local(&metadata),
                replace: None,
            });
            pending.push((path, name, 0usize, metadata));
        }
        pending.reverse();
        while let Some((path, relative, depth, metadata)) = pending.pop() {
            if stop.load(Ordering::Relaxed) {
                return Err(upload_cancelled());
            }
            if metadata.is_file() {
                let size = metadata.len();
                plan.total = plan.total.and_then(|total| total.checked_add(size));
                plan.files.push(UploadFile {
                    local: path,
                    relative,
                    size,
                });
                continue;
            }
            let scan = || -> io::Result<()> {
                if !metadata.is_dir() {
                    return Err(invalid(tr(
                        "Only regular files and directories can be uploaded",
                    )));
                }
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
        .ok_or_else(|| invalid(tr("The local item has no valid SFTP file name")))
}

struct UploadLimits {
    packet: usize,
    write: usize,
    handles: usize,
}

impl UploadLimits {
    fn write_size(&self, handle: &[u8]) -> io::Result<usize> {
        // Packet length, type, request ID, handle string, offset and data string length.
        let size = self
            .write
            .min(self.packet.saturating_sub(25 + handle.len()));
        if size == 0 {
            return Err(invalid(tr("Invalid SFTP write limit")));
        }
        Ok(size)
    }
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
        conflicts: &mut Conflicts<'_>,
    ) -> io::Result<FileNotice> {
        // Check the destination and negotiate limits in one round trip during the local scan.
        let stop = Arc::new(AtomicBool::new(false));
        let scan_stop = stop.clone();
        let sources = sources.to_vec();
        let scan = async move {
            spawn_blocking(move || UploadPlan::scan(sources, &scan_stop))
                .await
                .map_err(io::Error::other)?
        };
        let prepared = tokio::select! {
            _ = &mut cancelled => Err(upload_cancelled()),
            result = async {
                tokio::try_join!(scan, self.upload_limits(Some((target, follow_destination))))
            } => result,
        };
        stop.store(true, Ordering::Relaxed);
        let (mut plan, limits) = prepared?;
        let skipped = tokio::select! {
            _ = &mut cancelled => return Err(upload_cancelled()),
            result = self.resolve_upload(target, &mut plan, conflicts) => result?,
        };
        progress.lock().unwrap().set_total(plan.total);
        if plan.roots.is_empty() {
            return Ok(FileNotice::Uploaded {
                count: 0,
                destination: path_label(target),
                renamed: String::new(),
                skipped,
            });
        }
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

        let result = pipeline::UploadPipeline::new(&plan.files, &limits, progress)
            .run(self, &staging, &plan.directories, &mut cancelled)
            .await;
        let result = match result.and_then(|()| check_cancelled(&mut cancelled)) {
            Ok(()) => {
                self.publish_upload(
                    &staging,
                    target,
                    &plan.roots,
                    &mut cancelled,
                    &conflicts.items,
                )
                .await
            }
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            if !self.is_synchronized() {
                return Err(io::Error::other(tr_format!(
                    "{error}. Lost SFTP synchronization. Check {} for staged files",
                    "{error}。SFTP 已失去同步。请检查 {} 中是否有暂存文件",
                    path_label(&staging)
                )));
            }
            return match self.cleanup_upload(&staging).await {
                Ok(()) => Err(error),
                Err(cleanup) => Err(io::Error::other(tr_format!(
                    "{error}. Could not remove {}: {cleanup}",
                    "{error}。无法移除 {}：{cleanup}",
                    path_label(&staging)
                ))),
            };
        }
        self.request(REMOVE_DIR, &staging).await?.check_status()?;
        let mut renamed = String::new();
        for root in &plan.roots {
            if root.name != root.destination {
                renamed.push_str(&format!(
                    "\n{} → {}",
                    path_label(&root.name),
                    path_label(&root.destination)
                ));
            }
        }
        Ok(FileNotice::Uploaded {
            count: plan.roots.len(),
            destination: path_label(target),
            renamed,
            skipped,
        })
    }

    async fn resolve_upload(
        &mut self,
        target: &[u8],
        plan: &mut UploadPlan,
        conflicts: &mut Conflicts<'_>,
    ) -> io::Result<usize> {
        let mut reserved: HashSet<_> = plan.roots.iter().map(|root| root.name.clone()).collect();
        let mut skipped = HashSet::new();
        for roots in plan.roots.chunks_mut(MAX_BATCH_ITEMS) {
            let paths: Vec<_> = roots.iter().map(|root| join(target, &root.name)).collect();
            let replies = self.upload_requests(LSTAT, &paths, &[]).await?;
            for ((root, path), reply) in roots.iter_mut().zip(paths).zip(replies) {
                let index = root.index;
                if reply.kind == STATUS {
                    if reply.status()?.0 == NO_SUCH_FILE {
                        continue;
                    }
                    reply.check_status()?;
                    return Err(invalid(tr("Unexpected SFTP status for destination lookup")));
                }
                let existing = reply.expect(ATTRS)?.attributes(b"")?;
                let blocked = if root.directory || Kind::from_mode(existing.mode) != Kind::File {
                    Some(tr(
                        "Only regular files can be replaced. Folders are never merged.",
                    ))
                } else if !self.posix_rename {
                    Some(tr("This server does not support atomic replacement."))
                } else if existing.has_extended_attributes
                    || existing.mode.is_some_and(|mode| mode & 0o7000 != 0)
                    || existing.modified.is_none()
                    || existing.size.is_none()
                {
                    Some(tr(
                        "The original file cannot be checked or preserved safely.",
                    ))
                } else {
                    None
                };
                let choice = conflicts
                    .choose(
                        path_label(&path),
                        root.info,
                        FileInfo::remote(&existing),
                        blocked,
                    )
                    .await?;
                match choice {
                    ConflictChoice::Replace => root.replace = Some(existing),
                    ConflictChoice::Skip => {
                        conflicts.record(index, DestinationChange::Skipped);
                        skipped.insert(root.name.clone());
                    }
                    ConflictChoice::KeepBoth => {
                        root.destination = self
                            .unused_upload_name(target, root, &mut reserved, conflicts)
                            .await?;
                        let output = path_label(&join(target, &root.destination));
                        conflicts.record(index, DestinationChange::Renamed(output));
                    }
                }
            }
        }
        conflicts.report_destinations();
        if !skipped.is_empty() {
            let keep = |path: &[u8]| !skipped.contains(path.split(|&b| b == b'/').next().unwrap());
            plan.roots.retain(|root| keep(&root.name));
            for level in &mut plan.directories {
                level.retain(|path| keep(path));
            }
            plan.files.retain(|file| keep(&file.relative));
            plan.total = plan
                .files
                .iter()
                .try_fold(0u64, |sum, file| sum.checked_add(file.size));
        }
        Ok(skipped.len())
    }

    async fn unused_upload_name(
        &mut self,
        target: &[u8],
        root: &UploadRoot,
        reserved: &mut HashSet<Vec<u8>>,
        conflicts: &Conflicts<'_>,
    ) -> io::Result<Vec<u8>> {
        for number in 1..=10_000 {
            let name = numbered_name(&root.name, root.directory, number);
            if reserved.contains(&name) {
                continue;
            }
            let path = join(target, &name);
            let available = async {
                let reply = self.request(LSTAT, &path).await?;
                if reply.kind == STATUS {
                    if reply.status()?.0 == NO_SUCH_FILE {
                        return Ok(true);
                    }
                    reply.check_status()?;
                    return Err(invalid(tr("Unexpected SFTP status for destination lookup")));
                }
                reply.expect(ATTRS)?;
                Ok(false)
            };
            if conflicts
                .reserve(TransferPath::Remote(path.clone()), available)
                .await?
            {
                reserved.insert(name.clone());
                return Ok(name);
            }
        }
        Err(invalid(tr("Could not find an available remote file name")))
    }

    async fn cleanup_upload(&mut self, staging: &[u8]) -> io::Result<()> {
        // Only walk the private staging tree. Some roots may already have been published.
        let mut pending = vec![staging.to_vec()];
        let mut directories = Vec::new();
        while !pending.is_empty() {
            let level = std::mem::take(&mut pending);
            for directory in &level {
                // Recheck before descending. Never follow a replacement symlink.
                if Kind::from_mode(self.metadata(directory, false).await?.mode) != Kind::Directory {
                    return Err(invalid(tr("Upload staging directory changed type")));
                }
                let entries = self
                    .read_directory_until(directory, MAX_LISTING_READS, || false)
                    .await?;
                let mut files = Vec::new();
                let mut unknown = Vec::new();
                for entry in entries {
                    if entry.name.contains(&b'\\') {
                        return Err(invalid(tr(
                            "Cannot safely remove an upload name containing a backslash",
                        )));
                    }
                    let path = join(directory, &entry.name);
                    match entry.kind {
                        Kind::Directory => pending.push(path),
                        Kind::Unknown => unknown.push(path),
                        _ => files.push(path),
                    }
                }
                for paths in unknown.chunks(MAX_BATCH_ITEMS) {
                    let replies = self.upload_requests(LSTAT, paths, &[]).await?;
                    for (path, reply) in paths.iter().zip(replies) {
                        let mode = reply.expect(ATTRS)?.attributes(b"")?.mode;
                        if Kind::from_mode(mode) == Kind::Directory {
                            pending.push(path.clone());
                        } else {
                            files.push(path.clone());
                        }
                    }
                }
                self.remove_staged(REMOVE, &files).await?;
            }
            directories.push(level);
        }
        for level in directories.iter().rev() {
            self.remove_staged(REMOVE_DIR, level).await?;
        }
        Ok(())
    }

    async fn remove_staged(&mut self, kind: u8, paths: &[Vec<u8>]) -> io::Result<()> {
        for batch in paths.chunks(MAX_BATCH_ITEMS) {
            for response in self.upload_requests(kind, batch, &[]).await? {
                response.check_status()?;
            }
        }
        Ok(())
    }

    async fn publish_upload(
        &mut self,
        staging: &[u8],
        target: &[u8],
        roots: &[UploadRoot],
        cancelled: &mut oneshot::Receiver<()>,
        items: &TransferItems,
    ) -> io::Result<()> {
        let mut completed = 0;
        for batch in roots.chunks(MAX_BATCH_ITEMS) {
            let mut requests = Vec::with_capacity(batch.len());
            for root in batch {
                check_cancelled(cancelled)?;
                let from = join(staging, &root.name);
                let to = join(target, &root.destination);
                if let Some(original) = &root.replace {
                    let mode = original
                        .mode
                        .ok_or_else(|| invalid(tr("Missing original file mode")))?;
                    self.check_write_access(&to).await?;
                    self.preserve_file_attributes(&from, mode, original.ownership)
                        .await?;
                    let mut arguments = rename_target(&from);
                    arguments.extend_from_slice(&rename_target(&to));
                    requests.push((EXTENDED, POSIX_RENAME.to_vec(), arguments));
                } else {
                    requests.push((RENAME, from, rename_target(&to)));
                }
            }
            // Check every approved replacement again immediately before publishing.
            let replacements: Vec<_> = batch
                .iter()
                .filter_map(|root| root.replace.as_ref().map(|original| (&root.name, original)))
                .collect();
            if !replacements.is_empty() {
                let paths: Vec<_> = replacements
                    .iter()
                    .map(|(name, _)| join(target, name))
                    .collect();
                let replies = self.upload_requests(LSTAT, &paths, &[]).await?;
                for ((name, original), reply) in replacements.into_iter().zip(replies) {
                    if reply.expect(ATTRS)?.attributes(b"")? != *original {
                        return Err(io::Error::other(tr_format!(
                            "Remote file changed before replacement: {}",
                            "替换前远程文件已发生变化：{}",
                            path_label(name)
                        )));
                    }
                }
            }
            check_cancelled(cancelled)?;
            let responses = self
                .request_group(
                    requests
                        .iter()
                        .map(|(kind, value, args)| (*kind, value.as_slice(), args.as_slice())),
                )
                .await?;
            let mut failure = None;
            for (root, response) in batch.iter().zip(responses) {
                match response.check_status() {
                    Ok(()) => {
                        items.finish(root.index);
                        completed += 1;
                    }
                    Err(error) => {
                        failure.get_or_insert((&root.destination, error));
                    }
                }
            }
            if let Some((name, error)) = failure {
                return Err(io::Error::other(tr_format!(
                    "Published {completed} of {} items. {}: {error}",
                    "已上传 {completed}/{} 项。{}：{error}",
                    roots.len(),
                    path_label(name)
                )));
            }
        }
        Ok(())
    }

    async fn create_upload_directories(
        &mut self,
        staging: &[u8],
        directories: &[Vec<Vec<u8>>],
        cancelled: &mut oneshot::Receiver<()>,
    ) -> io::Result<()> {
        for level in directories {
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
        Ok(())
    }

    async fn upload_limits(
        &mut self,
        destination: Option<(&[u8], bool)>,
    ) -> io::Result<UploadLimits> {
        let lookup =
            destination.map(|(path, follow)| (if follow { STAT } else { LSTAT }, path, &[][..]));
        let negotiate = self
            .limits_extension
            .then_some((EXTENDED, LIMITS_EXTENSION, &[][..]));
        let mut replies = self
            .request_group(lookup.into_iter().chain(negotiate))
            .await?
            .into_iter();
        if destination.is_some() {
            let target = replies.next().unwrap();
            let mode = target.expect(ATTRS)?.attributes(b"")?.mode;
            if Kind::from_mode(mode) != Kind::Directory {
                return Err(invalid(tr(
                    "The remote upload destination is no longer a directory",
                )));
            }
        }
        let mut limits = UploadLimits::default();
        if let Some(response) = replies.next()
            && response.kind != STATUS
        {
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
        Ok(limits)
    }

    pub(super) async fn write_file_bytes(&mut self, handle: &[u8], bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        let chunk = self.upload_limits(None).await?.write_size(handle)?;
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
    io::Error::new(ErrorKind::Interrupted, tr("Upload canceled"))
}
