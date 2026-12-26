use std::time::Duration;

use iced::widget::{
    button, column, container, mouse_area, row, scrollable, space, stack, text_input, tooltip,
};
use iced::{Alignment, Element, Length, Padding, Rectangle, border};

use super::{clipped_text, control, editor, horizontal_rule, vertical_rule};
use crate::i18n::{tr, tr_format};
use crate::icons::Icon;
use crate::model::{
    ClosePrompt, CloseTarget, PaneAction, SessionStatus, TAB_HEIGHT, TabGroup, TabRename, Workspace,
};
use crate::style::*;
use crate::{Message, TAB_NAME, tab_strip};

mod drag;

const TAB_WIDTH: f32 = 180.0;
const BADGE_WIDTH: f32 = 24.0;
const ADD_WIDTH: u32 = 32;
const SCROLLBAR_WIDTH: f32 = 6.0;

#[derive(Clone, Copy)]
pub(super) struct TabLayout {
    columns: usize,
    width: f32,
    pub height: f32,
    pub body: Rectangle,
}

impl TabLayout {
    pub fn new(state: &Workspace, group: &TabGroup, pane: Rectangle) -> Self {
        let mut available = pane.width - super::panes::GROUP_BUTTON_WIDTH;
        if state.tab_groups.len() > 1 {
            available -= BADGE_WIDTH;
        }
        if state.storage_error.is_none() {
            available -= ADD_WIDTH as f32;
        }

        // Fit whole rows, keeping at least two thirds of a normal pane for its terminal.
        let columns = ((available / TAB_WIDTH).round() as usize).clamp(1, group.tabs.len().max(1));
        let rows = group.tabs.len().div_ceil(columns).max(1);
        let limit = ((pane.height / (3.0 * TAB_HEIGHT)) as usize).max(1);
        if rows > limit {
            available -= SCROLLBAR_WIDTH;
        }
        let height = (rows.min(limit) as f32 * TAB_HEIGHT).min(pane.height);
        Self {
            columns,
            width: (available / columns as f32).floor().clamp(1.0, TAB_WIDTH),
            height,
            body: Rectangle {
                y: pane.y + height,
                height: pane.height - height,
                ..pane
            },
        }
    }
}

pub(super) fn close_dialog<'a>(
    prompt: &'a ClosePrompt,
    state: &Workspace,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let (title, accept) = match &prompt.target {
        CloseTarget::Window => (tr("Exit RsTerminal?"), tr("Exit")),
        CloseTarget::Tabs(ids) if ids.len() == 1 => (tr("Close tab?"), tr("Close tab")),
        CloseTarget::Tabs(_) => (tr("Close selected tabs?"), tr("Close tabs")),
    };
    let saving = state
        .remote_editor
        .as_ref()
        .is_some_and(|editor| editor.saving());
    let detail = if saving {
        tr("Wait for the remote save to finish before closing.")
    } else if prompt.warnings.is_empty() {
        tr("The operation has finished. Continue closing?")
    } else {
        tr("Closing may interrupt tasks and discard unsaved changes.")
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
    layout: TabLayout,
) -> Element<'a, Message> {
    let colors = state.appearance.colors();
    let mut tabs = Vec::with_capacity(group.tabs.len() + 1);
    let mut selected_row = None;
    let last_row = group.tabs.len().saturating_sub(1) / layout.columns;
    for (index, tab) in group.tabs.iter().enumerate() {
        let id = tab.id;
        let active = group.selected == Some(id);
        if active {
            selected_row = Some(index / layout.columns);
        }
        let focused = active && state.active_group == group.id;
        let session = &state.sessions[&id];
        let name = state.tab_name(tab);
        let reason = session.status.message();
        let (color, status) = match &session.status {
            SessionStatus::Connecting => (iced::color!(0xe4ad25), reason.to_owned()),
            SessionStatus::Connected => (colors.online, reason.to_owned()),
            SessionStatus::Offline(_) => (
                colors.offline,
                tr_format!("Disconnected — {reason}", "已断开连接 — {reason}"),
            ),
            SessionStatus::Failed(_) => (
                colors.error,
                tr_format!("Failed — {reason}", "连接失败 — {reason}"),
            ),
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
                tr("Close tab"),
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
            horizontal_rule(if active && selected_row == Some(last_row) {
                background
            } else {
                colors.rule
            }),
        ])
        .width((layout.width - 1.0).max(0.0))
        .style(move |_| surface(background));
        tabs.push(
            row![
                mouse_area(tab).on_right_press(Message::OpenTabMenu(id)),
                vertical_rule(colors.rule, TAB_HEIGHT)
            ]
            .width(layout.width)
            .height(TAB_HEIGHT)
            .into(),
        );
    }
    let add = || {
        control(
            Icon::Plus,
            colors.tool,
            ADD_WIDTH,
            34,
            Message::OpenEditor(None),
            tr("New connection tab"),
            quiet,
        )
    };
    let single_row = last_row == 0;
    if single_row && state.storage_error.is_none() {
        tabs.push(add());
    }
    let tabs = scrollable(Element::new(drag::TabDrag {
        state,
        group,
        grid: layout,
        selected_row,
        children: tabs,
    }))
    .direction(scrollable::Direction::Vertical(
        scrollable::Scrollbar::new()
            .width(SCROLLBAR_WIDTH)
            .scroller_width(SCROLLBAR_WIDTH)
            .spacing(0),
    ))
    .id(tab_strip(group.id))
    .width(Length::Fill)
    .height(layout.height)
    .style(scroll_thumb);
    let tools = super::panes::group_button(state, group.id);
    let mut bar = row![];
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
            button(container(label).center_x(BADGE_WIDTH).center_y(34))
                .padding(0)
                .style(quiet)
                .on_press(Message::Pane(group.id, PaneAction::Focus)),
        );
    }
    bar = bar.push(tabs);
    if !single_row && state.storage_error.is_none() {
        bar = bar.push(add());
    }
    let rail = column![space().height(Length::Fill), horizontal_rule(colors.rule)];
    container(stack![rail, bar.push(tools)].height(layout.height))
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
        .size(interface_font_size())
        .padding(8)
        .style(connection_input)
        .on_input(Message::ChangeTabName)
        .on_submit(Message::FinishTabRename(true));
    let reset = button(interface_text(tr("Restore default")).color(colors.accent))
        .padding([7, 0])
        .style(quiet)
        .on_press(Message::ChangeTabName(default.to_owned()));
    let actions = editor::dialog_actions(
        tr("Save"),
        Some(Message::FinishTabRename(true)),
        cancel.clone(),
        accent,
    );
    editor::dialog(
        tr("Rename tab"),
        column![
            input,
            interface_text(tr("Only this tab will change.")).color(colors.secondary),
            row![reset, actions].align_y(Alignment::Center),
        ]
        .spacing(12),
        400,
        cancel,
        colors,
    )
}
