mod store;

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::SelectionPoint;

pub(crate) use store::{CommandHistory, CommandHistoryStore, SavedCommand};

const HISTORY_LIMIT: usize = 200;
pub(super) const MAX_COMMAND_BYTES: usize = 1024;
pub(super) const LIST_LIMIT: usize = 15;
const COMMANDS: &[&str] = &[
    "cat",
    "cd",
    "chmod",
    "cp",
    "df",
    "du",
    "echo",
    "find",
    "git",
    "grep",
    "head",
    "journalctl",
    "less",
    "ls",
    "mkdir",
    "mv",
    "ps",
    "pwd",
    "systemctl",
    "tail",
];
const GIT_COMMANDS: &[&str] = &[
    "git status",
    "git log",
    "git diff",
    "git branch",
    "git switch",
    "git show",
    "git add",
    "git commit",
    "git fetch",
    "git pull",
    "git push",
    "git stash",
    "git remote",
];

pub(super) fn builtins(prefix: &str) -> impl Iterator<Item = &'static str> {
    let commands = if prefix.starts_with("git ") {
        GIT_COMMANDS
    } else {
        COMMANDS
    };
    commands
        .iter()
        .copied()
        .filter(move |command| is_match(command, prefix))
}

fn is_match(command: &str, prefix: &str) -> bool {
    command.len() > prefix.len() && command.starts_with(prefix)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Origin {
    pub cursor: SelectionPoint,
    pub prompt_revision: u64,
    pub selection_revision: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Suggestion {
    command: Arc<str>,
    prefix: Arc<str>,
    origin: Origin,
}

impl Suggestion {
    pub(super) fn new(command: Arc<str>, prefix: Arc<str>, origin: Origin) -> Self {
        Self {
            command,
            prefix,
            origin,
        }
    }

    pub fn suffix(&self) -> &str {
        &self.command[self.prefix.len()..]
    }

    pub fn command(&self) -> &str {
        &self.command
    }

    pub fn is_builtin(&self) -> bool {
        builtins(&self.prefix).any(|command| command == self.command())
    }

    pub(super) fn matches(&self, prefix: &str, origin: Origin) -> bool {
        self.prefix.as_ref() == prefix && self.origin == origin
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct Entry {
    pub command: Arc<str>,
}

pub(super) struct History {
    commands: CommandHistory,
    pub last_input_at: Option<u64>,
    pub filled_suggestion: bool,
}

impl History {
    pub fn new(commands: CommandHistory) -> Self {
        Self {
            commands,
            last_input_at: None,
            filled_suggestion: false,
        }
    }

    pub fn record(&self, entry: Entry) {
        self.commands.record(entry);
    }

    pub fn matching(&self, prefix: &str) -> Vec<Arc<str>> {
        self.commands.matching(prefix)
    }
}
