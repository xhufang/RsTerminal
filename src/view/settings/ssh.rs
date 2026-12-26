use iced::widget::column;
use iced::{Element, Length};

use super::controls::{Choice, choice, number};
use super::{PageView, horizontal_rule, matches, message, toggle};
use crate::Message;
use crate::i18n::tr;
use crate::model::Workspace;
use crate::model::settings::{Action, Dialog, Page};
use crate::storage::{RetryInterval, SshSettings};
use crate::style::{Colors, interface_text};

pub(super) const PAGE: PageView = PageView {
    id: Page::Ssh,
    title: "SSH",
    alias: "ssh 连接 ssh连接",
    has_match: |query| {
        [
            TIMEOUT, INTERVAL, MISSED, AUTO, ATTEMPTS, DELAY, DIRECTORY, OUTPUT, SEPARATOR,
        ]
        .iter()
        .any(|keywords| matches(query, keywords))
    },
    content,
};

const TIMEOUT: &str = "ssh network operation timeout seconds 网络操作超时时间 网络超时 秒";
const INTERVAL: &str = "ssh keepalive heartbeat interval seconds 心跳间隔 保活 秒";
const MISSED: &str = "ssh maximum missed keepalives heartbeat 心跳最大失败次数 保活";
const AUTO: &str = "ssh automatically reconnect after disconnect network interruption 网络中断后自动重连 连接断开后自动重连 重新连接";
const ATTEMPTS: &str = "ssh maximum auto reconnect attempts 自动重连最大次数 重试次数";
const DELAY: &str =
    "ssh auto reconnect interval retry delay increasing fixed 自动重连间隔 递增等待 固定";
const DIRECTORY: &str = "ssh restore working directory after reconnect 重连后恢复工作目录 路径";
const OUTPUT: &str = "ssh keep terminal output after reconnect 重连后保留终端输出";
const SEPARATOR: &str = "ssh show separator on reconnect 重连时显示分隔提示 分隔线";

fn edit(settings: SshSettings) -> Message {
    message(Action::EditSsh(settings))
}

fn content<'a>(
    _: &'a Workspace,
    dialog: &'a Dialog,
    width: f32,
    query: &str,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let draft = dialog.draft.ssh;
    let mut body = column![].spacing(12).width(Length::Fill);
    let hint = |label: &'static str| interface_text(tr(label)).size(12).color(colors.secondary);
    if matches(query, TIMEOUT) {
        body = body.push(number(
            tr("Network timeout (seconds)"),
            draft.timeout_seconds,
            SshSettings::MAX_TIMEOUT,
            move |timeout_seconds| {
                edit(SshSettings {
                    timeout_seconds,
                    ..draft
                })
            },
        ));
    }
    if matches(query, INTERVAL) {
        body = body.push(number(
            tr("Keepalive interval (seconds)"),
            draft.keepalive_seconds,
            SshSettings::MAX_KEEPALIVE,
            move |keepalive_seconds| {
                edit(SshSettings {
                    keepalive_seconds,
                    ..draft
                })
            },
        ));
    }
    if matches(query, MISSED) {
        body = body.push(number(
            tr("Maximum missed keepalives"),
            draft.keepalive_max,
            SshSettings::MAX_MISSED,
            move |keepalive_max| {
                edit(SshSettings {
                    keepalive_max,
                    ..draft
                })
            },
        ));
    }
    if matches(query, INTERVAL) || matches(query, MISSED) {
        body = body.push(hint(
            "Keepalive changes take effect on new SSH connections.",
        ));
    }
    if query.is_empty() {
        body = body.push(horizontal_rule(colors.rule));
    }
    if matches(query, AUTO) {
        body = body.push(toggle(
            tr("Reconnect automatically after a network interruption"),
            draft.auto_reconnect,
            move |auto_reconnect| {
                edit(SshSettings {
                    auto_reconnect,
                    ..draft
                })
            },
        ));
    }
    if matches(query, ATTEMPTS) {
        body = body.push(number(
            tr("Maximum reconnect attempts"),
            draft.max_attempts,
            SshSettings::MAX_ATTEMPTS,
            move |max_attempts| {
                edit(SshSettings {
                    max_attempts,
                    ..draft
                })
            },
        ));
    }
    if matches(query, DELAY) {
        body = body.push(choice(
            tr("Reconnect interval"),
            &[
                Choice("Increasing", RetryInterval::Increasing),
                Choice("5 seconds", RetryInterval::FiveSeconds),
                Choice("10 seconds", RetryInterval::TenSeconds),
                Choice("30 seconds", RetryInterval::ThirtySeconds),
                Choice("1 minute", RetryInterval::OneMinute),
            ],
            draft.retry_interval,
            width,
            move |retry_interval| {
                edit(SshSettings {
                    retry_interval,
                    ..draft
                })
            },
        ));
        if draft.retry_interval == RetryInterval::Increasing {
            body = body.push(hint(
                "Start at 2 seconds and double the delay up to 60 seconds.",
            ));
        }
    }
    if query.is_empty() {
        body = body.push(horizontal_rule(colors.rule));
    }
    if matches(query, DIRECTORY) {
        body = body.push(toggle(
            tr("Restore the working directory after reconnecting"),
            draft.restore_directory,
            move |restore_directory| {
                edit(SshSettings {
                    restore_directory,
                    ..draft
                })
            },
        ));
    }
    if matches(query, OUTPUT) {
        body = body.push(toggle(
            tr("Keep terminal output after reconnecting"),
            draft.keep_output,
            move |keep_output| {
                edit(SshSettings {
                    keep_output,
                    ..draft
                })
            },
        ));
    }
    if matches(query, SEPARATOR) {
        body = body.push(toggle(
            tr("Show a separator when reconnecting"),
            draft.show_separator,
            move |show_separator| {
                edit(SshSettings {
                    show_separator,
                    ..draft
                })
            },
        ));
    }
    body.into()
}
