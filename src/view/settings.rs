mod about;
mod appearance;
mod commands;
mod controls;
mod general;
mod preview;
mod remote_editor;
mod security;
mod sftp;
mod ssh;

use iced::widget::{
    button, checkbox, column, container, pick_list, row, scrollable, space, stack, text, text_input,
};
use iced::{Alignment, Element, Length, Padding, Size};

use super::{command_history, editor, horizontal_rule, pane_scroll, resize, vertical_rule};
use crate::Message;
use crate::i18n::{tr, tr_format};
use crate::icons::Icon;
use crate::model::settings::{Action, CONTENT, Detail, Dialog, Page, SEARCH, SettingsTask};
use crate::model::{CommandHistoryAction, Workspace};
use crate::style::*;
use crate::terminal::HistoryMaintenance;

const INSET: f32 = 16.0;
const NAV_WIDTH: f32 = 184.0;
const PAGE_INSET: f32 = 18.0;
const SCROLL_GAP: f32 = 12.0;

const PAGES: &[PageView] = &[
    general::PAGE,
    appearance::PAGE,
    commands::PAGE,
    ssh::PAGE,
    sftp::PAGE,
    remote_editor::PAGE,
    security::PAGE,
    about::PAGE,
];

fn toggle<'a>(
    label: &'a str,
    checked: bool,
    on_toggle: impl Fn(bool) -> Message + 'a,
) -> Element<'a, Message> {
    let control = checkbox(checked)
        .label(label)
        .text_wrapping(text::Wrapping::WordOrGlyph)
        .size(16)
        .spacing(8)
        .text_size(interface_font_size())
        .on_toggle(on_toggle);
    if !checked {
        return control.into();
    }
    let control = control.style(|theme, status| {
        let fill = match status {
            checkbox::Status::Hovered { .. } => iced::color!(0x467ff2),
            _ => iced::color!(0x3574f0),
        };
        checkbox::Style {
            background: fill.into(),
            border: iced::border::rounded(3),
            icon_color: iced::Color::TRANSPARENT,
            ..checkbox::primary(theme, status)
        }
    });
    // Keep the native checkbox hit area and center the rounded check on wrapped labels.
    stack![
        control,
        container(Icon::Check.draw(iced::Color::WHITE)).center_y(Length::Fill),
    ]
    .into()
}

fn matches(query: &str, keywords: &str) -> bool {
    query.split_whitespace().all(|word| keywords.contains(word))
}

struct PageView {
    id: Page,
    title: &'static str,
    alias: &'static str,
    has_match: fn(&str) -> bool,
    content:
        for<'a> fn(&'a Workspace, &'a Dialog, f32, &str, &'static Colors) -> Element<'a, Message>,
}

impl PageView {
    // Matching a category shows the whole page. Otherwise filter its controls.
    fn filter<'a>(&self, query: &'a str) -> &'a str {
        if query.is_empty()
            || self.title.to_ascii_lowercase().contains(query)
            || self.alias.contains(query)
        {
            ""
        } else {
            query
        }
    }
}

impl PartialEq for PageView {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl std::fmt::Display for PageView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(tr(self.title))
    }
}

fn message(action: Action) -> Message {
    Message::Settings(action)
}

pub(super) fn dialog<'a>(
    state: &'a Workspace,
    dialog: &'a Dialog,
    colors: &'static Colors,
) -> Element<'a, Message> {
    resize::dialog(
        dialog.bounds,
        Size::new(1024.0, 680.0),
        Size::new(360.0, 240.0),
        false,
        colors,
        |bounds| message(Action::Resize(bounds)),
        move |size| panel(state, dialog, size, colors),
    )
}

fn panel<'a>(
    state: &'a Workspace,
    dialog: &'a Dialog,
    size: Size,
    colors: &'static Colors,
) -> Element<'a, Message> {
    if let Some(detail) = &dialog.detail {
        return detail_panel(detail, dialog, size, colors);
    }
    let query = dialog.query.trim().to_lowercase();
    let pages: Vec<_> = PAGES
        .iter()
        .filter(|page| {
            let filter = page.filter(&query);
            filter.is_empty() || (page.has_match)(filter)
        })
        .collect();
    let current = pages
        .iter()
        .copied()
        .find(|page| page.id == dialog.page)
        .or_else(|| pages.first().copied());
    let stacked = size.width < 560.0;
    let left = if stacked { 0.0 } else { PAGE_INSET };
    let width =
        size.width - 2.0 * INSET - left - SCROLL_GAP - if stacked { 0.0 } else { NAV_WIDTH + 1.0 };
    let browsing =
        current.is_some_and(|page| page.id == Page::CommandHistory) && dialog.history.visible;
    let page: Element<'_, Message> = if let Some(page) = current {
        let filter = page.filter(&query);
        let inset = Padding::default().left(left).right(SCROLL_GAP).bottom(4);
        if page.id == Page::CommandHistory {
            let tab = |label: &'static str, saved| {
                button(interface_text(label))
                    .padding([6, 10])
                    .style(if saved == browsing { selected } else { quiet })
                    .on_press(Message::CommandHistory(CommandHistoryAction::Browse(saved)))
            };
            let tabs = row![
                tab(tr("Preferences"), false),
                tab(tr("Saved commands"), true)
            ]
            .spacing(4);
            let header: Element<'_, Message> = if width >= 480.0 {
                row![
                    interface_text(tr(page.title))
                        .size(17)
                        .color(colors.ink)
                        .width(Length::Fill),
                    tabs
                ]
                .align_y(Alignment::Center)
                .into()
            } else {
                tabs.into()
            };
            let body = if browsing {
                command_history::browser(
                    state,
                    &dialog.history,
                    dialog.draft.commands.order,
                    width,
                    colors,
                )
            } else {
                pane_scroll((page.content)(state, dialog, width, filter, colors))
                    .id(CONTENT)
                    .into()
            };
            column![header, horizontal_rule(colors.rule), body]
                .padding(inset)
                .spacing(10)
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        } else {
            let mut content = column![].spacing(16).width(Length::Fill);
            if !stacked {
                content = content.push(interface_text(tr(page.title)).size(17).color(colors.ink));
            }
            content = content.push((page.content)(state, dialog, width, filter, colors));
            pane_scroll(content.padding(inset)).id(CONTENT).into()
        }
    } else {
        container(interface_text(tr("No matching settings")).color(colors.secondary))
            .center(Length::Fill)
            .into()
    };

    let body = layout(
        search_bar(&dialog.query, colors),
        pages,
        current,
        page,
        stacked,
        colors,
    );
    let mut content = column![
        horizontal_rule(colors.rule),
        body,
        horizontal_rule(colors.rule)
    ]
    .height(Length::Fill)
    .spacing(10);
    content = content.extend(feedback(dialog, colors));
    let marked = dialog.history.marked_count();
    if marked != 0 {
        content = content.push(
            row![
                interface_text(tr_format!(
                    "{marked} marked for deletion",
                    "已标记 {marked} 项待删除"
                ))
                .size(12)
                .color(colors.error),
                button(interface_text(tr("Undo all")).size(12))
                    .padding([4, 8])
                    .style(quiet)
                    .on_press(Message::CommandHistory(CommandHistoryAction::UndoAll))
            ]
            .align_y(Alignment::Center)
            .spacing(8),
        );
    }
    let changed =
        marked != 0 || dialog.draft.changed(state) || dialog.folder_changed() || dialog.retry_trim;
    editor::dialog_card(
        tr("Settings"),
        content.push(actions(changed, size.width < 440.0)),
        Some(message(Action::Close)),
        colors,
    )
    .padding(INSET)
    .width(size.width)
    .height(size.height)
    .into()
}

fn feedback<'a>(dialog: &'a Dialog, colors: &'static Colors) -> Option<Element<'a, Message>> {
    if let Some(error) = &dialog.error {
        let error = interface_text(error)
            .size(12)
            .wrapping(text::Wrapping::WordOrGlyph)
            .color(colors.error);
        return Some(
            container(scrollable(error).style(scroll_thumb))
                .max_height(44)
                .into(),
        );
    }
    #[cfg(windows)]
    if let Some(notice) = dialog.notice {
        return Some(
            interface_text(tr(notice))
                .size(12)
                .color(colors.online)
                .into(),
        );
    }
    None
}

fn detail_panel<'a>(
    detail: &'a Detail,
    dialog: &'a Dialog,
    size: Size,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let back = message(Action::Close);
    let mut footer = row![
        button(interface_text(tr("Back")))
            .padding([7, 10])
            .style(quiet)
            .on_press(back.clone()),
        space().width(Length::Fill)
    ]
    .spacing(8)
    .align_y(Alignment::Center);
    let (title, body): (_, Element<'a, Message>) = match detail {
        Detail::Manager(manager) => {
            let count = manager.selected();
            footer = footer.push(
                button(interface_text(tr_format!(
                    "Remove ({count})",
                    "移除（{count}）"
                )))
                .padding([7, 12])
                .style(danger)
                .on_press_maybe((count > 0).then_some(message(Action::RemoveSelected))),
            );
            (manager.kind.title(), security::manager(manager, colors))
        }
        Detail::License => (
            tr("Open source license"),
            pane_scroll(
                container(interface_text(include_str!("../../LICENSE")).size(12))
                    .center_x(Length::Fill)
                    .padding([0.0, SCROLL_GAP]),
            )
            .id(CONTENT)
            .into(),
        ),
        #[cfg(windows)]
        Detail::Diagnostics(report) => {
            use crate::model::settings::about::Action as About;
            footer = footer
                .push(
                    button(interface_text(tr("Copy")))
                        .style(quiet)
                        .padding([7, 10])
                        .on_press(message(Action::About(About::Copy))),
                )
                .push(
                    button(interface_text(tr("Export…")))
                        .style(accent)
                        .padding([7, 12])
                        .on_press(message(Action::About(About::Export))),
                );
            (tr("Diagnostic information"), about::preview(report, colors))
        }
    };
    let content = column![
        horizontal_rule(colors.rule),
        body,
        horizontal_rule(colors.rule)
    ]
    .extend(feedback(dialog, colors))
    .push(footer)
    .height(Length::Fill)
    .spacing(10);
    editor::dialog_card(title, content, Some(back), colors)
        .padding(INSET)
        .width(size.width)
        .height(size.height)
        .into()
}

pub(super) fn task_overlay(
    task: SettingsTask,
    colors: &'static Colors,
) -> Element<'static, Message> {
    match task {
        SettingsTask::ConfirmRemoval(kind, count) => security::confirm_removal(kind, count, colors),
        SettingsTask::Hosts => editor::dialog_panel(
            tr("Security & Privacy"),
            interface_text(tr("Updating trusted hosts…")),
            360,
            None,
            colors,
        ),
        #[cfg(windows)]
        SettingsTask::Credentials => editor::dialog_panel(
            tr("Security & Privacy"),
            interface_text(tr("Clearing saved credentials…")),
            360,
            None,
            colors,
        ),
        #[cfg(windows)]
        SettingsTask::About(label) => {
            editor::dialog_panel(tr("About"), interface_text(tr(label)), 360, None, colors)
        }
        SettingsTask::ConfirmClear => {
            let cancel = message(Action::Close);
            let buttons = row![
                space().width(Length::Fill),
                button(interface_text(tr("Cancel")))
                    .padding([7, 12])
                    .style(quiet)
                    .on_press(cancel.clone()),
                button(interface_text(tr("Clear all")))
                    .padding([7, 12])
                    .style(danger)
                    .on_press(message(Action::ConfirmClear)),
            ]
            .spacing(8);
            editor::dialog_panel(
                tr("Clear all command history?"),
                column![interface_text(tr("This permanently clears RsTerminal history for all SSH connections and local terminals in the current storage location. Copies in other folders will remain.")), buttons].spacing(16),
                460, cancel, colors,
            )
        }
        #[cfg(windows)]
        SettingsTask::Relocating { progress, .. } => {
            command_history::relocation_progress(progress, colors)
        }
        #[cfg(windows)]
        SettingsTask::Choosing(_) => editor::dialog_panel(
            tr("Settings"),
            interface_text(tr("Choosing a folder…")),
            360,
            None,
            colors,
        ),
        SettingsTask::Deleting {
            processed,
            total,
            saving,
            ..
        } => command_history::history_progress(
            if saving {
                tr("Saving command history…")
            } else {
                tr("Deleting saved commands…")
            },
            processed,
            total,
            tr_format!(
                "{processed} / {total} commands",
                "{processed} / {total} 条命令"
            ),
            colors,
        ),
        SettingsTask::Maintaining {
            operation,
            progress,
            ..
        } => {
            let label = match operation {
                HistoryMaintenance::Clear => tr("Clearing command history…"),
                HistoryMaintenance::Trim(_) => tr("Applying history limit…"),
            };
            if let Some((processed, total)) = progress {
                return command_history::history_progress(
                    label,
                    processed,
                    total,
                    tr_format!(
                        "{processed} / {total} files",
                        "{processed} / {total} 个文件"
                    ),
                    colors,
                );
            }
            editor::dialog_panel(
                tr("Command History"),
                interface_text(label),
                360,
                None,
                colors,
            )
        }
    }
}

fn layout<'a>(
    search: Element<'a, Message>,
    pages: Vec<&'static PageView>,
    current: Option<&'static PageView>,
    page: Element<'a, Message>,
    stacked: bool,
    colors: &'static Colors,
) -> Element<'a, Message> {
    if stacked {
        let mut bar = row![search].spacing(8).align_y(Alignment::Center);
        if current.is_some() {
            bar = bar.push(
                pick_list(pages, current, |page: &PageView| {
                    message(Action::Select(page.id))
                })
                .width(144)
                .padding([6, 8])
                .text_size(interface_font_size())
                .font(UI_FONT)
                .menu_style(group_menu),
            );
        }
        column![bar, page].spacing(10).height(Length::Fill).into()
    } else {
        let mut links = column![].spacing(4).width(Length::Fill);
        for page in pages {
            let active = current == Some(page);
            let color = if active { colors.accent } else { colors.ink };
            links = links.push(
                button(interface_text(tr(page.title)).color(color))
                    .width(Length::Fill)
                    .padding([9, 10])
                    .style(if active { selected } else { quiet })
                    .on_press(message(Action::Select(page.id))),
            );
        }
        let navigation = column![search, pane_scroll(links)]
            .width(NAV_WIDTH)
            .height(Length::Fill)
            .padding(Padding::default().right(14))
            .spacing(12);
        row![navigation, vertical_rule(colors.rule, Length::Fill), page]
            .height(Length::Fill)
            .into()
    }
}

fn search_bar<'a>(query: &'a str, colors: &'static Colors) -> Element<'a, Message> {
    let input = text_input(tr("Search settings"), query)
        .id(SEARCH)
        .font(UI_FONT)
        .size(interface_font_size())
        .padding([6, 8])
        .style(connection_input)
        .on_input(|query| message(Action::Search(query)));
    let mut bar = row![input].align_y(Alignment::Center).width(Length::Fill);
    if !query.is_empty() {
        bar = bar.push(
            button(Icon::Close.draw(colors.secondary))
                .padding(6)
                .style(quiet)
                .on_press(message(Action::Search(String::new()))),
        );
    }
    bar.into()
}

fn actions(changed: bool, compact: bool) -> Element<'static, Message> {
    let padding = [7u16, if compact { 8 } else { 12 }];
    row![
        space().width(Length::Fill),
        button(interface_text(tr("Cancel")))
            .padding(padding)
            .style(quiet)
            .on_press(message(Action::Close)),
        button(interface_text(tr("Apply")))
            .padding(padding)
            .style(quiet)
            .on_press_maybe(changed.then_some(message(Action::Apply { close: false }))),
        button(interface_text(tr("OK")))
            .padding([7, 20])
            .style(accent)
            .on_press(message(Action::Apply { close: true })),
    ]
    .align_y(Alignment::Center)
    .spacing(if compact { 4 } else { 8 })
    .into()
}
