use iced::widget::{button, column, container, row};
use iced::{Alignment, Element, Length};

use super::controls::adjustment;
use super::{PageView, matches, preview, toggle};
use crate::Message;
use crate::i18n::{Language, tr};
use crate::model::Workspace;
use crate::model::settings::{Action, Dialog, Page};
use crate::style::*;
use crate::view::horizontal_rule;

pub(super) const PAGE: PageView = PageView {
    id: Page::Appearance,
    title: "Appearance",
    alias: "外观",
    has_match,
    content,
};

const LANGUAGE: &str = "language english simplified chinese zh-cn 界面语言 英文 英语 简体中文 汉语";
const THEME: &str = "theme light dark follow system 主题 浅色 深色 跟随系统";
const SCALE: &str = "interface scale zoom dpi 界面缩放 比例";
const FONT: &str = "terminal font size zoom 终端字体 终端字号 缩放";
const SPACING: &str = "terminal line spacing height 终端行距 行高";
const NUMBERS: &str = "show terminal line numbers 终端行号 显示行号";
const FOLDS: &str = "show command fold buttons collapse expand output 显示命令折叠按钮 展开";
const CURSOR: &str =
    "terminal cursor style shape bar beam block underline 光标样式 形状 竖线 方块 下划线";
const BLINK: &str = "terminal cursor blinking 光标闪烁";

fn has_match(query: &str) -> bool {
    [
        LANGUAGE, THEME, SCALE, FONT, SPACING, NUMBERS, FOLDS, CURSOR, BLINK,
    ]
    .iter()
    .any(|keywords| matches(query, keywords))
}

fn edit(draft: AppearanceSettings) -> Message {
    Message::Settings(Action::EditAppearance(draft))
}

fn content<'a>(
    state: &'a Workspace,
    dialog: &'a Dialog,
    width: f32,
    query: &str,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let draft = dialog.draft.appearance;
    let defaults = AppearanceSettings::default();
    let compact = width < 420.0;
    let mut body = column![].spacing(10).width(Length::Fill);
    if matches(query, LANGUAGE) {
        let option = |language, label: &'static str| {
            button(interface_text(label))
                .padding([6, 10])
                .style(if draft.language == language {
                    accent
                } else {
                    quiet
                })
                .on_press(edit(AppearanceSettings { language, ..draft }))
        };
        body = body.push(
            row![
                interface_text(tr("Language")).width(Length::Fill),
                option(Language::English, "English"),
                option(Language::SimplifiedChinese, "简体中文"),
            ]
            .spacing(4)
            .align_y(Alignment::Center),
        );
    }
    if matches(query, THEME) {
        let theme = |choice, label: &'static str| {
            button(interface_text(label))
                .padding([6, 10])
                .style(if draft.theme == choice { accent } else { quiet })
                .on_press(edit(AppearanceSettings {
                    theme: choice,
                    ..draft
                }))
        };
        body = body.push(
            row![
                interface_text(tr("Theme")).width(Length::Fill),
                theme(ThemeChoice::Light, tr("Light")),
                theme(ThemeChoice::Dark, tr("Dark")),
                theme(
                    ThemeChoice::System,
                    if compact {
                        tr("System")
                    } else {
                        tr("Follow system")
                    }
                ),
            ]
            .spacing(4)
            .align_y(Alignment::Center),
        );
    }
    if matches(query, SCALE) {
        body = body.push(adjustment(
            tr("Interface scale"),
            draft.interface_scale,
            defaults.interface_scale,
            MIN_SCALE..=MAX_SCALE,
            5,
            "%",
            compact,
            colors,
            move |interface_scale| {
                edit(AppearanceSettings {
                    interface_scale,
                    ..draft
                })
            },
        ));
    }
    if query.is_empty() {
        body = body.push(horizontal_rule(colors.rule));
    }
    if matches(query, FONT) {
        body = body.push(adjustment(
            tr("Terminal font size"),
            draft.font_size,
            defaults.font_size,
            MIN_FONT_SIZE..=MAX_FONT_SIZE,
            1,
            " px",
            compact,
            colors,
            move |font_size| edit(AppearanceSettings { font_size, ..draft }),
        ));
    }
    if matches(query, SPACING) {
        body = body.push(adjustment(
            tr("Line spacing"),
            draft.line_spacing,
            defaults.line_spacing,
            MIN_LINE_SPACING..=MAX_LINE_SPACING,
            5,
            "%",
            compact,
            colors,
            move |line_spacing| {
                edit(AppearanceSettings {
                    line_spacing,
                    ..draft
                })
            },
        ));
    }
    let mut options = row![].spacing(22).align_y(Alignment::Center);
    if matches(query, NUMBERS) {
        options = options.push(toggle(
            tr("Show line numbers"),
            draft.show_line_numbers,
            move |show_line_numbers| {
                edit(AppearanceSettings {
                    show_line_numbers,
                    ..draft
                })
            },
        ));
    }
    if matches(query, FOLDS) {
        options = options.push(toggle(
            tr("Show command fold buttons"),
            draft.show_fold_buttons,
            move |show_fold_buttons| {
                edit(AppearanceSettings {
                    show_fold_buttons,
                    ..draft
                })
            },
        ));
    }
    if matches(query, NUMBERS) || matches(query, FOLDS) {
        body = body.push(container(options.wrap().vertical_spacing(10)).padding([4, 0]));
    }
    if query.is_empty() {
        body = body.push(horizontal_rule(colors.rule));
    }
    if matches(query, CURSOR) {
        let shape = |cursor_style, label: &'static str| {
            button(interface_text(label))
                .padding([6, 10])
                .style(if draft.cursor_style == cursor_style {
                    accent
                } else {
                    quiet
                })
                .on_press(edit(AppearanceSettings {
                    cursor_style,
                    ..draft
                }))
        };
        let choices = row![
            shape(CursorStyle::Bar, tr("Bar")),
            shape(CursorStyle::Block, tr("Block")),
            shape(CursorStyle::Underline, tr("Underline"))
        ]
        .spacing(4);
        let label = interface_text(tr("Cursor style"));
        if compact {
            body = body.push(column![label, choices].spacing(6));
        } else {
            body = body.push(row![label.width(Length::Fill), choices].align_y(Alignment::Center));
        }
    }
    if matches(query, BLINK) {
        body = body.push(toggle(
            tr("Blink cursor"),
            draft.cursor_blink,
            move |cursor_blink| {
                edit(AppearanceSettings {
                    cursor_blink,
                    ..draft
                })
            },
        ));
    }
    body.push(preview::terminal(state, draft, width)).into()
}
