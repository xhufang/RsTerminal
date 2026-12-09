#![cfg_attr(windows, windows_subsystem = "windows")]

mod editor_caret;
#[cfg(windows)]
mod file_dialog;
#[cfg(windows)]
mod file_drop;
mod files;
mod icons;
#[cfg(windows)]
mod local;
mod model;
mod ssh;
mod storage;
mod style;
mod terminal;
#[cfg(windows)]
mod update;
mod view;

use std::sync::{Arc, atomic::AtomicBool};

use alacritty_terminal::grid::Scroll;
use alacritty_terminal::index::Direction;
use alacritty_terminal::term::TermMode;
use iced::keyboard::{self, Key, key::Named};
use iced::widget::operation;
#[cfg(target_os = "windows")]
use iced::window::settings::platform::CornerPreference;
use iced::{Event, Point, Size, Task, event, window};
use model::{
    AuthChoice, CommandHistoryAction, ConnectionFilter, Field, FileAction, FileMenuAction,
    GroupChoice, Password, RemoteEditorAction, SearchChange, SearchNavigation, SidebarGroup,
    SidebarGroupHover, TabAction, TerminalContinuationAction, TerminalMenuAction,
    TerminalSendAction, TreeAction, TreeIndex, TreeMenu, TreeTarget, WindowState, Workspace,
};
use terminal::keyboard::{ENHANCED_KEYS, KeyEvent, KeyInput};
use uuid::Uuid;

const TERMINAL_FOCUS: &str = "terminal-surface";
const TERMINAL_SEND_TEXT: &str = "terminal-send-text";
const TERMINAL_SEARCH: &str = "terminal-search";
const TERMINAL_SEARCH_POSITION: &str = "terminal-search-position";
const CONNECTION_NAME: &str = "connection-name";
const CONNECTION_HOST: &str = "connection-host";
const CONNECTION_USER: &str = "connection-user";
const CONNECTION_PORT: &str = "connection-port";
const CONNECTION_PASSWORD: &str = "connection-password";
const CONNECTION_KEY_PATH: &str = "connection-key-path";
const GROUP_NAME: &str = "group-name";
const DIRECTORY_NAME: &str = "directory-name";
const DIRECTORY_PERMISSIONS: &str = "directory-permissions";
const FILE_PATH_INPUT: &str = "file-path-input";
const FILE_TASK_VALUE: &str = "file-task-value";
const REMOTE_EDITOR_TEXT: &str = "remote-editor-text";
const TAB_STRIP: &str = "session-tabs";
const CONNECTION_TREE: &str = "connection-tree";
const COMMAND_HISTORY_CONNECTION_SEARCH: &str = "command-history-connection-search";
const COMMAND_HISTORY_CONNECTION_TREE: &str = "command-history-connection-tree";
const COMMAND_HISTORY_SEARCH: &str = "command-history-search";
const COMMAND_HISTORY_LIST: &str = "command-history-list";
const INITIAL_WINDOW_SIZE: Size = Size::new(1273.0, 827.0);

fn main() -> iced::Result {
    #[cfg(windows)]
    if let Some(exit_code) = local::run_elevated_helper() {
        std::process::exit(exit_code);
    }
    #[cfg(windows)]
    let _ole = file_drop::OleApartment::initialize();
    #[cfg(windows)]
    let title = if local::is_elevated() {
        "RsTerminal (Administrator)"
    } else {
        "RsTerminal"
    };
    #[cfg(not(windows))]
    let title = "RsTerminal";
    iced::application(
        || {
            let fit_window = window::oldest().and_then(|id| {
                window::monitor_size(id).and_then(move |screen| {
                    if screen.width < INITIAL_WINDOW_SIZE.width
                        || screen.height < INITIAL_WINDOW_SIZE.height
                    {
                        window::maximize(id, true)
                            .chain(Task::done(Message::RefreshWindowState(id)))
                    } else {
                        Task::none()
                    }
                })
            });
            let (events, receiver) = iced::futures::channel::mpsc::unbounded();
            let state = Workspace::load(events);
            let task = Task::batch([Task::run(receiver, Message::Ssh), fit_window]);
            #[cfg(windows)]
            let task = Task::batch([task, file_drop::listen(state.file_drop.clone())]);
            #[cfg(all(windows, target_env = "msvc"))]
            let task = Task::batch([task, window::oldest().and_then(icons::set_native_icon)]);
            (state, task)
        },
        Workspace::update,
        view::workspace,
    )
    .title(title)
    .theme(|state: &Workspace| state.appearance.theme())
    .font(include_bytes!("assets/JetBrainsMono-Regular.ttf").as_slice())
    .font(include_bytes!("assets/JetBrainsMonoNL-Regular.ttf").as_slice())
    .default_font(style::UI_FONT)
    .subscription(|_| event::listen_with(event_message))
    .window(window::Settings {
        size: INITIAL_WINDOW_SIZE,
        min_size: Some(Size::new(720.0, 460.0)),
        decorations: false,
        exit_on_close_request: false,
        #[cfg(target_os = "windows")]
        platform_specific: window::settings::PlatformSpecific {
            // The native drop target supplies the full batch and the drop position together.
            drag_and_drop: false,
            corner_preference: CornerPreference::Round,
            ..Default::default()
        },
        ..window::Settings::default()
    })
    .centered()
    .run()
}

#[derive(Debug, Clone)]
pub(crate) enum Message {
    ClickConnection(usize),
    DoubleClickConnection(usize),
    #[cfg(windows)]
    ToggleLocalGroup,
    #[cfg(windows)]
    SelectLocalSession(local::Shell),
    #[cfg(windows)]
    OpenLocalSession(local::Shell),
    SelectSession(usize),
    RetrySession(usize),
    CloseTab(usize),
    OpenTabMenu(usize),
    CloseTabMenu,
    RunTabAction(TabAction),
    Window(WindowAction),
    ToggleAppearance,
    CommandHistory(CommandHistoryAction),
    #[cfg(windows)]
    CheckUpdate,
    #[cfg(windows)]
    UpdateChecked(Result<Option<update::Installer>, String>),
    #[cfg(windows)]
    InstallUpdate,
    #[cfg(windows)]
    UpdateInstallerOpened(Result<(), String>),
    #[cfg(windows)]
    CloseUpdate,
    WorkspaceResized {
        width: f32,
        file_panel_height_limit: f32,
    },
    ResizeSidebar(f32),
    ToggleSidebar,
    HoverSidebarGroup(SidebarGroupHover),
    DismissSidebarGroup(SidebarGroup),
    Files(FileAction),
    EditFilePath,
    ChangeFilePath(String),
    SubmitFilePath,
    RemoteEditor(RemoteEditorAction),
    OpenFileMenu {
        listing: Uuid,
        entry: Option<usize>,
    },
    CloseFileMenu,
    RunFileMenuAction(FileMenuAction),
    ChangeFileTaskValue(String),
    RunFileTask,
    CloseFileTask,
    #[cfg(windows)]
    ChooseDownloadDestination,
    #[cfg(windows)]
    ChooseUploadSources,
    #[cfg(windows)]
    DownloadDestinationChosen {
        request: Uuid,
        result: Result<Option<files::DownloadDestination>, String>,
    },
    #[cfg(windows)]
    UploadSourcesChosen {
        request: Uuid,
        result: Result<Option<Vec<std::path::PathBuf>>, String>,
    },
    #[cfg(windows)]
    FilesDropped {
        tab: Uuid,
        directory: Vec<u8>,
        sources: Vec<std::path::PathBuf>,
    },
    OpenDirectoryEditor,
    ChangeDirectoryName(String),
    ChangeDirectoryPermissions(String),
    CreateDirectory,
    CloseDirectoryEditor,
    RefreshWindowState(window::Id),
    WindowStateRead {
        request: u64,
        state: WindowState,
    },
    SelectGroup(usize),
    ToggleGroup(usize),
    TreeClickPosition(Point),
    OpenTreeMenu(TreeTarget),
    CloseTreeMenu,
    RunTreeAction(TreeAction),
    ChangeMoveDestination(GroupChoice),
    ToggleGroupPickerBranch(usize),
    ToggleConnectionGroupPicker,
    ApplyManagement,
    CloseManagement,
    SearchConnections(String),
    ScrollConnectionTree(f32),
    ToggleConnectionFilter,
    SetConnectionFilter(ConnectionFilter),
    OpenGroupEditor,
    ChangeGroupName(String),
    ChangeGroupParent(GroupChoice),
    SaveGroup,
    OpenEditor(Option<usize>),
    ChangeField(Field, String),
    ChangePassword(Password),
    ChangeAuth(AuthChoice),
    ChangeRemember(bool),
    TestConnection,
    ChangeConnectionGroup(GroupChoice),
    SaveConnection,
    CloseEditor,
    Ssh(ssh::Event),
    TrustHost {
        id: Uuid,
        accept: bool,
    },
    FocusTerminal,
    OpenTerminalMenu {
        session: usize,
        tab: Option<Uuid>,
        position: Point,
    },
    CloseTerminalMenu,
    RunTerminalMenuAction(TerminalMenuAction),
    AcceptTerminalSuggestion {
        session: usize,
        tab: Uuid,
        suggestion: terminal::Suggestion,
    },
    OpenTerminalSearch(usize),
    ChangeTerminalSearch(usize, SearchChange),
    SubmitTerminalSearch(usize),
    CloseTerminalSearch(usize),
    NavigateTerminalSearch(usize, SearchNavigation),
    EditTerminalSearchPosition(usize),
    ChangeTerminalSearchPosition(usize, String),
    TerminalSearchFinished {
        id: usize,
        token: Arc<AtomicBool>,
        update: Option<terminal::SearchUpdate>,
    },
    SelectTerminalText {
        session: usize,
        tab: Option<Uuid>,
        revision: u64,
        point: terminal::SelectionPoint,
        extend: bool,
    },
    FinishTerminalSelection {
        session: usize,
        tab: Option<Uuid>,
        revision: u64,
        selection: Option<terminal::MouseSelection>,
    },
    ExtendTerminalSelection {
        session: usize,
        tab: Uuid,
        revision: u64,
        point: terminal::SelectionPoint,
    },
    ResizeTerminal(usize, terminal::Size),
    ScrollTerminal(usize, i32),
    SeekTerminalScroll {
        session: usize,
        tab: Option<Uuid>,
        fraction: f32,
    },
    ToggleOutput {
        session: usize,
        line: i64,
    },
    KeyPressed(KeyInput),
    KeyReleased {
        physical_key: keyboard::key::Physical,
        modifiers: keyboard::Modifiers,
    },
    ReleaseTerminalKeys,
    ModifiersChanged(keyboard::Modifiers),
    PasteTerminal {
        session: usize,
        tab: Uuid,
        value: Option<String>,
        fallback: bool,
        selection: Option<terminal::CommandSelection>,
    },
    TerminalSend(TerminalSendAction),
    TerminalContinuation {
        session: usize,
        tab: Uuid,
        action: TerminalContinuationAction,
    },
    CancelTerminalPaste(usize),
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum WindowAction {
    Drag,
    Resize(window::Direction),
    Minimize,
    MaximizeOrRestore,
    Close,
    Fullscreen,
}

impl WindowAction {
    fn perform(self, id: window::Id) -> Task<Message> {
        match self {
            Self::Drag => window::drag(id),
            Self::Resize(direction) => window::drag_resize(id, direction),
            Self::Minimize => window::minimize(id, true),
            Self::Close => window::close(id),
            Self::MaximizeOrRestore | Self::Fullscreen => window::mode(id).then(move |mode| {
                let change = if mode == window::Mode::Fullscreen {
                    set_window_mode(id, window::Mode::Windowed)
                } else if matches!(self, Self::Fullscreen) {
                    set_window_mode(id, window::Mode::Fullscreen)
                } else {
                    window::toggle_maximize(id)
                };
                change.chain(Task::done(Message::RefreshWindowState(id)))
            }),
        }
    }
}

fn set_window_mode(id: window::Id, mode: window::Mode) -> Task<Message> {
    let change_mode = window::set_mode(id, mode);
    #[cfg(target_os = "windows")]
    let change_mode = if mode == window::Mode::Fullscreen {
        set_corner_preference(id, CornerPreference::DoNotRound).chain(change_mode)
    } else {
        change_mode.chain(set_corner_preference(id, CornerPreference::Round))
    };
    change_mode
}

fn read_window_state(id: window::Id) -> Task<WindowState> {
    window::mode(id).then(move |mode| {
        if mode == window::Mode::Fullscreen {
            Task::done(WindowState::Fullscreen)
        } else {
            window::is_maximized(id).map(|maximized| {
                if maximized {
                    WindowState::Maximized
                } else {
                    WindowState::Windowed
                }
            })
        }
    })
}

#[cfg(target_os = "windows")]
fn set_corner_preference(id: window::Id, preference: CornerPreference) -> Task<Message> {
    use iced::window::raw_window_handle::RawWindowHandle;
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_WINDOW_CORNER_PREFERENCE, DwmSetWindowAttribute,
    };

    window::run(id, move |window| {
        let Ok(handle) = window.window_handle() else {
            return;
        };
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            return;
        };
        let preference = preference as i32;

        // SAFETY: Iced keeps the HWND valid during the callback, and DWM reads an i32.
        unsafe {
            DwmSetWindowAttribute(
                handle.hwnd.get() as _,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                (&raw const preference).cast(),
                std::mem::size_of_val(&preference) as u32,
            );
        }
    })
    .discard()
}

fn event_message(event: Event, status: event::Status, id: window::Id) -> Option<Message> {
    match event {
        Event::Window(window::Event::Opened { .. } | window::Event::Resized(_)) => {
            Some(Message::RefreshWindowState(id))
        }
        Event::Window(window::Event::CloseRequested) => Some(Message::Window(WindowAction::Close)),
        Event::Window(window::Event::Unfocused) => Some(Message::ReleaseTerminalKeys),
        Event::Keyboard(keyboard::Event::KeyPressed {
            key,
            modified_key,
            physical_key,
            location,
            modifiers,
            text,
            repeat,
        }) if status == event::Status::Ignored
            || (key.as_ref() == Key::Named(Named::Escape) && modifiers.is_empty()) =>
        {
            Some(Message::KeyPressed(KeyInput {
                key,
                modified_key,
                physical_key,
                location,
                modifiers,
                text: text.map(|text| text.to_string()),
                event: if repeat {
                    KeyEvent::Repeat
                } else {
                    KeyEvent::Press
                },
            }))
        }
        Event::Keyboard(keyboard::Event::KeyReleased {
            physical_key,
            modifiers,
            ..
        }) => Some(Message::KeyReleased {
            physical_key,
            modifiers,
        }),
        _ => None,
    }
}

fn focus_connection_field(previous: bool, key_path: bool) -> Task<Message> {
    let mut fields = vec![
        CONNECTION_NAME,
        CONNECTION_HOST,
        CONNECTION_USER,
        CONNECTION_PORT,
    ];
    if key_path {
        fields.push(CONNECTION_KEY_PATH);
    }
    fields.push(CONNECTION_PASSWORD);
    Task::batch(
        fields.iter().enumerate().map(|(index, &id)| {
            operation::is_focused(id).map(move |focused| focused.then_some(index))
        }),
    )
    .collect()
    .then(move |focused| {
        let count = fields.len();
        let next = match (focused.into_iter().flatten().next(), previous) {
            (Some(index), true) => (index + count - 1) % count,
            (Some(index), false) => (index + 1) % count,
            (None, true) => count - 1,
            (None, false) => 0,
        };
        operation::focus(fields[next])
    })
}

impl Workspace {
    fn focus_selected_tab(&mut self) -> Task<Message> {
        let Some(index) = self.tabs.iter().position(|&id| self.active == Some(id)) else {
            return Task::none();
        };
        let offset = operation::AbsoluteOffset {
            x: Some(index as f32 * view::TAB_WIDTH),
            y: None,
        };
        Task::batch([
            operation::focus(TERMINAL_FOCUS),
            operation::scroll_to(TAB_STRIP, offset),
            self.refresh_terminal_search(),
        ])
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        let task = self.handle_message(message);
        self.refresh_terminal_completion();
        if self.file_path_input.is_some()
            && (self.terminal_focused || self.editable_file_path().is_none())
        {
            self.file_path_input = None;
        }
        task
    }

    fn handle_message(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::ClickConnection(profile) => {
                if self.click_connection(profile) {
                    return self.focus_selected_tab();
                }
            }
            Message::DoubleClickConnection(profile) => {
                self.sidebar_group_hover = None;
                self.double_click_connection(profile);
                return self.focus_selected_tab();
            }
            #[cfg(windows)]
            Message::ToggleLocalGroup => self.local_group_expanded = !self.local_group_expanded,
            #[cfg(windows)]
            Message::SelectLocalSession(shell) => {
                if self.select_local_session(shell) {
                    return self.focus_selected_tab();
                }
            }
            #[cfg(windows)]
            Message::OpenLocalSession(shell) => {
                self.sidebar_group_hover = None;
                self.open_local_session(shell);
                return self.focus_selected_tab();
            }
            Message::SelectSession(id) => {
                if !self.sessions.contains_key(&id) {
                    return Task::none();
                }
                self.select_session(id);
                return self.focus_selected_tab();
            }
            Message::RetrySession(id) => {
                if !self.sessions.contains_key(&id) {
                    return Task::none();
                }
                self.start_session(id);
                self.terminal_focused = true;
                return operation::focus(TERMINAL_FOCUS);
            }
            Message::CloseTab(id) => {
                self.close_tab(id);
                return self.focus_selected_tab();
            }
            Message::OpenTabMenu(id) => {
                if self.open_tab_menu(id) {
                    return operation::focus(TERMINAL_FOCUS);
                }
            }
            Message::CloseTabMenu => {
                self.close_tab_menu();
                return operation::focus(TERMINAL_FOCUS);
            }
            Message::RunTabAction(action) => {
                self.run_tab_action(action);
                return self.focus_selected_tab();
            }
            Message::Window(action) => {
                if matches!(action, WindowAction::Close) {
                    if self.remote_editor_blocks_window_close() {
                        return Task::none();
                    }
                    self.close_command_history();
                    if let Err(error) = self.save_group_expansion() {
                        eprintln!("Could not save collapsed groups: {error}");
                    }
                    if let Err(error) = storage::save_sidebar_expanded(self.sidebar_expanded) {
                        eprintln!("{error}");
                    }
                    if let Err(error) = storage::save_file_panel_state(
                        self.files_expanded,
                        self.files_height.preferred(),
                    ) {
                        eprintln!("{error}");
                    }
                }
                return window::oldest().and_then(move |id| action.perform(id));
            }
            Message::ToggleAppearance => self.toggle_appearance(),
            Message::CommandHistory(action) => return self.manage_command_history(action),
            #[cfg(windows)]
            Message::CheckUpdate => {
                if !self.update_dialog.as_ref().is_some_and(update::State::busy) {
                    self.update_dialog = Some(update::State::Checking);
                    return update::task(update::check, Message::UpdateChecked);
                }
            }
            #[cfg(windows)]
            Message::UpdateChecked(result) => {
                self.update_dialog = Some(match result {
                    Ok(Some(installer)) => update::State::Available(installer),
                    Ok(None) => update::State::UpToDate,
                    Err(error) => update::State::Failed(error),
                });
            }
            #[cfg(windows)]
            Message::InstallUpdate => {
                if let Some(update::State::Available(installer)) = &self.update_dialog {
                    let installer = installer.clone();
                    self.update_dialog = Some(update::State::Installing);
                    return update::task(
                        move || update::install(installer),
                        Message::UpdateInstallerOpened,
                    );
                }
            }
            #[cfg(windows)]
            Message::UpdateInstallerOpened(result) => match result {
                Ok(()) => return Task::done(Message::Window(WindowAction::Close)),
                Err(error) => self.update_dialog = Some(update::State::Failed(error)),
            },
            #[cfg(windows)]
            Message::CloseUpdate => {
                if !self.update_dialog.as_ref().is_some_and(update::State::busy) {
                    self.update_dialog = None;
                }
            }
            Message::WorkspaceResized {
                width,
                file_panel_height_limit,
            } => {
                self.fit_sidebar(width);
                self.files_height.set_limit(file_panel_height_limit);
            }
            Message::ResizeSidebar(width) => self.resize_sidebar(width),
            Message::ToggleSidebar => {
                self.sidebar_expanded = !self.sidebar_expanded;
                self.sidebar_group_hover = None;
                if self.sidebar_expanded {
                    let offset = operation::AbsoluteOffset {
                        x: None,
                        y: Some(self.connection_tree_offset),
                    };
                    return operation::scroll_to(CONNECTION_TREE, offset);
                }
                self.filter_menu_open = false;
            }
            Message::HoverSidebarGroup(hover) => {
                if !self.sidebar_expanded {
                    self.sidebar_group_hover = Some(hover);
                }
            }
            Message::DismissSidebarGroup(group) => {
                if self
                    .sidebar_group_hover
                    .is_some_and(|hover| hover.group == group)
                {
                    self.sidebar_group_hover = None;
                }
            }
            Message::Files(action) => {
                let editing_path = self.file_path_input.is_some();
                self.file_action(action);
                if editing_path && self.file_path_input.is_none() {
                    return self.focus_terminal();
                }
            }
            Message::EditFilePath => {
                if let Some(path) = self.editable_file_path() {
                    self.file_path_input = Some(
                        std::str::from_utf8(path)
                            .ok()
                            .filter(|path| !path.chars().any(char::is_control))
                            .unwrap_or_default()
                            .to_owned(),
                    );
                    self.terminal_focused = false;
                    return operation::focus(FILE_PATH_INPUT)
                        .chain(operation::select_all(FILE_PATH_INPUT));
                }
            }
            Message::ChangeFilePath(path) => {
                if let Some(input) = &mut self.file_path_input {
                    *input = path;
                }
            }
            Message::SubmitFilePath => {
                if self
                    .file_path_input
                    .as_ref()
                    .is_some_and(|path| !path.is_empty())
                    && let Some(path) = self.file_path_input.take()
                {
                    self.file_action(FileAction::GoToPath(path));
                    return self.focus_terminal();
                }
            }
            Message::RemoteEditor(action) => return self.remote_editor_action(action),
            Message::OpenFileMenu { listing, entry } => {
                if self.open_file_menu(listing, entry) {
                    return operation::focus(TERMINAL_FOCUS);
                }
            }
            Message::CloseFileMenu => self.close_file_menu(),
            Message::RunFileMenuAction(action) => return self.run_file_menu_action(action),
            Message::ChangeFileTaskValue(value) => {
                if let Some(task) = self.file_task.as_mut().filter(|task| !task.running()) {
                    task.value = value;
                    task.error = None;
                }
            }
            Message::RunFileTask => self.run_file_task(),
            #[cfg(windows)]
            Message::ChooseDownloadDestination => return self.choose_download_destination(),
            #[cfg(windows)]
            Message::ChooseUploadSources => return self.choose_upload_sources(),
            #[cfg(windows)]
            Message::DownloadDestinationChosen { request, result } => {
                if self.download_destination_chosen(request, result) {
                    return self.focus_after_file_dialog();
                }
            }
            #[cfg(windows)]
            Message::UploadSourcesChosen { request, result } => {
                if self.upload_sources_chosen(request, result) {
                    return operation::focus(TERMINAL_FOCUS);
                }
            }
            #[cfg(windows)]
            Message::FilesDropped {
                tab,
                directory,
                sources,
            } => {
                self.start_dropped_upload(tab, directory, sources);
            }
            Message::CloseFileTask => {
                if self.close_file_task() {
                    return self.focus_after_file_dialog();
                }
            }
            Message::OpenDirectoryEditor => {
                if self.open_directory_editor() {
                    return operation::focus(DIRECTORY_NAME);
                }
            }
            Message::ChangeDirectoryName(name) => {
                if let Some(draft) = self
                    .directory_draft
                    .as_mut()
                    .filter(|draft| !draft.saving())
                {
                    draft.name = name;
                    draft.error = None;
                }
            }
            Message::ChangeDirectoryPermissions(permissions) => {
                if let Some(draft) = self
                    .directory_draft
                    .as_mut()
                    .filter(|draft| !draft.saving())
                {
                    draft.permissions = permissions;
                    draft.error = None;
                }
            }
            Message::CreateDirectory => self.create_directory(),
            Message::CloseDirectoryEditor => {
                if self.close_directory_editor() {
                    return operation::focus(TERMINAL_FOCUS);
                }
            }
            Message::RefreshWindowState(id) => {
                self.window_state_request += 1;
                let request = self.window_state_request;
                return read_window_state(id)
                    .map(move |state| Message::WindowStateRead { request, state });
            }
            Message::WindowStateRead { request, state } => {
                if request == self.window_state_request {
                    self.window_state = state;
                }
            }
            Message::SelectGroup(id) => {
                if let Some(group) = self.groups.get(id) {
                    self.selected_group = Some(group.id);
                }
            }
            Message::ToggleGroup(id) => {
                if let Some(group) = self.groups.get_mut(id) {
                    group.expanded = !group.expanded;
                }
            }
            Message::TreeClickPosition(position) => self.tree_click = position,
            Message::OpenTreeMenu(target) => {
                if self.can_manage_tree() && self.tree_index(target).is_some() {
                    self.sidebar_group_hover = None;
                    self.tree_menu = Some(TreeMenu {
                        target,
                        position: self.tree_click,
                    });
                    self.terminal_focused = false;
                    return operation::focus(TERMINAL_FOCUS);
                }
            }
            Message::CloseTreeMenu => {
                if self.tree_menu.take().is_some() {
                    self.terminal_focused = self.active.is_some();
                    return operation::focus(TERMINAL_FOCUS);
                }
            }
            Message::RunTreeAction(action) => return self.run_tree_action(action),
            Message::ChangeMoveDestination(destination) => self.set_move_destination(destination),
            Message::ToggleGroupPickerBranch(id) => self.toggle_group_picker_branch(id),
            Message::ToggleConnectionGroupPicker => {
                if let Some(draft) = &mut self.editor {
                    draft.group_picker_open = !draft.group_picker_open;
                }
            }
            Message::ApplyManagement => {
                if self.trust.is_empty() && self.apply_management() {
                    return self.focus_selected_tab();
                }
            }
            Message::CloseManagement => {
                if self.management.take().is_some() {
                    self.terminal_focused = self.active.is_some();
                    return operation::focus(TERMINAL_FOCUS);
                }
            }
            Message::SearchConnections(query) => {
                self.terminal_focused = false;
                self.connection_query = query;
            }
            Message::ScrollConnectionTree(offset) => self.connection_tree_offset = offset,
            Message::ToggleConnectionFilter => self.filter_menu_open = !self.filter_menu_open,
            Message::SetConnectionFilter(filter) => {
                self.connection_filter = filter;
                self.filter_menu_open = false;
            }
            Message::OpenGroupEditor => {
                if self.can_manage_tree() && self.tree_menu.is_none() {
                    self.open_group_editor(None, None);
                    return operation::focus(GROUP_NAME);
                }
            }
            Message::ChangeGroupName(name) => {
                if let Some(draft) = &mut self.group_draft {
                    draft.name = name;
                    draft.error = None;
                }
            }
            Message::ChangeGroupParent(parent) => {
                if let Some(draft) = self.group_draft.as_mut().filter(|draft| {
                    draft.target.is_none() && draft.parent_picker.choices.contains(&parent)
                }) {
                    draft.parent = parent;
                    draft.error = None;
                    return operation::focus(GROUP_NAME);
                }
            }
            Message::SaveGroup => {
                if let Err(error) = self.save_group() {
                    if let Some(draft) = &mut self.group_draft {
                        draft.error = Some(error);
                    }
                } else {
                    return operation::focus(TERMINAL_FOCUS);
                }
            }
            Message::OpenEditor(target) => {
                if self.can_manage_tree()
                    && self.tree_menu.is_none()
                    && target.is_none_or(|id| id < self.profiles.len())
                {
                    self.filter_menu_open = false;
                    self.open_editor(target, None);
                    return operation::focus(CONNECTION_NAME);
                }
            }
            Message::ChangeField(field, value) => {
                if !matches!(field, Field::Name) {
                    self.invalidate_test();
                }
                if let Some(draft) = &mut self.editor {
                    draft.change(field, value);
                }
            }
            Message::ChangePassword(password) => {
                self.invalidate_test();
                if let Some(draft) = &mut self.editor {
                    draft.password = password;
                    draft.error = None;
                }
            }
            Message::ChangeAuth(auth) => {
                self.invalidate_test();
                if let Some(draft) = &mut self.editor {
                    draft.auth = auth;
                    draft.password = Password::default();
                    draft.error = None;
                }
            }
            Message::ChangeRemember(remember) => {
                if let Some(draft) = &mut self.editor {
                    draft.remember = remember;
                    draft.error = None;
                }
            }
            Message::ChangeConnectionGroup(group) => {
                let typing = matches!(group, GroupChoice::Named(_));
                if let Some(draft) = &mut self.editor
                    && (typing || draft.group_picker.choices.contains(&group))
                {
                    if typing {
                        draft.group_picker.collapsed.clear();
                    }
                    draft.group_picker_open = typing;
                    draft.group = group;
                    draft.error = None;
                }
            }
            Message::TestConnection => {
                if let Err(error) = self.test_connection() {
                    if let Some(draft) = &mut self.editor {
                        draft.test_result = Some(Err(error));
                    }
                }
            }
            Message::SaveConnection => {
                if !self.testing() {
                    match self.save_connection() {
                        Ok(_) => return self.focus_selected_tab(),
                        Err(error) => {
                            if let Some(draft) = &mut self.editor {
                                draft.error = Some(error);
                            }
                        }
                    }
                }
            }
            Message::CloseEditor => {
                self.cancel_test();
                self.group_draft = None;
                self.editor = None;
                self.terminal_focused = self.active.is_some();
                return operation::focus(TERMINAL_FOCUS);
            }
            Message::Ssh(event) => {
                let file_dialog_open = self.directory_draft.is_some() || self.file_task.is_some();
                let remote_editor_open = self.remote_editor.is_some();
                let redraw = matches!(&event, ssh::Event::Redraw(_));
                self.ssh_event(event);
                self.check_terminal_send_dialog();
                self.check_terminal_menu();
                let search = if redraw {
                    self.refresh_terminal_search()
                } else {
                    Task::none()
                };
                let file_dialog_closed =
                    file_dialog_open && self.directory_draft.is_none() && self.file_task.is_none();
                let remote_editor_closed = remote_editor_open && self.remote_editor.is_none();
                if (file_dialog_closed || remote_editor_closed) && self.trust.is_empty() {
                    return Task::batch([self.focus_after_file_dialog(), search]);
                }
                return search;
            }
            Message::TrustHost { id, accept } => {
                if self.trust.front().is_some_and(|prompt| prompt.id == id) {
                    self.trust.pop_front().unwrap().respond(accept);
                }
            }
            Message::FocusTerminal => return self.focus_terminal(),
            Message::OpenTerminalMenu {
                session,
                tab,
                position,
            } => {
                if self.open_terminal_menu(session, tab, position) {
                    return operation::focus(TERMINAL_FOCUS);
                }
            }
            Message::CloseTerminalMenu => self.terminal_menu = None,
            Message::RunTerminalMenuAction(action) => return self.run_terminal_menu_action(action),
            Message::AcceptTerminalSuggestion {
                session,
                tab,
                suggestion,
            } => self.accept_terminal_suggestion(session, tab, &suggestion),
            Message::OpenTerminalSearch(id) => {
                return self.open_terminal_search(id).unwrap_or_else(Task::none);
            }
            Message::ChangeTerminalSearch(id, change) => {
                return self.change_terminal_search(id, change);
            }
            Message::SubmitTerminalSearch(id) => {
                let navigation = if self.keyboard_modifiers.shift() {
                    SearchNavigation::Previous
                } else {
                    SearchNavigation::Next
                };
                return self.navigate_terminal_search(id, navigation);
            }
            Message::CloseTerminalSearch(id) => return self.close_terminal_search(id),
            Message::NavigateTerminalSearch(id, navigation) => {
                return self.navigate_terminal_search(id, navigation);
            }
            Message::EditTerminalSearchPosition(id) => {
                return self.edit_terminal_search_position(id);
            }
            Message::ChangeTerminalSearchPosition(id, value) => {
                self.change_terminal_search_position(id, value);
            }
            Message::TerminalSearchFinished { id, token, update } => {
                return self.finish_terminal_search(id, &token, update);
            }
            Message::SelectTerminalText {
                session,
                tab,
                revision,
                point,
                extend,
            } => {
                if self.terminal_send_dialog.is_none()
                    && self.terminal_menu.is_none()
                    && self.active == Some(session)
                    && let Some(session) = self.sessions.get(&session)
                    && session.terminal_id() == tab
                    && let Some(screen) = &session.screen
                {
                    screen.select(revision, point, extend);
                    if !extend {
                        self.dismiss_terminal_completion();
                        self.terminal_focused = true;
                        return operation::focus(TERMINAL_FOCUS);
                    }
                }
            }
            Message::ExtendTerminalSelection {
                session,
                tab,
                revision,
                point,
            } => self.extend_terminal_selection(session, tab, revision, point),
            Message::FinishTerminalSelection {
                session,
                tab,
                revision,
                selection,
            } => {
                self.finish_terminal_selection(session, tab, revision, selection);
            }
            Message::ResizeTerminal(id, size) => self.resize_terminal(id, size),
            Message::ScrollTerminal(id, lines) => {
                if self.active == Some(id) {
                    if let Some(screen) = self
                        .sessions
                        .get(&id)
                        .filter(|session| session.continuation.is_none())
                        .and_then(|session| session.screen.as_ref())
                    {
                        screen.scroll(Scroll::Delta(lines));
                    }
                }
            }
            Message::SeekTerminalScroll {
                session,
                tab,
                fraction,
            } => {
                if self.active == Some(session)
                    && let Some(session) = self.sessions.get(&session)
                    && session.terminal_id() == tab
                    && session.continuation.is_none()
                    && let Some(screen) = &session.screen
                {
                    screen.seek_scroll(fraction);
                }
            }
            Message::ToggleOutput { session, line } => {
                if self.active == Some(session)
                    && let Some(screen) = self
                        .sessions
                        .get(&session)
                        .and_then(|session| session.screen.as_ref())
                {
                    screen.toggle_output(line);
                    self.terminal_focused = true;
                    return operation::focus(TERMINAL_FOCUS);
                }
            }
            Message::KeyPressed(key) => return self.key_pressed(&key),
            Message::KeyReleased {
                physical_key,
                modifiers,
            } => {
                if self.completion_enter == Some(physical_key) {
                    self.completion_enter = None;
                }
                self.release_terminal_key(physical_key, modifiers);
            }
            Message::ReleaseTerminalKeys => {
                self.dismiss_terminal_completion();
                self.completion_enter = None;
                self.release_all_terminal_keys();
            }
            Message::ModifiersChanged(modifiers) => self.keyboard_modifiers = modifiers,
            Message::PasteTerminal {
                session,
                tab,
                value,
                fallback,
                selection,
            } => return self.terminal_clipboard(session, tab, value, fallback, selection),
            Message::TerminalSend(action) => return self.terminal_send_action(action),
            Message::TerminalContinuation {
                session,
                tab,
                action,
            } => {
                return self.terminal_continuation_action(session, tab, action);
            }
            Message::CancelTerminalPaste(id) => {
                if self.active == Some(id)
                    && let Some(session) = self.sessions.get_mut(&id)
                {
                    session.cancel_terminal_paste();
                    return operation::focus(TERMINAL_FOCUS);
                }
            }
        }
        Task::none()
    }

    fn focus_terminal(&mut self) -> Task<Message> {
        self.dismiss_terminal_completion();
        self.file_path_input = None;
        self.terminal_focused = self.active.is_some();
        operation::focus(TERMINAL_FOCUS)
    }

    fn run_tree_action(&mut self, action: TreeAction) -> Task<Message> {
        let Some(menu) = self.tree_menu.take() else {
            return Task::none();
        };
        if !self.can_manage_tree() {
            self.terminal_focused = self.active.is_some();
            return Task::none();
        }
        let Some(index) = self.tree_index(menu.target) else {
            return Task::none();
        };
        self.filter_menu_open = false;
        match (index, action) {
            (TreeIndex::Group(id), TreeAction::Edit) => {
                self.open_group_editor(Some(id), None);
                operation::focus(GROUP_NAME)
            }
            (TreeIndex::Group(id), TreeAction::NewGroup) => {
                self.open_group_editor(None, Some(id));
                operation::focus(GROUP_NAME)
            }
            (TreeIndex::Group(id), TreeAction::NewConnection) => {
                self.open_editor(None, Some(id));
                operation::focus(CONNECTION_NAME)
            }
            (TreeIndex::Connection(id), TreeAction::Edit) => {
                self.open_editor(Some(id), None);
                operation::focus(CONNECTION_NAME)
            }
            (_, TreeAction::Move) => {
                self.open_move(menu.target);
                operation::focus(TERMINAL_FOCUS)
            }
            (_, TreeAction::Delete) => {
                self.open_delete(menu.target);
                operation::focus(TERMINAL_FOCUS)
            }
            (TreeIndex::Connection(_), TreeAction::NewGroup | TreeAction::NewConnection) => {
                self.terminal_focused = self.active.is_some();
                Task::none()
            }
        }
    }

    fn key_pressed(&mut self, input: &KeyInput) -> Task<Message> {
        if self.completion_enter == Some(input.physical_key) {
            if input.event == KeyEvent::Repeat {
                return Task::none();
            }
            self.completion_enter = None;
        }
        let key = input.key.as_ref();
        let modifiers = input.modifiers;
        let text = input.text.as_deref();
        if let Some(prompt) = self.trust.front() {
            return if key == Key::Named(Named::Escape) {
                Task::done(Message::TrustHost {
                    id: prompt.id,
                    accept: false,
                })
            } else {
                Task::none()
            };
        }
        #[cfg(windows)]
        if let Some(state) = &self.update_dialog {
            return if key == Key::Named(Named::Escape) && modifiers.is_empty() && !state.busy() {
                Task::done(Message::CloseUpdate)
            } else {
                Task::none()
            };
        }
        if self.command_history_dialog.is_some() {
            return if key == Key::Named(Named::Escape) && modifiers.is_empty() {
                Task::done(Message::CommandHistory(CommandHistoryAction::Cancel))
            } else {
                Task::none()
            };
        }
        if self.terminal_send_dialog.is_some() {
            return if key == Key::Named(Named::Escape) && modifiers.is_empty() {
                Task::done(Message::TerminalSend(TerminalSendAction::Cancel))
            } else {
                Task::none()
            };
        }
        if self.tab_menu.is_some() {
            return if key == Key::Named(Named::Escape) && modifiers.is_empty() {
                Task::done(Message::CloseTabMenu)
            } else {
                Task::none()
            };
        }
        if self.terminal_menu.is_some() {
            return if key == Key::Named(Named::Escape) && modifiers.is_empty() {
                Task::done(Message::CloseTerminalMenu)
            } else {
                Task::none()
            };
        }
        if let Some(draft) = &self.directory_draft {
            return match key {
                Key::Named(Named::Escape) if modifiers.is_empty() && !draft.saving() => {
                    Task::done(Message::CloseDirectoryEditor)
                }
                Key::Named(Named::Tab)
                    if (modifiers - keyboard::Modifiers::SHIFT).is_empty() && !draft.saving() =>
                {
                    operation::is_focused(DIRECTORY_NAME).then(|focused| {
                        operation::focus(if focused {
                            DIRECTORY_PERMISSIONS
                        } else {
                            DIRECTORY_NAME
                        })
                    })
                }
                _ => Task::none(),
            };
        }
        if self.file_menu.is_some() || self.file_task.is_some() {
            return if key == Key::Named(Named::Escape) && modifiers.is_empty() {
                if self.file_menu.is_some() {
                    Task::done(Message::CloseFileMenu)
                } else {
                    Task::done(Message::CloseFileTask)
                }
            } else {
                Task::none()
            };
        }
        if let Some(editor) = &self.remote_editor {
            let action = if key == Key::Named(Named::Escape) && modifiers.is_empty() {
                if editor.confirmation.is_some() {
                    Some(RemoteEditorAction::Cancel)
                } else {
                    Some(RemoteEditorAction::Close)
                }
            } else if modifiers == keyboard::Modifiers::CTRL
                && matches!(key, Key::Character(value) if value.eq_ignore_ascii_case("s"))
            {
                Some(RemoteEditorAction::Save)
            } else {
                None
            };
            return action.map_or_else(Task::none, |action| {
                Task::done(Message::RemoteEditor(action))
            });
        }
        if self.tree_menu.is_some() || self.management.is_some() {
            return if key == Key::Named(Named::Escape) {
                Task::done(if self.management.is_some() {
                    Message::CloseManagement
                } else {
                    Message::CloseTreeMenu
                })
            } else {
                Task::none()
            };
        }
        if self.editor.is_some() || self.group_draft.is_some() {
            return match key {
                Key::Named(Named::Escape) if modifiers.is_empty() => {
                    Task::done(Message::CloseEditor)
                }
                Key::Named(Named::Tab) if (modifiers - keyboard::Modifiers::SHIFT).is_empty() => {
                    if let Some(draft) = &self.editor {
                        focus_connection_field(
                            modifiers.shift(),
                            draft.auth == AuthChoice::PrivateKey,
                        )
                    } else {
                        operation::focus(GROUP_NAME)
                    }
                }
                _ => Task::none(),
            };
        }
        if key == Key::Named(Named::Escape)
            && modifiers.is_empty()
            && self.file_path_input.is_some()
        {
            return self.focus_terminal();
        }
        if let Some(id) = self.active {
            let session = self.sessions.get(&id);
            if self.terminal_focused
                && let Some(tab) = session
                    .filter(|session| session.continuation.is_some())
                    .and_then(|session| session.terminal_id())
            {
                if key == Key::Named(Named::Escape) && modifiers.is_empty() {
                    return self.terminal_continuation_action(
                        id,
                        tab,
                        TerminalContinuationAction::Cancel,
                    );
                }
                return operation::focus(TERMINAL_FOCUS);
            }
            let searching = session.is_some_and(|session| session.search.is_some());
            if searching && key == Key::Named(Named::Escape) && modifiers.is_empty() {
                return self
                    .cancel_terminal_search_position(id)
                    .unwrap_or_else(|| self.close_terminal_search(id));
            }
            if modifiers == keyboard::Modifiers::CTRL
                && matches!(key, Key::Character(value) if value.eq_ignore_ascii_case("f"))
            {
                if self.terminal_focused
                    && let Some(task) = self.open_terminal_search(id)
                {
                    return task;
                }
                if searching && !self.terminal_focused {
                    return operation::is_focused(TERMINAL_SEARCH).then(move |focused| {
                        if focused {
                            Task::done(Message::OpenTerminalSearch(id))
                        } else {
                            Task::none()
                        }
                    });
                }
            }
        }
        let Some(id) = self.active.filter(|_| self.terminal_focused) else {
            return if key == Key::Named(Named::Tab) && modifiers.shift() {
                operation::focus_previous()
            } else if key == Key::Named(Named::Tab) {
                operation::focus_next()
            } else {
                Task::none()
            };
        };
        if modifiers.is_empty()
            && let Some(completion) = self
                .terminal_completion
                .as_mut()
                .filter(|menu| !menu.dismissed)
        {
            match key {
                Key::Named(Named::Escape) => {
                    self.dismiss_terminal_completion();
                    return Task::none();
                }
                Key::Named(Named::ArrowDown) => {
                    let index = completion
                        .selected
                        .map_or(0, |index| (index + 1) % completion.suggestions.len());
                    completion.selected = Some(index);
                    return view::reveal_terminal_completion(completion.scroll_id(), index);
                }
                Key::Named(Named::ArrowUp) => {
                    let index = completion
                        .selected
                        .and_then(|index| index.checked_sub(1))
                        .unwrap_or(completion.suggestions.len() - 1);
                    completion.selected = Some(index);
                    return view::reveal_terminal_completion(completion.scroll_id(), index);
                }
                Key::Named(Named::Enter) => {
                    if let Some(index) = completion.selected {
                        if input.event == KeyEvent::Press {
                            let (session, tab) = (completion.session, completion.tab);
                            let suggestion = completion.suggestions[index].clone();
                            self.completion_enter = Some(input.physical_key);
                            self.accept_terminal_suggestion(session, tab, &suggestion);
                        }
                        return Task::none();
                    }
                }
                _ => {}
            }
        }
        let continuation_shortcut =
            key == Key::Named(Named::Enter) && modifiers == keyboard::Modifiers::SHIFT;
        if continuation_shortcut && let Some(task) = self.start_terminal_continuation(id) {
            return task;
        }
        let Some(session) = self.sessions.get_mut(&id) else {
            return Task::none();
        };
        if key == Key::Named(Named::Escape)
            && modifiers.is_empty()
            && session
                .screen
                .as_ref()
                .is_some_and(|screen| screen.clear_selection())
        {
            return Task::none();
        }
        let clipboard_shortcut = modifiers.control() && !modifiers.alt() && !modifiers.logo();
        if clipboard_shortcut
            && matches!(key, Key::Character(value) if value.eq_ignore_ascii_case("c"))
            && let Some(copy) = session.copy_terminal_selection()
        {
            return copy;
        }
        let Some(tab) = session.terminal_id().filter(|_| session.is_connected()) else {
            return Task::none();
        };
        if session
            .screen
            .as_ref()
            .is_some_and(|screen| screen.modes().intersects(ENHANCED_KEYS))
        {
            if clipboard_shortcut
                && matches!(key, Key::Character(value) if value.eq_ignore_ascii_case("v"))
            {
                return session.paste_from_clipboard(id, tab, !modifiers.shift());
            }
            self.send_protocol_key(id, tab, input);
            return Task::none();
        }
        if continuation_shortcut {
            session.input_error = Some("Multiline editing is unavailable at the current prompt.");
            return Task::none();
        }
        if clipboard_shortcut
            && matches!(key, Key::Character(value) if value.eq_ignore_ascii_case("z"))
        {
            let redo = modifiers.shift();
            let handled = session.handle_command_input(if redo {
                terminal::Input::Redo
            } else {
                terminal::Input::Undo
            });
            if handled || redo {
                return Task::none();
            }
        }
        if clipboard_shortcut
            && !modifiers.shift()
            && matches!(key, Key::Character(value) if value.eq_ignore_ascii_case("x"))
            && let Some(cut) = session.cut_terminal_selection()
        {
            return cut;
        }
        if clipboard_shortcut
            && modifiers.shift()
            && matches!(key, Key::Character(value) if value.eq_ignore_ascii_case("a"))
            && session.handle_command_input(terminal::Input::SelectCommand(
                terminal::CommandSelectionTarget::All,
            ))
        {
            return Task::none();
        }
        let selection_input = match (&key, modifiers) {
            (Key::Named(key @ (Named::ArrowLeft | Named::ArrowRight)), modifiers) => {
                let direction = if *key == Named::ArrowLeft {
                    Direction::Left
                } else {
                    Direction::Right
                };
                if modifiers.is_empty() {
                    Some(terminal::Input::CollapseSelection(direction))
                } else if modifiers == keyboard::Modifiers::SHIFT {
                    Some(terminal::Input::SelectCommand(
                        terminal::CommandSelectionTarget::Step(direction),
                    ))
                } else {
                    None
                }
            }
            (Key::Named(key @ (Named::Home | Named::End)), modifiers)
                if modifiers == keyboard::Modifiers::SHIFT =>
            {
                let direction = if *key == Named::Home {
                    Direction::Left
                } else {
                    Direction::Right
                };
                Some(terminal::Input::SelectCommand(
                    terminal::CommandSelectionTarget::Edge(direction),
                ))
            }
            _ => None,
        };
        if let Some(input) = selection_input
            && session.handle_command_input(input)
        {
            return Task::none();
        }
        let Some(screen) = &session.screen else {
            return Task::none();
        };
        if clipboard_shortcut
            && matches!(key, Key::Character(value) if value.eq_ignore_ascii_case("v"))
        {
            return session.paste_from_clipboard(id, tab, !modifiers.shift());
        }
        if modifiers.shift() {
            match key {
                Key::Named(Named::PageUp) => {
                    screen.scroll(Scroll::PageUp);
                    return Task::none();
                }
                Key::Named(Named::PageDown) => {
                    screen.scroll(Scroll::PageDown);
                    return Task::none();
                }
                _ => {}
            }
        }
        let application_cursor = screen.modes().contains(TermMode::APP_CURSOR);
        if let Some(bytes) = terminal_key(key, modifiers, text, application_cursor) {
            session.send_user_input(terminal::Input::Key(bytes));
        }
        Task::none()
    }
}

fn terminal_key(
    key: Key<&str>,
    modifiers: keyboard::Modifiers,
    text: Option<&str>,
    application_cursor: bool,
) -> Option<Vec<u8>> {
    use Named::*;
    if modifiers.logo() {
        return None;
    }
    let mut bytes = match key {
        Key::Named(key) => match key {
            Enter => b"\r".to_vec(),
            Escape => b"\x1b".to_vec(),
            Backspace => b"\x7f".to_vec(),
            Space if modifiers.control() && !modifiers.alt() => vec![0],
            Space => b" ".to_vec(),
            Tab if modifiers.shift() => b"\x1b[Z".to_vec(),
            Tab => b"\t".to_vec(),
            ArrowUp | ArrowDown | ArrowRight | ArrowLeft | Home | End => {
                let direction = match key {
                    ArrowUp => b'A',
                    ArrowDown => b'B',
                    ArrowRight => b'C',
                    ArrowLeft => b'D',
                    Home => b'H',
                    End => b'F',
                    _ => unreachable!(),
                };
                terminal::cursor_key(direction, application_cursor).to_vec()
            }
            Delete => terminal::DELETE_KEY.to_vec(),
            Insert => b"\x1b[2~".to_vec(),
            PageUp => b"\x1b[5~".to_vec(),
            PageDown => b"\x1b[6~".to_vec(),
            F1 => b"\x1bOP".to_vec(),
            F2 => b"\x1bOQ".to_vec(),
            F3 => b"\x1bOR".to_vec(),
            F4 => b"\x1bOS".to_vec(),
            F5 => b"\x1b[15~".to_vec(),
            F6 => b"\x1b[17~".to_vec(),
            F7 => b"\x1b[18~".to_vec(),
            F8 => b"\x1b[19~".to_vec(),
            F9 => b"\x1b[20~".to_vec(),
            F10 => b"\x1b[21~".to_vec(),
            F11 => b"\x1b[23~".to_vec(),
            F12 => b"\x1b[24~".to_vec(),
            _ => return None,
        },
        Key::Character(value) if modifiers.control() && !modifiers.alt() => {
            let [byte] = value.as_bytes() else {
                return None;
            };
            let control = match byte.to_ascii_uppercase() {
                b'@'..=b'_' => byte.to_ascii_uppercase() & 0x1f,
                b' ' => 0,
                b'?' => 0x7f,
                _ => return None,
            };
            vec![control]
        }
        Key::Character(value) => text.unwrap_or(value).as_bytes().to_vec(),
        _ => return None,
    };
    if modifiers.alt() && !modifiers.control() {
        bytes.insert(0, 0x1b);
    }
    (!bytes.is_empty()).then_some(bytes)
}
