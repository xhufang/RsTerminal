use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use iced::{Task, widget::operation};
use tokio::runtime::{Builder, Runtime};
use tokio::task::AbortHandle;

use super::{SearchAction, SearchChange, SearchInput, SearchNavigation, Session, Workspace};
use crate::terminal::{SearchResult, SearchUpdate};
use crate::{Message, TERMINAL_FOCUS, TERMINAL_SEARCH, TERMINAL_SEARCH_POSITION};

// Share the timer and scan workers across local and SSH panes. Waiting for
// input to settle must not occupy a scan worker or delay SSH transport tasks.
static SEARCH_RUNTIME: LazyLock<std::io::Result<Runtime>> = LazyLock::new(|| {
    Builder::new_multi_thread()
        .thread_name("rs-terminal-search")
        .worker_threads(1)
        .max_blocking_threads(2)
        .enable_time()
        .build()
});

#[derive(Default)]
pub(crate) struct TerminalSearch {
    pub input: SearchInput,
    pub result: Option<SearchResult>,
    pub failed: bool,
    revision: u64,
    pending: Option<SearchJob>,
}

struct SearchJob {
    canceled: Arc<AtomicBool>,
    task: AbortHandle,
}

impl Drop for SearchJob {
    fn drop(&mut self) {
        // Aborting the timer cannot stop a scan that has already started.
        self.canceled.store(true, Ordering::Relaxed);
        self.task.abort();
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

    fn prune(&mut self, first: i64) {
        if let Some(result) = &mut self.result {
            let expired = result.prune_before(first);
            self.input.current = self
                .input
                .current
                .and_then(|index| index.checked_sub(expired));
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
        if search.input.query.is_empty() || search.pending.is_some() {
            return Task::none();
        }
        let Ok(runtime) = SEARCH_RUNTIME.as_ref() else {
            search.failed = true;
            return Task::none();
        };
        let screen = screen.clone();
        let query = search.input.query.clone();
        let case_sensitive = self.search_case_sensitive;
        let revision = search.revision;
        let refresh_from = search.result.as_ref().map(|result| result.refresh_from);
        let token = Arc::new(AtomicBool::new(false));
        let canceled = token.clone();
        let worker = runtime.spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            tokio::task::spawn_blocking(move || {
                if canceled.load(Ordering::Relaxed) {
                    return None;
                }
                screen.search_output(&query, case_sensitive, revision, refresh_from, &canceled)
            })
            .await
            .ok()
            .flatten()
        });
        search.pending = Some(SearchJob {
            canceled: token.clone(),
            task: worker.abort_handle(),
        });
        Task::perform(
            async move { worker.await.ok().flatten() },
            move |update| Message::TerminalSearchFinished { id, token, update },
        )
    }
}

impl Workspace {
    pub fn terminal_search_action(&mut self, id: usize, action: SearchAction) -> Task<Message> {
        match action {
            SearchAction::Change(change) => self.change_terminal_search(id, change),
            SearchAction::Submit => self.navigate_terminal_search(
                id,
                SearchNavigation::from_submit(self.keyboard_modifiers.shift()),
            ),
            SearchAction::Navigate(navigation) => self.navigate_terminal_search(id, navigation),
            SearchAction::EditPosition => self.edit_terminal_search_position(id),
            SearchAction::ChangePosition(value) => {
                self.change_terminal_search_position(id, value);
                Task::none()
            }
            SearchAction::CancelPosition => self
                .cancel_terminal_search_position(id)
                .unwrap_or_else(Task::none),
            SearchAction::Close => self.close_terminal_search(id),
        }
    }

    pub fn open_terminal_search(&mut self, id: usize) -> Option<Task<Message>> {
        if !self.terminal_available(id) {
            return None;
        }
        let session = self.sessions.get_mut(&id)?;
        let screen = session.screen.as_ref()?;
        let revision = screen.search_bounds()?.revision;
        let search = session.search.get_or_insert_with(TerminalSearch::default);
        search.input.position_input = None;
        if self.terminal_focused
            && let Some(selected) = screen.selected_text()
            && let Some(line) = selected.lines().find(|line| !line.trim().is_empty())
            && search.input.query != line
        {
            search.input.query = line.to_owned();
            search.input.current = None;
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
        search.input.current = None;
        search.input.position_input = None;
        self.terminal_focused = false;
        match change {
            SearchChange::Query(query) => {
                search.input.query = query;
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
        let visible = self.pane_visible(id);
        let Some(session) = self.sessions.get_mut(&id) else {
            return Task::none();
        };
        let (Some(search), Some(screen)) = (&mut session.search, &session.screen) else {
            return Task::none();
        };
        if !search
            .pending
            .as_ref()
            .is_some_and(|job| Arc::ptr_eq(&job.canceled, token))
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
                .input
                .current
                .and_then(|index| result.matches().get(index))
                .copied();
            result.replace_tail(update);
            result.prune_before(bounds.lines.start);
            search.input.current =
                selected.and_then(|item| result.matches().binary_search(&item).ok());
        } else {
            let previous = search.input.current.take();
            let mut result = update.result;
            result.prune_before(bounds.lines.start);
            if let Some(last) = result.matches().len().checked_sub(1)
                && let Some(index) = previous
                    .or_else(|| jump.then_some(last))
                    .map(|index| index.min(last))
                && (!jump || screen.reveal_search_match(result.revision, result.matches()[index]))
            {
                search.input.current = Some(index);
            }
            search.result = Some(result);
        }
        if visible && output_revision != bounds.output_revision {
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
            search.input.edit_position();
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
            && let Some(input) = &mut search.input.position_input
        {
            *input = value;
        }
    }

    pub fn cancel_terminal_search_position(&mut self, id: usize) -> Option<Task<Message>> {
        let search = self.sessions.get_mut(&id)?.search.as_mut()?;
        search.input.position_input.take()?;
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
            && let Some(index) = search.input.target(navigation, result.matches().len())
        {
            if screen.reveal_search_match(result.revision, result.matches()[index]) {
                search.input.current = Some(index);
                if search.input.position_input.take().is_some() {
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

    pub fn refresh_visible_searches(&mut self) -> Task<Message> {
        let panes: Vec<_> = self.visible_sessions().collect();
        Task::batch(panes.into_iter().map(|id| self.refresh_pane_search(id)))
    }

    pub fn refresh_pane_search(&mut self, id: usize) -> Task<Message> {
        let Some(session) = self.sessions.get_mut(&id) else {
            return Task::none();
        };
        let (Some(search), Some(screen)) = (&mut session.search, &session.screen) else {
            return Task::none();
        };
        let Some(bounds) = screen.search_bounds() else {
            if self.active == Some(id) {
                return self.close_terminal_search(id);
            }
            session.search = None;
            return Task::none();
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
