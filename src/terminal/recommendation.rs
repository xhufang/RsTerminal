mod store;

use std::{fmt, sync::Arc};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Directory, SelectionPoint, WindowsShell};

pub(crate) use store::{CommandHistory, CommandHistoryStore, HistoryMaintenance, SavedCommands};
#[cfg(windows)]
pub(crate) use store::{HistoryRelocationProgress, HistoryRelocationUpdate};

pub(super) const MAX_COMMAND_BYTES: usize = 1024;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum HistorySource {
    Ssh(Uuid),
    #[cfg(windows)]
    Local(crate::local::Shell),
}

impl HistorySource {
    pub(super) fn matches_prompt(self, windows_shell: Option<WindowsShell>) -> bool {
        match self {
            Self::Ssh(_) => windows_shell.is_none(),
            #[cfg(windows)]
            Self::Local(shell) => windows_shell == Some(shell.windows_shell()),
        }
    }

    pub(crate) fn uses_builtins(self) -> bool {
        matches!(self, Self::Ssh(_))
    }
}

impl fmt::Display for HistorySource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ssh(id) => write!(formatter, "{id}"),
            #[cfg(windows)]
            Self::Local(shell) => formatter.write_str(match shell {
                crate::local::Shell::Cmd => "local-cmd",
                crate::local::Shell::AdminCmd => "local-admin-cmd",
                crate::local::Shell::PowerShell => "local-powershell",
                crate::local::Shell::AdminPowerShell => "local-admin-powershell",
            }),
        }
    }
}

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

impl Entry {
    // Apply the same rules to live submissions and saved history, before
    // either can contribute to suggestion ranking or the per-profile limit.
    fn accepts(source: HistorySource, text: &str) -> bool {
        !text.is_empty()
            && text.len() <= MAX_COMMAND_BYTES
            && !text.starts_with(char::is_whitespace)
            && !text.contains(char::is_control)
            && !(matches!(source, HistorySource::Ssh(_)) && Directory::is_restore_command(text))
    }

    pub fn from_input(source: HistorySource, text: &str) -> Option<Self> {
        Self::accepts(source, text).then(|| Self {
            command: Arc::from(text),
        })
    }
}

pub(super) enum Submission {
    Ready(Entry),
    AwaitPrompt,
}

pub(super) struct History {
    commands: CommandHistory,
    pub last_input_at: Option<u64>,
    pub filled_suggestion: bool,
    pub browsing_shell_history: bool,
}

impl History {
    pub fn new(commands: CommandHistory) -> Self {
        Self {
            commands,
            last_input_at: None,
            filled_suggestion: false,
            browsing_shell_history: false,
        }
    }

    pub fn record(&self, entry: Entry) {
        self.commands.record(entry);
    }

    pub fn recording(&self) -> bool {
        self.commands.recording()
    }

    pub fn source(&self) -> HistorySource {
        self.commands.source
    }

    pub fn matching(&self, prefix: &str, rank_by_usage: bool, limit: usize) -> Vec<Arc<str>> {
        self.commands.matching(prefix, rank_by_usage, limit)
    }
}
