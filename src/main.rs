#![cfg_attr(windows, windows_subsystem = "windows")]

mod editor_caret;
#[cfg(windows)]
mod file_dialog;
#[cfg(windows)]
mod file_drop;
mod files;
mod i18n;
mod icons;
mod keys;
#[cfg(windows)]
mod local;
mod model;
mod ssh;
#[cfg(windows)]
mod startup;
mod storage;
mod style;
mod terminal;
#[cfg(windows)]
mod update;
mod view;
mod window_state;

use std::sync::{Arc, atomic::AtomicBool};

use iced::keyboard::{self, Key, key::Named};
use iced::widget::operation;
#[cfg(target_os = "windows")]
use iced::window::settings::platform::CornerPreference;
use iced::{Event, Point, Size, Task, event, window};
use model::{
    AuthChoice, CloseTarget, CommandHistoryAction, ConnectionFilter, Field, FileAction,
    FileMenuAction, GroupChoice, PaneAction, Password, RemoteEditorAction, SearchAction,
    SidebarGroup, SidebarGroupHover, TabAction, TerminalContinuationAction, TerminalMenuAction,
    TerminalSendAction, TerminalZoomAction, TreeAction, TreeIndex, TreeMenu, TreeTarget,
    WindowState, Workspace,
};
use terminal::keyboard::{KeyEvent, KeyInput};
use uuid::Uuid;
use window_state::{WindowAction, read_window_state};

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
const FILE_FORM_VALUE: &str = "file-form-value";
const REMOTE_EDITOR_TEXT: &str = "remote-editor-text";
const REMOTE_EDITOR_SEARCH: &str = "remote-editor-search";
const REMOTE_EDITOR_SEARCH_POSITION: &str = "remote-editor-search-position";
const TAB_NAME: &str = "session-tab-name";
const CONNECTION_TREE: &str = "connection-tree";
const COMMAND_HISTORY_CONNECTION_SEARCH: &str = "command-history-connection-search";
const COMMAND_HISTORY_CONNECTION_TREE: &str = "command-history-connection-tree";
const COMMAND_HISTORY_SEARCH: &str = "command-history-search";
const COMMAND_HISTORY_LIST: &str = "command-history-list";
const INITIAL_WINDOW_SIZE: Size = Size::new(1273.0, 827.0);

fn tab_strip(group: usize) -> String {
    format!("session-tabs-{group}")
}

fn main() -> iced::Result {
    #[cfg(windows)]
    if let Some(exit_code) = local::run_elevated_helper() {
        std::process::exit(exit_code);
    }
    #[cfg(windows)]
    let _ole = file_drop::OleApartment::initialize();
    #[cfg(windows)]
    let elevated = local::is_elevated();
    iced::application(
        || {
            let (events, receiver) = iced::futures::channel::mpsc::unbounded();
            let mut state = Workspace::load(events);
            let fit_window = window_state::restore(&mut state.preferences);
            let task = Task::batch([
                Task::run(receiver, Message::Ssh),
                fit_window,
                state.restore_workspace(),
                iced::system::theme().map(Message::SystemThemeChanged),
            ]);
            #[cfg(windows)]
            let task = Task::batch([
                task,
                file_drop::listen(state.file_drop.clone()),
                state.check_for_updates(false),
            ]);
            #[cfg(all(windows, target_env = "msvc"))]
            let task = Task::batch([task, window::oldest().and_then(icons::set_native_icon)]);
            (state, task)
        },
        Workspace::update,
        view::workspace,
    )
    .title(move |_: &Workspace| {
        #[cfg(windows)]
        if elevated {
            return i18n::tr("RsTerminal (Administrator)").to_owned();
        }
        "RsTerminal".to_owned()
    })
    .theme(|state: &Workspace| state.appearance.theme())
    .scale_factor(|state: &Workspace| state.appearance_settings.scale())
    .font(include_bytes!("assets/JetBrainsMono-Regular.ttf").as_slice())
    .font(include_bytes!("assets/JetBrainsMonoNL-Regular.ttf").as_slice())
    .default_font(style::UI_FONT)
    .subscription(|_| {
        iced::Subscription::batch([
            event::listen_with(event_message),
            iced::system::theme_changes().map(Message::SystemThemeChanged),
        ])
    })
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
    SelectTab(usize),
    RetrySession(usize),
    CloseTab(usize),
    OpenTabMenu(usize),
    CloseTabMenu,
    RunTabAction(TabAction),
    ChangeTabName(String),
    FinishTabRename(bool),
    ReorderTab {
        id: usize,
        target: usize,
    },
    ScrollTabs(usize, f32),
    ConfirmClose(bool),
    Window(WindowAction),
    #[cfg(windows)]
    ChangeWindowState {
        id: window::Id,
        current: WindowState,
        action: WindowAction,
    },
    #[cfg(windows)]
    AwaitWindowFrame(window_state::PendingFrame),
    #[cfg(windows)]
    WindowFrameLayout(Size),
    #[cfg(windows)]
    WindowTransitionFinished(window::Id, Option<window_state::FullscreenOrigin>),
    #[cfg(windows)]
    Tray(window_state::TrayAction),
    ToggleAppearance,
    DismissPreferenceWarning,
    SystemThemeChanged(iced::theme::Mode),
    Settings(model::settings::Action),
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
    ChangeFileFormValue(String),
    SubmitFileForm,
    CloseFileForm,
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
    FocusTerminal(usize),
    Pane(usize, PaneAction),
    PaneBounds(iced::Rectangle),
    ResizePanes(Uuid, f32),
    DragTab(Option<usize>),
    Transfer(model::transfers::TransferAction),
    Tunnel(model::tunnels::Action),
    RestoreFileScroll(Uuid),
    OpenTerminalLink {
        session: usize,
        tab: Uuid,
        target: terminal::LinkTarget,
    },
    ExternalLinkFinished(Uuid, Option<&'static str>),
    OpenTerminalMenu {
        session: usize,
        tab: Option<Uuid>,
        position: Point,
        link: Option<terminal::LinkTarget>,
    },
    CloseTerminalMenu,
    RunTerminalMenuAction(TerminalMenuAction),
    AcceptTerminalSuggestion {
        session: usize,
        tab: Uuid,
        suggestion: terminal::Suggestion,
    },
    OpenTerminalSearch(usize),
    ResumeTerminalSearch(usize),
    TerminalSearch(usize, SearchAction),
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
    TerminalWheel(usize, iced::mouse::ScrollDelta),
    TerminalZoom(usize, TerminalZoomAction),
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
            // On Windows, iced's unmodified key always uses the Num Lock-off mapping.
            // Resolve the keypad before completion, selection and terminal encoding.
            let key = if location == keyboard::Location::Numpad && modified_key != Key::Unidentified
            {
                modified_key.clone()
            } else {
                key
            };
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

impl Workspace {
    fn focus_selected_tab(&mut self) -> Task<Message> {
        let focus = if self.active.is_some() {
            operation::focus(TERMINAL_FOCUS)
        } else {
            self.focus_terminal()
        };
        Task::batch([focus, self.refresh_visible_searches()])
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        if matches!(message, Message::Ssh(ssh::Event::TunnelTick)) {
            self.tunnel_tick();
            return Task::none();
        }
        #[cfg(windows)]
        if self.window_transition.is_some() && matches!(message, Message::RefreshWindowState(_)) {
            // WindowTransitionFinished reads the final native state once.
            return Task::none();
        }
        let refresh_completion = match &message {
            Message::Ssh(ssh::Event::TransferProgress(..) | ssh::Event::TransferRequest(..)) => {
                false
            }
            #[cfg(windows)]
            Message::ChangeWindowState { .. }
            | Message::AwaitWindowFrame(_)
            | Message::WindowFrameLayout(_)
            | Message::WindowTransitionFinished(..) => false,
            Message::Ssh(ssh::Event::Redraw(id)) => {
                self.active
                    .and_then(|pane| self.sessions[&pane].terminal_id())
                    == Some(*id)
            }
            _ => true,
        };
        let previous = self.active;
        let mut task = self.handle_message(message);
        #[cfg(windows)]
        self.show_pending_update();
        if self
            .terminal_zoom_panel
            .is_some_and(|panel| !self.pane_visible(panel.session))
        {
            self.terminal_zoom_panel = None;
        }
        if let Some(id) = self.active.filter(|id| Some(*id) != previous) {
            task = Task::batch([task, self.refresh_pane_search(id)]);
        }
        if refresh_completion {
            self.refresh_terminal_completion();
        }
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
            Message::SelectTab(id) => {
                if self.tab(id).is_none() {
                    return Task::none();
                }
                self.select_tab(id);
                return self.focus_selected_tab();
            }
            Message::RetrySession(id) => return self.retry_session(id),
            Message::CloseTab(id) => return self.request_close(CloseTarget::Tabs(vec![id])),
            Message::OpenTabMenu(id) => {
                if self.open_tab_menu(id) {
                    return operation::focus(TERMINAL_FOCUS);
                }
            }
            Message::CloseTabMenu => {
                self.close_tab_menu();
                return operation::focus(TERMINAL_FOCUS);
            }
            Message::RunTabAction(action) => return self.run_tab_action(action),
            Message::ChangeTabName(name) => {
                if let Some(draft) = &mut self.tab_rename {
                    draft.name = name;
                }
            }
            Message::FinishTabRename(save) => return self.finish_tab_rename(save),
            Message::ReorderTab { id, target } => self.reorder_tab(id, target),
            Message::ScrollTabs(group, y) => {
                return operation::scroll_to(
                    tab_strip(group),
                    operation::AbsoluteOffset {
                        x: None,
                        y: Some(y),
                    },
                );
            }
            Message::ConfirmClose(accept) => return self.confirm_close(accept),
            Message::Window(action) => {
                #[cfg(windows)]
                if let Some(transition) = &mut self.window_transition {
                    // Complete the handoff and release the popup before closing its source.
                    transition.close_requested |= matches!(action, WindowAction::Close);
                    return Task::none();
                }
                if matches!(action, WindowAction::Close) {
                    return self.close_window();
                }
                return window::oldest().and_then(move |id| action.perform(id));
            }
            #[cfg(windows)]
            Message::Tray(action) => return self.tray_action(action),
            #[cfg(windows)]
            Message::ChangeWindowState {
                id,
                current,
                action,
            } => {
                return self.change_window_state(id, current, action);
            }
            #[cfg(windows)]
            Message::AwaitWindowFrame(frame) => {
                if let Some(transition) = &mut self.window_transition {
                    transition.frame = Some(frame);
                }
            }
            #[cfg(windows)]
            Message::WindowFrameLayout(size) => {
                if let Some(frame) = self.pending_window_frame() {
                    let scale = self.appearance_settings.scale();
                    return frame.after_present(Size::new(size.width * scale, size.height * scale));
                }
            }
            #[cfg(windows)]
            Message::WindowTransitionFinished(id, origin) => {
                self.fullscreen_origin = origin;
                let refresh = Task::done(Message::RefreshWindowState(id));
                let transition = self.window_transition.take();
                if transition.is_some_and(|t| t.close_requested) {
                    return Task::batch([refresh, self.close_window()]);
                }
                return refresh;
            }
            Message::ToggleAppearance => self.toggle_appearance(),
            Message::DismissPreferenceWarning => self.preferences.dismissed = true,
            Message::SystemThemeChanged(mode) => self.system_theme_changed(mode),
            Message::Settings(action) => return self.settings_action(action),
            Message::CommandHistory(action) => return self.manage_command_history(action),
            #[cfg(windows)]
            Message::CheckUpdate => return self.check_for_updates(true),
            #[cfg(windows)]
            Message::UpdateChecked(result) => {
                self.checking_updates = false;
                if matches!(self.update_dialog, Some(update::State::Checking)) {
                    self.update_dialog = Some(match result {
                        Ok(Some(installer)) => update::State::Available(installer),
                        Ok(None) => update::State::UpToDate,
                        Err(error) => update::State::Failed(error),
                    });
                } else if self.general_settings.check_updates {
                    self.pending_update = result.ok().flatten();
                }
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
                Ok(()) => {
                    self.update_dialog = None;
                    return self.request_close(CloseTarget::Window);
                }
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
            Message::ChangeFileFormValue(value) => {
                if let Some(task) = self.file_form.as_mut() {
                    task.value = value;
                    task.error = None;
                }
            }
            Message::SubmitFileForm => {
                if self.file_form.is_some() {
                    self.submit_file_form();
                    if self.file_form.is_none() {
                        return self.focus_after_file_dialog();
                    }
                }
            }
            #[cfg(windows)]
            Message::ChooseDownloadDestination => return self.choose_download_destination(None),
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
            Message::CloseFileForm => {
                if self.close_file_form() {
                    return self.focus_after_file_dialog();
                }
            }
            Message::OpenDirectoryEditor => {
                if self.open_directory_editor() {
                    return operation::focus(DIRECTORY_NAME);
                }
            }
            Message::ChangeDirectoryName(name) => {
                if let Some(draft) = &mut self.directory_draft {
                    draft.name = name;
                    draft.error = None;
                }
            }
            Message::ChangeDirectoryPermissions(permissions) => {
                if let Some(draft) = &mut self.directory_draft {
                    draft.permissions = permissions;
                    draft.error = None;
                }
            }
            Message::CreateDirectory => {
                if self.directory_draft.is_some() {
                    self.create_directory();
                    if self.directory_draft.is_none() {
                        return self.focus_after_file_dialog();
                    }
                }
            }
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
                let remote_editor_open = self.remote_editor.is_some();
                let loading_document = self
                    .remote_editor
                    .as_ref()
                    .is_some_and(|editor| editor.loading());
                let refresh_close = matches!(
                    &event,
                    ssh::Event::RemoteFileEdited(..)
                        | ssh::Event::TransferCanceled(..)
                        | ssh::Event::FileOperationFinished(..)
                        | ssh::Event::DirectoryCreated(..)
                        | ssh::Event::Closed(..)
                        | ssh::Event::Tunnel(..)
                        | ssh::Event::TransportClosed(..)
                );
                let refresh_tunnels = matches!(
                    &event,
                    ssh::Event::Tunnel(..)
                        | ssh::Event::TunnelTested(..)
                        | ssh::Event::TransportClosed(..)
                        | ssh::Event::Ready(_)
                );
                let task = self.ssh_event(event);
                if refresh_tunnels {
                    self.sync_tunnel_stats();
                }
                if refresh_close {
                    self.refresh_close_prompt();
                }
                self.check_terminal_send_dialog();
                self.check_terminal_menu();
                let remote_editor_closed = remote_editor_open && self.remote_editor.is_none();
                let document_ready = (loading_document || !remote_editor_open)
                    && self
                        .remote_editor
                        .as_ref()
                        .is_some_and(|editor| editor.document.is_some());
                if (remote_editor_closed || document_ready)
                    && self.trust.is_empty()
                    && !self.file_modal()
                {
                    return Task::batch([self.focus_after_file_dialog(), task]);
                }
                return task;
            }
            Message::TrustHost { id, accept } => {
                if self.trust.front().is_some_and(|prompt| prompt.id == id) {
                    self.trust.pop_front().unwrap().respond(accept);
                }
            }
            Message::FocusTerminal(id) => {
                if self.pane_visible(id) {
                    self.focus_pane(id);
                    return self.focus_terminal();
                }
            }
            Message::Pane(id, action) => return self.pane_action(id, action),
            Message::PaneBounds(bounds) => self.pane_bounds = bounds,
            Message::DragTab(tab) => self.drag_tab = tab,
            Message::ResizePanes(divider, ratio) => {
                self.group_layout.resize(divider, ratio);
            }
            Message::Transfer(action) => return self.transfer_action(action),
            Message::Tunnel(action) => return self.tunnel_action(action),
            Message::RestoreFileScroll(listing) => {
                if let Some(session) = self.active.and_then(|id| self.sessions.get(&id))
                    && session
                        .files
                        .listing
                        .as_ref()
                        .is_some_and(|(id, _)| *id == listing)
                {
                    return view::restore_file_scroll(session.files.first_row);
                }
            }
            Message::OpenTerminalLink {
                session,
                tab,
                target,
            } => {
                return self.open_terminal_link(session, tab, target);
            }
            Message::ExternalLinkFinished(tab, error) => {
                if let Some(error) = error
                    && let Some(session) = self
                        .sessions
                        .values_mut()
                        .find(|session| session.terminal_id() == Some(tab))
                {
                    session.input_error.get_or_insert(error);
                }
            }
            Message::OpenTerminalMenu {
                session,
                tab,
                position,
                link,
            } => {
                self.focus_pane(session);
                if self.open_terminal_menu(session, tab, position, link) {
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
                self.focus_pane(id);
                return self.open_terminal_search(id).unwrap_or_else(Task::none);
            }
            Message::ResumeTerminalSearch(id) => {
                if self.pane_visible(id) && self.sessions[&id].search.is_some() {
                    self.focus_pane(id);
                    self.terminal_focused = false;
                    return operation::focus(TERMINAL_SEARCH);
                }
            }
            Message::TerminalSearch(id, action) => {
                return self.terminal_search_action(id, action);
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
            Message::TerminalWheel(id, delta) => self.terminal_wheel(id, delta),
            Message::TerminalZoom(id, action) => self.terminal_zoom_action(id, action),
            Message::SeekTerminalScroll {
                session,
                tab,
                fraction,
            } => {
                if self.pane_visible(session)
                    && let Some(session) = self.sessions.get(&session)
                    && session.terminal_id() == tab
                    && let Some(screen) = &session.screen
                {
                    screen.seek_scroll(fraction);
                }
            }
            Message::ToggleOutput { session, line } => {
                if !self.appearance_settings.show_fold_buttons || self.settings_dialog.is_some() {
                    return Task::none();
                }
                self.focus_pane(session);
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
                if self.consumed_enter == Some(physical_key) {
                    self.consumed_enter = None;
                }
                self.release_terminal_key(physical_key, modifiers);
            }
            Message::ReleaseTerminalKeys => {
                self.terminal_zoom_panel = None;
                self.dismiss_terminal_completion();
                self.consumed_enter = None;
                self.release_all_terminal_keys();
            }
            Message::ModifiersChanged(modifiers) => self.set_keyboard_modifiers(modifiers),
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
            (TreeIndex::Connection(id), TreeAction::Tunnels) => {
                self.tunnel_action(model::tunnels::Action::Open(Some(id)))
            }
            (_, TreeAction::Move) => {
                self.open_move(menu.target);
                operation::focus(TERMINAL_FOCUS)
            }
            (_, TreeAction::Delete) => {
                self.open_delete(menu.target);
                operation::focus(TERMINAL_FOCUS)
            }
            (TreeIndex::Connection(_), TreeAction::NewGroup | TreeAction::NewConnection)
            | (TreeIndex::Group(_), TreeAction::Tunnels) => {
                self.terminal_focused = self.active.is_some();
                Task::none()
            }
        }
    }
}
