use iced::keyboard::{Key, Modifiers, key::Named};
use iced::widget::{
    Column, Container, Row, button, checkbox, column, container, opaque, pick_list, row,
    scrollable, space, text, text_editor, text_input,
};
use iced::{Alignment, Color, Element, Length, Theme, border};

use super::{clipped_text, files::permissions_label};
use crate::editor_caret::with_selection_caret;
use crate::files::path_label;
use crate::i18n::{tr, tr_format};
use crate::icons::Icon;
use crate::model::{
    AuthChoice, ConnectionDraft, DeleteDraft, DirectoryDraft, Field, FileCommand, FileForm,
    GroupChoice, GroupDraft, GroupPicker, MoveDraft, Password, TerminalSendAction,
    TerminalSendDialog, TreeTarget, Workspace,
};
use crate::ssh::TrustPrompt;
use crate::style::*;
use crate::{
    CONNECTION_HOST, CONNECTION_KEY_PATH, CONNECTION_NAME, CONNECTION_PASSWORD, CONNECTION_PORT,
    CONNECTION_USER, DIRECTORY_NAME, DIRECTORY_PERMISSIONS, FILE_FORM_VALUE, GROUP_NAME, Message,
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
    let name = text_input(tr("Group name"), &draft.name)
        .font(UI_FONT)
        .id(GROUP_NAME)
        .size(interface_font_size())
        .padding([7, 8])
        .style(connection_input)
        .on_input(Message::ChangeGroupName)
        .on_submit_maybe(save.clone());
    let editing = draft.target.is_some();
    let mut form = column![labeled(tr("Name"), name)].spacing(12);
    if !editing {
        let parent = group_picker(
            state,
            &draft.parent_picker,
            Some(&draft.parent),
            "",
            Message::ChangeGroupParent,
            colors,
        );
        form = form.push(labeled(tr("Parent group"), parent));
    }
    if !draft.name.trim().is_empty() && !can_save {
        form = form.push(
            interface_text(tr(
                "A group with this name already exists under this parent",
            ))
            .color(colors.validation),
        );
    }
    if let Some(error) = &draft.error {
        form = form.push(interface_text(error).color(colors.validation));
    }
    let action = if editing {
        tr("Save changes")
    } else {
        tr("Create group")
    };
    dialog(
        if editing {
            tr("Edit group")
        } else {
            tr("New group")
        },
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
    let create = can_create.then_some(Message::CreateDirectory);
    let name = text_input(tr("Folder name"), &draft.name)
        .font(UI_FONT)
        .id(DIRECTORY_NAME)
        .size(interface_font_size())
        .padding([7, 8])
        .style(connection_input)
        .on_input(Message::ChangeDirectoryName)
        .on_submit_maybe(create.clone());
    let permissions = text_input("0755", &draft.permissions)
        .font(UI_FONT)
        .id(DIRECTORY_PERMISSIONS)
        .size(interface_font_size())
        .padding([7, 8])
        .style(connection_input)
        .on_input(Message::ChangeDirectoryPermissions)
        .on_submit_maybe(create.clone());
    let mode = draft.mode();
    let preview = mode.map_or_else(|| "—".into(), permissions_label);
    let mut content = column![
        interface_text(path_label(&draft.parent)).color(colors.secondary),
        labeled(tr("Name"), name),
        labeled(
            tr("Permissions (octal)"),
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
            Some(tr("Enter a single folder name without a path separator"))
        } else if mode.is_none() {
            Some(tr("Enter 3 or 4 octal digits, for example 0755"))
        } else {
            None
        }
    });
    if let Some(error) = error {
        content = content.push(interface_text(error).color(colors.validation));
    }
    let cancel = Message::CloseDirectoryEditor;
    dialog(
        tr("New folder"),
        content.push(dialog_actions(
            tr("Create folder"),
            create,
            cancel.clone(),
            accent,
        )),
        420,
        cancel,
        colors,
    )
}

pub(super) fn file_form_dialog<'a>(
    task: &'a FileForm,
    can_run: bool,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let multiple = task.target.items.len() > 1;
    let (title, confirm, field) = match task.command {
        FileCommand::Delete if multiple => (tr("Delete items"), tr("Delete"), None),
        FileCommand::Delete => (tr("Delete item"), tr("Delete"), None),
        FileCommand::Rename => (tr("Rename item"), tr("Rename"), Some(tr("New name"))),
        FileCommand::Move if multiple => (
            tr("Move items"),
            tr("Move"),
            Some(tr("Remote destination directory")),
        ),
        FileCommand::Move => (
            tr("Move item"),
            tr("Move"),
            Some(tr("Remote destination directory")),
        ),
        FileCommand::Upload => (tr("Upload items"), tr("Choose files and folders…"), None),
        FileCommand::Download => {
            let title = if multiple {
                tr("Download items")
            } else {
                tr("Download item")
            };
            if task.uses_native_picker() {
                (title, tr("Choose location…"), None)
            } else {
                (
                    title,
                    tr("Download"),
                    Some(tr("Local destination directory")),
                )
            }
        }
    };
    let run = can_run.then_some(Message::SubmitFileForm);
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
    let mut form = column![interface_text(task.target.label()).color(colors.secondary)].spacing(12);
    if let Some(field) = field {
        form = form.push(labeled(
            field,
            text_input(field, &task.value)
                .font(UI_FONT)
                .id(FILE_FORM_VALUE)
                .size(interface_font_size())
                .padding([7, 8])
                .style(connection_input)
                .on_input(Message::ChangeFileFormValue)
                .on_submit_maybe(run.clone()),
        ));
    } else if task.command == FileCommand::Delete {
        let message = if multiple {
            tr("This will permanently delete all selected items and any folder contents.")
        } else if task.target.items[0].kind == crate::files::Kind::Directory {
            tr("This will permanently delete the folder and its contents.")
        } else {
            tr("This will permanently delete the selected item.")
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
    let cancel = task.can_close().then_some(Message::CloseFileForm);
    dialog(
        title,
        form.push(dialog_actions(confirm, run, cancel.clone(), style)),
        460,
        cancel,
        colors,
    )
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
        labeled(tr("Destination"), destination),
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
        tr("Move to"),
        form.push(dialog_actions(
            tr("Move"),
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
            container(interface_text(tr("No matching groups")).color(colors.secondary))
                .padding([5, 8]),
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
        tr("Delete group?")
    } else {
        tr("Delete connection?")
    };
    let mut form = column![interface_text(&draft.name).color(colors.ink)].spacing(12);
    if group {
        form = form.push(interface_text(
            tr("This also deletes all subgroups and every saved connection in this group or its subgroups.")
        ).color(colors.error));
        form = form.push(
            interface_text(tr_format!(
                "Saved connections to delete ({})",
                "将删除的已保存连接（{}）",
                draft.connections
            ))
            .color(colors.secondary),
        );
    } else {
        form = form.push(
            interface_text(tr(
                "This removes the saved connection and closes all its tabs.",
            ))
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
            tr("Delete"),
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
        tr("Testing…")
    } else {
        tr("Test connection")
    }))
    .padding([7, 10])
    .style(quiet)
    .on_press_maybe(enabled.then_some(Message::TestConnection));
    let input = |field, placeholder: &str, value: &str| {
        text_input(placeholder, value)
            .font(UI_FONT)
            .size(interface_font_size())
            .padding([6, 8])
            .style(connection_input)
            .on_input(move |value| Message::ChangeField(field, value))
            .on_submit_maybe(save.clone())
    };
    let group_input = text_input(tr("Choose or enter a group"), draft.group.label())
        .font(UI_FONT)
        .size(interface_font_size())
        .padding([6, 8])
        .style(connection_input)
        .on_input(|value| Message::ChangeConnectionGroup(GroupChoice::Named(value)));
    let arrow = if draft.group_picker_open {
        Icon::Up
    } else {
        Icon::Down
    };
    let browse = button(
        row![interface_text(tr("Browse")), arrow.draw(colors.tool)]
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
        tr("Defaults to IP or hostname")
    } else {
        host
    };

    let mut form = column![
        labeled(
            tr("Name"),
            input(Field::Name, name_placeholder, &draft.name).id(CONNECTION_NAME)
        ),
        labeled(
            tr("Host"),
            input(Field::Host, tr("Hostname or IP address"), &draft.host).id(CONNECTION_HOST)
        ),
        row![
            labeled(
                tr("Username"),
                input(Field::User, tr("Username"), &draft.user).id(CONNECTION_USER)
            ),
            labeled(
                tr("Port"),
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
    .text_size(interface_font_size())
    .font(UI_FONT)
    .menu_style(group_menu);
    form = form.push(labeled(tr("SSH authentication"), method));
    if draft.auth == AuthChoice::PrivateKey {
        form = form.push(labeled(
            tr("Private key file"),
            input(
                Field::KeyPath,
                tr("Path to the private key"),
                &draft.key_path,
            )
            .id(CONNECTION_KEY_PATH),
        ));
    }
    let (secret_label, placeholder) = match draft.auth {
        AuthChoice::PrivateKey => (tr("Passphrase"), tr("Optional")),
        AuthChoice::Password if !draft.has_cached_secret => (tr("Password"), tr("Required")),
        AuthChoice::Password => (
            tr("Password"),
            tr("Enter a password to replace the current one"),
        ),
    };
    let password = text_input(placeholder, &draft.password.0)
        .font(UI_FONT)
        .id(CONNECTION_PASSWORD)
        .secure(true)
        .size(interface_font_size())
        .padding([6, 8])
        .style(connection_input)
        .on_input(|value| Message::ChangePassword(Password(value)))
        .on_submit_maybe(save.clone());
    form = form.push(labeled(secret_label, password));
    #[cfg(windows)]
    {
        form = form.push(
            checkbox(draft.remember)
                .label(tr("Remember credentials"))
                .font(UI_FONT)
                .text_size(interface_font_size())
                .size(14)
                .on_toggle(Message::ChangeRemember),
        );
    }
    form = form.push(labeled(tr("Group"), group));
    if draft.changes_tunnel_account() {
        form = form.push(
            interface_text(tr("Changing the SSH server or username stops this connection's tunnels and turns off their automatic start."))
                .color(colors.validation),
        );
    }
    if draft.port_number().is_none() {
        form =
            form.push(interface_text(tr("Enter a port from 1 to 65535")).color(colors.validation));
    }
    if let Some(result) = &draft.test_result {
        form = form.push(match result {
            Ok(()) => interface_text(tr("SSH test passed. The server opened a shell."))
                .color(colors.online),
            Err(error) => interface_text(error).color(colors.error),
        });
    }
    if let Some(error) = &draft.error {
        form = form.push(interface_text(error).color(colors.validation));
    }
    let title = if is_new {
        tr("New SSH connection")
    } else {
        tr("Edit connection")
    };
    let action = if is_new {
        tr("Save connection")
    } else {
        tr("Save changes")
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
        State::Checking => tr("Checking GitHub for updates…").into(),
        State::Available(installer) => tr_format!(
            "RsTerminal {} is available. Opening setup will close this window and end any active sessions.",
            "发现新版本 RsTerminal {}。启动安装程序将关闭此窗口并结束所有活动会话。",
            installer.version()
        ),
        State::UpToDate => tr("No newer installer is available.").into(),
        State::Installing => tr("Downloading and verifying the installer…").into(),
        State::Failed(error) => tr_format!(
            "The update could not continue. {error}",
            "无法继续更新。{error}"
        ),
    };
    let close = (!state.busy()).then_some(Message::CloseUpdate);
    let mut content = column![
        interface_text(tr_format!(
            "Installed version {CURRENT_VERSION}",
            "当前版本 {CURRENT_VERSION}"
        ))
        .color(colors.secondary),
        interface_text(detail).color(colors.ink),
    ]
    .spacing(12);
    match state {
        State::Available(_) => {
            content = content.push(dialog_actions(
                tr("Download and install"),
                Some(Message::InstallUpdate),
                close.clone(),
                accent,
            ));
        }
        State::UpToDate | State::Failed(_) => {
            content = content.push(
                row![
                    space().width(Length::Fill),
                    button(interface_text(tr("Close")))
                        .padding([7, 10])
                        .style(quiet)
                        .on_press(Message::CloseUpdate),
                ]
                .spacing(8),
            );
        }
        State::Checking | State::Installing => {}
    }
    dialog(tr("RsTerminal update"), content, 440, close, colors)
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
        tr("Verify SSH host"),
        column![
            interface_text(&prompt.address).color(colors.ink),
            interface_text(&prompt.fingerprint).color(colors.ink),
            interface_text(tr(
                "Compare this fingerprint with the one provided by the server administrator."
            ))
            .color(colors.secondary),
            row![
                space().width(Length::Fill),
                button(interface_text(tr("Reject")))
                    .padding([7, 10])
                    .style(quiet)
                    .on_press(reject.clone()),
                button(interface_text(tr("Trust and continue")))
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
            interface_text(tr(
                "This shell may execute lines immediately when pasted as a block.",
            ))
            .color(colors.secondary),
        );
    }
    if let Some(error) = draft.error {
        body = body.push(interface_text(tr(error)).color(colors.error));
    }
    let cancel = Message::TerminalSend(TerminalSendAction::Cancel);
    dialog(
        tr("Send Text"),
        body.push(
            row![
                space().width(Length::Fill),
                button(interface_text(tr("Cancel")))
                    .padding([7, 10])
                    .style(quiet)
                    .on_press(cancel.clone()),
                button(interface_text(tr("Run line by line")))
                    .padding([7, 10])
                    .style(quiet)
                    .on_press_maybe(
                        can_run.then_some(Message::TerminalSend(TerminalSendAction::RunLines))
                    ),
                button(interface_text(tr("Paste as a block")))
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
        button(interface_text(tr("Cancel")))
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

pub(super) fn labeled<'a>(
    label: &'static str,
    control: impl Into<Element<'a, Message>>,
) -> Column<'a, Message> {
    column![interface_text(label).style(|theme| text::Style {
        color: Some(interface_ink(colors(theme).secondary))
    })]
    .push(control)
    .spacing(4)
    .width(Length::Fill)
}
