use iced::widget::{Column, column, container, pick_list, row, scrollable, text, text_input};
use iced::{Alignment, Element, Length};

use super::{control, editor, horizontal_rule};
use crate::icons::Icon;
use crate::model::{CommandHistoryAction, CommandHistoryDialog};
use crate::style::*;
use crate::{COMMAND_HISTORY_LIST, COMMAND_HISTORY_SEARCH, Message};

pub(super) fn dialog<'a>(
    draft: &'a CommandHistoryDialog,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let connection = pick_list(
        draft.connections.as_slice(),
        draft.selection(),
        |connection| Message::CommandHistory(CommandHistoryAction::Select(connection.id)),
    )
    .width(Length::Fill)
    .padding([6, 8])
    .text_size(TERMINAL_FONT_SIZE)
    .font(UI_FONT)
    .menu_style(group_menu);
    let search = text_input("Search commands", &draft.search)
        .id(COMMAND_HISTORY_SEARCH)
        .font(UI_FONT)
        .size(TERMINAL_FONT_SIZE)
        .padding([6, 8])
        .style(connection_input)
        .on_input(|value| Message::CommandHistory(CommandHistoryAction::Search(value)));

    let query = draft.search.trim().to_lowercase();
    let mut results = Column::new().width(Length::Fill);
    let mut found = false;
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
                                profile: draft.selected,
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
    if !found && draft.error.is_none() {
        let empty = if draft.entries.is_empty() {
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
    let mut content = column![connection, search].spacing(8).height(405);
    if let Some(error) = &draft.error {
        content = content.push(interface_text(error).color(colors.error));
    }
    editor::dialog_panel(
        "Command History",
        content.push(list).push(footer),
        620,
        cancel,
        colors,
    )
}
