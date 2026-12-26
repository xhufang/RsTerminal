use iced::widget::{column, pick_list, row, text_input};
use iced::{Alignment, Element, Length};

use super::controls::{Choice, choice};
use super::{PageView, horizontal_rule, matches, message, toggle};
use crate::Message;
use crate::files::{ConflictChoice, FileSort};
use crate::i18n::tr;
use crate::model::Workspace;
use crate::model::settings::{Action, Dialog, Page, SftpEdit};
use crate::storage::SftpSettings;
use crate::style::*;

pub(super) const PAGE: PageView = PageView {
    id: Page::Sftp,
    title: "SFTP Transfers",
    alias: "sftp 文件传输（sftp） file transfer",
    has_match: |query| {
        [
            DOWNLOAD,
            FOLLOW,
            HIDDEN,
            FOLDERS,
            SORT,
            LIMIT,
            CONFLICT,
            DELETE,
            PERMISSIONS,
        ]
        .iter()
        .any(|keywords| matches(query, keywords))
    },
    content,
};

const DOWNLOAD: &str = "default download directory folder location path ask every time 默认下载目录 默认下载文件夹 路径 每次询问";
const FOLLOW: &str = "follow terminal directory for new connections 新连接默认跟随终端目录";
const HIDDEN: &str = "show hidden files folders dotfiles 显示隐藏文件和文件夹";
const FOLDERS: &str = "sort folders first directories 文件夹优先排列";
const SORT: &str = "default sort order file name modified date size type 默认排序方式 文件名 修改时间 大小 文件类型 最新优先 最大优先";
const LIMIT: &str =
    "maximum concurrent transfers tasks limit parallel 最大并发传输数 最大并发传输任务数";
const CONFLICT: &str = "file conflicts ask every time replace overwrite skip keep both 文件冲突处理 每次询问 替换 覆盖 跳过 保留两份";
const DELETE: &str =
    "confirm before deleting files folders delete 删除文件和文件夹前确认 删除文件前确认";
const PERMISSIONS: &str = "default new folder directory permissions mode octal chmod 新建目录默认权限 新建文件夹的默认权限 八进制";

fn edit(change: SftpEdit) -> Message {
    message(Action::EditSftp(change))
}

fn content<'a>(
    _: &'a Workspace,
    dialog: &'a Dialog,
    width: f32,
    query: &str,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let settings = &dialog.draft.sftp;
    let listing = settings.listing;
    let mut body = column![].spacing(14).width(Length::Fill);
    let warning = |label: &'static str| interface_text(label).size(12).color(colors.validation);
    if matches(query, DOWNLOAD) {
        body = body.push(download_folder(settings, width, colors));
    }
    if matches(query, LIMIT) {
        let limit = pick_list(
            (1..=SftpSettings::MAX_CONCURRENT).collect::<Vec<_>>(),
            Some(settings.max_concurrent),
            |limit| edit(SftpEdit::MaxConcurrent(limit)),
        )
        .width(94)
        .padding([6, 8])
        .text_size(interface_font_size())
        .font(UI_FONT)
        .menu_style(group_menu);
        body = body.push(
            column![
                row![
                    interface_text(tr("Maximum concurrent transfers")).width(Length::Fill),
                    limit
                ]
                .align_y(Alignment::Center)
                .spacing(8),
                interface_text(tr(
                    "Across all connections. Each SSH connection runs one transfer at a time."
                ))
                .size(12)
                .color(colors.secondary),
            ]
            .spacing(4),
        );
    }
    if matches(query, CONFLICT) {
        body = body.push(choice(
            tr("File conflicts"),
            &[
                Choice("Ask every time", None),
                Choice("Skip", Some(ConflictChoice::Skip)),
                Choice("Keep both", Some(ConflictChoice::KeepBoth)),
                Choice("Replace", Some(ConflictChoice::Replace)),
            ],
            settings.conflict,
            width,
            |choice| edit(SftpEdit::Conflict(choice)),
        ));
        if settings.conflict == Some(ConflictChoice::Replace) {
            body = body.push(warning(
                tr("Uploads and downloads will overwrite files without asking. RsTerminal will still ask if it cannot replace a file safely."),
            ));
        }
    }
    if query.is_empty() {
        body = body.push(horizontal_rule(colors.rule));
    }
    if matches(query, FOLLOW) {
        body = body.push(toggle(
            tr("Follow terminal directory for new connections"),
            settings.follow_terminal_directory,
            |enabled| edit(SftpEdit::FollowDirectory(enabled)),
        ));
    }
    if matches(query, HIDDEN) {
        body = body.push(toggle(
            tr("Show hidden files and folders"),
            listing.show_hidden,
            |enabled| edit(SftpEdit::ShowHidden(enabled)),
        ));
    }
    if matches(query, FOLDERS) {
        body = body.push(toggle(
            tr("Sort folders first"),
            listing.folders_first,
            |enabled| edit(SftpEdit::FoldersFirst(enabled)),
        ));
    }
    if matches(query, SORT) {
        body = body.push(choice(
            tr("Default sort order"),
            &[
                Choice("File name", FileSort::Name),
                Choice("Newest first", FileSort::Modified),
                Choice("Largest first", FileSort::Size),
                Choice("File type", FileSort::Type),
            ],
            listing.sort_by,
            width,
            |sort| edit(SftpEdit::SortBy(sort)),
        ));
    }
    if query.is_empty() {
        body = body.push(horizontal_rule(colors.rule));
    }
    if matches(query, DELETE) {
        body = body.push(toggle(
            tr("Confirm before deleting files and folders"),
            settings.confirm_delete,
            |enabled| edit(SftpEdit::ConfirmDelete(enabled)),
        ));
        if !settings.confirm_delete {
            body = body.push(warning(tr(
                "Delete permanently removes selected items and all folder contents immediately.",
            )));
        }
    }
    if matches(query, PERMISSIONS) {
        let mode = text_input("0755", &settings.directory_permissions)
            .width(94)
            .padding([6, 8])
            .font(UI_FONT)
            .size(interface_font_size())
            .style(connection_input)
            .on_input(|value| edit(SftpEdit::DirectoryPermissions(value)));
        let permissions = crate::files::directory_mode(&settings.directory_permissions);
        let preview = permissions.map_or_else(|| "—".into(), crate::view::files::permissions_label);
        let controls = row![
            mode,
            interface_text(preview).color(colors.secondary).width(84)
        ]
        .align_y(Alignment::Center)
        .spacing(10);
        let label = interface_text(tr("Default permissions for new folders"));
        body = if width < 480.0 {
            body.push(column![label, controls].spacing(6))
        } else {
            body.push(row![label.width(Length::Fill), controls].align_y(Alignment::Center))
        };
        if permissions.is_none() {
            body = body.push(warning(tr("Enter 3 or 4 octal digits, for example 0755.")));
        }
    }
    body.into()
}

#[cfg(windows)]
fn download_folder<'a>(
    settings: &'a SftpSettings,
    width: f32,
    colors: &'static Colors,
) -> Element<'a, Message> {
    use std::time::Duration;

    use iced::border;
    use iced::widget::{button, container, responsive, text, tooltip};

    use crate::file_dialog::SettingsFolder;
    use crate::icons::Icon;
    use crate::view::{clipped_text, vertical_rule};

    let choose = || message(Action::ChooseFolder(SettingsFolder::Downloads));
    let folder = settings.download_folder.as_deref();
    let ask = toggle(tr("Ask every time"), folder.is_none(), move |enabled| {
        if enabled {
            edit(SftpEdit::DownloadFolder(None))
        } else {
            choose()
        }
    });
    let value = responsive(move |size| {
        let Some(path) = folder else {
            return clipped_text(interface_text(tr("Choose folder…")).color(colors.secondary));
        };
        let label = folder_label(&path.to_string_lossy(), size.width);
        clipped_text(interface_text(label).color(colors.ink))
    });
    let field = button(
        row![
            container(value)
                .width(Length::Fill)
                .height(interface_font_size() + 5.0),
            vertical_rule(colors.rule, 16),
            Icon::FolderOpen.draw(colors.accent).width(16).height(16),
        ]
        .spacing(10)
        .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .padding([7, 10])
    .style(move |theme, status| {
        let edge = match status {
            button::Status::Hovered | button::Status::Pressed => colors.focus,
            _ => colors.rule,
        };
        let mut style = quiet(theme, status);
        style.background.get_or_insert(colors.window.into());
        style.border = border::rounded(5).width(1).color(edge);
        style
    })
    .on_press(choose());
    let field: Element<'a, Message> = if let Some(path) = folder {
        tooltip(
            field,
            container(
                interface_text(path.to_string_lossy())
                    .size(12)
                    .color(colors.tooltip_ink)
                    .wrapping(text::Wrapping::WordOrGlyph),
            )
            .max_width(440),
            tooltip::Position::Bottom,
        )
        .padding(6)
        .gap(4)
        .delay(Duration::from_millis(400))
        .style(move |_| container::Style {
            border: border::rounded(4),
            ..surface(colors.tooltip)
        })
        .into()
    } else {
        field.into()
    };
    let label = interface_text(tr("Download folder"));
    if width < 580.0 {
        column![
            row![label.width(Length::Fill), ask].align_y(Alignment::Center),
            field,
        ]
        .spacing(8)
        .into()
    } else {
        row![label, field, ask]
            .align_y(Alignment::Center)
            .spacing(14)
            .into()
    }
}

#[cfg(windows)]
fn folder_label(path: &str, width: f32) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

    // JetBrains Mono uses a 0.6 em advance. Keep the destination visible.
    let columns = (width / (interface_font_size() * 0.6)) as usize;
    if path.width() <= columns {
        return path.to_owned();
    }
    let mut remaining = columns.saturating_sub(1);
    let mut start = path.len();
    for (index, ch) in path.char_indices().rev() {
        let cells = ch.width().unwrap_or_default();
        if cells > remaining {
            break;
        }
        remaining -= cells;
        start = index;
    }
    let tail = &path[start..];
    let tail = tail.find('\\').map_or(tail, |index| &tail[index..]);
    format!("…{tail}")
}

#[cfg(not(windows))]
fn download_folder<'a>(
    settings: &'a SftpSettings,
    _: f32,
    _: &'static Colors,
) -> Element<'a, Message> {
    let path = settings
        .download_folder
        .as_deref()
        .and_then(|path| path.to_str())
        .unwrap_or_default();
    column![
        interface_text(tr("Default download folder")),
        text_input(tr("Ask every time"), path)
            .font(UI_FONT)
            .size(interface_font_size())
            .padding([6, 8])
            .style(connection_input)
            .on_input(|value| edit(SftpEdit::DownloadFolder(
                (!value.is_empty()).then(|| value.into()),
            ))),
    ]
    .spacing(6)
    .into()
}
