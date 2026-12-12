use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use iced::keyboard::Modifiers;
use tokio::sync::oneshot;
use uuid::Uuid;

use super::{Session, Workspace};
use crate::files::{self, Listing, ROOT};
use crate::ssh::Tab;

const MIN_LIST_HEIGHT: f32 = 48.0;
const MIN_COLUMN_WIDTHS: [f32; 6] = [88.0, 148.0, 74.0, 64.0, 92.0, 72.0];
const DEFAULT_DIRECTORY_PERMISSIONS: &str = "0755";

#[derive(Clone, Debug)]
pub(crate) enum FileAction {
    TogglePanel,
    Resize(f32),
    ResizeColumn {
        index: usize,
        width: f32,
        available: f32,
    },
    ToggleFollow,
    SyncTerminalDirectory,
    Root,
    Parent,
    Refresh,
    GoToPath(String),
    Select {
        listing: Uuid,
        entry: usize,
        dragging: bool,
    },
    ExtendSelection {
        listing: Uuid,
        entry: usize,
    },
    EndSelection,
    ClearSelection,
    Open {
        listing: Uuid,
        entry: usize,
    },
    Scroll {
        listing: Uuid,
        first_row: usize,
    },
    Retry,
    DismissListingError,
}

pub(crate) struct FilePanelHeight {
    preferred: f32,
    limit: f32,
}

impl FilePanelHeight {
    pub(super) fn new(preferred: Option<f32>) -> Self {
        let preferred = preferred
            .filter(|height| height.is_finite())
            .map_or(120.0, |height| height.max(MIN_LIST_HEIGHT));
        Self {
            preferred,
            limit: f32::INFINITY,
        }
    }

    pub fn preferred(&self) -> f32 {
        self.preferred
    }

    pub fn current(&self, reserved: f32) -> f32 {
        self.preferred
            .min((self.limit - reserved).max(MIN_LIST_HEIGHT))
    }

    pub fn set_limit(&mut self, height: f32) {
        self.limit = height.max(MIN_LIST_HEIGHT);
    }
}

pub(crate) struct FileColumns {
    shares: [f32; 6],
}

impl Default for FileColumns {
    fn default() -> Self {
        Self {
            shares: [0.20, 0.13, 0.17, 0.16, 0.17, 0.17],
        }
    }
}

impl FileColumns {
    pub fn widths(&self, available: f32) -> [f32; 6] {
        let minimum: f32 = MIN_COLUMN_WIDTHS.iter().sum();
        let surplus = available - minimum;
        if surplus < 0.0 {
            return MIN_COLUMN_WIDTHS.map(|width| width * available / minimum);
        }
        std::array::from_fn(|index| MIN_COLUMN_WIDTHS[index] + surplus * self.shares[index])
    }

    fn resize(&mut self, index: usize, width: f32, available: f32) {
        let surplus = available - MIN_COLUMN_WIDTHS.iter().sum::<f32>();
        if surplus <= 0.0 || index >= self.shares.len() - 1 {
            return;
        }
        let pair = self.shares[index] + self.shares[index + 1];
        let share = ((width - MIN_COLUMN_WIDTHS[index]) / surplus).clamp(0.0, pair);
        self.shares[index] = share;
        self.shares[index + 1] = pair - share;
    }
}

pub(crate) struct DirectoryDraft {
    pub parent: Vec<u8>,
    pub name: String,
    pub permissions: String,
    pub error: Option<String>,
    pub(super) tab: Uuid,
    pending: Option<(Uuid, oneshot::Sender<()>)>,
}

impl DirectoryDraft {
    pub fn saving(&self) -> bool {
        self.pending.is_some()
    }

    pub fn valid_name(&self) -> bool {
        !self.name.trim().is_empty()
            && !matches!(self.name.as_str(), "." | "..")
            && !self
                .name
                .chars()
                .any(|ch| ch.is_control() || matches!(ch, '/' | '\\'))
    }

    pub fn mode(&self) -> Option<u32> {
        let value = self.permissions.trim();
        if !(3..=4).contains(&value.len())
            || !value.bytes().all(|digit| (b'0'..=b'7').contains(&digit))
        {
            return None;
        }
        u32::from_str_radix(value, 8).ok()
    }
}

#[derive(Default)]
pub(crate) struct Browser {
    pub listing: Option<(Uuid, Arc<Listing>)>,
    failure: Option<Failure>,
    pub first_row: usize,
    pub selection: Option<FileSelection>,
    pub pending: Option<Pending>,
    pub notice: Option<String>,
    pub follow_error: Option<String>,
    last_shell_directory: Option<Arc<[u8]>>,
    last_completed_mkdirs: u64,
    browsing_manually: bool,
}

pub(crate) struct FileSelection {
    anchor: usize,
    pub drag_end: Option<usize>,
    // Sorted, nonempty ranges that never overlap or touch.
    ranges: Vec<Range<usize>>,
}

impl FileSelection {
    fn new(anchor: usize) -> Self {
        Self {
            anchor,
            drag_end: None,
            ranges: Vec::new(),
        }
    }

    fn range_to(&self, end: usize, count: usize) -> Range<usize> {
        // An endpoint equal to the entry count is in the blank space below the rows.
        self.anchor.min(end)..self.anchor.max(end).saturating_add(1).min(count)
    }

    fn replace_range(&mut self, range: Range<usize>) {
        self.ranges.clear();
        if !range.is_empty() {
            self.ranges.push(range);
        }
    }

    pub fn contains(&self, entry: usize) -> bool {
        self.containing_range(entry).is_some()
    }

    fn containing_range(&self, entry: usize) -> Option<usize> {
        let index = self.ranges.partition_point(|range| range.end <= entry);
        self.ranges
            .get(index)
            .filter(|range| range.contains(&entry))
            .map(|_| index)
    }

    fn add_range(&mut self, mut range: Range<usize>) {
        let first = self.ranges.partition_point(|old| old.end < range.start);
        let end = self.ranges.partition_point(|old| old.start <= range.end);
        if first < end {
            range.start = range.start.min(self.ranges[first].start);
            range.end = range.end.max(self.ranges[end - 1].end);
        }
        drop(self.ranges.splice(first..end, [range]));
    }

    fn toggle(&mut self, entry: usize) {
        if let Some(index) = self.containing_range(entry) {
            let range = &self.ranges[index];
            let remaining = [range.start..entry, entry + 1..range.end];
            drop(self.ranges.splice(
                index..index + 1,
                remaining.into_iter().filter(|range| !range.is_empty()),
            ));
        } else {
            self.add_range(entry..entry + 1);
        }
    }
}

pub(crate) struct Failure {
    pub path: Vec<u8>,
    pub message: String,
    following: bool,
    dismissed: bool,
}

pub(crate) struct Pending {
    id: Uuid,
    pub path: Vec<u8>,
    following: bool,
    _cancel: oneshot::Sender<()>,
}

impl Browser {
    pub fn current_path(&self) -> &[u8] {
        self.listing
            .as_ref()
            .map_or(ROOT, |(_, listing)| listing.path.as_slice())
    }

    pub fn visible_failure(&self) -> Option<&Failure> {
        // Retain dismissed failures to suppress automatic retries of the initial listing.
        self.failure.as_ref().filter(|failure| !failure.dismissed)
    }

    fn select(&mut self, entry: usize, count: usize, dragging: bool, modifiers: Modifiers) {
        if entry == count && (modifiers.shift() || modifiers.control()) {
            return;
        }
        let selection = self
            .selection
            .get_or_insert_with(|| FileSelection::new(entry));
        selection.drag_end = None;
        if modifiers.shift() {
            if selection.anchor >= count {
                selection.anchor = entry;
            }
            if modifiers.control() {
                selection.add_range(selection.range_to(entry, count));
            } else {
                selection.replace_range(selection.range_to(entry, count));
            }
        } else {
            selection.anchor = entry;
            if modifiers.control() {
                selection.toggle(entry);
            } else {
                selection.drag_end = dragging.then_some(entry);
                selection.replace_range(selection.range_to(entry, count));
            }
        }
    }

    pub(super) fn select_for_menu(&mut self, entry: usize) -> impl Iterator<Item = usize> + '_ {
        let selection = self
            .selection
            .get_or_insert_with(|| FileSelection::new(entry));
        selection.drag_end = None;
        if !selection.contains(entry) {
            selection.anchor = entry;
            selection.replace_range(entry..entry + 1);
        }
        selection.ranges.iter().cloned().flatten()
    }

    fn end_selection(&mut self) {
        if let Some(selection) = &mut self.selection {
            selection.drag_end = None;
        }
    }

    pub(super) fn reset_scroll(&mut self) {
        self.first_row = 0;
        self.end_selection();
        if let Some((key, _)) = &mut self.listing {
            *key = Uuid::new_v4();
        }
    }

    pub(super) fn finish(&mut self, id: Uuid, result: Result<Arc<Listing>, String>) {
        if !self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.id == id)
        {
            return;
        }
        let pending = self.pending.take().unwrap();
        match result {
            Ok(listing) => {
                self.listing = Some((id, listing));
                self.first_row = 0;
                self.selection = None;
            }
            Err(message) => {
                self.failure = Some(Failure {
                    path: pending.path,
                    message,
                    following: pending.following,
                    dismissed: false,
                });
            }
        }
    }

    fn request(&mut self, tab: &Tab, path: Vec<u8>, following: bool) {
        if let Some(pending) = &mut self.pending
            && pending.path == path
        {
            pending.following &= following;
            return;
        }
        if self
            .listing
            .as_ref()
            .is_some_and(|(_, listing)| listing.path == path)
        {
            self.pending = None;
            self.failure = None;
            return;
        }
        self.start_listing(tab, path, following);
    }

    pub(super) fn refresh_directory(&mut self, tab: &Tab, path: &[u8]) {
        let following = match &self.pending {
            Some(pending) if pending.path.as_slice() == path => pending.following,
            None if self
                .listing
                .as_ref()
                .is_some_and(|(_, listing)| listing.path.as_slice() == path) =>
            {
                false
            }
            _ => return,
        };
        self.start_listing(tab, path.to_vec(), following);
    }

    fn start_listing(&mut self, tab: &Tab, path: Vec<u8>, following: bool) {
        self.pending = None;
        self.failure = None;
        let id = Uuid::new_v4();
        match tab.list_directory(id, path.clone()) {
            Ok(cancel) => {
                self.pending = Some(Pending {
                    id,
                    path,
                    following,
                    _cancel: cancel,
                });
            }
            Err(message) => {
                self.failure = Some(Failure {
                    path,
                    message,
                    following,
                    dismissed: false,
                });
            }
        }
    }

    fn stop_following(&mut self) {
        self.last_shell_directory = None;
        self.browsing_manually = false;
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.following)
        {
            self.pending = None;
        }
        if self
            .failure
            .as_ref()
            .is_some_and(|failure| failure.following)
        {
            self.failure = None;
        }
    }

    pub(super) fn resume_following(&mut self, tab: &Tab, directory: Arc<[u8]>) {
        if self.browsing_manually {
            self.browsing_manually = false;
            self.request(tab, directory.to_vec(), true);
            self.last_shell_directory = Some(directory);
        }
    }

    fn update_directory(&mut self, tab: &Tab, follow: bool) {
        let shell = tab.screen.shell_state();
        let refresh = self.last_completed_mkdirs != shell.completed_mkdirs;
        self.last_completed_mkdirs = shell.completed_mkdirs;
        if follow
            && let Some(directory) = shell.directory
            && self.last_shell_directory.as_ref() != Some(&directory)
        {
            let path = directory.to_vec();
            self.last_shell_directory = Some(directory);
            self.browsing_manually = false;
            if refresh {
                self.start_listing(tab, path, true);
            } else {
                self.request(tab, path, true);
            }
            return;
        }
        if refresh {
            // A pending navigation takes precedence over the rows still on screen.
            let current = self
                .pending
                .as_ref()
                .map(|pending| (&pending.path, pending.following))
                .or_else(|| {
                    self.listing
                        .as_ref()
                        .map(|(_, listing)| (&listing.path, false))
                });
            if let Some((path, following)) = current {
                self.start_listing(tab, path.clone(), following);
                return;
            }
        }
        if self.listing.is_none() && self.pending.is_none() && self.failure.is_none() {
            self.request(tab, ROOT.to_vec(), false);
        }
    }
}

impl Session {
    pub fn can_refresh_files(&self) -> bool {
        self.is_connected() && self.tab.is_some() && self.files.pending.is_none()
    }
}

impl Workspace {
    pub fn editable_file_path(&self) -> Option<&[u8]> {
        if !self.files_expanded
            || !self.can_manage_tree()
            || self.tree_menu.is_some()
            || self.terminal_menu.is_some()
            || self.terminal_send_dialog.is_some()
        {
            return None;
        }
        #[cfg(windows)]
        if self.update_dialog.is_some() {
            return None;
        }
        let session = self.active.and_then(|id| self.sessions.get(&id))?;
        session.tab.as_ref().filter(|_| session.is_connected())?;
        Some(session.files.current_path())
    }

    pub(super) fn directory_target(&self) -> Option<(&Tab, &Arc<Listing>)> {
        if self.file_task.is_some()
            || !self.files_expanded
            || !self.can_manage_tree()
            || self.tree_menu.is_some()
        {
            return None;
        }
        let session = self.active.and_then(|id| self.sessions.get(&id))?;
        let tab = session.tab.as_ref().filter(|_| session.is_connected())?;
        let (_, listing) = session.files.listing.as_ref()?;
        Some((tab, listing))
    }

    pub fn can_open_directory_editor(&self) -> bool {
        self.directory_target().is_some()
    }

    pub fn open_directory_editor(&mut self) -> bool {
        let Some((tab, listing)) = self.directory_target() else {
            return false;
        };
        self.directory_draft = Some(DirectoryDraft {
            parent: listing.path.clone(),
            name: String::new(),
            permissions: DEFAULT_DIRECTORY_PERMISSIONS.into(),
            error: None,
            tab: tab.id,
            pending: None,
        });
        self.terminal_focused = false;
        true
    }

    pub fn close_directory_editor(&mut self) -> bool {
        if self
            .directory_draft
            .as_ref()
            .is_some_and(|draft| !draft.saving())
        {
            self.directory_draft = None;
            self.terminal_focused = self.active.is_some();
            return true;
        }
        false
    }

    pub(super) fn directory_tab(
        sessions: &HashMap<usize, super::Session>,
        id: Uuid,
    ) -> Option<&Tab> {
        sessions
            .values()
            .filter(|session| session.is_connected())
            .find_map(|session| session.tab.as_ref().filter(|tab| tab.id == id))
    }

    pub fn can_create_directory(&self, draft: &DirectoryDraft) -> bool {
        !draft.saving()
            && draft.valid_name()
            && draft.mode().is_some()
            && self.trust.is_empty()
            && Self::directory_tab(&self.sessions, draft.tab).is_some()
    }

    pub fn create_directory(&mut self) {
        let Some(draft) = self.directory_draft.as_mut() else {
            return;
        };
        if draft.saving() || !draft.valid_name() || !self.trust.is_empty() {
            return;
        }
        let Some(mode) = draft.mode() else {
            return;
        };
        let Some(tab) = Self::directory_tab(&self.sessions, draft.tab) else {
            return;
        };
        let id = Uuid::new_v4();
        let path = files::join(&draft.parent, draft.name.as_bytes());
        match tab.create_directory(id, path, mode) {
            Ok(cancel) => {
                draft.pending = Some((id, cancel));
                draft.error = None;
            }
            Err(error) => draft.error = Some(error),
        }
    }

    pub(super) fn finish_directory_creation(
        &mut self,
        tab: Uuid,
        id: Uuid,
        result: Result<(), String>,
    ) {
        let Some(draft) = self.directory_draft.as_mut().filter(|draft| {
            draft.tab == tab
                && draft
                    .pending
                    .as_ref()
                    .is_some_and(|(pending, _)| *pending == id)
        }) else {
            return;
        };
        draft.pending = None;
        if let Err(error) = result {
            draft.error = Some(error);
            return;
        }
        let parent = std::mem::take(&mut draft.parent);
        self.close_directory_editor();
        if let Some(session) = self.live_session(tab)
            && let Some(tab) = &session.tab
        {
            session.files.refresh_directory(tab, &parent);
        }
    }

    pub(super) fn check_directory_connection(&mut self) {
        if let Some(draft) = &mut self.directory_draft
            && Self::directory_tab(&self.sessions, draft.tab).is_none()
        {
            draft.pending = None;
            draft.error = Some("SSH session closed".into());
        }
    }

    pub(super) fn refresh_active_files(&mut self) {
        if !self.files_expanded {
            return;
        }
        if let Some(session) = self.active.and_then(|id| self.sessions.get_mut(&id))
            && session.is_connected()
            && let Some(tab) = &session.tab
            && let Some(profile) = session.ssh_profile()
        {
            session.files.update_directory(
                tab,
                self.profiles[profile].connection.follow_terminal_directory,
            );
        }
    }

    fn toggle_file_follow(&mut self) {
        let Some(profile) = self.active_profile() else {
            return;
        };
        let mut connection = self.profiles[profile].connection.clone();
        connection.follow_terminal_directory = !connection.follow_terminal_directory;
        if let Err(error) = self.persist(Some((Some(profile), &connection))) {
            if let Some(session) = self.active.and_then(|id| self.sessions.get_mut(&id)) {
                session.files.follow_error = Some(error);
            }
            return;
        }
        for session in self
            .sessions
            .values_mut()
            .filter(|session| session.ssh_profile() == Some(profile))
        {
            if !connection.follow_terminal_directory {
                session.files.stop_following();
            }
            session.files.follow_error = None;
        }
        self.profiles[profile].connection = connection;
        self.refresh_active_files();
    }

    pub fn file_action(&mut self, action: FileAction) {
        if self.remote_editor.is_some() && !matches!(action, FileAction::EndSelection) {
            return;
        }
        match action {
            FileAction::TogglePanel => {
                self.files_expanded = !self.files_expanded;
                self.file_path_input = None;
                if let Some(session) = self.active.and_then(|id| self.sessions.get_mut(&id)) {
                    session.files.reset_scroll();
                }
                self.refresh_active_files();
                return;
            }
            FileAction::Resize(height) => {
                if self.files_expanded {
                    self.files_height.preferred =
                        height.clamp(MIN_LIST_HEIGHT, self.files_height.limit);
                }
                return;
            }
            FileAction::ResizeColumn {
                index,
                width,
                available,
            } => {
                self.file_columns.resize(index, width, available);
                return;
            }
            FileAction::ToggleFollow => {
                self.toggle_file_follow();
                return;
            }
            _ => {}
        }
        let Some(session) = self.active.and_then(|id| self.sessions.get_mut(&id)) else {
            return;
        };
        if !self.files_expanded || !session.is_connected() {
            return;
        }
        let (Some(tab), Some(profile)) = (&session.tab, session.ssh_profile()) else {
            return;
        };
        let modifiers = self.keyboard_modifiers;
        let modifying_selection = modifiers.shift() || modifiers.control();
        let files = &mut session.files;
        let current = files.listing.as_ref();
        let path = match action {
            FileAction::SyncTerminalDirectory => {
                if let Some(directory) = tab.screen.shell_state().directory {
                    self.file_path_input = None;
                    files.browsing_manually = false;
                    files.request(tab, directory.to_vec(), false);
                }
                None
            }
            FileAction::Root => Some(ROOT.to_vec()),
            FileAction::Parent => current
                .and_then(|(_, listing)| files::parent(&listing.path))
                .map(<[u8]>::to_vec),
            FileAction::Refresh => {
                if files.pending.is_none() {
                    self.file_path_input = None;
                    files.start_listing(tab, files.current_path().to_vec(), false);
                }
                None
            }
            FileAction::GoToPath(path) => {
                let path = path.into_bytes();
                if path.starts_with(ROOT) || path.as_slice() == b"~" || path.starts_with(b"~/") {
                    Some(path)
                } else {
                    Some(files::join(files.current_path(), &path))
                }
            }
            FileAction::Select {
                listing,
                entry,
                dragging,
            } => {
                if let Some((id, current)) = current
                    && *id == listing
                    && entry <= current.entries.len()
                {
                    files.select(entry, current.entries.len(), dragging, modifiers);
                }
                None
            }
            FileAction::ExtendSelection { listing, entry } => {
                if let Some((id, current)) = current
                    && *id == listing
                    && entry <= current.entries.len()
                    && let Some(selection) = &mut files.selection
                    && selection.drag_end.is_some_and(|end| end != entry)
                {
                    selection.drag_end = Some(entry);
                    selection.replace_range(selection.range_to(entry, current.entries.len()));
                }
                None
            }
            FileAction::EndSelection => {
                files.end_selection();
                None
            }
            FileAction::ClearSelection => {
                if !modifying_selection {
                    files.selection = None;
                }
                None
            }
            FileAction::Open { listing, entry } => {
                let Some((_, listing)) =
                    current.filter(|(id, _)| *id == listing && !modifying_selection)
                else {
                    return;
                };
                let Some(entry) = listing.entries.get(entry) else {
                    return;
                };
                if entry.kind == files::Kind::File {
                    let target = super::file_menu::FileTarget {
                        tab: tab.id,
                        parent: listing.path.clone(),
                        items: vec![files::FileItem {
                            name: entry.name.clone(),
                            kind: entry.kind,
                        }],
                    };
                    files.end_selection();
                    self.open_remote_editor(target);
                    return;
                }
                entry
                    .kind
                    .can_open()
                    .then(|| files::join(&listing.path, &entry.name))
            }
            FileAction::Scroll { listing, first_row } => {
                if current.is_some_and(|(id, _)| *id == listing) {
                    files.first_row = first_row;
                }
                None
            }
            FileAction::Retry => {
                if let Some(failure) = files.failure.take() {
                    files.start_listing(tab, failure.path, failure.following);
                }
                None
            }
            FileAction::DismissListingError => {
                if let Some(failure) = &mut files.failure {
                    failure.dismissed = true;
                }
                None
            }
            FileAction::TogglePanel
            | FileAction::Resize(_)
            | FileAction::ResizeColumn { .. }
            | FileAction::ToggleFollow => None,
        };
        if let Some(path) = path {
            self.file_path_input = None;
            if self.profiles[profile].connection.follow_terminal_directory {
                files.last_shell_directory = tab.screen.shell_state().directory;
                files.browsing_manually = true;
            }
            files.request(tab, path, false);
        }
    }
}
