use iced::widget::{button, column, row};
use iced::{Alignment, Element, Length};

use super::controls::number;
use super::{PageView, horizontal_rule, matches, message, toggle};
use crate::Message;
use crate::i18n::tr;
use crate::model::Workspace;
use crate::model::settings::{Action, Dialog, Page};
use crate::storage::{CommandSettings, HistoryOrder};
use crate::style::*;
#[cfg(windows)]
use crate::view::command_history;

pub(super) const PAGE: PageView = PageView {
    id: Page::CommandHistory,
    title: "Command History",
    alias: "命令历史与自动补全",
    has_match: |query| {
        [
            RECORD,
            LIMIT,
            ORDER,
            AUTO,
            COUNT,
            VISIBLE_ROWS,
            BUILTINS,
            HISTORY,
            CLEAR,
            #[cfg(windows)]
            LOCATION,
        ]
        .iter()
        .any(|keywords| matches(query, keywords))
    },
    content,
};

const RECORD: &str = "record command history 记录命令历史";
const LIMIT: &str =
    "maximum history entries per connection limit 每个连接的历史记录上限 每个连接最大历史记录数";
#[cfg(windows)]
const LOCATION: &str =
    "history storage location directory folder path 历史记录存储目录 路径 存储位置";
const ORDER: &str =
    "history order sort most used frequent recent 历史记录排序 最常使用 使用频率 最近使用";
const AUTO: &str = "enable autocomplete auto completion suggestions 启用自动补全";
const COUNT: &str =
    "maximum total autocomplete suggestions count limit 补全建议最大数量 补全建议总数上限";
const VISIBLE_ROWS: &str = "maximum visible autocomplete suggestions rows display scroll 补全建议最大显示数量 补全建议显示行数 可见行数 最多显示行数 滚动";
const BUILTINS: &str =
    "built-in builtin command suggestions autocomplete 启用内置命令建议 建议内置命令 ssh";
const HISTORY: &str = "history command suggestions autocomplete 启用历史命令建议 建议历史命令";
const CLEAR: &str = "clear all command history delete 清空所有命令历史";

fn edit(settings: CommandSettings) -> Message {
    message(Action::EditCommands(settings))
}

fn content<'a>(
    state: &'a Workspace,
    dialog: &'a Dialog,
    width: f32,
    query: &str,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let settings = dialog.draft.commands;
    let mut body = column![].spacing(14).width(Length::Fill);
    let hint = |text: &'static str| interface_text(text).size(12).color(colors.secondary);
    if matches(query, RECORD) {
        body = body.push(toggle(
            tr("Record command history"),
            settings.record_history,
            move |record_history| {
                edit(CommandSettings {
                    record_history,
                    ..settings
                })
            },
        ));
        if !settings.record_history {
            body = body.push(hint(tr(
                "Existing history remains available. New commands will not be saved.",
            )));
        }
    }
    if matches(query, LIMIT) {
        body = body.push(number(
            tr("Maximum entries per connection"),
            settings.history_limit,
            CommandSettings::MAX_HISTORY,
            move |history_limit| {
                edit(CommandSettings {
                    history_limit,
                    ..settings
                })
            },
        ));
        if settings.history_limit > 0
            && settings.history_limit < state.command_settings.history_limit
        {
            body = body.push(
                interface_text(tr(
                    "Applying a lower limit permanently removes older entries.",
                ))
                .size(12)
                .color(colors.validation),
            );
        }
    }
    #[cfg(windows)]
    if matches(query, LOCATION) {
        if let Some(location) = &dialog.location {
            body = body.push(command_history::storage_row(
                location,
                dialog.pending_folder.as_deref(),
                message(Action::ChooseFolder(
                    crate::file_dialog::SettingsFolder::CommandHistory,
                )),
                colors,
            ));
            if dialog.folder_changed() {
                body = body.push(hint(tr("Apply to copy history into a new subfolder here. The original files will be kept.")));
            }
        } else if dialog.location_request.is_some() {
            body = body.push(hint(tr("Loading history location…")));
        } else {
            body = body.push(hint(tr("History storage is unavailable.")));
        }
    }
    if matches(query, ORDER) {
        let choice = |label: &'static str, order| {
            button(interface_text(label))
                .padding([6, 10])
                .style(if settings.order == order {
                    accent
                } else {
                    quiet
                })
                .on_press(edit(CommandSettings { order, ..settings }))
        };
        let buttons = row![
            choice(tr("Most used"), HistoryOrder::Frequent),
            choice(tr("Most recent"), HistoryOrder::Recent)
        ]
        .spacing(4);
        let label = interface_text(tr("History order"));
        body = if width < 380.0 {
            body.push(column![label, buttons].spacing(6))
        } else {
            body.push(row![label.width(Length::Fill), buttons].align_y(Alignment::Center))
        };
    }
    if query.is_empty() {
        body = body.push(horizontal_rule(colors.rule));
    }
    if matches(query, AUTO) {
        body = body.push(toggle(
            tr("Enable autocomplete"),
            settings.autocomplete,
            move |autocomplete| {
                edit(CommandSettings {
                    autocomplete,
                    ..settings
                })
            },
        ));
    }
    if matches(query, COUNT) {
        body = body.push(number(
            tr("Maximum suggestions in list"),
            settings.suggestion_limit,
            CommandSettings::MAX_SUGGESTIONS,
            move |suggestion_limit| {
                edit(CommandSettings {
                    suggestion_limit,
                    ..settings
                })
            },
        ));
    }
    if matches(query, VISIBLE_ROWS) {
        body = body.push(number(
            tr("Maximum visible rows"),
            settings.visible_suggestion_rows,
            CommandSettings::MAX_SUGGESTIONS,
            move |visible_suggestion_rows| {
                edit(CommandSettings {
                    visible_suggestion_rows,
                    ..settings
                })
            },
        ));
    }
    if matches(query, BUILTINS) {
        body = body.push(toggle(
            tr("Suggest built-in commands (SSH)"),
            settings.suggest_builtins,
            move |suggest_builtins| {
                edit(CommandSettings {
                    suggest_builtins,
                    ..settings
                })
            },
        ));
    }
    if matches(query, HISTORY) {
        body = body.push(toggle(
            tr("Suggest commands from history"),
            settings.suggest_history,
            move |suggest_history| {
                edit(CommandSettings {
                    suggest_history,
                    ..settings
                })
            },
        ));
    }
    if query.is_empty() {
        body = body.push(horizontal_rule(colors.rule));
    }
    if matches(query, CLEAR) {
        let mut actions = row![
            button(interface_text(tr("Clear all command history…")))
                .padding([7, 10])
                .style(danger)
                .on_press_maybe(
                    state
                        .storage_error
                        .is_none()
                        .then(|| message(Action::ClearHistory))
                )
        ]
        .spacing(12)
        .align_y(Alignment::Center);
        if dialog.history_cleared {
            actions = actions.push(hint(tr("History cleared.")));
        }
        body = body.push(actions.wrap().vertical_spacing(6));
    }
    body.into()
}
