use std::fmt;
use std::time::{Duration, Instant};

use iced::widget::{
    button, checkbox, column, container, pick_list, row, scrollable, space, text_input, tooltip,
};
use iced::{Alignment, Element, Length, border};
use uuid::Uuid;

use super::{clipped_text, control, editor, files::size_label, horizontal_rule};
use crate::Message;
use crate::i18n::{tr, tr_format};
use crate::icons::Icon;
use crate::model::Workspace;
use crate::model::tunnels::{
    Action, ConnectionTest, Dialog, Draft, Field, Manager, Phase, State, Target, TestStatus,
};
use crate::storage::{Connection, Tunnel, TunnelKind, authority};
use crate::style::*;

fn message(action: Action) -> Message {
    Message::Tunnel(action)
}

#[derive(Clone, PartialEq, Eq)]
struct Choice(usize, String);

impl fmt::Display for Choice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.1)
    }
}

pub(super) fn toolbar_button(
    manager: &Manager,
    colors: &'static Colors,
    compact: bool,
) -> Element<'static, Message> {
    let states = &manager.states;
    let skipped = manager.skipped;
    let mut listening = 0;
    let mut degraded = 0;
    let mut reconnecting = 0;
    let mut failed = 0;
    for state in states.values() {
        match state {
            State::Failed(_) => failed += 1,
            State::Reconnecting { .. } => reconnecting += 1,
            State::Active { .. } if state.listening() => {
                listening += 1;
                if state.needs_attention() {
                    degraded += 1;
                }
            }
            State::Active { attempt, .. } if *attempt > 0 => reconnecting += 1,
            _ => {}
        }
    }
    let mut details = tr_format!(
        "SSH tunnels · {listening} listening",
        "SSH 隧道 · {listening} 个正在监听"
    );
    for (count, status) in [
        (degraded, tr("degraded")),
        (reconnecting, tr("reconnecting")),
        (failed, tr("failed")),
        (skipped, tr("skipped")),
    ] {
        if count > 0 {
            details.push_str(&format!(" · {count} {status}"));
        }
    }
    let color = if degraded + failed + skipped > 0 {
        colors.validation
    } else if listening < states.len() {
        colors.accent
    } else if listening > 0 {
        colors.online
    } else {
        details = tr("Manage SSH tunnels").into();
        colors.ink
    };
    let label = if skipped > 0 && states.is_empty() {
        tr("Tunnels (!)").to_owned()
    } else if states.is_empty() {
        tr("Tunnels").to_owned()
    } else {
        tr_format!("Tunnels ({listening})", "隧道 ({listening})")
    };
    let mut content = row![Icon::Link.draw(color).width(17).height(17)];
    if !compact {
        content = content.push(interface_text(label).color(interface_ink(color)));
    }
    let action = button(content.spacing(7).align_y(Alignment::Center))
        .padding([6, 8])
        .style(quiet)
        .on_press(message(Action::Open(None)));
    tooltip(
        action,
        interface_text(details).size(12).color(colors.tooltip_ink),
        tooltip::Position::Bottom,
    )
    .delay(Duration::from_millis(400))
    .padding(6)
    .gap(4)
    .style(move |_| container::Style {
        border: border::rounded(4),
        ..surface(colors.tooltip)
    })
    .into()
}

pub(super) fn center<'a>(
    state: &'a Workspace,
    dialog: &'a Dialog,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let connection = &state.profiles[dialog.profile].connection;
    if let Some(test) = dialog.socks_test() {
        return socks_test(connection, test, colors);
    }
    if let Some(draft) = &dialog.draft {
        return form(connection, draft, dialog, colors);
    }
    if let Some(id) = dialog.deleting
        && let Some(rule) = connection.tunnels.iter().find(|rule| rule.id == id)
    {
        let mut content = column![
            interface_text(tr_format!(
                "Remove {} from {}?",
                "从“{1}”中移除“{0}”？",
                rule.name,
                connection.name
            )),
            interface_text(route(rule)).color(colors.secondary),
        ]
        .spacing(12);
        if let Some(error) = &dialog.error {
            content = content.push(interface_text(error).color(colors.error));
        }
        return editor::dialog(
            tr("Delete SSH tunnel?"),
            content.push(editor::dialog_actions(
                tr("Delete"),
                Some(message(Action::ConfirmDelete)),
                message(Action::Cancel),
                danger,
            )),
            460,
            message(Action::Cancel),
            colors,
        );
    }

    let manager = &state.tunnels;
    let choices: Vec<_> = state
        .profiles
        .iter()
        .enumerate()
        .map(|(index, profile)| {
            let conn = &profile.connection;
            let running = conn
                .tunnels
                .iter()
                .filter(|rule| manager.states.get(&rule.id).is_some_and(State::listening))
                .count();
            let mut label = format!("{}  ·  {}", conn.name, conn.address());
            if running > 0 {
                label.push_str(&tr_format!(
                    "  ·  {running} listening",
                    "  ·  {running} 个正在监听"
                ));
            }
            if manager.needs_attention(conn) {
                label.push_str(tr("  ·  Check tunnels"));
            }
            Choice(index, label)
        })
        .collect();
    let current = choices[dialog.profile].clone();
    let selector = pick_list(choices, Some(current), |choice: Choice| {
        message(Action::Select(choice.0))
    })
    .width(Length::Fill)
    .padding([6, 8])
    .text_size(interface_font_size())
    .font(UI_FONT)
    .menu_style(group_menu);
    let toolbar = row![
        selector,
        button(interface_text(tr("New tunnel")))
            .padding([7, 12])
            .style(accent)
            .on_press(message(Action::Add)),
    ]
    .align_y(Alignment::Center)
    .spacing(12);
    let mut list = column![].spacing(12);
    if !connection.invalid_tunnels.is_empty() {
        let count = connection.invalid_tunnels.len();
        let rules = if count == 1 { "rule" } else { "rules" };
        list = list.push(
            interface_text(tr_format!(
                "Skipped {count} invalid or duplicate tunnel {rules}. Saving preserves the original data in invalid_tunnels in connections.json.",
                "已跳过 {count} 条无效或重复的隧道规则。保存时，原始数据将保留在 connections.json 的 invalid_tunnels 字段中。"
            ))
            .color(colors.validation),
        );
    }
    if connection.tunnels.is_empty() {
        list = list.push(
            interface_text(tr("Choose Local to access a service from this PC, Remote to access one from the SSH server, or Dynamic to set up a SOCKS5 proxy."))
                .color(colors.secondary),
        );
    }
    for rule in &connection.tunnels {
        list = list.push(horizontal_rule(colors.rule)).push(tunnel_row(
            rule,
            manager.states.get(&rule.id),
            dialog,
            colors,
        ));
    }
    let content = column![
        toolbar,
        interface_text(
            tr("Tunnels stay open after you close a tab and reconnect after network interruptions. Listening means the port is open. Active means a client is connected.")
        )
        .color(colors.secondary),
        scrollable(list)
            .width(Length::Fill)
            .height(Length::Shrink)
            .spacing(8)
            .style(scroll_thumb),
    ]
    .spacing(12);
    editor::dialog_panel(
        tr("SSH tunnels"),
        content,
        760,
        message(Action::Cancel),
        colors,
    )
}

fn route(rule: &Tunnel) -> String {
    let listener = rule.listener();
    match &rule.destination {
        Some((host, port)) => {
            let target = authority(host, *port);
            if rule.kind == TunnelKind::Remote {
                tr_format!(
                    "SSH server {listener}  →  This PC  →  {target}",
                    "SSH 服务器 {listener}  →  本机  →  {target}"
                )
            } else {
                tr_format!(
                    "This PC {listener}  →  SSH server  →  {target}",
                    "本机 {listener}  →  SSH 服务器  →  {target}"
                )
            }
        }
        None => tr_format!(
            "This PC {listener}  →  SOCKS5 proxy via SSH",
            "本机 {listener}  →  通过 SSH 建立的 SOCKS5 代理"
        ),
    }
}

fn tunnel_row<'a>(
    rule: &'a Tunnel,
    state: Option<&'a State>,
    dialog: &'a Dialog,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let id = rule.id;
    let mut stats = None;
    let mut notice = None;
    let (status, color) = match state {
        Some(State::Active {
            handle,
            phase,
            attempt,
        }) => {
            let (count, sent, received, error) = handle.stats.snapshot();
            stats = Some(tr_format!(
                "Connections {count}     Sent {}     Received {}",
                "连接数 {count}     已发送 {}     已接收 {}",
                size_label(sent),
                size_label(received)
            ));
            if handle.stopping() {
                (tr("Stopping…"), colors.secondary)
            } else if *phase == Phase::Connecting {
                if *attempt > 0 {
                    (tr("Reconnecting…"), colors.accent)
                } else {
                    (tr("Connecting…"), colors.accent)
                }
            } else if *phase == Phase::Starting {
                (tr("Starting…"), colors.accent)
            } else if let Some(error) = error {
                notice = Some(tr_format!(
                    "Still listening. Last forwarding error: {error}",
                    "仍在监听。上次转发错误为 {error}"
                ));
                (tr("Degraded"), colors.validation)
            } else if count > 0 {
                (tr("Connected"), colors.online)
            } else {
                (tr("Listening"), colors.accent)
            }
        }
        Some(State::Reconnecting {
            reason,
            retry_at,
            attempt,
        }) => {
            let seconds = retry_at
                .saturating_duration_since(Instant::now())
                .as_secs_f32()
                .ceil();
            notice = Some(tr_format!(
                "{reason}. Retry {attempt} in {seconds} s.",
                "{reason}。将在 {seconds} 秒后进行第 {attempt} 次重试。"
            ));
            (tr("Reconnecting"), colors.accent)
        }
        Some(State::Failed(error)) => {
            notice = Some(error.clone());
            (tr("Failed"), colors.error)
        }
        None => (tr("Stopped"), colors.secondary),
    };
    let active = state.is_some_and(State::active);
    let stopping = matches!(state, Some(State::Active { handle, .. }) if handle.stopping());
    let mut header = row![
        container(space().width(9).height(9)).style(move |_| container::Style {
            border: border::rounded(5),
            ..surface(color)
        }),
        clipped_text(interface_text(&rule.name).color(colors.ink)),
        interface_text(tr(rule.kind.name())).color(colors.secondary),
        interface_text(status).color(color),
    ]
    .align_y(Alignment::Center)
    .spacing(9);
    if rule.auto_start {
        header = header.push(interface_text(tr("Auto")).color(colors.accent));
    }
    if !active {
        header = header
            .push(control(
                Icon::Edit,
                colors.tool,
                26,
                26,
                message(Action::Edit(id)),
                tr("Edit tunnel"),
                quiet,
            ))
            .push(control(
                Icon::Trash,
                colors.tool,
                26,
                26,
                message(Action::Delete(id)),
                tr("Delete tunnel"),
                quiet,
            ));
    }
    if matches!(state, Some(State::Reconnecting { .. })) {
        header = header.push(
            button(interface_text(tr("Retry now")))
                .padding([5, 7])
                .style(quiet)
                .on_press(message(Action::Start(id))),
        );
    }
    let action = if active {
        Action::Stop(id)
    } else {
        Action::Start(id)
    };
    header = header.push(
        button(interface_text(if active {
            tr("Stop")
        } else {
            tr("Start")
        }))
        .padding([5, 12])
        .style(if active { quiet } else { accent })
        .on_press_maybe((!stopping).then(|| message(action))),
    );
    let path = row![
        interface_text(route(rule))
            .width(Length::Fill)
            .color(colors.secondary),
        control(
            Icon::Copy,
            colors.tool,
            26,
            24,
            message(Action::Copy(id)),
            tr("Copy listening address"),
            quiet
        ),
        test_button(dialog, Some(id)),
    ]
    .align_y(Alignment::Center)
    .spacing(6);
    let mut row = column![header, path].spacing(4);
    if let Some(stats) = stats {
        row = row.push(interface_text(stats).color(colors.secondary));
    }
    if let Some(error) = notice {
        row = row.push(interface_text(error).color(colors.validation));
    }
    if let Some(test) = dialog.test.as_ref().filter(|test| test.rule == Some(id))
        && let Some(result) = test_message(test, colors)
    {
        row = row.push(result);
    }
    row.into()
}

fn test_button(dialog: &Dialog, rule: Option<Uuid>) -> Element<'static, Message> {
    let running = dialog.testing();
    let cancel = running && dialog.test.as_ref().is_some_and(|test| test.rule == rule);
    button(interface_text(if cancel {
        tr("Cancel test")
    } else {
        tr("Test connection")
    }))
    .padding([6, 10])
    .style(quiet)
    .on_press_maybe(if cancel {
        Some(message(Action::CancelTest))
    } else {
        (!running).then(|| message(Action::Test(rule)))
    })
    .into()
}

fn test_message<'a>(
    test: &'a ConnectionTest,
    colors: &'static Colors,
) -> Option<Element<'a, Message>> {
    let remote = test.kind == TunnelKind::Remote;
    let text = match &test.status {
        TestStatus::Idle => return None,
        TestStatus::Running(_) => interface_text(if remote {
            tr("Testing the destination from this PC…")
        } else {
            tr("Testing the destination via SSH…")
        })
        .color(colors.secondary),
        TestStatus::Reached(elapsed) => {
            let latency = if elapsed.as_millis() == 0 {
                "<1 ms".to_owned()
            } else {
                format!("{} ms", elapsed.as_millis())
            };
            let detail = if remote {
                tr_format!(
                    "TCP destination reachable from this PC · {latency}. SSH listener not tested.",
                    "本机可连接到 TCP 目标 · {latency}。未测试 SSH 监听端口。"
                )
            } else {
                tr_format!(
                    "TCP destination reachable via SSH · {latency}",
                    "通过 SSH 可连接到 TCP 目标 · {latency}"
                )
            };
            interface_text(detail).color(colors.online)
        }
        TestStatus::Unverified(reason) => interface_text(tr_format!(
            "Destination not tested. {reason}",
            "未测试目标地址。{reason}"
        ))
        .color(colors.validation),
        TestStatus::Failed(reason) => interface_text(reason).color(colors.error),
    };
    Some(text.into())
}

fn tunnel_input<'a>(
    field: Field,
    hint: &'static str,
    value: &'a str,
    submit: Option<Message>,
) -> Element<'a, Message> {
    text_input(hint, value)
        .id(field.id())
        .font(UI_FONT)
        .size(interface_font_size())
        .padding([6, 8])
        .style(connection_input)
        .on_input(move |value| message(Action::Change(field, value)))
        .on_submit_maybe(submit)
        .into()
}

fn destination_fields<'a>(
    target: &'a Target,
    label: &'static str,
    submit: Option<Message>,
) -> Element<'a, Message> {
    row![
        editor::labeled(
            label,
            tunnel_input(
                Field::Host,
                tr("Hostname or IP"),
                &target.host,
                submit.clone()
            )
        ),
        editor::labeled(
            tr("Destination port"),
            tunnel_input(Field::Port, "8080", &target.port, submit)
        )
        .width(134),
    ]
    .spacing(12)
    .into()
}

fn socks_test<'a>(
    connection: &Connection,
    test: &'a ConnectionTest,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let submit = (!test.running()).then(|| message(Action::RunTest));
    let mut content = column![
        interface_text(format!("{}  ·  {}", connection.name, connection.address())),
        interface_text(tr(
            "Choose a temporary TCP destination for this test. It won’t be saved with the proxy."
        ))
        .color(colors.secondary),
        destination_fields(
            &test.target,
            tr("Destination host as seen by the SSH server"),
            submit
        ),
    ]
    .spacing(12);
    if let Some(result) = test_message(test, colors) {
        content = content.push(result);
    }
    let (label, action) = if test.running() {
        (tr("Cancel test"), Action::CancelTest)
    } else {
        (tr("Test connection"), Action::RunTest)
    };
    let actions = row![
        space().width(Length::Fill),
        button(interface_text(tr("Back")))
            .padding([7, 10])
            .style(quiet)
            .on_press(message(Action::Cancel)),
        button(interface_text(label))
            .padding([7, 10])
            .style(accent)
            .on_press(message(action)),
    ]
    .spacing(8);
    editor::dialog(
        tr("Test SOCKS5 destination"),
        content.push(actions),
        540,
        message(Action::Cancel),
        colors,
    )
}

fn form<'a>(
    connection: &Connection,
    draft: &'a Draft,
    dialog: &'a Dialog,
    colors: &'static Colors,
) -> Element<'a, Message> {
    use TunnelKind::*;
    let save = (!dialog.testing()).then(|| message(Action::Save { start: false }));
    let mut types = row![].spacing(6);
    for (kind, label) in [
        (Local, tr("Local")),
        (Remote, tr("Remote")),
        (Dynamic, tr("Dynamic · SOCKS5")),
    ] {
        types = types.push(
            button(interface_text(label))
                .padding([6, 12])
                .style(if draft.kind == kind { selected } else { quiet })
                .on_press(message(Action::Kind(kind))),
        );
    }
    let (help, listener, placeholder) = match draft.kind {
        Local => (
            tr(
                "Let apps on this PC reach a service through the SSH server. If the service runs on that server, use 127.0.0.1 as the destination host.",
            ),
            tr("Local port"),
            "18080",
        ),
        Remote => (
            tr(
                "Let apps on the SSH server reach a service through this PC. For a service running on this PC, leave the destination host as 127.0.0.1.",
            ),
            tr("Server port"),
            "18080",
        ),
        Dynamic => (
            tr(
                "Route an app through the SSH server using a local SOCKS5 proxy. Supports TCP connections without proxy authentication.",
            ),
            tr("Local port"),
            "1080",
        ),
    };
    let mut content = column![
        interface_text(format!("{}  ·  {}", connection.name, connection.address()))
            .color(colors.secondary),
        types,
        interface_text(help).color(colors.secondary),
        row![
            editor::labeled(
                tr("Name (optional)"),
                tunnel_input(
                    Field::Name,
                    tr("e.g. Development"),
                    &draft.name,
                    save.clone()
                )
            ),
            editor::labeled(
                listener,
                tunnel_input(Field::Listen, placeholder, &draft.listen, save.clone())
            )
            .width(134),
        ]
        .spacing(12),
    ]
    .spacing(12);
    if draft.kind != Dynamic {
        let host_label = if draft.kind == Local {
            tr("Destination host as seen by the SSH server")
        } else {
            tr("Destination host as seen by this PC")
        };
        content = content.push(destination_fields(&draft.target, host_label, save.clone()));
    }
    if let Ok(port) = draft.listen.trim().parse::<u16>()
        && port != 0
    {
        let hint = match draft.kind {
            Local => tr_format!(
                "Connect your app on this PC to 127.0.0.1:{port}.",
                "请将本机应用连接到 127.0.0.1:{port}。"
            ),
            Remote => tr_format!(
                "Connect the app on the SSH server to 127.0.0.1:{port}.",
                "请将 SSH 服务器上的应用连接到 127.0.0.1:{port}。"
            ),
            Dynamic => tr_format!(
                "Set your app’s SOCKS5 proxy to 127.0.0.1:{port}.",
                "请将应用的 SOCKS5 代理设为 127.0.0.1:{port}。"
            ),
        };
        content = content.push(interface_text(hint).color(colors.accent));
    }
    content = content.push(
        checkbox(draft.auto_start)
            .label(tr("Start automatically when an SSH session connects"))
            .font(UI_FONT)
            .text_size(interface_font_size())
            .size(14)
            .on_toggle(|checked| message(Action::AutoStart(checked))),
    );
    if let Some(test) = &dialog.test
        && let Some(result) = test_message(test, colors)
    {
        content = content.push(result);
    }
    if let Some(error) = &dialog.error {
        content = content.push(interface_text(error).color(colors.error));
    }
    let actions = row![
        test_button(dialog, None),
        space().width(Length::Fill),
        button(interface_text(tr("Cancel")))
            .padding([7, 10])
            .style(quiet)
            .on_press(message(Action::Cancel)),
        button(interface_text(tr("Save")))
            .padding([7, 10])
            .style(quiet)
            .on_press_maybe(save),
        button(interface_text(tr("Save and start")))
            .padding([7, 10])
            .style(accent)
            .on_press_maybe((!dialog.testing()).then(|| message(Action::Save { start: true }))),
    ]
    .spacing(8);
    editor::dialog(
        if draft.editing.is_some() {
            tr("Edit SSH tunnel")
        } else {
            tr("New SSH tunnel")
        },
        content.push(actions),
        590,
        message(Action::Cancel),
        colors,
    )
}
