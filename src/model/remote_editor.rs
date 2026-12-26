use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::widget::{operation, text_editor};
use iced::{Rectangle, Size, Task};
use tokio::sync::oneshot;
use uuid::Uuid;

use super::file_menu::FileTarget;
use super::{
    FileCommand, SearchAction, SearchChange, SearchInput, SearchNavigation, SessionStatus,
    Workspace,
};
use crate::editor_caret::{EditorContent, EditorHighlight, EditorScroll, perform_editor_action};
use crate::files::{self, MAX_EDIT_BYTES, RemoteFile, RemoteFileOperation, RemoteFileResult};
use crate::i18n::{tr, tr_format};
use crate::storage::RemoteEditorSettings;
use crate::terminal::{SourceLocation, literal_regex};
use crate::{
    Message, REMOTE_EDITOR_SEARCH, REMOTE_EDITOR_SEARCH_POSITION, REMOTE_EDITOR_TEXT,
    TERMINAL_FOCUS,
};

const UTF8_BOM: &[u8] = &[0xef, 0xbb, 0xbf];
const MAX_UNDO_STEPS: usize = 32;
const MAX_HISTORY_BYTES: usize = 4 * 1024 * 1024;
const EDIT_GROUP_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Debug, Clone)]
pub(crate) enum RemoteEditorAction {
    Resize(Rectangle),
    ToggleFullscreen,
    Text(text_editor::Action),
    FocusText,
    CenterLocation,
    PositionSearch(Size),
    OpenSearch { use_selection: bool },
    Search(SearchAction),
    Undo,
    Redo,
    Unlock,
    Save,
    SaveOnClose,
    BackupOriginal(bool),
    Download,
    Reconnect,
    Close,
    Confirm,
    Cancel,
}

#[derive(Clone, Copy)]
pub(crate) enum EditorConfirmation {
    Unlock,
    Save { backup: bool },
    Close { backup: bool },
}

pub(crate) struct RemoteEditor {
    pub(super) session: usize,
    pub settings: RemoteEditorSettings,
    target: FileTarget,
    path: Vec<u8>,
    pub file_name: String,
    pub bounds: Option<Rectangle>,
    pub fullscreen: bool,
    pub document: Option<RemoteDocument>,
    pub search: Option<RemoteEditorSearch>,
    pub search_case_sensitive: bool,
    pub editable: bool,
    pub confirmation: Option<EditorConfirmation>,
    pub error: Option<String>,
    pub reconnecting: bool,
    pending: Option<(Uuid, oneshot::Sender<()>)>,
    save_attempt: Option<SaveAttempt>,
}

#[derive(Default)]
pub(crate) struct RemoteEditorSearch {
    pub input: SearchInput,
    pub matches: Vec<EditorHighlight>,
    pub at_bottom: bool,
    pub failed: bool,
}

impl RemoteEditorSearch {
    fn refresh(&mut self, content: &EditorContent, case_sensitive: bool) {
        self.matches.clear();
        self.input.current = None;
        self.failed = false;
        if self.input.query.is_empty() {
            return;
        }
        let Ok(regex) = literal_regex(&self.input.query, case_sensitive) else {
            self.failed = true;
            return;
        };
        for (line, text) in content.lines().enumerate() {
            self.matches
                .extend(
                    regex
                        .find_iter(text.text.as_bytes())
                        .map(|found| EditorHighlight {
                            line,
                            start: found.start(),
                            end: found.end(),
                        }),
                );
        }
        let cursor = content.cursor().position;
        let index = self
            .matches
            .partition_point(|found| (found.line, found.end) <= (cursor.line, cursor.column));
        if !self.matches.is_empty() {
            self.input.current = Some(if index == self.matches.len() {
                0
            } else {
                index
            });
        }
    }

    fn reveal(&self, document: &mut RemoteDocument) {
        let Some(found) = self.input.current.and_then(|index| self.matches.get(index)) else {
            return;
        };
        document.location = None;
        document.content.move_to(text_editor::Cursor {
            position: text_editor::Position {
                line: found.line,
                column: found.end,
            },
            selection: Some(text_editor::Position {
                line: found.line,
                column: found.start,
            }),
        });
        // Collapse the selection to its start so finding text leaves no editable selection.
        document
            .content
            .perform(text_editor::Action::Move(text_editor::Motion::Left));
        document.group = None;
    }
}

struct SaveAttempt {
    bytes: Arc<[u8]>,
    backup: Option<Vec<u8>>,
    unconfirmed: bool,
}

impl RemoteEditor {
    pub(super) fn confirm_close(&self, warn_unsaved: bool) -> bool {
        self.has_unconfirmed_save()
            || (warn_unsaved
                && self
                    .document
                    .as_ref()
                    .is_some_and(RemoteDocument::has_changes))
    }

    pub fn loading(&self) -> bool {
        self.pending.is_some() && self.document.is_none()
    }

    pub fn saving(&self) -> bool {
        self.pending.is_some() && self.save_attempt.is_some()
    }

    pub fn checking_version(&self) -> bool {
        self.pending.is_some() && self.document.is_some() && self.save_attempt.is_none()
    }

    pub fn has_unconfirmed_save(&self) -> bool {
        self.save_attempt
            .as_ref()
            .is_some_and(|save| save.unconfirmed)
    }

    pub fn dirty(&self) -> bool {
        self.document
            .as_ref()
            .is_some_and(|document| document.dirty)
    }

    pub fn can_save(&self) -> bool {
        self.editable && (self.dirty() || self.has_unconfirmed_save()) && self.pending.is_none()
    }

    fn open_search(&mut self, use_selection: bool) -> Task<Message> {
        let Some(document) = &mut self.document else {
            return Task::none();
        };
        let search = self.search.get_or_insert_with(RemoteEditorSearch::default);
        search.input.position_input = None;
        if use_selection
            && let Some(selected) = document.content.selection()
            && let Some(line) = selected.lines().find(|line| !line.trim().is_empty())
            && search.input.query != line
        {
            search.input.query = line.to_owned();
            search.refresh(&document.content, self.search_case_sensitive);
            search.reveal(document);
        }
        operation::focus(REMOTE_EDITOR_SEARCH).chain(operation::select_all(REMOTE_EDITOR_SEARCH))
    }

    fn search_action(&mut self, action: SearchAction, shift: bool) -> Task<Message> {
        let (Some(search), Some(document)) = (&mut self.search, &mut self.document) else {
            return Task::none();
        };
        match action {
            SearchAction::Change(change) => {
                search.input.position_input = None;
                let refocus = match change {
                    SearchChange::Query(query) => {
                        search.input.query = query;
                        false
                    }
                    SearchChange::ToggleCaseSensitivity => {
                        self.search_case_sensitive = !self.search_case_sensitive;
                        true
                    }
                };
                search.refresh(&document.content, self.search_case_sensitive);
                search.reveal(document);
                if refocus {
                    return operation::focus(REMOTE_EDITOR_SEARCH);
                }
            }
            SearchAction::Submit | SearchAction::Navigate(_) => {
                let navigation = match action {
                    SearchAction::Navigate(navigation) => navigation,
                    _ => SearchNavigation::from_submit(shift),
                };
                if let Some(index) = search.input.target(navigation, search.matches.len()) {
                    search.input.current = Some(index);
                    search.input.position_input = None;
                    search.reveal(document);
                    return operation::focus(REMOTE_EDITOR_SEARCH);
                }
            }
            SearchAction::EditPosition => {
                if !search.matches.is_empty() {
                    search.input.edit_position();
                    return operation::focus(REMOTE_EDITOR_SEARCH_POSITION)
                        .chain(operation::select_all(REMOTE_EDITOR_SEARCH_POSITION));
                }
            }
            SearchAction::ChangePosition(value) => {
                if let Some(input) = &mut search.input.position_input {
                    *input = value;
                }
            }
            SearchAction::CancelPosition => {
                search.input.position_input = None;
                return operation::focus(REMOTE_EDITOR_SEARCH);
            }
            SearchAction::Close => {
                self.search = None;
                return operation::focus(REMOTE_EDITOR_TEXT);
            }
        }
        Task::none()
    }

    fn show_file(&mut self, file: RemoteFile, location: Option<SourceLocation>) {
        match RemoteDocument::open(file) {
            Ok(mut document) => {
                self.error = location.and_then(|location| document.reveal_location(location));
                self.document = Some(document);
            }
            Err(error) => self.error = Some(error),
        }
    }

    fn read(&mut self, tab: &crate::ssh::Tab) {
        let id = Uuid::new_v4();
        match tab.edit_remote_file(id, self.path.clone(), RemoteFileOperation::Read) {
            Ok(cancel) => {
                self.pending = Some((id, cancel));
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
    }
}

struct Snapshot {
    text: String,
    cursor: text_editor::Cursor,
}

#[derive(Default)]
struct History {
    snapshots: VecDeque<Snapshot>,
    bytes: usize,
}

impl History {
    fn push(&mut self, snapshot: Snapshot) {
        let length = snapshot.text.len();
        while self.snapshots.len() >= MAX_UNDO_STEPS || self.bytes + length > MAX_HISTORY_BYTES {
            let Some(oldest) = self.snapshots.pop_front() else {
                return;
            };
            self.bytes -= oldest.text.len();
        }
        self.bytes += length;
        self.snapshots.push_back(snapshot);
    }

    fn pop(&mut self) -> Option<Snapshot> {
        let snapshot = self.snapshots.pop_back()?;
        self.bytes -= snapshot.text.len();
        Some(snapshot)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditGroupKind {
    Insert,
    Backspace,
    Delete,
}

struct EditGroup {
    kind: EditGroupKind,
    cursor: text_editor::Cursor,
    at: Instant,
}

pub(crate) struct RemoteDocument {
    pub content: EditorContent,
    pub scroll: EditorScroll,
    pub location: Option<SourceLocation>,
    original: RemoteFile,
    initial_text: String,
    size_bound: usize,
    bom: bool,
    line_ending: Option<text_editor::LineEnding>,
    dirty: bool,
    undo: History,
    redo: History,
    group: Option<EditGroup>,
}

impl RemoteDocument {
    fn open(original: RemoteFile) -> Result<Self, String> {
        let bom = original.bytes.starts_with(UTF8_BOM);
        let text = original
            .bytes
            .strip_prefix(UTF8_BOM)
            .unwrap_or(&original.bytes);
        let text = files::validate_editor_text(text).map_err(|error| {
            tr_format!(
                "{error} Use Download to save a copy.",
                "{error} 请使用“下载”保存副本。"
            )
        })?;
        let content = EditorContent::with_text(text);
        let line_ending = {
            let mut endings = content
                .lines()
                .map(|line| line.ending)
                .filter(|ending| *ending != text_editor::LineEnding::None);
            endings
                .next()
                .filter(|ending| endings.all(|other| other == *ending))
        };
        let text = content.text();
        Ok(Self {
            content,
            scroll: EditorScroll::default(),
            location: None,
            original,
            size_bound: text.len(),
            initial_text: text,
            bom,
            line_ending,
            dirty: false,
            undo: History::default(),
            redo: History::default(),
            group: None,
        })
    }

    pub fn encoding(&self) -> &'static str {
        if self.bom { "UTF-8 BOM" } else { "UTF-8" }
    }

    fn reveal_location(&mut self, requested: SourceLocation) -> Option<String> {
        let line_count = self.content.line_count();
        let line = requested
            .line
            .saturating_sub(1)
            .min(line_count.saturating_sub(1));
        let text = self.content.line(line)?;
        // Iced stores byte offsets. A terminal location counts characters from one.
        let mut column = 1;
        let mut byte = 0;
        for ch in text.text.chars().take(requested.column.saturating_sub(1)) {
            byte += ch.len_utf8();
            column += 1;
        }
        self.content.move_to(text_editor::Cursor {
            position: text_editor::Position { line, column: byte },
            selection: None,
        });
        self.location = Some(SourceLocation {
            line: line + 1,
            column,
        });
        if requested.line > line_count {
            Some(tr_format!(
                "Line {} is outside this file. Showing the last line ({line_count}).",
                "第 {} 行超出文件范围，已显示最后一行（第 {line_count} 行）。",
                requested.line
            ))
        } else if requested.column > column {
            Some(tr_format!(
                "Column {} is beyond the end of line {}. Showing column {column}.",
                "第 {1} 行没有第 {0} 列，已显示第 {column} 列。",
                requested.column,
                requested.line
            ))
        } else {
            None
        }
    }

    fn has_changes(&self) -> bool {
        self.dirty && self.content.text() != self.initial_text
    }

    fn apply(&mut self, action: text_editor::Action, tab_width: u8) -> Result<(), &'static str> {
        use text_editor::{Action, Edit};
        if !matches!(action, Action::Scroll { .. }) {
            self.location = None;
        }
        let Action::Edit(edit) = action else {
            self.group = None;
            perform_editor_action(&mut self.content, action);
            return Ok(());
        };
        const TOO_LARGE: &str = "The editor supports files up to 2 MiB.";
        match &edit {
            Edit::Paste(text) => {
                if text.len() > MAX_EDIT_BYTES {
                    return Err(tr(TOO_LARGE));
                }
                files::validate_editor_text(text.as_bytes())?;
            }
            Edit::Insert(ch) if ch.is_ascii_control() => {
                files::validate_editor_text(&[*ch as u8])?;
            }
            _ => {}
        }
        let (kind, growth) = match &edit {
            Edit::Insert(ch) if !ch.is_control() => (Some(EditGroupKind::Insert), ch.len_utf8()),
            Edit::Backspace => (Some(EditGroupKind::Backspace), 0),
            Edit::Delete => (Some(EditGroupKind::Delete), 0),
            // Other edits are separate undo operations and have their actual size checked.
            _ => (None, MAX_EDIT_BYTES + 1),
        };
        let cursor = self.content.cursor();
        let now = Instant::now();
        let kind = kind.filter(|_| cursor.selection.is_none());
        let continuing = self.group.as_ref().is_some_and(|group| {
            Some(group.kind) == kind
                && group.cursor == cursor
                && now.duration_since(group.at) <= EDIT_GROUP_INTERVAL
        });
        let bound = self.size_bound.saturating_add(growth);
        if continuing && bound <= MAX_EDIT_BYTES {
            self.content.perform(text_editor::Action::Edit(edit));
            self.size_bound = bound;
            self.dirty = true;
        } else {
            let before = self.content.text();
            match edit {
                Edit::Indent | Edit::Unindent => {
                    self.indent(cursor, usize::from(tab_width), edit == Edit::Unindent)?;
                }
                _ => self.content.perform(text_editor::Action::Edit(edit)),
            }
            let after = self.content.text();
            if after.len() > MAX_EDIT_BYTES {
                // Undo just this edit without disturbing the existing history.
                self.content = EditorContent::with_text(&before);
                self.content.move_to(cursor);
                return Err(tr(TOO_LARGE));
            }
            self.size_bound = after.len();
            if before == after {
                return Ok(());
            }
            if !continuing {
                self.undo.push(Snapshot {
                    text: before,
                    cursor,
                });
            }
            self.redo = History::default();
            self.dirty = after != self.initial_text;
        }
        self.group = kind.map(|kind| EditGroup {
            kind,
            cursor: self.content.cursor(),
            at: now,
        });
        Ok(())
    }

    // Use one paste so a whole block is a single undo step. Keep existing
    // tabs and line endings intact outside the indentation being changed.
    fn indent(
        &mut self,
        mut cursor: text_editor::Cursor,
        width: usize,
        outdent: bool,
    ) -> Result<(), &'static str> {
        use text_editor::{Action, Cursor, Edit, Position};
        let spaces = " ".repeat(width);
        if !outdent && cursor.selection.is_none() {
            self.content
                .perform(Action::Edit(Edit::Paste(Arc::new(spaces))));
            return Ok(());
        }
        let anchor = cursor.selection.unwrap_or(cursor.position);
        let (start, end) = if cursor.position.line <= anchor.line {
            (cursor.position, anchor)
        } else {
            (anchor, cursor.position)
        };
        let first = start.line;
        let last = end.line - usize::from(end.line > first && end.column == 0);
        let mut replacement = String::new();
        let mut last_column = 0;
        let mut changed = false;
        for index in first..=last {
            let line = self.content.line(index).unwrap();
            let text = line.text.as_ref();
            last_column = text.len();
            let removed = if outdent {
                if text.starts_with('\t') {
                    1
                } else {
                    text.bytes().take(width).take_while(|&b| b == b' ').count()
                }
            } else {
                replacement.push_str(&spaces);
                0
            };
            changed |= !outdent || removed > 0;
            replacement.push_str(&text[removed..]);
            if index != last {
                replacement.push_str(line.ending.as_str());
            }
            if replacement.len() > MAX_EDIT_BYTES {
                return Err(tr("The editor supports files up to 2 MiB."));
            }
            for pos in std::iter::once(&mut cursor.position).chain(cursor.selection.iter_mut()) {
                if pos.line == index {
                    pos.column = if outdent {
                        pos.column.saturating_sub(removed)
                    } else {
                        pos.column + width
                    };
                }
            }
        }
        if changed {
            self.content.move_to(Cursor {
                position: Position {
                    line: last,
                    column: last_column,
                },
                selection: Some(Position {
                    line: first,
                    column: 0,
                }),
            });
            self.content
                .perform(Action::Edit(Edit::Paste(Arc::new(replacement))));
            self.content.move_to(cursor);
        }
        Ok(())
    }

    fn restore(&mut self, snapshot: Snapshot) -> Snapshot {
        let text = self.content.text();
        let cursor = self.content.cursor();
        self.content = EditorContent::with_text(&snapshot.text);
        self.content.move_to(snapshot.cursor);
        self.size_bound = snapshot.text.len();
        self.dirty = snapshot.text != self.initial_text;
        self.group = None;
        Snapshot { text, cursor }
    }

    fn undo(&mut self) {
        if let Some(snapshot) = self.undo.pop() {
            let redo = self.restore(snapshot);
            self.redo.push(redo);
        }
    }

    fn redo(&mut self) {
        if let Some(snapshot) = self.redo.pop() {
            let undo = self.restore(snapshot);
            self.undo.push(undo);
        }
    }

    fn bytes_to_save(&self) -> Arc<[u8]> {
        let mut bytes =
            Vec::with_capacity(self.size_bound + usize::from(self.bom) * UTF8_BOM.len());
        if self.bom {
            bytes.extend_from_slice(UTF8_BOM);
        }
        if let Some(ending) = self.line_ending {
            let mut lines = self.content.lines().peekable();
            while let Some(line) = lines.next() {
                bytes.extend_from_slice(line.text.as_bytes());
                if lines.peek().is_some() {
                    bytes.extend_from_slice(ending.as_str().as_bytes());
                }
            }
        } else {
            bytes.extend_from_slice(self.content.text().as_bytes());
        }
        bytes.into()
    }
}

impl Workspace {
    pub fn focus_after_file_dialog(&self) -> Task<Message> {
        let target = if self.remote_editor.is_some() {
            REMOTE_EDITOR_TEXT
        } else {
            TERMINAL_FOCUS
        };
        operation::focus(target)
    }

    pub(super) fn open_remote_editor(
        &mut self,
        target: FileTarget,
        loaded: Option<(RemoteFile, Option<SourceLocation>)>,
    ) {
        if !self.can_manage_tree() || !target.can_open() {
            return;
        }
        let Some(session) = self.active else {
            return;
        };
        let Some(tab) = self
            .sessions
            .get(&session)
            .filter(|session| session.is_connected())
            .and_then(|session| session.tab.as_ref())
            .filter(|tab| tab.id == target.tab)
        else {
            return;
        };
        let path = files::join(&target.parent, &target.items[0].name);
        let file_name = files::path_label(&target.items[0].name);
        let mut editor = RemoteEditor {
            session,
            settings: self.editor_settings,
            target,
            path,
            file_name,
            bounds: None,
            fullscreen: false,
            document: None,
            search: None,
            search_case_sensitive: false,
            editable: !self.editor_settings.read_only,
            confirmation: None,
            error: None,
            reconnecting: false,
            pending: None,
            save_attempt: None,
        };
        if let Some((file, location)) = loaded {
            editor.show_file(file, location);
        } else {
            editor.read(tab);
        }
        self.remote_editor = Some(editor);
        self.terminal_focused = false;
    }

    pub fn remote_editor_action(&mut self, action: RemoteEditorAction) -> Task<Message> {
        if self.file_modal() || !self.trust.is_empty() {
            return Task::none();
        }
        let Some(editor) = &mut self.remote_editor else {
            return Task::none();
        };
        if let RemoteEditorAction::Resize(bounds) = action {
            if !editor.fullscreen {
                editor.bounds = Some(bounds);
            }
            return Task::none();
        }
        if let Some(confirmation) = editor.confirmation {
            match (action, confirmation) {
                (RemoteEditorAction::BackupOriginal(backup), EditorConfirmation::Save { .. }) => {
                    editor.confirmation = Some(EditorConfirmation::Save { backup });
                    return Task::none();
                }
                (RemoteEditorAction::BackupOriginal(backup), EditorConfirmation::Close { .. }) => {
                    editor.confirmation = Some(EditorConfirmation::Close { backup });
                    return Task::none();
                }
                (RemoteEditorAction::SaveOnClose, EditorConfirmation::Close { backup })
                | (RemoteEditorAction::Confirm, EditorConfirmation::Save { backup }) => {
                    return self.save_remote_editor(backup);
                }
                (RemoteEditorAction::Cancel, _) => {
                    editor.confirmation = None;
                    return operation::focus(REMOTE_EDITOR_TEXT);
                }
                (RemoteEditorAction::Confirm, EditorConfirmation::Unlock) => {
                    editor.confirmation = None;
                    editor.editable = true;
                    return operation::focus(REMOTE_EDITOR_TEXT);
                }
                (RemoteEditorAction::Confirm, EditorConfirmation::Close { .. }) => {
                    return self.close_remote_editor();
                }
                _ => return Task::none(),
            }
        }
        match action {
            RemoteEditorAction::ToggleFullscreen => {
                editor.fullscreen = !editor.fullscreen;
                if let Some(search) = &editor.search {
                    return operation::focus(if search.input.position_input.is_some() {
                        REMOTE_EDITOR_SEARCH_POSITION
                    } else {
                        REMOTE_EDITOR_SEARCH
                    });
                }
                if editor.document.is_some() {
                    return operation::focus(REMOTE_EDITOR_TEXT);
                }
            }
            RemoteEditorAction::FocusText => return operation::focus(REMOTE_EDITOR_TEXT),
            RemoteEditorAction::CenterLocation => {
                if let Some(document) = &mut editor.document
                    && document.location.is_some()
                    && let Some(action) = document.scroll.center_cursor()
                {
                    document.content.perform(action);
                }
            }
            RemoteEditorAction::PositionSearch(size) => {
                if let (Some(search), Some(document)) = (&mut editor.search, &editor.document) {
                    search.at_bottom = document.scroll.search_at_bottom(size);
                }
            }
            RemoteEditorAction::OpenSearch { use_selection } => {
                return editor.open_search(use_selection);
            }
            RemoteEditorAction::Search(action) => {
                return editor.search_action(action, self.keyboard_modifiers.shift());
            }
            RemoteEditorAction::Text(action) => {
                let can_edit = editor.editable && !editor.saving();
                if let Some(document) = &mut editor.document {
                    if !action.is_edit() {
                        let _ = document.apply(action, editor.settings.tab_width);
                    } else if can_edit {
                        let result = document.apply(action, editor.settings.tab_width);
                        if result.is_ok()
                            && let Some(search) = &mut editor.search
                        {
                            search.refresh(&document.content, editor.search_case_sensitive);
                        }
                        editor.error = result.err().map(str::to_owned);
                    }
                }
            }
            RemoteEditorAction::Undo | RemoteEditorAction::Redo
                if editor.editable && !editor.saving() =>
            {
                if let Some(document) = &mut editor.document {
                    if matches!(action, RemoteEditorAction::Undo) {
                        document.undo();
                    } else {
                        document.redo();
                    }
                    if let Some(search) = &mut editor.search {
                        search.refresh(&document.content, editor.search_case_sensitive);
                    }
                    editor.error = None;
                }
            }
            RemoteEditorAction::Unlock if !editor.editable && editor.document.is_some() => {
                editor.confirmation = Some(EditorConfirmation::Unlock);
            }
            RemoteEditorAction::Save if editor.can_save() => {
                if editor.has_unconfirmed_save() {
                    return self.save_remote_editor(false);
                }
                let Some(document) = &mut editor.document else {
                    return Task::none();
                };
                document.dirty = document.has_changes();
                if !document.dirty {
                    return Task::none();
                }
                if Self::directory_tab(&self.sessions, editor.target.tab).is_some() {
                    editor.confirmation = Some(EditorConfirmation::Save {
                        backup: editor.settings.backup,
                    });
                } else {
                    editor.error = Some(tr("SSH session closed. Your edits were kept.").into());
                }
            }
            RemoteEditorAction::Download if !editor.saving() => {
                if Self::directory_tab(&self.sessions, editor.target.tab).is_some() {
                    let target = editor.target.clone();
                    return self.start_file_form(target, FileCommand::Download);
                }
            }
            RemoteEditorAction::Reconnect if !editor.reconnecting => {
                let session = editor.session;
                if self
                    .sessions
                    .get(&session)
                    .is_some_and(|session| session.can_reconnect())
                {
                    editor.reconnecting = true;
                    editor.error = None;
                    self.start_session(session);
                    self.check_remote_editor_connection();
                }
            }
            RemoteEditorAction::Close if !editor.saving() => {
                if !editor.confirm_close(self.confirmations.unsaved_file) {
                    return self.close_remote_editor();
                }
                editor.confirmation = Some(EditorConfirmation::Close {
                    backup: editor.settings.backup,
                });
            }
            _ => {}
        }
        Task::none()
    }

    pub fn remote_editor_connected(&self) -> bool {
        self.remote_editor
            .as_ref()
            .is_some_and(|editor| Self::directory_tab(&self.sessions, editor.target.tab).is_some())
    }

    fn close_remote_editor(&mut self) -> Task<Message> {
        self.remote_editor = None;
        self.terminal_focused = self.active.is_some();
        operation::focus(TERMINAL_FOCUS)
    }

    fn save_remote_editor(&mut self, backup: bool) -> Task<Message> {
        let Some(editor) = &mut self.remote_editor else {
            return Task::none();
        };
        let Some(document) = editor.document.as_ref().filter(|_| editor.can_save()) else {
            return Task::none();
        };
        let Some(tab) = Self::directory_tab(&self.sessions, editor.target.tab) else {
            editor.error = Some(tr("SSH session closed. Your edits were kept.").into());
            return operation::focus(REMOTE_EDITOR_TEXT);
        };
        // A delayed save click during revalidation must leave the dialog intact.
        editor.confirmation = None;
        if editor.has_unconfirmed_save() {
            editor.read(tab);
            return operation::focus(REMOTE_EDITOR_TEXT);
        }
        if self
            .transfers
            .busy(&self.sessions, tab, std::slice::from_ref(&editor.path))
        {
            editor.error =
                Some(tr("Another operation is using this file. Your edits were kept.").into());
            return operation::focus(REMOTE_EDITOR_TEXT);
        }
        let bytes = document.bytes_to_save();
        if bytes.len() > MAX_EDIT_BYTES {
            editor.error = Some(tr("The editor supports files up to 2 MiB.").into());
            return operation::focus(REMOTE_EDITOR_TEXT);
        }
        let id = Uuid::new_v4();
        let operation = RemoteFileOperation::Save {
            original: document.original.clone(),
            bytes: Arc::clone(&bytes),
            backup,
        };
        match tab.edit_remote_file(id, editor.path.clone(), operation) {
            Ok(cancel) => {
                editor.pending = Some((id, cancel));
                editor.save_attempt = Some(SaveAttempt {
                    bytes,
                    backup: None,
                    unconfirmed: false,
                });
                editor.error = None;
            }
            Err(error) => editor.error = Some(error),
        }
        operation::focus(REMOTE_EDITOR_TEXT)
    }

    pub(super) fn finish_remote_edit(
        &mut self,
        tab: Uuid,
        id: Uuid,
        result: Result<RemoteFileResult, String>,
    ) {
        let Some(editor) = self.remote_editor.as_mut().filter(|editor| {
            editor.target.tab == tab
                && editor
                    .pending
                    .as_ref()
                    .is_some_and(|(pending, _)| *pending == id)
        }) else {
            return;
        };
        editor.pending = None;
        match result {
            Ok(RemoteFileResult::Saved { backup }) => self.finish_remote_save(tab, backup),
            Ok(RemoteFileResult::SaveUnconfirmed { backup }) => {
                if let Some(save) = &mut editor.save_attempt {
                    save.backup = backup;
                    save.unconfirmed = true;
                }
                if let Some(tab) = Self::directory_tab(&self.sessions, tab) {
                    editor.read(tab);
                } else {
                    editor.error =
                        Some(tr("Could not confirm the save. Reconnect to check it.").into());
                }
            }
            Ok(RemoteFileResult::Opened(file)) if editor.has_unconfirmed_save() => {
                self.finish_save_verification(tab, file);
            }
            Ok(RemoteFileResult::Opened(file)) => {
                // Revalidation is read-only. Replacing the document would also
                // lose the draft, undo stack, search and cursor position.
                let Some(document) = &editor.document else {
                    editor.show_file(file, None);
                    return;
                };
                if document.original != file {
                    editor.error = Some(
                        tr("The remote file changed while disconnected. Your local copy was kept.")
                            .into(),
                    );
                }
            }
            Err(error) if editor.has_unconfirmed_save() => {
                editor.error = Some(tr_format!(
                    "Could not confirm the previous save. {error}",
                    "无法确认上次保存的结果。{error}"
                ));
            }
            Err(error) => {
                editor.save_attempt = None;
                editor.error = Some(error);
            }
        }
    }

    fn finish_save_verification(&mut self, tab: Uuid, file: RemoteFile) {
        let Some(editor) = &mut self.remote_editor else {
            return;
        };
        let (Some(save), Some(document)) = (editor.save_attempt.take(), &mut editor.document)
        else {
            return;
        };
        if file.bytes != save.bytes {
            editor.error = Some(
                if file == document.original {
                    tr("The remote file still matches the original. Your edits were kept.")
                } else {
                    tr("Save conflict. The remote file changed. Your edits were kept.")
                }
                .into(),
            );
            return;
        }
        if document.bytes_to_save() == save.bytes {
            self.finish_remote_save(tab, save.backup);
            return;
        }
        // The draft may have been edited again while the connection was down.
        match RemoteDocument::open(file) {
            Ok(saved) => {
                document.original = saved.original;
                document.initial_text = saved.initial_text;
                document.dirty = document.content.text() != document.initial_text;
                editor.error = None;
            }
            Err(error) => editor.error = Some(error),
        }
    }

    fn finish_remote_save(&mut self, tab: Uuid, backup: Option<Vec<u8>>) {
        let Some(editor) = self.remote_editor.take() else {
            return;
        };
        self.terminal_focused = self.active.is_some();
        if let Some(session) = self.live_session(tab)
            && let Some(tab) = &session.tab
        {
            session.files.notice = Some(files::FileNotice::Saved(
                backup.map(|path| files::path_label(&path)),
            ));
            session.files.refresh_directory(tab, &editor.target.parent);
        }
    }

    pub(super) fn check_remote_editor_connection(&mut self) {
        if self.remote_editor_connected() {
            return;
        }
        let Some(editor) = &mut self.remote_editor else {
            return;
        };
        let status = self
            .sessions
            .get(&editor.session)
            .map(|session| &session.status);
        if editor.reconnecting && matches!(status, Some(SessionStatus::Connecting)) {
            return;
        }
        editor.reconnecting = false;
        editor.pending = None;
        if let Some(save) = &mut editor.save_attempt {
            save.unconfirmed = true;
        }
        let reason = match status {
            Some(status @ (SessionStatus::Failed(_) | SessionStatus::Offline(_))) => {
                status.message()
            }
            _ => tr("SSH session closed"),
        };
        editor.error = Some(if editor.has_unconfirmed_save() {
            tr_format!(
                "{reason}. Reconnect to confirm the previous save.",
                "{reason}。请重新连接以确认上次保存的结果。"
            )
        } else if editor.dirty() {
            tr_format!(
                "{reason}. Your edits were kept.",
                "{reason}。已保留你的修改。"
            )
        } else {
            reason.to_owned()
        });
    }

    pub(super) fn remote_editor_session_ready(&mut self, id: Uuid) {
        let Some(editor) = self
            .remote_editor
            .as_mut()
            .filter(|editor| editor.reconnecting)
        else {
            return;
        };
        let Some(tab) = self
            .sessions
            .get(&editor.session)
            .and_then(|session| session.tab.as_ref())
            .filter(|tab| tab.id == id)
        else {
            return;
        };
        editor.target.tab = id;
        editor.reconnecting = false;
        editor.error = None;
        editor.read(tab);
    }
}
