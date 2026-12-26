use iced::widget::{column, container};
use iced::{Element, Length, Padding};

use super::{PageView, matches, message, toggle};
use crate::Message;
use crate::i18n::tr;
use crate::model::Workspace;
use crate::model::settings::{Action, Dialog, GeneralSettings, Page};
use crate::style::{Colors, interface_text};

pub(super) const PAGE: PageView = PageView {
    id: Page::General,
    title: "General",
    alias: "常规",
    has_match: |query| ITEMS.iter().any(|item| matches(query, item.keywords)),
    content,
};

struct Item {
    label: &'static str,
    description: &'static str,
    keywords: &'static str,
    field: fn(&mut GeneralSettings) -> &mut bool,
}

const ITEMS: &[Item] = &[
    #[cfg(windows)]
    Item {
        label: "Check for updates on startup",
        description: "Notify me when a new version is available.",
        keywords: "check for updates on startup launch version 启动时检查更新 版本",
        field: |s| &mut s.check_updates,
    },
    Item {
        label: "Restore the last workspace",
        description: "Restore tabs and splits, reconnect SSH and reopen local shells. Start administrator shells manually.",
        keywords: "restore the last workspace startup tabs splits ssh sessions 恢复上次的工作区 恢复上次工作区 分屏 标签页 会话 重连",
        field: |s| &mut s.restore_workspace,
    },
    #[cfg(windows)]
    Item {
        label: "Minimize to tray on close",
        description: "Keep sessions running. Right-click the tray icon and choose Exit to quit.",
        keywords: "minimize to the system tray on close window background 关闭窗口时最小化到托盘 后台",
        field: |s| &mut s.close_to_tray,
    },
    #[cfg(windows)]
    Item {
        label: "Start with Windows",
        description: "Launch RsTerminal when you sign in to this Windows account.",
        keywords: "start with windows rsterminal when i sign in to windows login startup auto launch 随 windows 启动 开机自启动 登录 自动启动",
        field: |s| &mut s.start_on_login,
    },
];

fn content<'a>(
    _: &'a Workspace,
    dialog: &'a Dialog,
    _: f32,
    query: &str,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let mut body = column![].spacing(20).width(Length::Fill);
    for item in ITEMS.iter().filter(|item| matches(query, item.keywords)) {
        let mut settings = dialog.draft.general;
        let checked = *(item.field)(&mut settings);
        let control = toggle(tr(item.label), checked, move |enabled| {
            let mut changed = settings;
            *(item.field)(&mut changed) = enabled;
            message(Action::EditGeneral(changed))
        });
        let hint = interface_text(tr(item.description))
            .size(12)
            .color(colors.secondary);
        body = body.push(
            column![
                control,
                container(hint).padding(Padding::default().left(24))
            ]
            .spacing(5),
        );
    }
    body.into()
}
