use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::SelectionPoint;

const MAX_STEPS: usize = 100;
pub(super) const MAX_TEXT_BYTES: usize = 256 * 1024;
const GROUP_INTERVAL: Duration = Duration::from_millis(600);
const ECHO_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub(super) struct Line {
    pub prompt: SelectionPoint,
    pub text: String,
    pub cursor: usize,
}

pub(super) enum Change<'a> {
    Type(&'a str),
    Backspace,
    Delete,
    Replace {
        offset: usize,
        len: usize,
        text: &'a str,
    },
    Paste(&'a str),
}

pub(super) enum Motion {
    Left,
    Right,
    Start,
    End,
    To(usize),
}

pub(super) enum Update {
    Invalidate,
    Move(Line),
    Edit(PreparedEdit),
    Keep,
}

pub(super) struct PreparedEdit {
    line: Line,
    edit: Edit,
}

#[derive(Clone, Copy)]
enum Group {
    Typing,
    Backspace,
    Delete,
    Single,
}

struct Edit {
    offset: usize,
    inserted: String,
    removed: String,
    before: usize,
    after: usize,
    group: Group,
}

impl Edit {
    fn text_bytes(&self) -> usize {
        self.removed.len() + self.inserted.len()
    }
}

#[derive(Clone, Copy)]
pub(super) enum Direction {
    Undo,
    Redo,
}

pub(super) struct Step<'a> {
    pub offset: usize,
    pub delete: usize,
    pub insert: &'a str,
    pub line: Line,
    pub position: usize,
}

#[derive(Default)]
pub(super) struct History {
    line: Option<Line>,
    wait_since: Option<Instant>,
    edits: VecDeque<Edit>,
    text_bytes: usize,
    last_edit: Option<Instant>,
    position: usize,
    target: Option<usize>,
    pub local_required: bool,
}

impl History {
    pub fn invalidate(&mut self) {
        let local_required = self.local_required;
        *self = Self {
            local_required,
            ..Self::default()
        };
    }

    pub fn observe(&mut self, observed: &Line) {
        let Some(line) = &mut self.line else {
            return;
        };
        let waiting = self
            .wait_since
            .is_some_and(|since| since.elapsed() < ECHO_TIMEOUT);
        if line.prompt != observed.prompt || (line.text != observed.text && !waiting) {
            self.invalidate();
        } else if line.text == observed.text && (line.cursor == observed.cursor || !waiting) {
            line.cursor = observed.cursor;
            self.wait_since = None;
        }
    }

    pub fn prepare_edit(&mut self, observed: Line, change: Change<'_>) -> Update {
        self.observe(&observed);
        let mut line = self.line.as_ref().unwrap_or(&observed).clone();
        let cursor = line.cursor;
        let (offset, len, text, group) = match change {
            Change::Type(text) => (cursor, 0, text, Group::Typing),
            Change::Paste(text) => (cursor, 0, text, Group::Single),
            Change::Replace { offset, len, text } => (offset, len, text, Group::Single),
            Change::Backspace if cursor > 0 => (cursor - 1, 1, "", Group::Backspace),
            Change::Delete if byte_at(&line.text, cursor) != Some(line.text.len()) => {
                (cursor, 1, "", Group::Delete)
            }
            Change::Backspace | Change::Delete => return Update::Keep,
        };
        if !text.chars().all(|character| !character.is_control()) {
            return Update::Invalidate;
        }
        let (Some(start), Some(end)) = (
            byte_at(&line.text, offset),
            byte_at(&line.text, offset + len),
        ) else {
            return Update::Invalidate;
        };
        let inserted = text.chars().count();
        let removed = line.text[start..end].to_owned();
        if line.text.len() - removed.len() + text.len() > MAX_TEXT_BYTES {
            return Update::Invalidate;
        }
        line.cursor = offset + inserted;
        if removed == text {
            return Update::Move(line);
        }
        line.text.replace_range(start..end, text);
        Update::Edit(PreparedEdit {
            line,
            edit: Edit {
                offset,
                inserted: text.into(),
                removed,
                before: cursor,
                after: offset + inserted,
                group,
            },
        })
    }

    pub fn prepare_motion(&mut self, observed: Line, motion: Motion) -> Update {
        self.observe(&observed);
        let mut line = self.line.as_ref().unwrap_or(&observed).clone();
        let end = line.text.chars().count();
        line.cursor = match motion {
            Motion::Left => line.cursor.saturating_sub(1),
            Motion::Right => (line.cursor + 1).min(end),
            Motion::Start => 0,
            Motion::End => end,
            Motion::To(offset) => offset.min(end),
        };
        Update::Move(line)
    }

    pub fn apply(&mut self, update: Update) {
        self.target = None;
        match update {
            Update::Invalidate => self.invalidate(),
            Update::Keep => self.last_edit = None,
            Update::Move(line) => {
                self.last_edit = None;
                self.expect(line);
            }
            Update::Edit(PreparedEdit { line, edit }) => {
                while self.edits.len() > self.position {
                    if let Some(undone) = self.edits.pop_back() {
                        self.text_bytes -= undone.text_bytes();
                    }
                }
                self.text_bytes += edit.text_bytes();
                if !self.coalesce(&edit) {
                    self.edits.push_back(edit);
                }
                while self.edits.len() > MAX_STEPS || self.text_bytes > MAX_TEXT_BYTES {
                    if let Some(oldest) = self.edits.pop_front() {
                        self.text_bytes -= oldest.text_bytes();
                    }
                }
                self.position = self.edits.len();
                self.last_edit = Some(Instant::now());
                self.expect(line);
            }
        }
    }

    fn coalesce(&mut self, edit: &Edit) -> bool {
        let Some(previous) = self.edits.back_mut() else {
            return false;
        };
        if self
            .last_edit
            .is_none_or(|time| time.elapsed() > GROUP_INTERVAL)
        {
            return false;
        }
        match (previous.group, edit.group) {
            (Group::Typing, Group::Typing)
                if previous.offset + previous.inserted.chars().count() == edit.offset =>
            {
                previous.inserted.push_str(&edit.inserted);
            }
            (Group::Backspace, Group::Backspace) if previous.offset == edit.offset + 1 => {
                previous.offset = edit.offset;
                previous.removed.insert_str(0, &edit.removed);
            }
            (Group::Delete, Group::Delete) if previous.offset == edit.offset => {
                previous.removed.push_str(&edit.removed);
            }
            _ => return false,
        }
        previous.after = edit.after;
        true
    }

    pub fn request(&mut self, direction: Direction) {
        let current = self.target.unwrap_or(self.position);
        let target = match direction {
            Direction::Undo => current.saturating_sub(1),
            Direction::Redo => (current + 1).min(self.edits.len()),
        };
        self.target = (target != self.position).then_some(target);
    }

    pub fn pending(&self) -> bool {
        self.target.is_some()
    }

    pub fn expected_line(&self, prompt: SelectionPoint) -> Option<&Line> {
        self.line.as_ref().filter(|line| {
            line.prompt == prompt
                && self
                    .wait_since
                    .is_some_and(|since| since.elapsed() < ECHO_TIMEOUT)
        })
    }

    pub fn has_edits(&self) -> bool {
        !self.edits.is_empty()
    }

    pub fn cancel(&mut self) {
        self.target = None;
    }

    pub fn next(&self, observed: &Line) -> Option<Step<'_>> {
        let target = self.target?;
        if self.line.as_ref()?.text != observed.text {
            return None;
        }
        let undo = target < self.position;
        let index = if undo {
            self.position - 1
        } else {
            self.position
        };
        let edit = self.edits.get(index)?;
        let (remove, insert, cursor, position) = if undo {
            (&edit.inserted, &edit.removed, edit.before, index)
        } else {
            (&edit.removed, &edit.inserted, edit.after, index + 1)
        };
        let mut line = observed.clone();
        let delete = remove.chars().count();
        let start = byte_at(&line.text, edit.offset)?;
        let end = byte_at(&line.text, edit.offset + delete)?;
        if &line.text[start..end] != remove.as_str() {
            return None;
        }
        line.text.replace_range(start..end, insert);
        line.cursor = cursor;
        Some(Step {
            offset: edit.offset,
            delete,
            insert,
            line,
            position,
        })
    }

    pub fn applied(&mut self, position: usize, line: Line) {
        self.position = position;
        if self.target == Some(position) {
            self.target = None;
        }
        self.last_edit = None;
        self.expect(line);
    }

    fn expect(&mut self, line: Line) {
        self.line = Some(line);
        self.wait_since = Some(Instant::now());
    }
}

fn byte_at(text: &str, offset: usize) -> Option<usize> {
    text.char_indices()
        .map(|(index, _)| index)
        .chain(std::iter::once(text.len()))
        .nth(offset)
}
