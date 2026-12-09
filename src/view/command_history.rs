use iced::widget::{Column, column, container, row, scrollable, text, text_input};
use iced::{Alignment, Element, Length, Size};

use super::{
    ConnectionTree, ConnectionTreeView, connection_tree, control, editor, horizontal_rule, resize,
    vertical_rule,
};
use crate::icons::Icon;
use crate::model::{CommandHistoryAction, CommandHistoryDialog, Workspace};
use crate::style::*;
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
                size,
                colors,
            )
        },
    )
}

fn panel<'a>(
    draft: &'a CommandHistoryDialog,
    connections: Element<'a, Message>,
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

    let query = draft.search.trim().to_lowercase();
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
    let cancel = Message::CommandHistory(CommandHistoryAction::Cancel);
    let marked = draft.marked_count();
    let mut footer = row![];
    if marked != 0 {
        footer = footer
            .push(interface_text(format!("{marked} marked for deletion")).color(colors.secondary));
    }
    let footer = footer
        .push(editor::dialog_actions(
            "OK",
            Some(Message::CommandHistory(CommandHistoryAction::Confirm)),
            cancel.clone(),
            if marked == 0 { accent } else { danger },
        ))
        .align_y(Alignment::Center)
        .spacing(8);
    let mut commands = column![search].spacing(8).height(Length::Fill);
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
    editor::dialog_card(
        "Command History",
        column![panes, footer].spacing(8).height(Length::Fill),
        Some(cancel),
        colors,
    )
    .width(size.width)
    .height(size.height)
    .into()
}
