use crate::i18n::{tr, tr_format};

use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::oneshot;
use tokio::time::{Instant, MissedTickBehavior, interval_at};

use super::conflict::{ConflictChoice, Conflicts};
use super::{Kind, Metadata, Sftp, TransferRequest, invalid, join, valid_entry_name};

pub(super) const OPEN: u8 = 3;
pub(super) const LSTAT: u8 = 7;
pub(super) const REMOVE: u8 = 13;
pub(super) const REMOVE_DIR: u8 = 15;
pub(super) const STAT: u8 = 17;
pub(super) const RENAME: u8 = 18;
pub(super) const ATTRS: u8 = 105;
pub(super) const EXTENDED: u8 = 200;
pub(super) const EXTENDED_REPLY: u8 = 201;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

#[derive(Clone)]
pub(crate) struct FileItem {
    pub name: Vec<u8>,
    pub kind: Kind,
}

pub(crate) enum FileOperation {
    Delete,
    Rename(Vec<u8>),
    Move(Vec<u8>),
    Download(DownloadDestination, Option<ConflictChoice>),
    Upload(Vec<PathBuf>, Option<ConflictChoice>),
}

#[derive(Clone, Debug)]
pub(crate) enum DownloadDestination {
    SaveAs(PathBuf),
    IntoDirectory(PathBuf),
}

#[derive(Clone, Debug)]
pub(crate) enum FileNotice {
    Created,
    Deleted(usize),
    Moved(usize),
    Changed,
    Saved(Option<String>),
    TooLarge,
    NonText,
    Uploaded {
        count: usize,
        destination: String,
        renamed: String,
        skipped: usize,
    },
    Downloaded {
        count: Option<usize>,
        destination: String,
        skipped: usize,
        special: usize,
    },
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
    Scanning(usize),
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

pub(crate) async fn perform(
    reader: impl AsyncRead + Unpin,
    writer: impl AsyncWrite + Unpin,
    parent: &[u8],
    items: &[FileItem],
    operation: &FileOperation,
    mut cancelled: Option<oneshot::Receiver<()>>,
    report: impl FnMut(TransferProgress),
    notify: impl Fn(TransferRequest) + Sync,
) -> io::Result<FileNotice> {
    if !parent.starts_with(b"/")
        || parent.contains(&0)
        || (items.is_empty() && !matches!(operation, FileOperation::Upload(..)))
        || items.iter().any(|item| !valid_entry_name(&item.name))
    {
        return Err(invalid(tr("Invalid remote item path")));
    }
    match operation {
        FileOperation::Rename(name) if items.len() != 1 || !valid_entry_name(name) => {
            return Err(invalid(tr("Choose a single item to rename")));
        }
        FileOperation::Move(directory)
            if !directory.starts_with(b"/") || directory.contains(&0) =>
        {
            return Err(invalid(tr("Invalid remote destination directory")));
        }
        FileOperation::Upload(..)
            if !items.is_empty() && !matches!(items, [item] if item.kind == Kind::Directory) =>
        {
            return Err(invalid(tr("Choose a single remote folder for the upload")));
        }
        _ => {}
    }

    let connect = Sftp::connect(reader, writer);
    let mut sftp = if let Some(signal) = &mut cancelled {
        tokio::select! {
            biased;
            _ = signal => return Err(io::Error::new(io::ErrorKind::Interrupted, tr("Transfer canceled"))),
            result = connect => result?,
        }
    } else {
        connect.await?
    };
    let progress = Mutex::new(TransferProgress::default());
    match operation {
        FileOperation::Download(destination, policy) => {
            let mut conflicts = Conflicts::new(&notify, items.len(), *policy);
            let cancelled =
                cancelled.ok_or_else(|| invalid(tr("Missing download cancellation receiver")))?;
            let result = report_transfer(
                sftp.download_items(
                    parent,
                    items,
                    destination,
                    cancelled,
                    &progress,
                    &mut conflicts,
                ),
                &progress,
                report,
            )
            .await;
            if result.is_err() {
                conflicts.report_failure();
            }
            return result;
        }
        FileOperation::Upload(sources, policy) => {
            let mut conflicts = Conflicts::new(&notify, sources.len(), *policy);
            let selected_folder = items.first().map(|item| join(parent, &item.name));
            let target = selected_folder.as_deref().unwrap_or(parent);
            let cancelled =
                cancelled.ok_or_else(|| invalid(tr("Missing upload cancellation receiver")))?;
            let result = report_transfer(
                sftp.upload(
                    target,
                    items.is_empty(),
                    sources,
                    cancelled,
                    &progress,
                    &mut conflicts,
                ),
                &progress,
                report,
            )
            .await;
            if result.is_err() {
                conflicts.report_failure();
            }
            return result;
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
            FileOperation::Download(..) | FileOperation::Upload(..) => unreachable!(),
        };
        if let Err(error) = result {
            return if items.len() == 1 {
                Err(error)
            } else {
                Err(io::Error::other(tr_format!(
                    "{completed} of {} items completed · {}: {error}",
                    "已完成 {completed}/{} 项 · {}：{error}",
                    items.len(),
                    super::path_label(&path),
                )))
            };
        }
    }
    Ok(match (operation, items.len()) {
        (FileOperation::Delete, count) => FileNotice::Deleted(count),
        (FileOperation::Move(_), count) if count > 1 => FileNotice::Moved(count),
        _ => FileNotice::Changed,
    })
}

async fn report_transfer(
    transfer: impl Future<Output = io::Result<FileNotice>>,
    progress: &Mutex<TransferProgress>,
    mut report: impl FnMut(TransferProgress),
) -> io::Result<FileNotice> {
    tokio::pin!(transfer);
    let mut ticks = interval_at(Instant::now() + PROGRESS_INTERVAL, PROGRESS_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut last_report = TransferProgress::default();
    loop {
        tokio::select! {
            result = &mut transfer => {
                let mut final_progress = *progress.lock().unwrap();
                if result.is_ok() {
                    final_progress.total = TransferTotal::Known(final_progress.bytes);
                }
                if final_progress != last_report {
                    report(final_progress);
                }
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
                return Err(invalid(tr(
                    "The remote item type changed. Refresh the list before deleting it",
                )));
            }
            match kind {
                Kind::Directory => {
                    let entries = self.read_directory(&path).await?;
                    let children = entries
                        .iter()
                        .map(|entry| {
                            if entry.name.contains(&b'\\') {
                                return Err(invalid(tr(
                                    "Cannot safely recurse into a name containing a backslash",
                                )));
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
}

pub(super) fn rename_target(destination: &[u8]) -> Vec<u8> {
    let mut target = Vec::with_capacity(4 + destination.len());
    target.extend_from_slice(&(destination.len() as u32).to_be_bytes());
    target.extend_from_slice(destination);
    target
}
