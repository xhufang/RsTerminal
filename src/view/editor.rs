use iced::keyboard::{Key, Modifiers, key::Named};
use iced::widget::{
    Column, Container, Row, button, checkbox, column, container, opaque, pick_list, progress_bar,
    row, scrollable, space, text, text_editor, text_input,
};
use iced::{Alignment, Color, Element, Length, Theme, alignment, border};

use super::{
    clipped_text,
    files::{permissions_label, size_label},
};
use crate::editor_caret::with_selection_caret;
use crate::files::{TransferTotal, path_label};
use crate::icons::Icon;
use crate::model::{
    AuthChoice, ConnectionDraft, DeleteDraft, DirectoryDraft, Field, FileCommand, FileTask,
    GroupChoice, GroupDraft, GroupPicker, MoveDraft, Password, TerminalSendAction,
    TerminalSendDialog, TreeTarget, Workspace,
};
use crate::ssh::TrustPrompt;
use crate::style::*;
use crate::{
    CONNECTION_HOST, CONNECTION_KEY_PATH, CONNECTION_NAME, CONNECTION_PASSWORD, CONNECTION_PORT,
    CONNECTION_USER, DIRECTORY_NAME, DIRECTORY_PERMISSIONS, FILE_TASK_VALUE, GROUP_NAME, Message,
    TERMINAL_SEND_TEXT,
};

const GROUP_PICKER_ROW_HEIGHT: u32 = 28;
const GROUP_PICKER_MAX_HEIGHT: u32 = GROUP_PICKER_ROW_HEIGHT * 6;

pub(super) fn group_dialog<'a>(
    draft: &'a GroupDraft,
    state: &'a Workspace,
    can_save: bool,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let save = can_save.then_some(Message::SaveGroup);
    let name = text_input("Group name", &draft.name)
        .font(UI_FONT)
        .id(GROUP_NAME)
        .size(TERMINAL_FONT_SIZE)
        .padding([7, 8])
        .style(connection_input)
        .on_input(Message::ChangeGroupName)
        .on_submit_maybe(save.clone());
    let editing = draft.target.is_some();
    let mut form = column![labeled("Name", name)].spacing(12);
    if !editing {
        let parent = group_picker(
            state,
            &draft.parent_picker,
            Some(&draft.parent),
            "",
            Message::ChangeGroupParent,
            colors,
        );
        form = form.push(labeled("Parent group", parent));
    }
    if !draft.name.trim().is_empty() && !can_save {
        form = form.push(
            interface_text("A group with this name already exists under this parent")
                .color(colors.validation),
        );
    }
    if let Some(error) = &draft.error {
        form = form.push(interface_text(error).color(colors.validation));
    }
    let action = if editing {
        "Save changes"
    } else {
        "Create group"
    };
    dialog(
        if editing { "Edit group" } else { "New group" },
        form.push(dialog_actions(action, save, Message::CloseEditor, accent)),
        420,
        Message::CloseEditor,
        colors,
    )
}

pub(super) fn directory_dialog<'a>(
    draft: &'a DirectoryDraft,
    can_create: bool,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let saving = draft.saving();
    let create = can_create.then_some(Message::CreateDirectory);
    let name = text_input("Folder name", &draft.name)
        .font(UI_FONT)
        .id(DIRECTORY_NAME)
        .size(TERMINAL_FONT_SIZE)
        .padding([7, 8])
        .style(connection_input)
        .on_input_maybe((!saving).then_some(Message::ChangeDirectoryName))
        .on_submit_maybe(create.clone());
    let permissions = text_input("0755", &draft.permissions)
        .font(UI_FONT)
        .id(DIRECTORY_PERMISSIONS)
        .size(TERMINAL_FONT_SIZE)
        .padding([7, 8])
        .style(connection_input)
        .on_input_maybe((!saving).then_some(Message::ChangeDirectoryPermissions))
        .on_submit_maybe(create.clone());
    let mode = draft.mode();
    let preview = mode.map_or_else(|| "—".into(), permissions_label);
    let mut content = column![
        interface_text(path_label(&draft.parent)).color(colors.secondary),
        labeled("Name", name),
        labeled(
            "Permissions (octal)",
            row![
                permissions,
                interface_text(preview).color(colors.secondary).width(84)
            ]
            .align_y(Alignment::Center)
            .spacing(10)
        ),
    ]
    .spacing(12);
    let error = draft.error.as_deref().or_else(|| {
        if !draft.name.is_empty() && !draft.valid_name() {
            Some("Enter a single folder name without a path separator")
        } else if mode.is_none() {
            Some("Enter 3 or 4 octal digits, for example 0755")
        } else {
            None
        }
    });
    if let Some(error) = error {
        content = content.push(interface_text(error).color(colors.validation));
    }
    let cancel = (!saving).then_some(Message::CloseDirectoryEditor);
    dialog(
        "New folder",
        content.push(dialog_actions(
            if saving {
                "Creating…"
            } else {
                "Create folder"
            },
            create,
            cancel.clone(),
            accent,
        )),
        420,
        cancel,
        colors,
    )
}

pub(super) fn file_task_dialog<'a>(
    task: &'a FileTask,
    can_run: bool,
    colors: &'static Colors,
) -> Element<'a, Message> {
    if task.show_transfer_progress() {
        return transfer_dialog(task, can_run, colors);
    }
    let multiple = task.target.items.len() > 1;
    let (title, confirm, field) = match task.command {
        FileCommand::Delete if multiple => ("Delete items", "Delete", None),
        FileCommand::Delete => ("Delete item", "Delete", None),
        FileCommand::Rename => ("Rename item", "Rename", Some("New name")),
        FileCommand::Move if multiple => {
            ("Move items", "Move", Some("Remote destination directory"))
        }
        FileCommand::Move => ("Move item", "Move", Some("Remote destination directory")),
        FileCommand::Upload => ("Upload items", "Choose files and folders…", None),
        FileCommand::Download => {
            let title = if multiple {
                "Download items"
            } else {
                "Download item"
            };
            if task.uses_native_picker() {
                (title, "Choose location…", None)
            } else {
                (title, "Download", Some("Local destination directory"))
            }
        }
    };
    let run = can_run.then_some(Message::RunFileTask);
    #[cfg(windows)]
    let run = if task.uses_native_picker() {
        can_run.then_some(if task.command == FileCommand::Upload {
            Message::ChooseUploadSources
        } else {
            Message::ChooseDownloadDestination
        })
    } else {
        run
    };
    let running = task.running();
    let mut form = column![interface_text(task.target.label()).color(colors.secondary)].spacing(12);
    if let Some(field) = field {
        form = form.push(labeled(
            field,
            text_input(field, &task.value)
                .font(UI_FONT)
                .id(FILE_TASK_VALUE)
                .size(TERMINAL_FONT_SIZE)
                .padding([7, 8])
                .style(connection_input)
                .on_input_maybe((!running).then_some(Message::ChangeFileTaskValue))
                .on_submit_maybe(run.clone()),
        ));
    } else if task.command == FileCommand::Delete {
        let message = if multiple {
            "This will permanently delete all selected items and any folder contents."
        } else if task.target.items[0].kind == crate::files::Kind::Directory {
            "This will permanently delete the folder and its contents."
        } else {
            "This will permanently delete the selected item."
        };
        form = form.push(interface_text(message).color(colors.secondary));
    }
    if let Some(error) = task.error.as_deref().or_else(|| task.validation()) {
        form = form.push(interface_text(error).color(colors.validation));
    }
    let style = if task.command == FileCommand::Delete {
        danger
    } else {
        accent
    };
    let cancel = task.can_close().then_some(Message::CloseFileTask);
    dialog(
        title,
        form.push(dialog_actions(
            if running { "Working…" } else { confirm },
            run,
            cancel.clone(),
            style,
        )),
        460,
        cancel,
        colors,
    )
}

fn transfer_dialog<'a>(
    task: &'a FileTask,
    can_run: bool,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let completed = task.transfer_complete.as_deref();
    let (title, transferred) = match (task.command, completed.is_some()) {
        (FileCommand::Upload, _) => ("Upload items", "Uploaded"),
        (_, true) => ("Download complete", "Downloaded"),
        (_, false) => ("Download item", "Downloaded"),
    };
    let progress = task.transfer_progress;
    let (total_label, percent) = match progress.total {
        TransferTotal::Known(total) if progress.bytes <= total => {
            let percent = if completed.is_some() {
                100.0
            } else if total == 0 {
                0.0
            } else {
                (100.0 * progress.bytes as f64 / total as f64) as f32
            };
            (transfer_size_label(total), Some(percent))
        }
        TransferTotal::Known(_) => ("Recalculating…".into(), None),
        TransferTotal::Calculating => ("Calculating…".into(), None),
        TransferTotal::Scanning(files) => {
            let unit = if files == 1 { "file" } else { "files" };
            (format!("Scanning… · {files} {unit}"), None)
        }
        TransferTotal::Unavailable => ("Unavailable".into(), None),
    };
    let percentage_label = percent.map_or_else(|| "—".into(), |value| format!("{}%", value as u32));
    let mut form = column![
        interface_text(format!("{} · {}", task.host, task.target.label())).color(colors.secondary),
        column![
            transfer_progress_row("Total size", total_label, colors),
            transfer_progress_row(transferred, transfer_size_label(progress.bytes), colors),
            row![
                progress_bar(0.0..=100.0, percent.unwrap_or(0.0))
                    .length(Length::Fill)
                    .girth(7)
                    .style(move |_| progress_bar::Style {
                        background: colors.rule.into(),
                        bar: colors.accent.into(),
                        border: border::rounded(3),
                    }),
                interface_text(percentage_label)
                    .width(36)
                    .align_x(alignment::Horizontal::Right)
                    .color(colors.secondary),
            ]
            .align_y(Alignment::Center)
            .spacing(8),
        ]
        .spacing(6),
    ]
    .spacing(12);
    if let Some(error) = task.error.as_deref() {
        form = form.push(interface_text(error).color(colors.validation));
    }
    let cancelling = task.cancelling();
    let cancel = (!cancelling).then_some(Message::CloseFileTask);
    let actions = if let Some(notice) = completed {
        form = form.push(interface_text(notice).color(colors.secondary));
        row![
            space().width(Length::Fill),
            button(interface_text("OK"))
                .padding([7, 10])
                .style(accent)
                .on_press(Message::CloseFileTask),
        ]
    } else if task.running() {
        row![
            space().width(Length::Fill),
            button(interface_text(if cancelling {
                "Canceling…"
            } else {
                "Cancel"
            }))
            .padding([7, 10])
            .style(quiet)
            .on_press_maybe(cancel.clone()),
            button(interface_text("Run in background"))
                .padding([7, 10])
                .style(accent)
                .on_press(Message::MinimizeTransfer(true)),
        ]
        .spacing(8)
    } else {
        #[cfg(windows)]
        let retry = can_run.then_some(Message::ChooseUploadSources);
        #[cfg(not(windows))]
        let retry = can_run.then_some(Message::RunFileTask);
        dialog_actions("Choose files again…", retry, cancel.clone(), accent)
    };
    dialog(title, form.push(actions), 460, cancel, colors)
}

pub(super) fn transfer_status(
    task: &FileTask,
    colors: &'static Colors,
) -> Element<'static, Message> {
    let status = if let Some(error) = &task.error {
        error.to_owned()
    } else if task.transfer_complete.is_some() {
        "Complete".to_owned()
    } else if task.cancelling() {
        "Canceling…".to_owned()
    } else {
        let progress = task.transfer_progress;
        match progress.total {
            TransferTotal::Known(n) if n > 0 => {
                format!("{:.0}%", 100.0 * progress.bytes as f64 / n as f64)
            }
            _ => transfer_size_label(progress.bytes),
        }
    };
    let title = format!("{} · {} · {}", task.host, task.target.label(), status);
    let color = if task.error.is_some() {
        colors.error
    } else {
        colors.ink
    };
    let icon = if task.command == FileCommand::Upload {
        Icon::Upload
    } else {
        Icon::Download
    };
    button(
        row![
            icon.draw(color),
            super::clipped_text(interface_text(title).color(color)),
            interface_text("Details").color(colors.accent),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .height(28)
    .padding([4, 12])
    .style(quiet)
    .on_press(Message::MinimizeTransfer(false))
    .into()
}

fn transfer_progress_row(
    label: &'static str,
    value: String,
    colors: &'static Colors,
) -> Row<'static, Message> {
    row![
        interface_text(label)
            .color(colors.secondary)
            .width(Length::Fill),
        interface_text(value).color(colors.ink),
    ]
    .spacing(8)
}

fn transfer_size_label(bytes: u64) -> String {
    let size = size_label(bytes);
    if bytes < 1024 {
        size
    } else {
        format!("{size} ({bytes} B)")
    }
}

pub(super) fn move_dialog<'a>(
    draft: &'a MoveDraft,
    state: &'a Workspace,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let destination = group_picker(
        state,
        &draft.picker,
        draft.destination.as_ref(),
        "",
        Message::ChangeMoveDestination,
        colors,
    );
    let mut form = column![
        interface_text(&draft.name).color(colors.ink),
        labeled("Destination", destination),
    ]
    .spacing(12);
    if let Some(error) = &draft.error {
        form = form.push(interface_text(error).color(colors.error));
    }
    let save = draft
        .destination
        .is_some()
        .then_some(Message::ApplyManagement);
    dialog(
        "Move to",
        form.push(dialog_actions(
            "Move",
            save,
            Message::CloseManagement,
            accent,
        )),
        440,
        Message::CloseManagement,
        colors,
    )
}

fn group_picker<'a>(
    state: &'a Workspace,
    picker: &'a GroupPicker,
    selection: Option<&GroupChoice>,
    query: &str,
    choose: fn(GroupChoice) -> Message,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let tree = state.group_tree();
    let query = query.trim().to_lowercase();
    let filtering = !query.is_empty();
    let mut choices = vec![None; state.groups.len()];
    let mut visible = vec![false; state.groups.len()];
    let mut root_choice = None;
    for choice in &picker.choices {
        if let Some(id) = choice.id() {
            choices[id] = Some(choice);
            visible[id] = !filtering || choice.label().to_lowercase().contains(query.as_str());
        } else if matches!(choice, GroupChoice::TopLevel) {
            root_choice = Some(choice);
        }
    }
    // A visible group can have an ancestor that is not an available destination.
    for id in tree.parent_order().into_iter().rev() {
        if visible[id]
            && let Some(parent) = state.groups[id].parent
        {
            visible[parent] = true;
        }
    }

    let mut rows = Column::new().width(Length::Fill);
    let mut row_count = 0u32;
    if let Some(choice) = root_choice {
        rows = rows.push(row![
            space().width(24),
            group_picker_row(
                choice.label(),
                Some(choose(choice.clone())),
                selection == Some(choice),
                colors
            ),
        ]);
        row_count += 1;
    }
    let mut pending: Vec<_> = tree.roots.iter().rev().map(|&id| (id, 0u32)).collect();
    while let Some((id, depth)) = pending.pop() {
        if !visible[id] {
            continue;
        }
        let children = &tree.children[id];
        let expanded = !picker.collapsed.contains(&id);
        let disclosure: Element<'a, Message> = if children.iter().any(|&child| visible[child]) {
            let icon = if expanded { Icon::Down } else { Icon::Right };
            button(
                container(icon.draw(colors.tool))
                    .center_x(24)
                    .center_y(GROUP_PICKER_ROW_HEIGHT),
            )
            .padding(0)
            .style(quiet)
            .on_press(Message::ToggleGroupPickerBranch(id))
            .into()
        } else {
            space().width(24).into()
        };
        let choice = choices[id];
        rows = rows.push(row![
            space().width(depth.min(9) * 16),
            disclosure,
            group_picker_row(
                &state.groups[id].name,
                choice.cloned().map(choose),
                choice.is_some_and(|choice| selection == Some(choice)),
                colors,
            ),
        ]);
        row_count += 1;
        if expanded {
            pending.extend(children.iter().rev().map(|&child| (child, depth + 1)));
        }
    }
    if row_count == 0 {
        rows = rows.push(
            container(interface_text("No matching groups").color(colors.secondary)).padding([5, 8]),
        );
        row_count = 1;
    }
    let height = row_count
        .saturating_mul(GROUP_PICKER_ROW_HEIGHT)
        .min(GROUP_PICKER_MAX_HEIGHT);
    container(
        scrollable(rows)
            .width(Length::Fill)
            .height(height)
            .style(scroll_thumb),
    )
    .width(Length::Fill)
    .padding(4)
    .style(move |_| container::Style {
        border: border::rounded(6).width(1).color(colors.rule),
        ..surface(colors.window)
    })
    .into()
}

fn group_picker_row<'a>(
    label: &'a str,
    action: Option<Message>,
    active: bool,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let color = if active {
        colors.accent
    } else if action.is_some() {
        colors.ink
    } else {
        colors.secondary
    };
    button(
        row![
            Icon::Folder.draw(color).width(14).height(14),
            clipped_text(interface_text(label).color(color)),
        ]
        .height(GROUP_PICKER_ROW_HEIGHT)
        .spacing(8)
        .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .padding([0, 6])
    .style(if active { selected } else { quiet })
    .on_press_maybe(action)
    .into()
}

pub(super) fn delete_dialog<'a>(
    draft: &'a DeleteDraft,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let group = matches!(draft.target, TreeTarget::Group(_));
    let title = if group {
        "Delete group?"
    } else {
        "Delete connection?"
    };
    let mut form = column![interface_text(&draft.name).color(colors.ink)].spacing(12);
    if group {
        form = form.push(interface_text(
            "This also deletes all subgroups and every saved connection in this group or its subgroups."
        ).color(colors.error));
        form = form.push(
            interface_text(format!(
                "Saved connections to delete ({})",
                draft.connections
            ))
            .color(colors.secondary),
        );
    } else {
        form = form.push(
            interface_text("This removes the saved connection and closes all its tabs.")
                .color(colors.secondary),
        );
    }
    for warning in &draft.warnings {
        form = form.push(interface_text(warning).color(colors.error));
    }
    if let Some(error) = &draft.error {
        form = form.push(interface_text(error).color(colors.error));
    }
    dialog(
        title,
        form.push(dialog_actions(
            "Delete",
            Some(Message::ApplyManagement),
            Message::CloseManagement,
            danger,
        )),
        440,
        Message::CloseManagement,
        colors,
    )
}

pub(super) fn connection_editor<'a>(
    draft: &'a ConnectionDraft,
    state: &'a Workspace,
    testing: bool,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let is_new = draft.target.is_none();
    let enabled = draft.can_submit() && !testing;
    let save = enabled.then_some(Message::SaveConnection);
    let test = button(interface_text(if testing {
        "Testing…"
    } else {
        "Test connection"
    }))
    .padding([7, 10])
    .style(quiet)
    .on_press_maybe(enabled.then_some(Message::TestConnection));
    let input = |field, placeholder: &str, value: &str| {
        text_input(placeholder, value)
            .font(UI_FONT)
            .size(TERMINAL_FONT_SIZE)
            .padding([6, 8])
            .style(connection_input)
            .on_input(move |value| Message::ChangeField(field, value))
            .on_submit_maybe(save.clone())
    };
    let group_input = text_input("Choose or enter a group", draft.group.label())
        .font(UI_FONT)
        .size(TERMINAL_FONT_SIZE)
        .padding([6, 8])
        .style(connection_input)
        .on_input(|value| Message::ChangeConnectionGroup(GroupChoice::Named(value)));
    let arrow = if draft.group_picker_open {
        Icon::Up
    } else {
        Icon::Down
    };
    let browse = button(
        row![interface_text("Browse"), arrow.draw(colors.tool)]
            .spacing(6)
            .align_y(Alignment::Center),
    )
    .padding([6, 8])
    .style(quiet)
    .on_press(Message::ToggleConnectionGroupPicker);
    let group_input_row = row![group_input, browse]
        .spacing(6)
        .align_y(Alignment::Center);
    let mut group = column![group_input_row].spacing(6).width(Length::Fill);
    if draft.group_picker_open {
        let query = match &draft.group {
            GroupChoice::Named(name) => name.as_str(),
            _ => "",
        };
        group = group.push(group_picker(
            state,
            &draft.group_picker,
            Some(&draft.group),
            query,
            Message::ChangeConnectionGroup,
            colors,
        ));
    }
    let host = draft.host.trim();
    let name_placeholder = if host.is_empty() {
        "Defaults to IP or hostname"
    } else {
        host
    };

    let mut form = column![
        labeled(
            "Name",
            input(Field::Name, name_placeholder, &draft.name).id(CONNECTION_NAME)
        ),
        labeled(
            "Host",
            input(Field::Host, "Hostname or IP address", &draft.host).id(CONNECTION_HOST)
        ),
        row![
            labeled(
                "Username",
                input(Field::User, "Username", &draft.user).id(CONNECTION_USER)
            ),
            labeled(
                "Port",
                input(Field::Port, "22", &draft.port).id(CONNECTION_PORT)
            )
            .width(60),
        ]
        .spacing(8),
    ]
    .spacing(12)
    .width(Length::Fill);
    let method = pick_list(
        [AuthChoice::Password, AuthChoice::PrivateKey],
        Some(draft.auth),
        Message::ChangeAuth,
    )
    .width(Length::Fill)
    .padding([6, 8])
    .text_size(TERMINAL_FONT_SIZE)
    .font(UI_FONT)
    .menu_style(group_menu);
    form = form.push(labeled("SSH authentication", method));
    if draft.auth == AuthChoice::PrivateKey {
        form = form.push(labeled(
            "Private key file",
            input(Field::KeyPath, "Path to the private key", &draft.key_path)
                .id(CONNECTION_KEY_PATH),
        ));
    }
    let (secret_label, placeholder) = match draft.auth {
        AuthChoice::PrivateKey => ("Passphrase", "Optional"),
        AuthChoice::Password if is_new => ("Password", "Required"),
        AuthChoice::Password => ("Password", "Enter a password to replace the current one"),
    };
    let password = text_input(placeholder, &draft.password.0)
        .font(UI_FONT)
        .id(CONNECTION_PASSWORD)
        .secure(true)
        .size(TERMINAL_FONT_SIZE)
        .padding([6, 8])
        .style(connection_input)
        .on_input(|value| Message::ChangePassword(Password(value)))
        .on_submit_maybe(save.clone());
    form = form.push(labeled(secret_label, password));
    #[cfg(windows)]
    {
        form = form.push(
            checkbox(draft.remember)
                .label("Remember credentials")
                .font(UI_FONT)
                .text_size(TERMINAL_FONT_SIZE)
                .size(14)
                .on_toggle(Message::ChangeRemember),
        );
    }
    form = form.push(labeled("Group", group));
    if draft.port_number().is_none() {
        form = form.push(interface_text("Enter a port from 1 to 65535").color(colors.validation));
    }
    if let Some(result) = &draft.test_result {
        form = form.push(match result {
            Ok(()) => {
                interface_text("SSH test passed. The server opened a shell.").color(colors.online)
            }
            Err(error) => interface_text(error).color(colors.error),
        });
    }
    if let Some(error) = &draft.error {
        form = form.push(interface_text(error).color(colors.validation));
    }
    let title = if is_new {
        "New SSH connection"
    } else {
        "Edit connection"
    };
    let action = if is_new {
        "Save connection"
    } else {
        "Save changes"
    };
    dialog(
        title,
        column![
            form,
            row![
                test,
                dialog_actions(action, save, Message::CloseEditor, accent)
            ]
            .spacing(6),
        ]
        .spacing(14),
        460,
        Message::CloseEditor,
        colors,
    )
}

#[cfg(windows)]
pub(super) fn update_dialog<'a>(
    state: &'a crate::update::State,
    colors: &'static Colors,
) -> Element<'a, Message> {
    use crate::update::{CURRENT_VERSION, State};

    let detail = match state {
        State::Checking => "Checking GitHub for updates…".into(),
        State::Available(installer) => format!(
            "RsTerminal {} is available. Opening setup will close this window and end any active sessions.",
            installer.version()
        ),
        State::UpToDate => "No newer installer is available.".into(),
        State::Installing => "Downloading and verifying the installer…".into(),
        State::Failed(error) => format!("The update could not continue. {error}"),
    };
    let close = (!state.busy()).then_some(Message::CloseUpdate);
    let mut content = column![
        interface_text(format!("Installed version {CURRENT_VERSION}")).color(colors.secondary),
        interface_text(detail).color(colors.ink),
    ]
    .spacing(12);
    match state {
        State::Available(_) => {
            content = content.push(dialog_actions(
                "Download and install",
                Some(Message::InstallUpdate),
                close.clone(),
                accent,
            ));
        }
        State::UpToDate | State::Failed(_) => {
            content = content.push(
                row![
                    space().width(Length::Fill),
                    button(interface_text("Close"))
                        .padding([7, 10])
                        .style(quiet)
                        .on_press(Message::CloseUpdate),
                ]
                .spacing(8),
            );
        }
        State::Checking | State::Installing => {}
    }
    dialog("RsTerminal update", content, 440, close, colors)
}

pub(super) fn host_verification<'a>(
    prompt: &'a TrustPrompt,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let decision = |accept| Message::TrustHost {
        id: prompt.id,
        accept,
    };
    let reject = decision(false);
    dialog(
        "Verify SSH host",
        column![
            interface_text(&prompt.address).color(colors.ink),
            interface_text(&prompt.fingerprint).color(colors.ink),
            interface_text(
                "Compare this fingerprint with the one provided by the server administrator."
            )
            .color(colors.secondary),
            row![
                space().width(Length::Fill),
                button(interface_text("Reject"))
                    .padding([7, 10])
                    .style(quiet)
                    .on_press(reject.clone()),
                button(interface_text("Trust and continue"))
                    .padding([7, 10])
                    .style(accent)
                    .on_press(decision(true)),
            ]
            .spacing(8),
        ]
        .spacing(12),
        460,
        reject,
        colors,
    )
}

pub(super) fn terminal_send_dialog<'a>(
    draft: &'a TerminalSendDialog,
    bracketed_paste: bool,
    colors: &'static Colors,
) -> Element<'a, Message> {
    use text_editor::{Binding, Status};

    let text = draft.content.text();
    let can_send = !text.is_empty();
    let can_run = text.lines().any(|line| !line.trim().is_empty());
    let editor = text_editor(&draft.content)
        .id(TERMINAL_SEND_TEXT)
        .height(Length::Fixed(200.0))
        .font(TERMINAL_FONT)
        .size(TERMINAL_FONT_SIZE)
        .padding(8)
        .style(move |_, _| text_editor::Style {
            background: colors.terminal.into(),
            border: border::rounded(5).width(1).color(colors.rule),
            placeholder: colors.secondary,
            value: colors.terminal_foreground,
            selection: colors.selected,
        })
        .on_action(|action| Message::TerminalSend(TerminalSendAction::Edit(action)))
        .key_binding(move |key| {
            if matches!(key.status, Status::Focused { .. })
                && key.key.as_ref() == Key::Named(Named::Enter)
                && key.modifiers == Modifiers::ALT
            {
                return can_send.then_some(Binding::Custom(Message::TerminalSend(
                    TerminalSendAction::Block,
                )));
            }
            Binding::from_key_press(key)
        });
    let mut body = column![with_selection_caret(
        editor,
        true,
        colors.terminal_foreground
    )]
    .spacing(12);
    if !bracketed_paste && text.contains(['\r', '\n']) {
        body = body.push(
            interface_text("This shell may execute lines immediately when pasted as a block.")
                .color(colors.secondary),
        );
    }
    if let Some(error) = draft.error {
        body = body.push(interface_text(error).color(colors.error));
    }
    let cancel = Message::TerminalSend(TerminalSendAction::Cancel);
    dialog(
        "Send Text",
        body.push(
            row![
                space().width(Length::Fill),
                button(interface_text("Cancel"))
                    .padding([7, 10])
                    .style(quiet)
                    .on_press(cancel.clone()),
                button(interface_text("Run line by line"))
                    .padding([7, 10])
                    .style(quiet)
                    .on_press_maybe(
                        can_run.then_some(Message::TerminalSend(TerminalSendAction::RunLines))
                    ),
                button(interface_text("Paste as a block"))
                    .padding([7, 10])
                    .style(accent)
                    .on_press_maybe(
                        can_send.then_some(Message::TerminalSend(TerminalSendAction::Block))
                    ),
            ]
            .spacing(8),
        ),
        540,
        cancel,
        colors,
    )
}

pub(super) fn dialog<'a>(
    title: &'static str,
    content: Column<'a, Message>,
    width: u32,
    cancel: impl Into<Option<Message>>,
    palette: &'static Colors,
) -> Element<'a, Message> {
    dialog_panel(
        title,
        scrollable(content)
            .height(Length::Shrink)
            .style(scroll_thumb),
        width,
        cancel,
        palette,
    )
}

pub(super) fn dialog_panel<'a>(
    title: &'static str,
    content: impl Into<Element<'a, Message>>,
    width: u32,
    cancel: impl Into<Option<Message>>,
    palette: &'static Colors,
) -> Element<'a, Message> {
    let panel = dialog_card(title, content, cancel.into(), palette).width(width);
    opaque(
        container(panel)
            .padding(12)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .style(|theme| {
                let opacity = if matches!(theme, Theme::Dark) {
                    0.52
                } else {
                    0.28
                };
                surface(Color::BLACK.scale_alpha(opacity))
            }),
    )
}

pub(super) fn dialog_card<'a>(
    title: &'static str,
    content: impl Into<Element<'a, Message>>,
    cancel: Option<Message>,
    palette: &'static Colors,
) -> Container<'a, Message> {
    let close_color = palette
        .secondary
        .scale_alpha(if cancel.is_some() { 1.0 } else { 0.45 });
    let header = row![
        interface_text(title).color(palette.ink).width(Length::Fill),
        button(Icon::Close.draw(close_color))
            .padding(6)
            .style(quiet)
            .on_press_maybe(cancel),
    ]
    .align_y(Alignment::Center);
    container(column![header].push(content).spacing(12))
        .padding(20)
        .style(|theme| container::Style {
            border: border::rounded(10).width(1).color(colors(theme).rule),
            ..surface(colors(theme).panel)
        })
}

pub(super) fn dialog_actions<'a>(
    label: &'static str,
    primary: Option<Message>,
    cancel: impl Into<Option<Message>>,
    primary_style: fn(&Theme, button::Status) -> button::Style,
) -> Row<'a, Message> {
    row![
        space().width(Length::Fill),
        button(interface_text("Cancel"))
            .padding([7, 10])
            .style(quiet)
            .on_press_maybe(cancel.into()),
        button(interface_text(label))
            .padding([7, 10])
            .style(primary_style)
            .on_press_maybe(primary),
    ]
    .spacing(8)
}

fn labeled<'a>(
    label: &'static str,
    control: impl Into<Element<'a, Message>>,
) -> Column<'a, Message> {
    column![interface_text(label).style(|theme| text::Style {
        color: Some(colors(theme).secondary)
    })]
    .push(control)
    .spacing(4)
    .width(Length::Fill)
}
