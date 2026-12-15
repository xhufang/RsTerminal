use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write;
use std::fs;
use std::io;
#[cfg(windows)]
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

#[cfg(windows)]
use iced::futures::{Stream, StreamExt, channel::oneshot, stream};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{ssh, storage};

use super::{Entry, HISTORY_LIMIT, HistorySource, LIST_LIMIT, MAX_COMMAND_BYTES, is_match};

const FLUSH_INTERVAL: Duration = Duration::from_secs(5);
const SYNC_INTERVAL: Duration = Duration::from_secs(1);
const FORMAT_VERSION: u32 = 1;
const LOCATION_FILE: &str = "command-history-location.json";

type SharedHistory = Arc<Mutex<HistoryState>>;

#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HistoryRelocationProgress {
    CheckingDirectory,
    PreparingHistory,
    Copying { completed: usize, total: usize },
    Switching { total: usize },
}

#[cfg(windows)]
#[derive(Clone, Debug)]
pub(crate) enum HistoryRelocationUpdate {
    Progress(HistoryRelocationProgress),
    Finished(Result<PathBuf, String>),
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Record {
    endpoint: Arc<str>,
    entry: Entry,
    #[serde(default)]
    recorded_at: Option<SystemTime>,
    #[serde(default = "initial_use_count")]
    use_count: u64,
}

fn initial_use_count() -> u64 {
    1
}

impl Record {
    fn is_after(&self, cutoff: SystemTime) -> bool {
        self.recorded_at.is_some_and(|recorded| recorded > cutoff)
    }

    fn usage_rank(&self) -> Reverse<(u64, Option<SystemTime>)> {
        Reverse((self.use_count, self.recorded_at))
    }

    fn key(&self) -> String {
        let mut digest = Sha256::new();
        // Keep old directory-specific deletion keys separate from command-wide deletions.
        digest.update(b"command-history\0");
        for field in [self.endpoint.as_bytes(), self.entry.command.as_bytes()] {
            digest.update((field.len() as u64).to_le_bytes());
            digest.update(field);
        }
        let mut key = String::with_capacity(64);
        for byte in digest.finalize().iter() {
            write!(key, "{byte:02x}").expect("writing to a string succeeds");
        }
        key
    }
}

pub(crate) struct SavedCommand {
    pub key: String,
    pub command: Arc<str>,
    pub recorded_at: Option<SystemTime>,
    pub use_count: u64,
}

#[derive(Default)]
struct ProfileHistory {
    recent: VecDeque<Record>,
    // Keep each unsaved submission so a deletion cutoff can filter them individually.
    pending: VecDeque<Record>,
    needs_save: bool,
    removed: bool,
}

impl ProfileHistory {
    fn sync(&mut self, mut saved: StoredHistory) -> bool {
        self.removed = saved.removed;
        if self.removed {
            self.needs_save = false;
        }
        self.pending.retain(|record| saved.keeps(record));
        for record in self.pending.iter().rev() {
            remember(&mut saved.recent, record.clone());
        }
        let changed = self.recent != saved.recent;
        self.recent = saved.recent;
        changed
    }
}

#[derive(Default)]
struct HistoryState {
    profiles: HashMap<HistorySource, ProfileHistory>,
    pending_removals: HashSet<Uuid>,
    closing: bool,
}

pub(crate) struct CommandHistoryStore {
    files: HistoryFiles,
    state: SharedHistory,
    writer: Option<(mpsc::Sender<()>, JoinHandle<()>)>,
}

impl CommandHistoryStore {
    pub fn for_program(config_dir: &Path, events: ssh::Events) -> Self {
        let program_dir = match std::env::current_exe() {
            Ok(mut executable) => {
                executable.pop();
                executable
            }
            Err(error) => {
                eprintln!("Could not locate the program directory for command history: {error}");
                config_dir.to_owned()
            }
        };
        Self::new(&program_dir, config_dir, Some(events))
    }

    fn new(program_dir: &Path, config_dir: &Path, events: Option<ssh::Events>) -> Self {
        let files = HistoryFiles {
            root: program_dir.join("command-history"),
            previous_root: config_dir.join("command-history"),
            config_dir: config_dir.to_owned(),
            write_guard: Arc::default(),
        };
        let state = SharedHistory::default();
        let (stop, stopped) = mpsc::channel();
        let worker_files = files.clone();
        let worker_state = state.clone();
        let worker = thread::Builder::new()
            .name("rs-terminal-command-history".into())
            .spawn(move || {
                let mut last_flush = Instant::now();
                while let Err(mpsc::RecvTimeoutError::Timeout) = stopped.recv_timeout(SYNC_INTERVAL)
                {
                    if last_flush.elapsed() >= FLUSH_INTERVAL {
                        flush(&worker_files, &worker_state);
                        last_flush = Instant::now();
                    }
                    sync(&worker_files, &worker_state, events.as_ref());
                }
                flush(&worker_files, &worker_state);
                let _ = retry_removals(&worker_files, &worker_state);
            });
        let writer = match worker {
            Ok(worker) => Some((stop, worker)),
            Err(error) => {
                eprintln!("Could not start the command history writer: {error}");
                None
            }
        };
        Self {
            files,
            state,
            writer,
        }
    }

    pub fn open(&self, profile: HistorySource, endpoint: String) -> CommandHistory {
        if !self.state.lock().unwrap().profiles.contains_key(&profile) {
            let history = self.files.load(profile).unwrap_or_else(|error| {
                eprintln!("Could not read command history for {profile}: {error}");
                ProfileHistory::default()
            });
            self.state
                .lock()
                .unwrap()
                .profiles
                .entry(profile)
                .or_insert(history);
        }
        CommandHistory {
            state: self.state.clone(),
            source: profile,
            endpoint: endpoint.into(),
        }
    }

    pub fn flush_profile(&self, profile: HistorySource) -> io::Result<()> {
        let _write = self.files.write_guard.lock().unwrap();
        flush_profile(&self.files, &self.state, profile)
    }

    #[cfg(windows)]
    pub fn location(&self) -> io::Result<PathBuf> {
        Ok(self.files.active()?.root)
    }

    #[cfg(windows)]
    pub fn relocate(
        &self,
        directory: PathBuf,
    ) -> impl Stream<Item = HistoryRelocationUpdate> + use<> {
        let files = self.files.clone();
        let state = self.state.clone();
        let (progress, updates) = iced::futures::channel::mpsc::unbounded();
        let (done, result) = oneshot::channel();
        let start_error = thread::Builder::new()
            .name("rs-terminal-history-relocation".into())
            .spawn(move || {
                let result = files
                    .relocate(&state, &directory, |stage| {
                        let _ = progress.unbounded_send(stage);
                    })
                    .map_err(|error| error.to_string());
                let _ = done.send(result);
            })
            .err();
        updates
            .map(HistoryRelocationUpdate::Progress)
            .chain(stream::once(async move {
                let result = match start_error {
                    Some(error) => Err(error.to_string()),
                    None => result
                        .await
                        .unwrap_or_else(|_| Err("The history copy ended unexpectedly.".into())),
                };
                HistoryRelocationUpdate::Finished(result)
            }))
    }

    pub fn saved_commands(
        &self,
        profile: HistorySource,
        endpoint: &str,
    ) -> io::Result<Vec<SavedCommand>> {
        let mut records: Vec<_> = self
            .files
            .read(profile)?
            .recent
            .into_iter()
            .filter(|record| record.endpoint.as_ref() == endpoint)
            .collect();
        records.sort_by_key(Record::usage_rank);
        Ok(records
            .into_iter()
            .map(|record| SavedCommand {
                key: record.key(),
                command: record.entry.command,
                recorded_at: record.recorded_at,
                use_count: record.use_count,
            })
            .collect())
    }

    pub fn delete(&self, profile: HistorySource, keys: &HashSet<String>) -> io::Result<()> {
        let _write = self.files.write_guard.lock().unwrap();
        let saved = self.files.delete(profile, keys)?;
        if let Some(history) = self.state.lock().unwrap().profiles.get_mut(&profile) {
            history.sync(saved);
        }
        Ok(())
    }

    pub fn sync_profile(&self, profile: HistorySource) -> io::Result<()> {
        let _write = self.files.write_guard.lock().unwrap();
        sync_profile(&self.files, &self.state, profile).map(|_| ())
    }

    pub fn remove_profiles(&self, profiles: Vec<Uuid>) -> io::Result<()> {
        let _write = self.files.write_guard.lock().unwrap();
        {
            let mut state = self.state.lock().unwrap();
            for profile in profiles {
                state.pending_removals.insert(profile);
                state.profiles.insert(
                    HistorySource::Ssh(profile),
                    ProfileHistory {
                        removed: true,
                        ..ProfileHistory::default()
                    },
                );
            }
        }
        retry_removals(&self.files, &self.state).map(|_| ())
    }

    pub fn has_pending_removals(&self) -> bool {
        !self.state.lock().unwrap().pending_removals.is_empty()
    }
}

impl Drop for CommandHistoryStore {
    fn drop(&mut self) {
        self.state.lock().unwrap().closing = true;
        if let Some((stop, worker)) = self.writer.take() {
            drop(stop);
            if worker.join().is_ok() {
                return;
            }
        }
        flush(&self.files, &self.state);
        let _ = retry_removals(&self.files, &self.state);
    }
}

pub(crate) struct CommandHistory {
    state: SharedHistory,
    pub(super) source: HistorySource,
    endpoint: Arc<str>,
}

impl CommandHistory {
    pub(super) fn record(&self, entry: Entry) {
        let mut state = self.state.lock().unwrap();
        if state.closing {
            return;
        }
        let history = state
            .profiles
            .get_mut(&self.source)
            .expect("open command history");
        if history.removed {
            return;
        }
        let record = Record {
            endpoint: self.endpoint.clone(),
            entry,
            recorded_at: Some(SystemTime::now()),
            use_count: 1,
        };
        remember(&mut history.recent, record.clone());
        history.pending.push_front(record);
    }

    pub(super) fn matching(&self, prefix: &str, rank_by_usage: bool) -> Vec<Arc<str>> {
        let state = self.state.lock().unwrap();
        let matching = state.profiles[&self.source].recent.iter().filter(|record| {
            record.endpoint == self.endpoint && is_match(&record.entry.command, prefix)
        });
        if !rank_by_usage {
            return matching
                .take(LIST_LIMIT)
                .map(|record| record.entry.command.clone())
                .collect();
        }
        let mut ranked: Vec<_> = matching.collect();
        ranked.sort_by_key(|record| record.usage_rank());
        ranked
            .into_iter()
            .take(LIST_LIMIT)
            .map(|record| record.entry.command.clone())
            .collect()
    }
}

fn remember(records: &mut VecDeque<Record>, mut record: Record) {
    if let Some(index) = records.iter().position(|previous| {
        previous.endpoint == record.endpoint && previous.entry.command == record.entry.command
    }) && let Some(previous) = records.remove(index)
    {
        record.use_count = record.use_count.saturating_add(previous.use_count);
        record.recorded_at = record.recorded_at.max(previous.recorded_at);
    }
    records.push_front(record);
    records.truncate(HISTORY_LIMIT);
}

fn sync(files: &HistoryFiles, state: &SharedHistory, events: Option<&ssh::Events>) {
    let removals = {
        let _write = files.write_guard.lock().unwrap();
        retry_removals(files, state)
    };
    if matches!(removals, Ok(true))
        && let Some(events) = events
    {
        let _ = events.unbounded_send(ssh::Event::CommandHistoryCleanupDone);
    }
    let profiles: Vec<_> = state
        .lock()
        .unwrap()
        .profiles
        .iter()
        .filter(|(_, history)| !history.removed)
        .map(|(&profile, _)| profile)
        .collect();
    for profile in profiles {
        let result = {
            let _write = files.write_guard.lock().unwrap();
            sync_profile(files, state, profile)
        };
        if matches!(result, Ok(true))
            && let Some(events) = events
        {
            let _ = events.unbounded_send(ssh::Event::CommandHistoryChanged(profile));
        }
    }
}

fn sync_profile(
    files: &HistoryFiles,
    state: &SharedHistory,
    profile: HistorySource,
) -> io::Result<bool> {
    let saved = files.read(profile)?;
    let mut state = state.lock().unwrap();
    Ok(state
        .profiles
        .get_mut(&profile)
        .is_some_and(|history| !history.removed && history.sync(saved)))
}

fn retry_removals(files: &HistoryFiles, state: &SharedHistory) -> io::Result<bool> {
    let profiles = state.lock().unwrap().pending_removals.clone();
    let mut error = None;
    for &profile in &profiles {
        match files.remove_profile(profile) {
            Ok(()) => {
                state.lock().unwrap().pending_removals.remove(&profile);
            }
            Err(cause) => {
                error.get_or_insert(cause);
            }
        }
    }
    error.map_or(Ok(!profiles.is_empty()), Err)
}

fn flush(files: &HistoryFiles, state: &SharedHistory) {
    let _write = files.write_guard.lock().unwrap();
    let profiles: Vec<_> = state
        .lock()
        .unwrap()
        .profiles
        .iter()
        .filter(|(_, history)| history.needs_save || !history.pending.is_empty())
        .map(|(&profile, _)| profile)
        .collect();
    for profile in profiles {
        if let Err(error) = flush_profile(files, state, profile) {
            eprintln!("Could not save command history for {profile}: {error}");
        }
    }
}

fn flush_profile(
    files: &HistoryFiles,
    state: &SharedHistory,
    profile: HistorySource,
) -> io::Result<()> {
    // Release the history mutex before waiting on the filesystem.
    let (mut pending, needs_save) = {
        let mut state = state.lock().unwrap();
        let Some(history) = state.profiles.get_mut(&profile) else {
            return Ok(());
        };
        (
            std::mem::take(&mut history.pending),
            std::mem::take(&mut history.needs_save),
        )
    };
    if (needs_save || !pending.is_empty())
        && let Err(error) = files.save(profile, &pending)
    {
        let mut state = state.lock().unwrap();
        let history = state
            .profiles
            .get_mut(&profile)
            .expect("open command history");
        history.pending.append(&mut pending);
        history.needs_save |= needs_save;
        return Err(error);
    }
    Ok(())
}

#[derive(Clone)]
struct HistoryFiles {
    root: PathBuf,
    previous_root: PathBuf,
    config_dir: PathBuf,
    write_guard: Arc<Mutex<()>>,
}

impl HistoryFiles {
    fn active(&self) -> io::Result<Self> {
        let mut files = self.clone();
        match fs::read(self.config_dir.join(LOCATION_FILE)) {
            Ok(bytes) => {
                let root: PathBuf = serde_json::from_slice(&bytes)?;
                if !root.is_absolute() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "The history path must be absolute.",
                    ));
                }
                files.previous_root = root.clone();
                files.root = root;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        Ok(files)
    }

    fn lock_location(&self) -> io::Result<fs::File> {
        storage::lock(&self.config_dir, "command-history-location.lock")
    }

    #[cfg(windows)]
    fn relocate(
        &self,
        state: &SharedHistory,
        directory: &Path,
        mut progress: impl FnMut(HistoryRelocationProgress),
    ) -> io::Result<PathBuf> {
        if !directory.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Choose an absolute folder path.",
            ));
        }
        check_writable(directory).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("Cannot write to {}. {error}", directory.display()),
            )
        })?;
        progress(HistoryRelocationProgress::PreparingHistory);

        let _write = self.write_guard.lock().unwrap();
        let _location = self.lock_location()?;
        let source = self.active()?;
        let selected = directory.canonicalize()?;
        if source
            .root
            .canonicalize()
            .is_ok_and(|root| root == selected)
        {
            return Ok(source.root);
        }

        let (pending, removals) = {
            let state = state.lock().unwrap();
            let pending: HashMap<_, _> = state
                .profiles
                .iter()
                .filter(|(_, history)| !history.pending.is_empty())
                .map(|(&profile, history)| (profile, history.pending.clone()))
                .collect();
            (pending, state.pending_removals.clone())
        };
        let mut profiles = HashSet::new();
        collect_history_profiles(&source.root, &mut profiles)?;
        if source.previous_root != source.root {
            collect_history_profiles(&source.previous_root, &mut profiles)?;
        }
        profiles.extend(pending.keys().copied());
        profiles.extend(removals.iter().copied().map(HistorySource::Ssh));

        let destination = new_history_directory(directory).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!(
                    "Could not create a history folder in {}. {error}",
                    directory.display()
                ),
            )
        })?;
        let total = profiles.len();
        if total != 0 {
            progress(HistoryRelocationProgress::Copying {
                completed: 0,
                total,
            });
        }
        for (index, profile) in profiles.into_iter().enumerate() {
            let removed = matches!(profile, HistorySource::Ssh(id) if removals.contains(&id));
            if removed || source.is_removed(profile)? {
                storage::replace(&destination.path().join(format!("{profile}.removed")), b"")?;
            } else {
                let mut history = source.read_at_root(profile)?;
                if let Some(records) = pending.get(&profile) {
                    history.apply_pending(records);
                }
                write_history(&history_file(destination.path(), profile), &mut history)?;
            }
            progress(HistoryRelocationProgress::Copying {
                completed: index + 1,
                total,
            });
        }

        progress(HistoryRelocationProgress::Switching { total });
        let location = serde_json::to_vec(destination.path())?;
        storage::replace(&self.config_dir.join(LOCATION_FILE), &location)?;
        let destination = destination.keep();
        let mut state = state.lock().unwrap();
        for (profile, records) in pending {
            if let Some(history) = state.profiles.get_mut(&profile) {
                // New submissions arrived at the front while the snapshot was being copied.
                history
                    .pending
                    .truncate(history.pending.len() - records.len());
            }
        }
        Ok(destination)
    }

    fn read(&self, profile: HistorySource) -> io::Result<StoredHistory> {
        self.active()?.read_at_root(profile)
    }

    fn read_at_root(&self, profile: HistorySource) -> io::Result<StoredHistory> {
        if self.is_removed(profile)? {
            return Ok(StoredHistory {
                removed: true,
                ..StoredHistory::default()
            });
        }
        match read_history(&history_file(&self.root, profile))? {
            Some(history) => Ok(history),
            None => self.read_previous(profile),
        }
    }

    fn load(&self, profile: HistorySource) -> io::Result<ProfileHistory> {
        self.active()?.load_at_root(profile)
    }

    fn load_at_root(&self, profile: HistorySource) -> io::Result<ProfileHistory> {
        if self.is_removed(profile)? {
            return Ok(ProfileHistory {
                removed: true,
                ..ProfileHistory::default()
            });
        }
        if let Some(current) = read_history(&history_file(&self.root, profile))? {
            return Ok(ProfileHistory {
                needs_save: current.version < FORMAT_VERSION,
                recent: current.recent,
                ..ProfileHistory::default()
            });
        }
        let previous = self.read_previous(profile)?;
        Ok(ProfileHistory {
            needs_save: !previous.recent.is_empty(),
            recent: previous.recent,
            ..ProfileHistory::default()
        })
    }

    fn read_previous(&self, profile: HistorySource) -> io::Result<StoredHistory> {
        if self.previous_root == self.root {
            return Ok(StoredHistory::default());
        }
        Ok(read_history(&history_file(&self.previous_root, profile))?.unwrap_or_default())
    }

    fn save(&self, profile: HistorySource, pending: &VecDeque<Record>) -> io::Result<()> {
        let _location = self.lock_location()?;
        self.active()?.save_at_root(profile, pending)
    }

    fn save_at_root(&self, profile: HistorySource, pending: &VecDeque<Record>) -> io::Result<()> {
        let _lock = storage::lock(&self.root, &format!("{profile}.lock"))?;
        if self.is_removed(profile)? {
            return Ok(());
        }
        let path = history_file(&self.root, profile);
        // Use the current file if another window already migrated or saved this history.
        let mut history = match read_history(&path)? {
            Some(history) if pending.is_empty() && history.version == FORMAT_VERSION => {
                return Ok(());
            }
            Some(history) => history,
            None => self.read_previous(profile)?,
        };
        history.apply_pending(pending);
        write_history(&path, &mut history)
    }

    fn delete(&self, profile: HistorySource, keys: &HashSet<String>) -> io::Result<StoredHistory> {
        let _location = self.lock_location()?;
        self.active()?.delete_at_root(profile, keys)
    }

    fn delete_at_root(
        &self,
        profile: HistorySource,
        keys: &HashSet<String>,
    ) -> io::Result<StoredHistory> {
        let lock_name = format!("{profile}.lock");
        let _lock = storage::lock(&self.root, &lock_name)?;
        if self.is_removed(profile)? {
            return Ok(StoredHistory {
                removed: true,
                ..StoredHistory::default()
            });
        }
        let previous = history_file(&self.previous_root, profile);
        let previous_lock = (self.previous_root != self.root && previous.try_exists()?)
            .then(|| storage::lock(&self.previous_root, &lock_name))
            .transpose()?;
        let cutoff = SystemTime::now();
        if previous_lock.is_some()
            && let Some(mut history) = read_history(&previous)?
        {
            history.delete(keys, cutoff);
            write_history(&previous, &mut history)?;
        }

        let path = history_file(&self.root, profile);
        let mut history = self.read_at_root(profile)?;
        history.delete(keys, cutoff);
        write_history(&path, &mut history)?;
        Ok(history)
    }

    fn removal_marker(&self, profile: HistorySource) -> PathBuf {
        self.root.join(format!("{profile}.removed"))
    }

    fn is_removed(&self, profile: HistorySource) -> io::Result<bool> {
        self.removal_marker(profile).try_exists()
    }

    fn remove_profile(&self, profile: Uuid) -> io::Result<()> {
        let _location = self.lock_location()?;
        self.active()?.remove_profile_at_root(profile)
    }

    fn remove_profile_at_root(&self, profile: Uuid) -> io::Result<()> {
        let profile = HistorySource::Ssh(profile);
        let lock_name = format!("{profile}.lock");
        let _lock = storage::lock(&self.root, &lock_name)?;
        let marker = self.removal_marker(profile);
        if !marker.try_exists()? {
            // Older sessions can still hold commands for this connection in memory.
            storage::replace(&marker, b"")?;
        }
        remove_history_file(&history_file(&self.root, profile))?;
        if self.previous_root != self.root {
            let previous = history_file(&self.previous_root, profile);
            if previous.try_exists()? {
                let _previous_lock = storage::lock(&self.previous_root, &lock_name)?;
                remove_history_file(&previous)?;
            }
        }
        Ok(())
    }
}

#[derive(Default, Deserialize, Serialize)]
struct StoredHistory {
    #[serde(default)]
    version: u32,
    recent: VecDeque<Record>,
    #[serde(default)]
    cleared: HashMap<Arc<str>, SystemTime>,
    #[serde(default)]
    deleted: HashMap<String, SystemTime>,
    #[serde(skip)]
    removed: bool,
}

impl StoredHistory {
    fn keeps(&self, record: &Record) -> bool {
        !self.removed
            && self
                .cleared
                .get(record.endpoint.as_ref())
                .is_none_or(|&cutoff| record.is_after(cutoff))
            && (self.deleted.is_empty()
                || self
                    .deleted
                    .get(&record.key())
                    .is_none_or(|&cutoff| record.is_after(cutoff)))
    }

    fn apply_pending(&mut self, pending: &VecDeque<Record>) {
        for record in pending.iter().rev() {
            if self.keeps(record) {
                remember(&mut self.recent, record.clone());
            }
        }
    }

    fn delete(&mut self, keys: &HashSet<String>, cutoff: SystemTime) {
        for key in keys {
            let latest = self.deleted.entry(key.clone()).or_insert(cutoff);
            *latest = (*latest).max(cutoff);
        }
        self.recent
            .retain(|record| !keys.contains(&record.key()) || record.is_after(cutoff));
    }
}

#[cfg(windows)]
fn check_writable(directory: &Path) -> io::Result<()> {
    let mut probe = tempfile::NamedTempFile::new_in(directory)?;
    probe.write_all(b"RsTerminal")?;
    probe.as_file().sync_all()?;
    probe.close()
}

#[cfg(windows)]
fn new_history_directory(parent: &Path) -> io::Result<tempfile::TempDir> {
    // Keep any existing history in the chosen folder intact.
    match tempfile::Builder::new()
        .prefix("command-history")
        .rand_bytes(0)
        .tempdir_in(parent)
    {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => tempfile::Builder::new()
            .prefix("command-history-")
            .tempdir_in(parent),
        result => result,
    }
}

#[cfg(windows)]
fn collect_history_profiles(
    directory: &Path,
    profiles: &mut HashSet<HistorySource>,
) -> io::Result<()> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let path = entry?.path();
        if !matches!(
            path.extension().and_then(|ext| ext.to_str()),
            Some("json" | "removed")
        ) {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        if let Ok(id) = Uuid::parse_str(name) {
            profiles.insert(HistorySource::Ssh(id));
        } else if let Some(shell) = crate::local::Shell::ALL
            .into_iter()
            .find(|shell| shell.name() == name)
        {
            profiles.insert(HistorySource::Local(shell));
        }
    }
    Ok(())
}

fn history_file(root: &Path, profile: HistorySource) -> PathBuf {
    root.join(format!("{profile}.json"))
}

fn remove_history_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn read_history(path: &Path) -> io::Result<Option<StoredHistory>> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum HistoryFile {
        WithClears(StoredHistory),
        Previous(VecDeque<Record>),
    }

    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut history = match serde_json::from_slice(&bytes)? {
        HistoryFile::WithClears(history) => history,
        HistoryFile::Previous(recent) => StoredHistory {
            recent,
            ..StoredHistory::default()
        },
    };
    if history.version > FORMAT_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Unsupported command history version",
        ));
    }
    let mut recent = std::mem::take(&mut history.recent);
    let mut seen = HashSet::new();
    recent.retain(|record| {
        let command = record.entry.command.as_ref();
        seen.len() < HISTORY_LIMIT
            && !command.is_empty()
            && command.len() <= MAX_COMMAND_BYTES
            && !command.starts_with(char::is_whitespace)
            && !command.contains(char::is_control)
            && history.keeps(record)
            && seen.insert((record.endpoint.clone(), record.entry.command.clone()))
    });
    history.recent = recent;
    Ok(Some(history))
}

fn write_history(path: &Path, history: &mut StoredHistory) -> io::Result<()> {
    history.version = FORMAT_VERSION;
    let bytes = serde_json::to_vec(history)?;
    storage::replace(path, &bytes)
}
