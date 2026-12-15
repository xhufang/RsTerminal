use std::time::Duration;

use iced::widget::{
    button, column, container, mouse_area, row, scrollable, space, stack, text_input, tooltip,
};
use iced::{Alignment, Element, Length, Padding, border};

use super::{clipped_text, control, editor, horizontal_rule, vertical_rule};
use crate::icons::Icon;
use crate::model::{
    ClosePrompt, CloseTarget, PaneAction, SessionStatus, TabGroup, TabRename, Workspace,
};
use crate::style::*;
use crate::{Message, TAB_NAME, tab_strip};

mod drag;

pub(super) fn close_dialog<'a>(
    prompt: &'a ClosePrompt,
    state: &Workspace,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let (title, accept) = match &prompt.target {
        CloseTarget::Window => ("Exit RsTerminal?", "Exit"),
        CloseTarget::Tabs(ids) if ids.len() == 1 => ("Close tab?", "Close tab"),
        CloseTarget::Tabs(_) => ("Close selected tabs?", "Close tabs"),
    };
    let saving = state
        .remote_editor
        .as_ref()
        .is_some_and(|editor| editor.saving());
    let detail = if saving {
        "Wait for the remote save to finish before closing."
    } else if prompt.warnings.is_empty() {
        "The operation has finished. Continue closing?"
    } else {
        "Closing may interrupt tasks and discard unsaved changes."
    };
    let mut form = column![interface_text(detail).color(colors.secondary)].spacing(10);
    for warning in &prompt.warnings {
        form = form.push(interface_text(warning).color(colors.ink));
    }
    let cancel = Message::ConfirmClose(false);
    let actions = editor::dialog_actions(
        accept,
        (!saving).then_some(Message::ConfirmClose(true)),
        cancel.clone(),
        danger,
    );
    editor::dialog(title, form.push(actions), 480, cancel, colors)
}

pub(super) fn tab_bar<'a>(
    state: &'a Workspace,
    group: &'a TabGroup,
    width: f32,
) -> Element<'a, Message> {
    let colors = state.appearance.colors();
    let mut tabs = row![].align_y(Alignment::Center);
    for tab in &group.tabs {
        let id = tab.id;
        let active = group.selected == Some(id);
        let focused = active && state.active_group == group.id;
        let session = &state.sessions[&id];
        let name = state.tab_name(tab);
        let (color, status) = match &session.status {
            SessionStatus::Connecting => (iced::color!(0xe4ad25), "Connecting".to_owned()),
            SessionStatus::Connected => (colors.online, "Connected".to_owned()),
            SessionStatus::Offline(reason) => (colors.offline, format!("Disconnected — {reason}")),
            SessionStatus::Failed(reason) => (colors.error, format!("Failed — {reason}")),
        };
        let dot = container(space().width(8).height(8)).style(move |_| container::Style {
            border: border::rounded(4),
            ..surface(color)
        });
        let name_color = if !focused && session.screen.as_ref().is_some_and(|s| s.has_activity()) {
            colors.tab_activity
        } else {
            colors.ink
        };
        let mut title = row![dot, clipped_text(interface_text(name).color(name_color))]
            .spacing(7)
            .align_y(Alignment::Center);
        if tab.pinned {
            title = title.push(Icon::Pin.draw(colors.accent).width(14).height(14));
        }
        let select = button(container(title).center_y(32))
            .width(Length::Fill)
            .height(32)
            .padding(Padding::default().left(10).right(5))
            .style(quiet)
            .on_press(Message::SelectTab(id));
        let description = format!("{name} — {status}");
        let select = tooltip(
            select,
            container(
                interface_text(description)
                    .size(12)
                    .color(colors.tooltip_ink),
            )
            .max_width(420),
            tooltip::Position::Bottom,
        )
        .delay(Duration::from_millis(400))
        .padding(6)
        .gap(4)
        .style(move |_| container::Style {
            border: border::rounded(4),
            ..surface(colors.tooltip)
        });
        let mut content = row![select].align_y(Alignment::Center).width(Length::Fill);
        if !tab.pinned {
            content = content.push(control(
                Icon::Close,
                colors.tool,
                20,
                20,
                Message::CloseTab(id),
                "Close tab",
                quiet,
            ));
        }
        let background = if active {
            colors.terminal
        } else {
            colors.tab_bar
        };
        let stripe = container(space().height(2))
            .width(Length::Fill)
            .style(move |_| {
                surface(if focused {
                    colors.focus
                } else if active {
                    colors.tool
                } else {
                    colors.tab_bar
                })
            });
        let tab = container(column![
            stripe,
            content,
            horizontal_rule(if active { background } else { colors.rule }),
        ])
        .width(width - 1.0)
        .style(move |_| surface(background));
        tabs = tabs
            .push(mouse_area(tab).on_right_press(Message::OpenTabMenu(id)))
            .push(vertical_rule(colors.rule, 35));
    }
    let add = control(
        Icon::Plus,
        colors.tool,
        32,
        34,
        Message::OpenEditor(None),
        "New connection tab",
        quiet,
    );
    if state.storage_error.is_none() {
        tabs = tabs.push(add);
    }
    let rail = column![space().height(34), horizontal_rule(colors.rule)].width(Length::Fill);
    let tabs = scrollable(stack![
        tabs,
        Element::new(drag::TabDrag {
            state,
            group,
            width
        })
    ])
    .direction(scrollable::Direction::Horizontal(
        scrollable::Scrollbar::new().width(3).scroller_width(3),
    ))
    .id(tab_strip(group.id))
    .width(Length::Fill)
    .height(35);
    let tools = super::panes::group_button(state, group.id);
    let mut bar = row![].align_y(Alignment::Center);
    if state.tab_groups.len() > 1 {
        let color = if state.active_group == group.id {
            colors.focus
        } else {
            colors.secondary
        };
        let label = interface_text(state.group_label(group.id))
            .size(12)
            .color(color);
        bar = bar.push(
            button(container(label).center_x(24).center_y(34))
                .padding(0)
                .style(quiet)
                .on_press(Message::Pane(group.id, PaneAction::Focus)),
        );
    }
    container(bar.push(stack![rail, tabs].width(Length::Fill)).push(tools))
        .height(35)
        .style(move |_| surface(colors.tab_bar))
        .into()
}

pub(super) fn rename_dialog<'a>(
    draft: &'a TabRename,
    state: &'a Workspace,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let cancel = Message::FinishTabRename(false);
    let default = state.default_tab_name(draft.id);
    let input = text_input(default, &draft.name)
        .id(TAB_NAME)
        .font(UI_FONT)
        .size(TERMINAL_FONT_SIZE)
        .padding(8)
        .style(connection_input)
        .on_input(Message::ChangeTabName)
        .on_submit(Message::FinishTabRename(true));
    let reset = button(interface_text("Restore default").color(colors.accent))
        .padding([7, 0])
        .style(quiet)
        .on_press(Message::ChangeTabName(default.to_owned()));
    let actions = editor::dialog_actions(
        "Save",
        Some(Message::FinishTabRename(true)),
        cancel.clone(),
        accent,
    );
    editor::dialog(
        "Rename tab",
        column![
            input,
            interface_text("Only this tab will change.").color(colors.secondary),
            row![reset, actions].align_y(Alignment::Center),
        ]
        .spacing(12),
        400,
        cancel,
        colors,
    )
}
