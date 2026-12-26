use iced::widget::{button, column, container, row};
use iced::{Alignment, Element, Length};

use super::{PageView, horizontal_rule, matches, message};
use crate::Message;
use crate::i18n::tr;
use crate::icons::{Icon, project_logo};
use crate::model::Workspace;
#[cfg(windows)]
use crate::model::settings::about::Action as About;
use crate::model::settings::{Action, Dialog, Page};
use crate::style::*;

pub(super) const PAGE: PageView = PageView {
    id: Page::About,
    title: "About",
    alias: "关于",
    has_match: |query| {
        matches(query, VERSION) || LINKS.iter().any(|link| matches(query, link.keywords))
    },
    content,
};

const VERSION: &str = "rsterminal version check for updates 当前版本号 检查更新";

struct Link {
    label: &'static str,
    keywords: &'static str,
    icon: Icon,
    action: fn() -> Action,
}

const LINKS: &[Link] = &[
    #[cfg(windows)]
    Link {
        label: "Release notes",
        keywords: "github releases release notes changelog update 更新日志 版本记录",
        icon: Icon::Link,
        action: || Action::About(About::Releases),
    },
    #[cfg(windows)]
    Link {
        label: "GitHub repository",
        keywords: "github repository source code github 仓库 源代码",
        icon: Icon::Link,
        action: || Action::About(About::Repository),
    },
    Link {
        label: "Open source license",
        keywords: "open source license apache 2.0 开源许可证",
        icon: Icon::File,
        action: || Action::License,
    },
    #[cfg(windows)]
    Link {
        label: "Open configuration folder",
        keywords: "open configuration folder directory settings path 打开配置文件目录 配置目录",
        icon: Icon::FolderOpen,
        action: || Action::About(About::ConfigFolder),
    },
    #[cfg(windows)]
    Link {
        label: "Export diagnostics",
        keywords: "export copy diagnostic information diagnostics system info 导出诊断信息 复制系统信息",
        icon: Icon::Download,
        action: || Action::About(About::Diagnostics),
    },
];

fn content<'a>(
    _: &'a Workspace,
    _: &'a Dialog,
    _: f32,
    query: &str,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let mut body = column![].spacing(6).width(Length::Fill);
    if matches(query, VERSION) {
        #[cfg(windows)]
        let version = crate::update::CURRENT_VERSION;
        #[cfg(not(windows))]
        let version = env!("CARGO_PKG_VERSION");
        #[cfg(windows)]
        let platform = match std::env::consts::ARCH {
            "x86_64" => "Windows x64",
            "aarch64" => "Windows ARM64",
            _ => "Windows",
        };
        #[cfg(not(windows))]
        let platform = std::env::consts::OS;
        let identity = column![
            project_logo().width(64).height(64),
            interface_text("RsTerminal").size(21).color(colors.ink),
            interface_text(format!("v{version}  ·  {platform}"))
                .color(colors.secondary)
                .size(12),
        ]
        .align_x(Alignment::Center)
        .spacing(8);
        #[cfg(windows)]
        let identity = identity.push(
            button(interface_text(tr("Check for updates")))
                .padding([7, 14])
                .style(accent)
                .on_press(Message::CheckUpdate),
        );
        body = body.push(container(identity).center_x(Length::Fill).padding([8, 0]));
    }
    if query.is_empty() {
        body = body.push(horizontal_rule(colors.rule));
    }
    for link in LINKS.iter().filter(|link| matches(query, link.keywords)) {
        let label = row![
            container(link.icon.draw(colors.accent)).center_x(24),
            interface_text(tr(link.label)).width(Length::Fill),
            Icon::Right.draw(colors.secondary)
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        body = body.push(
            button(label)
                .style(quiet)
                .width(Length::Fill)
                .padding([9, 10])
                .on_press(message((link.action)())),
        );
    }
    body.into()
}

#[cfg(windows)]
pub(super) fn preview<'a>(report: &'a str, colors: &'static Colors) -> Element<'a, Message> {
    super::pane_scroll(
        column![
            interface_text(tr(
                "Only the information shown below is exported. The report is saved locally."
            ))
            .color(colors.secondary),
            interface_text(report)
                .size(13)
                .wrapping(iced::widget::text::Wrapping::WordOrGlyph),
        ]
        .spacing(16),
    )
    .id(super::CONTENT)
    .into()
}
