use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use super::Emulator;

const LONG_COMMAND: Duration = Duration::from_secs(10);

// The reader records activity at arrival time. A delayed Redraw must not
// highlight output that the user already saw before switching tabs.
#[derive(Default)]
pub(super) struct TabActivity(AtomicU8);

impl TabActivity {
    const WATCHING: u8 = 0;
    const FOCUSED: u8 = 1;
    const PENDING: u8 = 2;
    const UNREAD: u8 = 3;

    pub fn focus(&self, focused: bool) {
        if focused {
            self.0.store(Self::FOCUSED, Ordering::Relaxed);
        } else {
            // Reorganizing another pane must preserve this tab's unread state.
            self.transition(Self::FOCUSED, Self::WATCHING);
        }
    }

    pub fn watching(&self) -> bool {
        self.0.load(Ordering::Relaxed) == Self::WATCHING
    }

    pub fn record(&self) {
        self.transition(Self::WATCHING, Self::PENDING);
    }

    pub fn pending(&self) -> bool {
        self.0.load(Ordering::Relaxed) == Self::PENDING
    }

    pub fn redrawn(&self) {
        if self.pending() {
            self.transition(Self::PENDING, Self::UNREAD);
        }
    }

    pub fn unread(&self) -> bool {
        matches!(self.0.load(Ordering::Relaxed), Self::PENDING | Self::UNREAD)
    }

    fn transition(&self, from: u8, to: u8) {
        let _ = self
            .0
            .compare_exchange(from, to, Ordering::Relaxed, Ordering::Relaxed);
    }
}

pub(super) struct Completion {
    pub duration: Duration,
    pub had_output: bool,
    pub prompt_chars: usize,
}

#[derive(Default)]
pub(super) struct Output {
    pub printed: usize,
    pub bell: bool,
}

impl Output {
    pub fn needs_attention(
        self,
        terminal: &Emulator,
        completion: Option<Completion>,
        pasting: bool,
    ) -> bool {
        if self.bell {
            return true;
        }
        if let Some(command) = completion {
            // The command may have printed its entire output before the user
            // switched away. Count only new text beyond the returning prompt.
            return command.duration >= LONG_COMMAND
                || (command.had_output && self.printed > command.prompt_chars);
        }
        if terminal.at_cmd_continuation() {
            return !pasting;
        }
        // Includes interactive prompts without a trailing newline. Never
        // infer a request for input just because a command has gone quiet.
        self.printed != 0
    }
}
