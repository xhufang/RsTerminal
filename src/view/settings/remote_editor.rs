use iced::widget::column;
use iced::{Element, Length};

use super::controls::adjustment;
use super::{PageView, horizontal_rule, matches, message, toggle};
use crate::Message;
use crate::i18n::tr;
use crate::model::Workspace;
use crate::model::settings::{Action, Dialog, Page};
use crate::storage::RemoteEditorSettings;
use crate::style::*;

pub(super) const PAGE: PageView = PageView {
    id: Page::RemoteEditor,
    title: "Remote Editor",
    alias: "远程编辑器",
    has_match: |query| {
        [FONT, SPACING, NUMBERS, WRAP, READ_ONLY, BACKUP, TAB]
            .iter()
            .any(|keywords| matches(query, keywords))
    },
    content,
};

const FONT: &str = "remote editor font size 远程编辑器字号 字体大小";
const SPACING: &str = "remote editor line spacing height 远程编辑器行距 行高";
const NUMBERS: &str = "remote editor show line numbers 远程编辑器显示行号";
const WRAP: &str = "remote editor wrap long lines word wrap 远程编辑器自动换行";
const READ_ONLY: &str = "remote editor open files read-only readonly 远程编辑器打开文件默认只读";
const BACKUP: &str =
    "remote editor backup back up original file before saving 远程编辑器保存前默认备份原文件";
const TAB: &str = "remote editor tab indentation width spaces 远程编辑器缩进宽度 空格 制表符";

fn edit(settings: RemoteEditorSettings) -> Message {
    message(Action::EditRemoteEditor(settings))
}

fn content<'a>(
    _: &'a Workspace,
    dialog: &'a Dialog,
    width: f32,
    query: &str,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let draft = dialog.draft.editor;
    let defaults = RemoteEditorSettings::default();
    let compact = width < 420.0;
    let mut body = column![].spacing(14).width(Length::Fill);
    if matches(query, FONT) {
        body = body.push(adjustment(
            tr("Editor font size"),
            draft.font_size,
            defaults.font_size,
            MIN_FONT_SIZE..=MAX_FONT_SIZE,
            1,
            " px",
            compact,
            colors,
            move |font_size| edit(RemoteEditorSettings { font_size, ..draft }),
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
                edit(RemoteEditorSettings {
                    line_spacing,
                    ..draft
                })
            },
        ));
    }
    if matches(query, TAB) {
        body = body.push(adjustment(
            tr("Tab width (spaces)"),
            draft.tab_width,
            defaults.tab_width,
            1..=RemoteEditorSettings::MAX_TAB_WIDTH,
            1,
            "",
            compact,
            colors,
            move |tab_width| edit(RemoteEditorSettings { tab_width, ..draft }),
        ));
    }
    if matches(query, NUMBERS) {
        body = body.push(toggle(
            tr("Show line numbers"),
            draft.show_line_numbers,
            move |show_line_numbers| {
                edit(RemoteEditorSettings {
                    show_line_numbers,
                    ..draft
                })
            },
        ));
    }
    if matches(query, WRAP) {
        body = body.push(toggle(tr("Wrap long lines"), draft.wrap, move |wrap| {
            edit(RemoteEditorSettings { wrap, ..draft })
        }));
    }
    if query.is_empty() {
        body = body.push(horizontal_rule(colors.rule));
    }
    if matches(query, READ_ONLY) {
        body = body.push(toggle(
            tr("Open files in read-only mode by default"),
            draft.read_only,
            move |read_only| edit(RemoteEditorSettings { read_only, ..draft }),
        ));
    }
    if matches(query, BACKUP) {
        body = body.push(toggle(
            tr("Back up the original file by default when saving"),
            draft.backup,
            move |backup| edit(RemoteEditorSettings { backup, ..draft }),
        ));
    }
    body.into()
}
