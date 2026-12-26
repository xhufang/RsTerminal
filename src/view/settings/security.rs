use iced::widget::{button, column, container, row, text, text_input};
use iced::{Alignment, Element, Length, Padding};

use super::{PageView, editor, horizontal_rule, matches, message, pane_scroll, toggle};
use crate::Message;
use crate::i18n::{tr, tr_format};
use crate::model::Workspace;
use crate::model::settings::security::{Confirmations, Kind, Manager};
use crate::model::settings::{Action, CONTENT, Dialog, Page, SEARCH};
use crate::style::*;

pub(super) const PAGE: PageView = PageView {
    id: Page::Security,
    title: "Security & Privacy",
    alias: "security and privacy 安全与隐私",
    has_match: |query| {
        MANAGERS
            .iter()
            .any(|(_, keywords)| matches(query, keywords))
            || WARNINGS.iter().any(|item| matches(query, item.keywords))
    },
    content,
};

const MANAGERS: &[(Kind, &str)] = &[
    (
        Kind::Hosts,
        "manage trusted ssh host fingerprints keys known_hosts 管理已信任的 ssh 主机指纹 主机密钥",
    ),
    #[cfg(windows)]
    (
        Kind::Credentials,
        "manage clear saved ssh credentials passwords private key passphrases 管理和清除已保存的 ssh 凭据 已保存的凭据 密码 私钥口令",
    ),
];

struct Warning {
    label: &'static str,
    keywords: &'static str,
    field: fn(&mut Confirmations) -> &mut bool,
}

const FILE_WARNING: &str = "confirm before closing a session editor unsaved remote files edits 关闭会话前确认 编辑器 远程文件有未保存的修改 未保存文件";
const WARNINGS: &[Warning] = &[
    Warning {
        label: "A command may still be running",
        keywords: "confirm before closing a session running commands 关闭会话前确认 命令可能仍在运行 运行命令",
        field: |s| &mut s.running_command,
    },
    Warning {
        label: "File transfers are queued or running",
        keywords: "confirm before closing a session pending unfinished file transfers 关闭会话前确认 存在未完成的文件传输 未完成传输",
        field: |s| &mut s.transfers,
    },
    Warning {
        label: "A remote file has unsaved changes",
        keywords: FILE_WARNING,
        field: |s| &mut s.unsaved_file,
    },
];

fn content<'a>(
    _: &'a Workspace,
    dialog: &'a Dialog,
    _: f32,
    query: &str,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let mut body = column![].spacing(14).width(Length::Fill);
    for &(kind, keywords) in MANAGERS {
        if matches(query, keywords) {
            body = body.push(
                row![
                    interface_text(kind.title()).width(Length::Fill),
                    button(interface_text(tr("Manage…")))
                        .style(quiet)
                        .padding([6, 10])
                        .on_press(message(Action::Manage(kind)))
                ]
                .align_y(Alignment::Center)
                .spacing(8),
            );
        }
    }
    if query.is_empty() {
        body = body.push(horizontal_rule(colors.rule));
    }
    let mut warnings = WARNINGS
        .iter()
        .filter(|item| matches(query, item.keywords))
        .peekable();
    if warnings.peek().is_some() {
        body = body.push(interface_text(tr("Confirm before closing")).color(colors.ink));
    }
    for item in warnings {
        let mut settings = dialog.draft.confirmations;
        let checked = *(item.field)(&mut settings);
        body = body.push(toggle(tr(item.label), checked, move |enabled| {
            let mut changed = settings;
            *(item.field)(&mut changed) = enabled;
            message(Action::EditConfirmations(changed))
        }));
    }
    if !dialog.draft.confirmations.unsaved_file && matches(query, FILE_WARNING) {
        body = body.push(
            interface_text(tr(
                "Closing the editor or session will discard unsaved changes without asking.",
            ))
            .color(colors.validation)
            .size(12),
        );
    }
    if query.is_empty() {
        body = body.push(
            interface_text(tr(
                "SSH host key changes and remote save conflicts are always checked.",
            ))
            .color(colors.secondary)
            .size(12),
        );
    }
    body.into()
}

pub(super) fn manager<'a>(manager: &'a Manager, colors: &'static Colors) -> Element<'a, Message> {
    let (placeholder, empty) = match manager.kind {
        Kind::Hosts => (
            tr("Search hosts or fingerprints"),
            tr("No trusted SSH hosts"),
        ),
        #[cfg(windows)]
        Kind::Credentials => (
            tr("Search connections or accounts"),
            tr("No saved SSH credentials"),
        ),
    };
    let input = text_input(placeholder, &manager.query)
        .id(SEARCH)
        .font(UI_FONT)
        .size(interface_font_size())
        .padding([6, 8])
        .style(connection_input)
        .on_input(|value| message(Action::FilterEntries(value)));
    let mut list = column![].spacing(10).padding(Padding::default().right(12));
    let mut count = 0;
    for (index, entry) in manager.visible() {
        if count > 0 {
            list = list.push(horizontal_rule(colors.rule));
        }
        count += 1;
        list = list.push(
            column![
                toggle(&entry.title, entry.selected, move |checked| {
                    message(Action::SelectEntry(index, checked))
                }),
                container(
                    interface_text(&entry.detail)
                        .wrapping(text::Wrapping::WordOrGlyph)
                        .color(colors.secondary)
                        .size(12)
                )
                .padding(Padding::default().left(24))
            ]
            .spacing(5),
        );
    }
    if count == 0 {
        list = list.push(
            interface_text(if manager.entries.is_empty() {
                empty
            } else {
                tr("No matching entries")
            })
            .color(colors.secondary),
        );
    }
    let mut header = row![input].align_y(Alignment::Center).spacing(10);
    if count > 0 {
        header = header.push(toggle(
            tr("Select all"),
            manager.selected() == count,
            |checked| message(Action::SelectVisible(checked)),
        ));
    }
    column![header, pane_scroll(list).id(CONTENT)]
        .height(Length::Fill)
        .spacing(14)
        .into()
}

pub(super) fn confirm_removal(
    kind: Kind,
    count: usize,
    colors: &'static Colors,
) -> Element<'static, Message> {
    let description = match kind {
        Kind::Hosts => tr_format!(
            "Remove {count} trusted host key(s) now? Existing sessions will stay connected. Verify the fingerprint on the next new SSH connection.",
            "立即移除 {count} 条主机信任记录？现有会话将保持连接，下次新建 SSH 连接时需重新核对指纹。"
        ),
        #[cfg(windows)]
        Kind::Credentials => tr_format!(
            "Clear {count} saved credential(s) from Windows now? Connections and private key files will be kept. Active sessions will stay connected.",
            "立即从 Windows 清除 {count} 条已保存的凭据？连接配置和私钥文件会保留，现有会话将保持连接。"
        ),
    };
    let cancel = message(Action::Close);
    editor::dialog_panel(
        kind.title(),
        column![
            interface_text(description),
            editor::dialog_actions(
                tr("Remove"),
                Some(message(Action::ConfirmRemoval)),
                cancel.clone(),
                danger,
            )
        ]
        .spacing(16),
        460,
        cancel,
        colors,
    )
}
