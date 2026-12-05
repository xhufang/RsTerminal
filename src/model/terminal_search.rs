use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use iced::futures::channel::oneshot;
use iced::{Task, widget::operation};

use super::{Session, Workspace};
use crate::terminal::{SearchResult, SearchUpdate};
use crate::{Message, TERMINAL_FOCUS, TERMINAL_SEARCH, TERMINAL_SEARCH_POSITION};

#[derive(Default)]
pub(crate) struct TerminalSearch {
    pub query: String,
    pub result: Option<SearchResult>,
    pub current: Option<usize>,
    pub position_input: Option<String>,
    pub failed: bool,
    revision: u64,
    pending: Option<SearchJob>,
}

#[derive(Debug, Clone)]
pub(crate) enum SearchChange {
    Query(String),
    ToggleCaseSensitivity,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum SearchNavigation {
    First,
    Previous,
    Next,
    Last,
    GoToNumber,
}

struct SearchJob(Arc<AtomicBool>);

impl Drop for SearchJob {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

impl TerminalSearch {
    pub fn searching(&self) -> bool {
        self.pending.is_some() && self.result.is_none()
    }

    pub fn match_count(&self) -> usize {
        self.result
            .as_ref()
            .map_or(0, |result| result.matches().len())
    }

    pub fn entered_position(&self) -> Option<usize> {
        self.position_input
            .as_ref()?
            .trim()
            .parse::<usize>()
            .ok()?
            .checked_sub(1)
    }

    fn prune(&mut self, first: i64) {
        if let Some(result) = &mut self.result {
            let expired = result.prune_before(first);
            self.current = self.current.and_then(|index| index.checked_sub(expired));
        }
    }
}

impl Session {
    fn start_search(&mut self, id: usize, revision: u64) -> Task<Message> {
        let Some(search) = &mut self.search else {
            return Task::none();
        };
        search.pending = None;
        search.result = None;
        search.failed = false;
        search.revision = revision;
        self.queue_search(id)
    }

    fn queue_search(&mut self, id: usize) -> Task<Message> {
        let (Some(search), Some(screen)) = (&mut self.search, &self.screen) else {
            return Task::none();
        };
        if search.query.is_empty() || search.pending.is_some() {
            return Task::none();
        }
        let canceled = Arc::new(AtomicBool::new(false));
        search.pending = Some(SearchJob(canceled.clone()));

        let screen = screen.clone();
        let query = search.query.clone();
        let case_sensitive = self.search_case_sensitive;
        let revision = search.revision;
        let refresh_from = search.result.as_ref().map(|result| result.refresh_from);
        let token = canceled.clone();
        let (sender, receiver) = oneshot::channel();
        let worker = std::thread::Builder::new()
            .name("rs-terminal-search".into())
            .spawn(move || {
                std::thread::sleep(Duration::from_millis(120));
                if !canceled.load(Ordering::Relaxed) {
                    let update = screen.search_output(
                        &query,
                        case_sensitive,
                        revision,
                        refresh_from,
                        &canceled,
                    );
                    let _ = sender.send(update);
                }
            });
        if worker.is_err() {
            search.pending = None;
            search.failed = true;
            return Task::none();
        }
        Task::perform(
            async move { receiver.await.ok().flatten() },
            move |update| Message::TerminalSearchFinished { id, token, update },
        )
    }
}

impl Workspace {
    pub fn open_terminal_search(&mut self, id: usize) -> Option<Task<Message>> {
        if !self.terminal_available(id) {
            return None;
        }
        let session = self.sessions.get_mut(&id)?;
        let screen = session.screen.as_ref()?;
        let revision = screen.search_bounds()?.revision;
        let search = session.search.get_or_insert_with(TerminalSearch::default);
        search.position_input = None;
        if self.terminal_focused
            && let Some(selected) = screen.selected_text()
            && let Some(line) = selected.lines().find(|line| !line.trim().is_empty())
            && search.query != line
        {
            search.query = line.to_owned();
            search.current = None;
        }
        self.terminal_focused = false;
        Some(Task::batch([
            operation::focus(TERMINAL_SEARCH).chain(operation::select_all(TERMINAL_SEARCH)),
            session.start_search(id, revision),
        ]))
    }

    pub fn change_terminal_search(&mut self, id: usize, change: SearchChange) -> Task<Message> {
        if !self.terminal_available(id) {
            return Task::none();
        }
        let Some(session) = self.sessions.get_mut(&id) else {
            return Task::none();
        };
        let Some(bounds) = session
            .screen
            .as_ref()
            .and_then(|screen| screen.search_bounds())
        else {
            return Task::none();
        };
        let Some(search) = &mut session.search else {
            return Task::none();
        };
        search.current = None;
        search.position_input = None;
        self.terminal_focused = false;
        match change {
            SearchChange::Query(query) => {
                search.query = query;
                session.start_search(id, bounds.revision)
            }
            SearchChange::ToggleCaseSensitivity => {
                session.search_case_sensitive = !session.search_case_sensitive;
                Task::batch([
                    operation::focus(TERMINAL_SEARCH),
                    session.start_search(id, bounds.revision),
                ])
            }
        }
    }

    pub fn finish_terminal_search(
        &mut self,
        id: usize,
        token: &Arc<AtomicBool>,
        update: Option<SearchUpdate>,
    ) -> Task<Message> {
        let jump = self.terminal_available(id);
        let Some(session) = self.sessions.get_mut(&id) else {
            return Task::none();
        };
        let (Some(search), Some(screen)) = (&mut session.search, &session.screen) else {
            return Task::none();
        };
        if !search
            .pending
            .as_ref()
            .is_some_and(|job| Arc::ptr_eq(&job.0, token))
        {
            return Task::none();
        }
        search.pending = None;
        let Some(bounds) = screen.search_bounds() else {
            return Task::none();
        };
        if search.revision != bounds.revision {
            return session.start_search(id, bounds.revision);
        }
        let Some(update) = update else {
            search.failed = true;
            return Task::none();
        };
        search.failed = false;
        let output_revision = update.result.output_revision;
        if let Some(result) = &mut search.result {
            let selected = search
                .current
                .and_then(|index| result.matches().get(index))
                .copied();
            result.replace_tail(update);
            result.prune_before(bounds.lines.start);
            search.current = selected.and_then(|item| result.matches().binary_search(&item).ok());
        } else {
            let previous = search.current.take();
            let mut result = update.result;
            result.prune_before(bounds.lines.start);
            if let Some(last) = result.matches().len().checked_sub(1)
                && let Some(index) = previous
                    .or_else(|| jump.then_some(last))
                    .map(|index| index.min(last))
                && (!jump || screen.reveal_search_match(result.revision, result.matches()[index]))
            {
                search.current = Some(index);
            }
            search.result = Some(result);
        }
        if self.active == Some(id) && output_revision != bounds.output_revision {
            return session.queue_search(id);
        }
        Task::none()
    }

    pub fn edit_terminal_search_position(&mut self, id: usize) -> Task<Message> {
        if self.terminal_available(id)
            && let Some(search) = self
                .sessions
                .get_mut(&id)
                .and_then(|session| session.search.as_mut())
            && search.match_count() > 0
        {
            search.position_input = Some((search.current.unwrap_or(0) + 1).to_string());
            self.terminal_focused = false;
            return operation::focus(TERMINAL_SEARCH_POSITION)
                .chain(operation::select_all(TERMINAL_SEARCH_POSITION));
        }
        Task::none()
    }

    pub fn change_terminal_search_position(&mut self, id: usize, value: String) {
        if self.terminal_available(id)
            && let Some(search) = self
                .sessions
                .get_mut(&id)
                .and_then(|session| session.search.as_mut())
            && let Some(input) = &mut search.position_input
        {
            *input = value;
        }
    }

    pub fn cancel_terminal_search_position(&mut self, id: usize) -> Option<Task<Message>> {
        let search = self.sessions.get_mut(&id)?.search.as_mut()?;
        search.position_input.take()?;
        self.terminal_focused = false;
        Some(operation::focus(TERMINAL_SEARCH))
    }

    pub fn navigate_terminal_search(
        &mut self,
        id: usize,
        navigation: SearchNavigation,
    ) -> Task<Message> {
        if !self.terminal_available(id) {
            return Task::none();
        }
        let Some(session) = self.sessions.get_mut(&id) else {
            return Task::none();
        };
        let (Some(search), Some(screen)) = (&mut session.search, &session.screen) else {
            return Task::none();
        };
        let Some(bounds) = screen.search_bounds() else {
            return Task::none();
        };
        if search.revision != bounds.revision {
            return session.start_search(id, bounds.revision);
        }
        search.prune(bounds.lines.start);
        if let Some(result) = &search.result
            && !result.matches().is_empty()
        {
            let matches = result.matches();
            let last = matches.len() - 1;
            let index = match navigation {
                SearchNavigation::First => 0,
                SearchNavigation::Previous => search
                    .current
                    .and_then(|index| index.checked_sub(1))
                    .unwrap_or(last),
                SearchNavigation::Next => search
                    .current
                    .filter(|&index| index < last)
                    .map_or(0, |index| index + 1),
                SearchNavigation::Last => last,
                SearchNavigation::GoToNumber => {
                    let Some(index) = search.entered_position().filter(|&index| index <= last)
                    else {
                        return Task::none();
                    };
                    index
                }
            };
            if screen.reveal_search_match(result.revision, matches[index]) {
                search.current = Some(index);
                if search.position_input.take().is_some() {
                    self.terminal_focused = false;
                    return operation::focus(TERMINAL_SEARCH);
                }
            }
        }
        Task::none()
    }

    pub fn close_terminal_search(&mut self, id: usize) -> Task<Message> {
        if self.terminal_available(id)
            && let Some(session) = self.sessions.get_mut(&id)
            && session.search.take().is_some()
        {
            self.terminal_focused = true;
            return operation::focus(TERMINAL_FOCUS);
        }
        Task::none()
    }

    pub fn refresh_terminal_search(&mut self) -> Task<Message> {
        let Some(id) = self.active else {
            return Task::none();
        };
        let Some(session) = self.sessions.get_mut(&id) else {
            return Task::none();
        };
        let (Some(search), Some(screen)) = (&mut session.search, &session.screen) else {
            return Task::none();
        };
        let Some(bounds) = screen.search_bounds() else {
            return self.close_terminal_search(id);
        };
        if search.revision != bounds.revision {
            return session.start_search(id, bounds.revision);
        }
        search.prune(bounds.lines.start);
        if search
            .result
            .as_ref()
            .is_some_and(|result| result.output_revision != bounds.output_revision)
        {
            return session.queue_search(id);
        }
        Task::none()
    }
}
