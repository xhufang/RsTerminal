use std::time::Duration;

use iced::border;
use iced::widget::{
    button, column, container, keyed_column, progress_bar, row, sensor, space, text, text_input,
    tooltip,
};
use iced::{Alignment, Element, Length};

use super::{
    ConnectionTree, ConnectionTreeView, connection_tree, control, editor, horizontal_rule,
    pane_scroll, vertical_rule,
};
use crate::i18n::tr;
use crate::icons::Icon;
#[cfg(windows)]
use crate::model::CommandHistoryLocation;
use crate::model::{CommandHistoryAction, HistoryBrowser, Workspace};
use crate::storage::HistoryOrder;
use crate::style::*;
#[cfg(windows)]
use crate::terminal::HistoryRelocationProgress;
use crate::{
    COMMAND_HISTORY_CONNECTION_SEARCH, COMMAND_HISTORY_LIST, COMMAND_HISTORY_SEARCH, Message,
};

pub(super) fn browser<'a>(
    state: &'a Workspace,
    draft: &'a HistoryBrowser,
    history_order: HistoryOrder,
    width: f32,
    colors: &'static Colors,
) -> Element<'a, Message> {
    if let Some(error) = &state.storage_error {
        return interface_text(error).color(colors.error).into();
    }
    let compact = width < 520.0;
    let connections = || {
        let view = ConnectionTreeView::History(draft);
        let tree = ConnectionTree::new(state, view);
        connection_tree(state, &tree, view)
    };
    let connection_search = text_input(tr("Search connections"), &draft.connection_query)
        .id(COMMAND_HISTORY_CONNECTION_SEARCH)
        .font(UI_FONT)
        .size(interface_font_size())
        .padding([6, 8])
        .style(connection_input)
        .on_input(|query| Message::CommandHistory(CommandHistoryAction::SearchConnections(query)));
    if compact && draft.selected.is_none() {
        return column![connection_search, connections()]
            .spacing(8)
            .height(Length::Fill)
            .into();
    }
    let search_action = |value| Message::CommandHistory(CommandHistoryAction::Search(value));
    let search = text_input(tr("Search commands"), &draft.search)
        .id(COMMAND_HISTORY_SEARCH)
        .font(UI_FONT)
        .size(interface_font_size())
        .padding([6, 8])
        .style(connection_input)
        .on_input_maybe(draft.selected.is_some().then_some(search_action));

    let order_button = |label: &'static str, order| {
        button(interface_text(label).size(12))
            .padding([5, 7])
            .style(if history_order == order {
                selected
            } else {
                quiet
            })
            .on_press(Message::CommandHistory(CommandHistoryAction::Sort(order)))
    };
    let sorting = row![
        order_button(tr("Most used"), HistoryOrder::Frequent),
        order_button(tr("Most recent"), HistoryOrder::Recent),
    ]
    .spacing(4);
    let list = command_list(draft, colors);
    let mut commands = column![].spacing(8).height(Length::Fill);
    if compact {
        let back = button(interface_text(tr("‹ Connections")))
            .padding([4, 6])
            .style(quiet)
            .on_press(Message::CommandHistory(CommandHistoryAction::Connections));
        let name = match draft.selected {
            Some(crate::terminal::HistorySource::Ssh(id)) => state
                .profiles
                .iter()
                .find(|profile| profile.connection.id == id)
                .map_or("", |profile| profile.connection.name.as_str()),
            #[cfg(windows)]
            Some(crate::terminal::HistorySource::Local(shell)) => shell.label(),
            None => "",
        };
        commands = commands.push(
            row![back, super::clipped_text(interface_text(name))]
                .spacing(8)
                .align_y(Alignment::Center),
        );
    }
    commands = commands.push(search).push(sorting);
    if let Some(error) = &draft.error {
        commands = commands.push(interface_text(error).color(colors.error));
    }
    let commands = commands.push(list).width(Length::Fill);
    if compact {
        return commands.into();
    }
    row![
        column![connection_search, connections()]
            .spacing(8)
            .width((width * 0.35).clamp(200.0, 320.0))
            .height(Length::Fill),
        vertical_rule(colors.rule, Length::Fill),
        commands,
    ]
    .spacing(10)
    .height(Length::Fill)
    .into()
}

fn command_list<'a>(draft: &'a HistoryBrowser, colors: &'static Colors) -> Element<'a, Message> {
    let count = draft.matches.len();
    if count == 0 {
        let label = if draft.loading() {
            tr("Loading command history…")
        } else if draft.error.is_some() {
            ""
        } else if draft.selected.is_none() {
            tr("Select a connection to view its command history")
        } else if draft.commands.entries.is_empty() {
            tr("No saved commands")
        } else {
            tr("No matching commands")
        };
        return container(interface_text(label).color(colors.secondary))
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(8)
            .into();
    }

    // Keep the scroll extent exact, including each row's one-pixel separator.
    const ROW: f32 = 37.0;
    const BUFFER: usize = 3;
    let list = draft.list_id;
    let height = if draft.height > 0.0 {
        draft.height
    } else {
        680.0
    };
    let visible = (height / ROW).ceil() as usize;
    let first = draft.first_row.min(count.saturating_sub(visible));
    let start = first.saturating_sub(BUFFER);
    let end = (first + visible + BUFFER + 1).min(count);
    let mut rows = keyed_column![].width(Length::Fill);
    for &index in &draft.matches[start..end] {
        let entry = &draft.commands.entries[index];
        let marked = draft.is_marked(&entry.key);
        let color = if marked { colors.secondary } else { colors.ink };
        let command = || {
            text(entry.command.as_ref())
                .font(TERMINAL_FONT)
                .size(TERMINAL_FONT_SIZE)
        };
        let description = tooltip(
            super::clipped_text(command().color(color)),
            container(command().wrapping(text::Wrapping::WordOrGlyph)).max_width(480),
            tooltip::Position::Top,
        )
        .padding(8)
        .delay(Duration::from_millis(400))
        .style(move |_| container::Style {
            border: border::rounded(4).width(1).color(colors.rule),
            ..surface(colors.tooltip)
        });
        let actions = row![
            description,
            control(
                Icon::Copy,
                colors.tool,
                26,
                26,
                Message::CommandHistory(CommandHistoryAction::Copy { list, index }),
                tr("Copy command"),
                quiet,
            ),
            control(
                if marked { Icon::Reset } else { Icon::Trash },
                if marked { colors.error } else { colors.tool },
                30,
                26,
                Message::CommandHistory(CommandHistoryAction::Toggle { list, index }),
                if marked {
                    tr("Undo deletion mark")
                } else {
                    tr("Mark for deletion")
                },
                quiet,
            ),
        ]
        .align_y(Alignment::Center)
        .spacing(8);
        rows = rows.push(
            index,
            column![
                container(actions).height(ROW - 1.0).padding([5, 6]),
                horizontal_rule(colors.rule),
            ],
        );
    }
    let viewport = move |first_row, height| {
        Message::CommandHistory(CommandHistoryAction::Viewport {
            list,
            first_row,
            height,
        })
    };
    let scroll = pane_scroll(column![
        space().height(start as f32 * ROW),
        rows,
        space().height((count - end) as f32 * ROW),
    ])
    .id(COMMAND_HISTORY_LIST)
    .on_scroll(move |view| {
        viewport(
            Some((view.absolute_offset().y / ROW) as usize),
            view.bounds().height,
        )
    });
    sensor(scroll)
        .key(list)
        .on_show(move |size| viewport(Some(0), size.height))
        .on_resize(move |size| viewport(None, size.height))
        .into()
}

pub(super) fn history_progress(
    title: &'static str,
    processed: usize,
    total: usize,
    label: String,
    colors: &'static Colors,
) -> Element<'static, Message> {
    editor::dialog_panel(
        title,
        column![
            interface_text(label).color(colors.secondary),
            progress_bar(0.0..=total as f32, processed as f32)
                .length(Length::Fill)
                .girth(7),
        ]
        .spacing(8),
        360,
        None,
        colors,
    )
}

#[cfg(windows)]
pub(super) fn storage_row<'a>(
    location: &'a CommandHistoryLocation,
    pending: Option<&std::path::Path>,
    choose: Message,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let path = pending.or(location.directory.as_deref()).map_or_else(
        || tr("Unavailable").to_owned(),
        |directory| directory.to_string_lossy().into_owned(),
    );
    let value = container(super::clipped_text(
        interface_text(path.clone()).size(12).color(colors.ink),
    ))
    .width(Length::Fill)
    .center_y(24)
    .padding([0, 8])
    .style(move |_| container::Style {
        border: border::rounded(4).width(1).color(colors.rule),
        ..surface(colors.window)
    });
    let value = tooltip(
        value,
        container(
            interface_text(path)
                .size(12)
                .wrapping(text::Wrapping::WordOrGlyph),
        )
        .max_width(440.0),
        tooltip::Position::Bottom,
    )
    .padding(6)
    .delay(Duration::from_millis(400))
    .style(move |_| container::Style {
        border: border::rounded(4),
        ..surface(colors.tooltip)
    });
    let change_location: Element<'a, Message> = control(
        Icon::Folder,
        colors.tool,
        30,
        24,
        choose,
        tr("Change command history location"),
        quiet,
    );
    let mut summary = row![
        interface_text(tr("Storage location"))
            .size(12)
            .color(colors.secondary),
        value,
        change_location,
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    if location.synced {
        summary = summary.push(
            interface_text(tr("Synced"))
                .size(12)
                .color(colors.secondary),
        );
    }
    let mut content = column![summary].spacing(4);
    if let Some(error) = &location.error {
        content = content.push(
            interface_text(error)
                .size(12)
                .wrapping(text::Wrapping::WordOrGlyph)
                .color(colors.error),
        );
    }
    container(content).max_width(620.0).into()
}

#[cfg(windows)]
pub(super) fn relocation_progress(
    progress: HistoryRelocationProgress,
    colors: &'static Colors,
) -> Element<'static, Message> {
    let (label, fraction, copied) = match progress {
        HistoryRelocationProgress::CheckingDirectory => {
            (tr("Checking folder permissions…"), 0.0, None)
        }
        HistoryRelocationProgress::PreparingHistory => {
            (tr("Preparing command history…"), 0.0, None)
        }
        HistoryRelocationProgress::Copying { completed, total } => (
            tr("Syncing history files…"),
            (completed + 1) as f32 / (total + 2) as f32,
            Some((completed, total)),
        ),
        HistoryRelocationProgress::Switching { total } => (
            tr("Saving the new location…"),
            (total + 1) as f32 / (total + 2) as f32,
            (total != 0).then_some((total, total)),
        ),
    };
    let mut detail = row![interface_text(label).color(colors.ink).width(Length::Fill)].spacing(8);
    if let Some((completed, total)) = copied {
        detail =
            detail.push(interface_text(format!("{completed} / {total}")).color(colors.secondary));
    }
    editor::dialog_panel(
        tr("Changing command history location"),
        column![
            detail,
            progress_bar(0.0..=1.0, fraction)
                .length(Length::Fill)
                .girth(7)
                .style(move |_| progress_bar::Style {
                    background: colors.rule.into(),
                    bar: colors.accent.into(),
                    border: border::rounded(3),
                }),
        ]
        .spacing(8),
        460,
        None,
        colors,
    )
}
