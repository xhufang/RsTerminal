use std::borrow::Cow;
use std::fmt;

use chrono::{DateTime, Local};
use iced::widget::{
    Row, button, column, container, keyed_column, mouse_area, responsive, row, space, stack, text,
    text_input,
};
use iced::{Alignment, Element, Length, Size};
use uuid::Uuid;

use super::resize::{COLUMN_GAP, ResizeEdge, ResizeTarget};
use super::{control, horizontal_rule, pane_scroll, transfers, tree_menu};
use crate::files::{self, Entry, EntryLabels, FileNotice, Kind, Listing, ROOT};
use crate::i18n::{tr, tr_format, tr_write};
use crate::icons::Icon;
use crate::model::transfers::TransferManager;
use crate::model::{
    FileAction, FileColumns, FileCommand, FileMenu, FileMenuAction, FileSelection, Session,
    SessionStatus, Workspace,
};
use crate::style::{Colors, accent, connection_input, interface_text, quiet, selected, surface};
use crate::{FILE_PATH_INPUT, Message};

const FILE_LIST: &str = "active-file-list";

pub(crate) fn restore_file_scroll(first: usize) -> iced::Task<Message> {
    use iced::widget::operation;
    operation::scroll_to(
        FILE_LIST,
        operation::AbsoluteOffset {
            x: None,
            y: Some(first as f32 * ROW_HEIGHT as f32),
        },
    )
}

const HEADER_HEIGHT: u32 = 32;
const FOOTER_HEIGHT: u32 = 30;
const ROW_HEIGHT: u32 = 24;
const TABLE_HEADER_HEIGHT: u32 = 24;
const ROW_PADDING: [u16; 2] = [0, 14];
const COLUMNS: [(&str, Alignment); 6] = [
    ("Name", Alignment::Start),
    ("Modified", Alignment::Start),
    ("Type", Alignment::Start),
    ("Size", Alignment::Start),
    ("Permissions", Alignment::Start),
    ("Owner", Alignment::Start),
];
const MIN_WORKSPACE_HEIGHT: f32 = 112.0;

pub(super) fn context_menu(
    menu: &FileMenu,
    session: Option<&Session>,
    settings: &crate::storage::SftpSettings,
    colors: &'static Colors,
) -> Element<'static, Message> {
    use FileMenuAction::{Copy, Run};
    let refresh = (Icon::Refresh, "Refresh", FileMenuAction::Refresh);
    let upload = (Icon::Upload, "Upload…", Run(FileCommand::Upload));
    let copy_path = (
        Icon::Link,
        "Copy path",
        Copy {
            path: true,
            terminal: false,
        },
    );
    let copy_path_to_terminal = (
        Icon::Terminal,
        "Copy path to terminal",
        Copy {
            path: true,
            terminal: true,
        },
    );
    let background_actions = [
        refresh,
        upload,
        (
            Icon::FolderPlus,
            "New folder…",
            FileMenuAction::NewDirectory,
        ),
        copy_path,
        copy_path_to_terminal,
    ];
    let item_actions = [
        (Icon::File, "Open", FileMenuAction::Open),
        refresh,
        (
            Icon::Trash,
            if settings.confirm_delete {
                "Delete…"
            } else {
                "Delete permanently"
            },
            Run(FileCommand::Delete),
        ),
        (Icon::Edit, "Rename…", Run(FileCommand::Rename)),
        (Icon::Move, "Move to…", Run(FileCommand::Move)),
        (
            Icon::Download,
            if settings.download_folder.is_some() {
                "Download"
            } else {
                "Download…"
            },
            Run(FileCommand::Download),
        ),
        upload,
        (
            Icon::Copy,
            "Copy name",
            Copy {
                path: false,
                terminal: false,
            },
        ),
        (
            Icon::Terminal,
            "Copy name to terminal",
            Copy {
                path: false,
                terminal: true,
            },
        ),
        copy_path,
        copy_path_to_terminal,
    ];
    let background = menu.is_background();
    let actions = if background {
        background_actions.as_slice()
    } else {
        item_actions.as_slice()
    };
    let current = !background || menu.is_current_directory(session);
    tree_menu::context_menu(
        menu.position,
        actions
            .iter()
            .copied()
            .filter(|(_, _, action)| match action {
                FileMenuAction::Open => menu.can_open(),
                Run(FileCommand::Rename) => !menu.is_multiple(),
                Run(FileCommand::Upload) => background || menu.can_upload(),
                _ => true,
            })
            .map(|(icon, label, action)| {
                let enabled = current
                    && match action {
                        FileMenuAction::Refresh => menu.can_refresh(session),
                        Run(FileCommand::Upload) => menu.can_upload(),
                        _ => true,
                    };
                tree_menu::MenuItem {
                    icon,
                    label,
                    action: enabled.then_some(Message::RunFileMenuAction(action)),
                    danger: matches!(action, Run(FileCommand::Delete)),
                }
            })
            .collect(),
        Message::CloseFileMenu,
        218,
        colors,
    )
}

pub(super) fn height_limit(height: f32) -> f32 {
    // Include the top border and both separators around the file list.
    let controls_height = HEADER_HEIGHT + FOOTER_HEIGHT + 3;
    height - controls_height as f32 - MIN_WORKSPACE_HEIGHT
}

pub(super) fn panel(state: &Workspace) -> Element<'_, Message> {
    let colors = state.appearance.colors();
    let session = state.active.and_then(|id| state.sessions.get(&id));
    let reserved = (state.terminal_minimum().height - MIN_WORKSPACE_HEIGHT).max(0.0);
    let height = state.files_height.current(reserved);
    let bar = stack![
        column![horizontal_rule(colors.rule), header(session, state, colors)],
        Element::new(ResizeEdge {
            target: ResizeTarget::Height(height),
            colors,
        })
    ];
    let columns = &state.file_columns;
    let list = container(responsive(move |size| body(session, size, columns, colors)))
        .width(Length::Fill)
        .height(height)
        .clip(true)
        .style(move |_| surface(colors.sidebar));
    let follow = session
        .and_then(Session::ssh_profile)
        .is_some_and(|profile| state.profiles[profile].connection.follow_terminal_directory);
    let content = column![
        bar,
        horizontal_rule(colors.rule),
        list,
        horizontal_rule(colors.rule),
        footer(session, &state.transfers, follow, colors),
    ];
    let panel = container(content)
        .width(Length::Fill)
        .style(move |_| surface(colors.panel));
    #[cfg(windows)]
    let panel = stack![
        panel,
        state
            .file_drop
            .track(state.file_drop_target(), state.appearance_settings.scale())
    ];
    panel.into()
}

fn header(
    session: Option<&Session>,
    state: &Workspace,
    colors: &'static Colors,
) -> Element<'static, Message> {
    let path = session.map_or(ROOT, |session| session.files.current_path());
    let display = if session.is_none() && state.tab_groups.len() > 1 {
        tr("Empty group · Select a terminal to browse files").to_owned()
    } else if session.is_some_and(|s| s.ssh_profile().is_none()) {
        tr("Local terminal · SFTP unavailable").to_owned()
    } else if let Some(id) = state.active
        && state.tab_groups.len() > 1
    {
        format!("{} · {}", state.pane_label(id), files::path_label(path))
    } else {
        files::path_label(path)
    };
    let path_label = container(label(display, colors.ink))
        .center_y(24)
        .padding([0, 5]);
    let can_edit_path = state.editable_file_path().is_some();
    let path_field: Element<'static, Message> =
        if let Some(input) = state.file_path_input.as_ref().filter(|_| can_edit_path) {
            text_input(tr("Remote directory"), input)
                .id(FILE_PATH_INPUT)
                .size(12)
                .padding([3, 5])
                .width(Length::Fill)
                .style(connection_input)
                .on_input(Message::ChangeFilePath)
                .on_submit(Message::SubmitFilePath)
                .into()
        } else {
            button(path_label)
                .width(Length::Fill)
                .padding(0)
                .style(quiet)
                .on_press_maybe(can_edit_path.then_some(Message::EditFilePath))
                .into()
        };
    let can_create = state.can_open_directory_editor();
    let create = control(
        Icon::Plus,
        if can_create {
            colors.tool
        } else {
            colors.offline
        },
        28,
        24,
        can_create.then_some(Message::OpenDirectoryEditor),
        tr("New folder"),
        quiet,
    );
    let mut bar = row![path_field, create];
    if path != ROOT {
        bar = bar
            .push(
                button(interface_text("/"))
                    .padding([2, 6])
                    .style(quiet)
                    .on_press(Message::Files(FileAction::Root)),
            )
            .push(control(
                Icon::Up,
                colors.tool,
                26,
                24,
                Message::Files(FileAction::Parent),
                tr("Parent directory"),
                quiet,
            ));
    }
    let can_refresh = session.is_some_and(Session::can_refresh_files);
    bar.push(control(
        Icon::Refresh,
        if can_refresh {
            colors.tool
        } else {
            colors.offline
        },
        26,
        24,
        can_refresh.then_some(Message::Files(FileAction::Refresh)),
        tr("Refresh file list"),
        quiet,
    ))
    .push(control(
        Icon::Minimize,
        colors.tool,
        32,
        24,
        Message::Files(FileAction::TogglePanel),
        tr("Collapse files"),
        quiet,
    ))
    .spacing(8)
    .padding([0, 10])
    .height(HEADER_HEIGHT)
    .align_y(Alignment::Center)
    .into()
}

fn footer(
    session: Option<&Session>,
    transfers: &TransferManager,
    follow: bool,
    colors: &'static Colors,
) -> Element<'static, Message> {
    let mut bar = row![].spacing(8).padding([0, 10]).height(FOOTER_HEIGHT);
    let can_sync = session
        .filter(|session| session.is_connected())
        .and_then(|session| session.tab.as_ref())
        .is_some_and(|tab| tab.screen.shell_state().directory.is_some());
    let mut has_file_status = false;
    if let Some(session) = session {
        let browser = &session.files;
        let failure = browser.visible_failure();
        let (status, color) = if let Some(failure) = failure {
            (
                format!("{} · {}", failure.message, files::path_label(&failure.path)),
                colors.error,
            )
        } else if let Some((label, error)) = browser.change_errors.front() {
            (format!("{label} · {error}"), colors.error)
        } else if browser.changing() {
            (tr("Updating remote files…").into(), colors.secondary)
        } else if let Some(error) = &browser.follow_error {
            (error.clone(), colors.error)
        } else if let Some(path) = browser.loading_path() {
            (
                tr_format!("Loading {}…", "正在加载 {}…", files::path_label(path)),
                colors.secondary,
            )
        } else if session.is_connected() && follow && !can_sync {
            (
                tr("Waiting for the shell to report its directory").into(),
                colors.secondary,
            )
        } else if let Some(notice) = &browser.notice {
            (notice.to_string(), colors.secondary)
        } else {
            (String::new(), colors.secondary)
        };
        has_file_status = !status.is_empty();
        if has_file_status {
            bar = bar.push(label(status, color));
        }
        if failure.is_some() {
            bar = bar
                .push(
                    button(interface_text(tr("Retry")))
                        .padding([2, 7])
                        .style(accent)
                        .on_press(Message::Files(FileAction::Retry)),
                )
                .push(control(
                    Icon::Close,
                    colors.tool,
                    24,
                    24,
                    Message::Files(FileAction::DismissListingError),
                    tr("Dismiss error"),
                    quiet,
                ));
        } else if !browser.change_errors.is_empty() {
            bar = bar.push(control(
                Icon::Close,
                colors.tool,
                24,
                24,
                Message::Files(FileAction::DismissChangeError),
                tr("Dismiss file operation error"),
                quiet,
            ));
        }
    }
    if transfers.visible() {
        bar = bar.push(if has_file_status {
            transfers::compact_status(transfers, colors)
        } else {
            transfers::status(transfers, colors)
        });
    } else if !has_file_status {
        bar = bar.push(space().width(Length::Fill));
    }
    if session.is_some() {
        bar = bar.push(control(
            Icon::Locate,
            if follow { colors.accent } else { colors.tool },
            32,
            24,
            Message::Files(FileAction::ToggleFollow),
            if follow {
                tr("Stop following terminal directory")
            } else {
                tr("Follow terminal directory")
            },
            if follow { selected } else { quiet },
        ));
    } else {
        bar = bar.push(
            button(
                container(Icon::Locate.draw(colors.offline))
                    .center_x(32)
                    .center_y(24),
            )
            .padding(0)
            .style(quiet),
        );
    }
    bar.push(control(
        Icon::Crosshair,
        if can_sync {
            colors.tool
        } else {
            colors.offline
        },
        32,
        24,
        can_sync.then_some(Message::Files(FileAction::SyncTerminalDirectory)),
        tr("Go to terminal directory"),
        quiet,
    ))
    .align_y(Alignment::Center)
    .into()
}

fn body<'a>(
    session: Option<&'a Session>,
    size: Size,
    columns: &FileColumns,
    colors: &'static Colors,
) -> Element<'a, Message> {
    if session.is_some_and(|session| session.ssh_profile().is_none()) {
        return container(
            interface_text(tr("Select an SSH pane to browse its files")).color(colors.secondary),
        )
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .into();
    }
    let available =
        (size.width - 2.0 * f32::from(ROW_PADDING[1]) - COLUMN_GAP * (COLUMNS.len() - 1) as f32)
            .max(0.0);
    let widths = columns.widths(available);
    column![
        container(table_header(widths, available, colors))
            .width(Length::Fill)
            .height(TABLE_HEADER_HEIGHT)
            .padding(ROW_PADDING)
            .style(move |_| surface(colors.panel)),
        directory_body(
            session,
            size.height - TABLE_HEADER_HEIGHT as f32,
            widths,
            colors
        ),
    ]
    .height(Length::Fill)
    .into()
}

fn table_header(
    widths: [f32; 6],
    available: f32,
    colors: &'static Colors,
) -> Row<'static, Message> {
    let mut headings = row![].align_y(Alignment::Center).height(Length::Fill);
    for (index, (title, alignment)) in COLUMNS.into_iter().enumerate() {
        if index > 0 {
            headings = headings.push(Element::new(ResizeEdge {
                target: ResizeTarget::Column {
                    index: index - 1,
                    width: widths[index - 1],
                    available,
                },
                colors,
            }));
        }
        headings = headings.push(table_cell(
            tr(title),
            widths[index],
            alignment,
            colors.secondary,
        ));
    }
    headings
}

fn directory_body<'a>(
    session: Option<&'a Session>,
    height: f32,
    widths: [f32; 6],
    colors: &'static Colors,
) -> Element<'a, Message> {
    let hint = match session {
        Some(session) if session.is_connected() => {
            if let Some((id, listing)) = &session.files.listing {
                if listing.len() == 0 {
                    return mouse_area(
                        container(
                            text(if listing.has_hidden_entries() {
                                tr("This directory contains only hidden items")
                            } else {
                                tr("This directory is empty")
                            })
                            .size(12)
                            .color(colors.secondary),
                        )
                        .width(Length::Fill)
                        .height(Length::Fill)
                        .padding([10, 14]),
                    )
                    .on_right_press(Message::OpenFileMenu {
                        listing: *id,
                        entry: None,
                    })
                    .into();
                }
                return directory(
                    *id,
                    listing,
                    session.files.first_row,
                    session.files.selection.as_ref(),
                    height,
                    widths,
                    colors,
                );
            }
            ""
        }
        Some(session) if matches!(session.status, SessionStatus::Connecting) => {
            tr("Waiting for the SSH connection…")
        }
        _ => tr("Connect to a server to browse remote files"),
    };
    container(text(hint).size(12).color(colors.secondary))
        .padding([10, 14])
        .into()
}

fn directory<'a>(
    id: Uuid,
    listing: &'a Listing,
    first_row: usize,
    selection: Option<&FileSelection>,
    height: f32,
    widths: [f32; 6],
    colors: &'static Colors,
) -> Element<'a, Message> {
    let count = listing.len();
    let row_height = ROW_HEIGHT as f32;
    let content_height = count as f32 * row_height;
    let max_offset = (content_height - height).max(0.0);
    let first = first_row.min((max_offset / row_height) as usize);
    let end = (first + (height / row_height).ceil() as usize + 1).min(count);
    let mut entries = keyed_column![];
    for index in first..end {
        let entry = &listing[index];
        let select = |dragging| {
            Message::Files(FileAction::Select {
                listing: id,
                entry: index,
                dragging,
            })
        };
        let item = container(file_row(entry, widths, colors))
            .width(Length::Fill)
            .height(ROW_HEIGHT)
            .padding(ROW_PADDING);
        let extend = Message::Files(FileAction::ExtendSelection {
            listing: id,
            entry: index,
        });
        let item = mouse_area(item)
            .on_press(select(true))
            .on_enter(extend.clone());
        let item = if selection
            .and_then(|selection| selection.drag_end)
            .is_some_and(|end| end != index)
        {
            item.on_move(move |_| extend.clone())
        } else {
            item
        };
        let item = if entry.kind.can_open() || entry.kind == Kind::File {
            item.on_double_click(Message::Files(FileAction::Open {
                listing: id,
                entry: index,
            }))
        } else {
            item
        };
        let row = button(item)
            .width(Length::Fill)
            .height(ROW_HEIGHT)
            .padding(0)
            .style(
                if selection.is_some_and(|selection| selection.contains(index)) {
                    selected
                } else {
                    quiet
                },
            )
            .on_press(select(false));
        entries = entries.push(
            index,
            mouse_area(row).on_right_press(Message::OpenFileMenu {
                listing: id,
                entry: Some(index),
            }),
        );
    }
    // Keep the stateless spacers outside the keyed rows. Iced 0.14 can reuse
    // the trailing child's state as the visible range grows.
    let blank_height = height - content_height;
    let mut entries = column![
        space().height(first as f32 * ROW_HEIGHT as f32),
        entries,
        space().height((count - end) as f32 * ROW_HEIGHT as f32),
    ];
    if blank_height > 0.0 {
        entries = entries.push(
            mouse_area(space().width(Length::Fill).height(blank_height))
                .on_press(Message::Files(FileAction::Select {
                    listing: id,
                    entry: count,
                    dragging: true,
                }))
                .on_enter(Message::Files(FileAction::ExtendSelection {
                    listing: id,
                    entry: count,
                }))
                .on_right_press(Message::OpenFileMenu {
                    listing: id,
                    entry: None,
                }),
        );
    }
    let list = pane_scroll(entries)
        .id(FILE_LIST)
        .on_scroll(move |viewport| {
            Message::Files(FileAction::Scroll {
                listing: id,
                first_row: (viewport.absolute_offset().y / ROW_HEIGHT as f32) as usize,
            })
        });
    let list = iced::widget::sensor(list)
        .key(id)
        .on_show(move |_| Message::RestoreFileScroll(id));
    keyed_column![(id, list)].height(Length::Fill).into()
}

fn file_row<'a>(entry: &'a Entry, widths: [f32; 6], colors: &'static Colors) -> Row<'a, Message> {
    let (icon, kind) = match entry.kind {
        Kind::Directory => (Icon::Folder, tr("Directory")),
        Kind::Link => (Icon::Link, tr("Symlink")),
        Kind::File => (Icon::File, tr("File")),
        Kind::BlockDevice => (Icon::File, tr("Block device")),
        Kind::CharacterDevice => (Icon::File, tr("Char device")),
        Kind::Pipe => (Icon::File, tr("FIFO")),
        Kind::Socket => (Icon::File, tr("Socket")),
        Kind::Unknown => (Icon::File, "—"),
    };
    let icon_color = if entry.kind.can_open() {
        colors.accent
    } else {
        colors.tool
    };
    let metadata = &entry.metadata;
    let labels = entry.labels.get_or_init(|| {
        Box::new(EntryLabels {
            name: files::path_label(&entry.name),
            modified: metadata
                .modified
                .and_then(|seconds| DateTime::from_timestamp(i64::from(seconds), 0))
                .map(|time| {
                    time.with_timezone(&Local)
                        .format("%Y-%m-%d %H:%M:%S")
                        .to_string()
                }),
            size: metadata.size.map(size_label),
            permissions: metadata.mode.map(permissions_label),
        })
    });
    let name = row![
        icon.draw(icon_color).width(14).height(14),
        label(labels.name.as_str(), colors.ink),
    ]
    .align_y(Alignment::Center)
    .spacing(8);
    let details = [
        labels.modified.as_deref().unwrap_or("—"),
        kind,
        labels.size.as_deref().unwrap_or("—"),
        labels.permissions.as_deref().unwrap_or("—"),
        metadata.owner.as_deref().unwrap_or("—"),
    ];
    let mut cells = row![container(name).width(widths[0]).clip(true)]
        .spacing(COLUMN_GAP)
        .align_y(Alignment::Center)
        .height(Length::Fill);
    for (index, value) in details.into_iter().enumerate() {
        let index = index + 1;
        cells = cells.push(table_cell(
            value,
            widths[index],
            COLUMNS[index].1,
            colors.secondary,
        ));
    }
    cells
}

fn table_cell(
    value: &str,
    width: f32,
    alignment: Alignment,
    color: iced::Color,
) -> Element<'_, Message> {
    container(
        text(value)
            .size(12)
            .color(color)
            .width(Length::Fill)
            .align_x(alignment)
            .wrapping(text::Wrapping::None),
    )
    .width(width)
    .clip(true)
    .into()
}

impl fmt::Display for FileNotice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (skipped, special) = match self {
            Self::Created => return f.write_str(tr("Folder created")),
            Self::Deleted(1) => return f.write_str(tr("Deleted")),
            Self::Deleted(n) => return tr_write!(f, "Deleted {n} items", "已删除 {n} 项"),
            Self::Moved(n) => return tr_write!(f, "Moved {n} items", "已移动 {n} 项"),
            Self::Changed => return f.write_str(tr("Changes saved")),
            Self::Saved(backup) => {
                f.write_str(tr("Saved to remote"))?;
                if let Some(path) = backup {
                    tr_write!(f, " · Backup saved as {path}", " · 备份已保存为 {path}")?;
                }
                return Ok(());
            }
            Self::TooLarge => {
                return f.write_str(tr("File exceeds 2 MiB. Use Download to save a copy."));
            }
            Self::NonText => {
                return f.write_str(tr(
                    "Not a supported UTF-8 text file. Use Download to save a copy.",
                ));
            }
            Self::Uploaded {
                count,
                destination,
                renamed,
                skipped,
            } => {
                if *count == 0 {
                    f.write_str(tr("No items uploaded"))?;
                } else {
                    let unit = if *count == 1 { "item" } else { "items" };
                    tr_write!(
                        f,
                        "Uploaded {count} {unit} to {destination}",
                        "已上传 {count} 项到 {destination}"
                    )?;
                }
                f.write_str(renamed)?;
                (*skipped, 0)
            }
            Self::Downloaded {
                count,
                destination,
                skipped,
                special,
            } => {
                match count {
                    Some(n) => tr_write!(
                        f,
                        "Downloaded {n} items to {destination}",
                        "已下载 {n} 项到 {destination}"
                    )?,
                    None => tr_write!(f, "Downloaded to {destination}", "已下载到 {destination}")?,
                }
                (*skipped, *special)
            }
        };
        if skipped > 0 {
            tr_write!(
                f,
                " · {skipped} conflicts skipped",
                " · 已跳过 {skipped} 个冲突项"
            )?;
        }
        if special > 0 {
            tr_write!(
                f,
                " · {special} links or special files skipped",
                " · 已跳过 {special} 个链接或特殊文件"
            )?;
        }
        Ok(())
    }
}

pub(super) fn size_label(bytes: u64) -> String {
    let mut size = bytes as f64;
    let mut unit = "B";
    for next in ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"] {
        if size < 1024.0 {
            break;
        }
        size /= 1024.0;
        unit = next;
    }
    if unit == "B" {
        format!("{bytes} B")
    } else {
        format!("{size:.1} {unit}")
    }
}

pub(super) fn permissions_label(mode: u32) -> String {
    let mut permission = String::with_capacity(9);
    for (shift, special, marker) in [(6, 0o4000, 's'), (3, 0o2000, 's'), (0, 0o1000, 't')] {
        let bits = mode >> shift;
        permission.push(if bits & 4 != 0 { 'r' } else { '-' });
        permission.push(if bits & 2 != 0 { 'w' } else { '-' });
        permission.push(match (bits & 1 != 0, mode & special != 0) {
            (true, true) => marker,
            (false, true) => marker.to_ascii_uppercase(),
            (true, false) => 'x',
            (false, false) => '-',
        });
    }
    permission
}

fn label<'a>(value: impl Into<Cow<'a, str>>, color: iced::Color) -> Element<'a, Message> {
    let value: Cow<'a, str> = value.into();
    container(
        text(value)
            .size(12)
            .color(color)
            .wrapping(text::Wrapping::None),
    )
    .width(Length::Fill)
    .clip(true)
    .into()
}
