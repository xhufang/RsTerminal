#[cfg(windows)]
use std::time::Duration;

#[cfg(windows)]
use iced::border;
use iced::widget::{Column, button, column, container, row, scrollable, text, text_input};
#[cfg(windows)]
use iced::widget::{progress_bar, tooltip};
use iced::{Alignment, Element, Length, Size};

use super::{
    ConnectionTree, ConnectionTreeView, connection_tree, control, editor, horizontal_rule, resize,
    vertical_rule,
};
use crate::icons::Icon;
#[cfg(windows)]
use crate::model::CommandHistoryLocation;
use crate::model::{CommandHistoryAction, CommandHistoryDialog, Workspace};
use crate::storage::HistoryOrder;
use crate::style::*;
#[cfg(windows)]
use crate::terminal::HistoryRelocationProgress;
use crate::{
    COMMAND_HISTORY_CONNECTION_SEARCH, COMMAND_HISTORY_LIST, COMMAND_HISTORY_SEARCH, Message,
};

pub(super) fn dialog<'a>(
    state: &'a Workspace,
    draft: &'a CommandHistoryDialog,
    colors: &'static Colors,
) -> Element<'a, Message> {
    resize::dialog(
        draft.bounds,
        Size::new(900.0, 540.0),
        Size::new(560.0, 300.0),
        false,
        colors,
        |bounds| Message::CommandHistory(CommandHistoryAction::Resize(bounds)),
        move |size| {
            let view = ConnectionTreeView::History(draft);
            let connections = ConnectionTree::new(state, view);
            panel(
                draft,
                connection_tree(state, &connections, view),
                state
                    .active
                    .filter(|id| state.sessions[id].can_insert_history())
                    .map(|id| state.session_name(id)),
                size,
                colors,
            )
        },
    )
}

fn panel<'a>(
    draft: &'a CommandHistoryDialog,
    connections: Element<'a, Message>,
    destination: Option<&'a str>,
    size: Size,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let connection_search = text_input("Search connections", &draft.connection_query)
        .id(COMMAND_HISTORY_CONNECTION_SEARCH)
        .font(UI_FONT)
        .size(TERMINAL_FONT_SIZE)
        .padding([6, 8])
        .style(connection_input)
        .on_input(|query| Message::CommandHistory(CommandHistoryAction::SearchConnections(query)));
    let search_action = |value| Message::CommandHistory(CommandHistoryAction::Search(value));
    let search = text_input("Search commands", &draft.search)
        .id(COMMAND_HISTORY_SEARCH)
        .font(UI_FONT)
        .size(TERMINAL_FONT_SIZE)
        .padding([6, 8])
        .style(connection_input)
        .on_input_maybe(draft.selected.is_some().then_some(search_action));

    let order_button = |label: &'static str, order| {
        button(interface_text(label).size(12))
            .padding([5, 7])
            .style(if draft.order == order {
                selected
            } else {
                quiet
            })
            .on_press(Message::CommandHistory(CommandHistoryAction::Sort(order)))
    };
    let sorting = row![
        order_button("Most used", HistoryOrder::Frequent),
        order_button("Most recent", HistoryOrder::Recent),
    ]
    .spacing(4);
    let query = draft.search.trim().to_lowercase();
    let marked_count = draft.marked_count();
    let can_insert = destination.is_some() && marked_count == 0;
    let mut results = Column::new().width(Length::Fill);
    let mut found = false;
    if let Some(source) = draft.selected {
        for entry in &draft.entries {
            if !query.is_empty() && !entry.command.to_lowercase().contains(&query) {
                continue;
            }
            found = true;
            let marked = draft.is_marked(&entry.key);
            let color = if marked { colors.secondary } else { colors.ink };
            let description = text(entry.command.as_ref())
                .font(TERMINAL_FONT)
                .size(TERMINAL_FONT_SIZE)
                .color(color)
                .width(Length::Fill);
            results = results
                .push(
                    container(
                        row![
                            description,
                            control(
                                Icon::Copy,
                                colors.tool,
                                26,
                                26,
                                Message::CommandHistory(CommandHistoryAction::Copy(
                                    entry.key.clone()
                                )),
                                "Copy command",
                                quiet,
                            ),
                            control(
                                Icon::Terminal,
                                if can_insert {
                                    colors.tool
                                } else {
                                    colors.offline
                                },
                                26,
                                26,
                                can_insert.then(|| Message::CommandHistory(
                                    CommandHistoryAction::Insert(entry.key.clone()),
                                )),
                                if marked_count != 0 {
                                    "Finish or undo pending deletions first"
                                } else if destination.is_some() {
                                    "Insert at the active terminal cursor without running"
                                } else {
                                    "No active terminal ready for input"
                                },
                                quiet,
                            ),
                            control(
                                Icon::Close,
                                if marked {
                                    colors.secondary
                                } else {
                                    colors.tool
                                },
                                30,
                                26,
                                Message::CommandHistory(CommandHistoryAction::Toggle {
                                    source,
                                    key: entry.key.clone(),
                                }),
                                if marked {
                                    "Undo deletion mark"
                                } else {
                                    "Mark for deletion"
                                },
                                quiet,
                            ),
                        ]
                        .align_y(Alignment::Center)
                        .spacing(8),
                    )
                    .padding([5, 6]),
                )
                .push(horizontal_rule(colors.rule));
        }
    }
    if !found && draft.error.is_none() {
        let empty = if draft.selected.is_none() {
            "Select a connection to view its command history"
        } else if draft.entries.is_empty() {
            "No saved commands"
        } else {
            "No matching commands"
        };
        results = results.push(container(interface_text(empty).color(colors.secondary)).padding(8));
    }
    let list = scrollable(results)
        .id(COMMAND_HISTORY_LIST)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(scroll_thumb);
    #[cfg(windows)]
    let controls_enabled = !draft.location_busy();
    #[cfg(not(windows))]
    let controls_enabled = true;
    let cancel = controls_enabled.then_some(Message::CommandHistory(CommandHistoryAction::Cancel));
    let mut footer = row![];
    if marked_count != 0 {
        footer = footer.push(
            interface_text(format!("{marked_count} marked for deletion")).color(colors.secondary),
        );
    } else if let Some(name) = destination {
        footer = footer.push(super::clipped_text(
            interface_text(format!("Insert into {name}")).color(colors.secondary),
        ));
    }
    let footer = footer
        .push(editor::dialog_actions(
            "OK",
            controls_enabled.then_some(Message::CommandHistory(CommandHistoryAction::Confirm)),
            cancel.clone(),
            if marked_count == 0 { accent } else { danger },
        ))
        .align_y(Alignment::Center)
        .spacing(8);
    let mut commands = column![search, sorting].spacing(8).height(Length::Fill);
    if let Some(error) = &draft.error {
        commands = commands.push(interface_text(error).color(colors.error));
    }
    let panes = row![
        column![connection_search, connections]
            .spacing(8)
            .width(Length::FillPortion(1))
            .height(Length::Fill),
        vertical_rule(colors.rule, Length::Fill),
        container(commands.push(list))
            .width(Length::FillPortion(2))
            .height(Length::Fill),
    ]
    .spacing(8)
    .height(Length::Fill);
    let content = Column::new().spacing(8).height(Length::Fill);
    #[cfg(windows)]
    let content = content.push(storage_row(&draft.location, colors));
    editor::dialog_card(
        "Command History",
        content.push(panes).push(footer),
        cancel,
        colors,
    )
    .width(size.width)
    .height(size.height)
    .into()
}

#[cfg(windows)]
fn storage_row<'a>(
    location: &'a CommandHistoryLocation,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let path = location.directory.as_ref().map_or_else(
        || "Unavailable".to_owned(),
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
        if location.busy() {
            colors.secondary
        } else {
            colors.tool
        },
        30,
        24,
        (!location.busy()).then_some(Message::CommandHistory(
            CommandHistoryAction::ChooseLocation,
        )),
        "Change command history location",
        quiet,
    );
    let mut summary = row![
        interface_text("Storage location")
            .size(12)
            .color(colors.secondary),
        value,
        change_location,
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    if location.synced {
        summary = summary.push(interface_text("Synced").size(12).color(colors.secondary));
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
        HistoryRelocationProgress::CheckingDirectory => ("Checking folder permissions…", 0.0, None),
        HistoryRelocationProgress::PreparingHistory => ("Preparing command history…", 0.0, None),
        HistoryRelocationProgress::Copying { completed, total } => (
            "Syncing history files…",
            (completed + 1) as f32 / (total + 2) as f32,
            Some((completed, total)),
        ),
        HistoryRelocationProgress::Switching { total } => (
            "Saving the new location…",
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
        "Changing command history location",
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
