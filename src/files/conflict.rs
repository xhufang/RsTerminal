use crate::i18n::tr;

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConflictChoice {
    Replace,
    Skip,
    KeepBoth,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct FileInfo {
    pub size: Option<u64>,
    pub modified: Option<u64>,
}

impl FileInfo {
    pub fn local(metadata: &std::fs::Metadata) -> Self {
        Self {
            size: metadata.is_file().then(|| metadata.len()),
            modified: metadata.modified().ok().and_then(seconds),
        }
    }

    pub fn remote(metadata: &super::Metadata) -> Self {
        Self {
            size: metadata.size,
            modified: metadata.modified.map(u64::from),
        }
    }
}

fn seconds(time: SystemTime) -> Option<u64> {
    Some(time.duration_since(UNIX_EPOCH).ok()?.as_secs())
}

#[derive(Clone, Debug)]
pub(crate) struct Conflict {
    pub id: Uuid,
    pub path: String,
    pub source: FileInfo,
    pub existing: FileInfo,
    pub replace_blocked: Option<&'static str>,
    pub reply: mpsc::UnboundedSender<(ConflictChoice, bool)>,
}

#[derive(Clone, Debug)]
pub(crate) enum TransferPath {
    Local(PathBuf),
    Remote(Vec<u8>),
}

#[derive(Clone, Debug)]
pub(crate) enum DestinationChange {
    Renamed(String),
    Skipped,
}

#[derive(Clone, Debug)]
pub(crate) enum TransferRequest {
    Started,
    Destinations(HashMap<usize, DestinationChange>),
    Published(Vec<usize>),
    Prompt(Conflict),
    Reserve(TransferPath, mpsc::UnboundedSender<bool>),
    Release(TransferPath),
}

// One counter per original selection, initially accounting for the root itself.
// A download directory stays pending until EOF and all of its children have
// been published. The disk writer can finish only part of a batch.
#[derive(Clone, Default)]
pub(super) struct TransferItems(Arc<[AtomicUsize]>);

impl TransferItems {
    fn new(count: usize) -> Self {
        Self((0..count).map(|_| AtomicUsize::new(1)).collect())
    }

    pub fn add_child(&self, index: usize) {
        self.0[index].fetch_add(1, Ordering::Relaxed);
    }

    pub fn finish(&self, index: usize) {
        self.0[index].fetch_sub(1, Ordering::Relaxed);
    }

    fn published(&self) -> Vec<usize> {
        self.0
            .iter()
            .enumerate()
            .filter_map(|(index, count)| (count.load(Ordering::Relaxed) == 0).then_some(index))
            .collect()
    }
}

// Each attempt starts with the configured policy. "Apply to all" stays local to it.
pub(super) struct Conflicts<'a> {
    pub items: TransferItems,
    notify: &'a (dyn Fn(TransferRequest) + Sync),
    policy: Option<ConflictChoice>,
    changes: HashMap<usize, DestinationChange>,
}

impl<'a> Conflicts<'a> {
    pub fn new(
        notify: &'a (dyn Fn(TransferRequest) + Sync),
        count: usize,
        policy: Option<ConflictChoice>,
    ) -> Self {
        Self {
            items: TransferItems::new(count),
            notify,
            policy,
            changes: HashMap::new(),
        }
    }

    pub fn report_failure(&mut self) {
        self.report_destinations();
        let published = self.items.published();
        if !published.is_empty() {
            (self.notify)(TransferRequest::Published(published));
        }
    }

    // Index by original selection, before removing skipped roots or reordering
    // directory traversal. The original operation stays intact for Retry.
    pub fn record(&mut self, index: usize, change: DestinationChange) {
        self.changes.insert(index, change);
    }

    pub fn report_destinations(&mut self) {
        if !self.changes.is_empty() {
            (self.notify)(TransferRequest::Destinations(std::mem::take(
                &mut self.changes,
            )));
        }
    }

    pub async fn choose(
        &mut self,
        path: String,
        source: FileInfo,
        existing: FileInfo,
        replace_blocked: Option<&'static str>,
    ) -> io::Result<ConflictChoice> {
        let allowed = |choice| choice != ConflictChoice::Replace || replace_blocked.is_none();
        if let Some(choice) = self.policy.filter(|choice| allowed(*choice)) {
            return Ok(choice);
        }
        self.report_destinations();
        let (reply, mut answer) = mpsc::unbounded_channel();
        (self.notify)(TransferRequest::Prompt(Conflict {
            id: Uuid::new_v4(),
            path,
            source,
            existing,
            replace_blocked,
            reply,
        }));
        let (choice, apply) = answer
            .recv()
            .await
            .ok_or_else(|| io::Error::new(io::ErrorKind::Interrupted, tr("Transfer canceled")))?;
        if !allowed(choice) {
            return Err(super::invalid(tr("This item cannot be replaced safely")));
        }
        if apply {
            self.policy = Some(choice);
        }
        Ok(choice)
    }

    // Hold the candidate across the filesystem lookup. Accepted names stay
    // reserved until the attempt ends, even while files are still being staged.
    pub async fn reserve(
        &self,
        path: TransferPath,
        available: impl Future<Output = io::Result<bool>>,
    ) -> io::Result<bool> {
        let (reply, mut answer) = mpsc::unbounded_channel();
        (self.notify)(TransferRequest::Reserve(path.clone(), reply));
        let granted = answer
            .recv()
            .await
            .ok_or_else(|| io::Error::new(io::ErrorKind::Interrupted, tr("Transfer canceled")))?;
        if !granted {
            return Ok(false);
        }
        let result = available.await;
        if !matches!(result, Ok(true)) {
            (self.notify)(TransferRequest::Release(path));
        }
        result
    }
}

pub(super) fn numbered_name(name: &[u8], directory: bool, number: usize) -> Vec<u8> {
    let split = name
        .iter()
        .rposition(|&byte| byte == b'.')
        .filter(|&pos| !directory && pos > 0 && pos + 1 < name.len())
        .unwrap_or(name.len());
    [
        &name[..split],
        format!(" ({number})").as_bytes(),
        &name[split..],
    ]
    .concat()
}
