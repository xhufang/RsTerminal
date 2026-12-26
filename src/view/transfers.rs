use chrono::{DateTime, Local};
use iced::widget::{
    button, checkbox, column, keyed_column, progress_bar, row, scrollable, space, text,
};
use iced::{Alignment, Element, Length, border};

use super::{clipped_text, editor, files::size_label, horizontal_rule};
use crate::Message;
use crate::files::{ConflictChoice, TransferTotal};
use crate::i18n::{tr, tr_format, tr_write};
use crate::icons::Icon;
use crate::model::Workspace;
use crate::model::transfers::{
    Transfer, TransferAction as Action, TransferFilter, TransferManager, TransferState,
    TransferTitle,
};
use crate::style::{
    Colors, UI_FONT, accent, danger, interface_text, quiet, scroll_thumb, selected,
};

const TRANSFER_LIST: &str = "transfer-list";

pub(crate) fn scroll_transfers_to_top() -> iced::Task<Message> {
    use iced::widget::operation;
    operation::scroll_to(
        TRANSFER_LIST,
        operation::AbsoluteOffset {
            x: None,
            y: Some(0.0),
        },
    )
}

impl std::fmt::Display for TransferTitle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Item(name) => f.write_str(name),
            Self::Count(count) => tr_write!(f, "{count} items", "{count} 项"),
        }
    }
}

fn message(action: Action) -> Message {
    Message::Transfer(action)
}

fn progress_percent(task: &Transfer) -> Option<f32> {
    let bytes = task.progress.bytes;
    match task.progress.total {
        TransferTotal::Known(total) if total > 0 && bytes <= total => {
            Some((100.0 * bytes as f64 / total as f64) as f32)
        }
        _ => None,
    }
}

fn progress_label(task: &Transfer) -> (String, Option<f32>) {
    let bytes = task.progress.bytes;
    let sent = size_label(bytes);
    match (task.progress.total, progress_percent(task)) {
        (TransferTotal::Known(total), Some(percent)) => (
            format!("{sent} / {} · {}%", size_label(total), percent as u32),
            Some(percent),
        ),
        (TransferTotal::Scanning(count), _) => (
            tr_format!(
                "Scanning · {count} files · {sent}",
                "正在扫描 · {count} 个文件 · {sent}"
            ),
            None,
        ),
        (TransferTotal::Calculating, _) => (tr("Preparing…").into(), None),
        _ => (sent, None),
    }
}

pub(super) fn compact_status(
    manager: &TransferManager,
    colors: &'static Colors,
) -> Element<'static, Message> {
    let pending = manager.active.len();
    let (label, color) = if manager.active.iter().any(|task| task.conflict().is_some()) {
        (
            tr("Transfers · Review conflict").to_owned(),
            colors.validation,
        )
    } else if manager.new_failures > 0 {
        (
            tr_format!(
                "Transfers · {} failed",
                "文件传输 · {} 项失败",
                manager.new_failures
            ),
            colors.error,
        )
    } else if let Some(task) = manager
        .active
        .iter()
        .find(|task| matches!(task.state, TransferState::Running { .. }))
    {
        let progress = if matches!(task.state, TransferState::Running { cancel: None, .. }) {
            tr("Canceling…").to_owned()
        } else if let Some(percent) = progress_percent(task) {
            format!("{}%", percent as u32)
        } else {
            size_label(task.progress.bytes)
        };
        (
            tr_format!(
                "Transfers ({pending}) · {progress}",
                "文件传输（{pending}）· {progress}"
            ),
            colors.accent,
        )
    } else if pending > 0 {
        (
            tr_format!(
                "Transfers · {pending} queued",
                "文件传输 · {pending} 项排队中"
            ),
            colors.accent,
        )
    } else if manager.new_completions > 0 {
        (
            tr_format!(
                "Transfers · {} completed",
                "文件传输 · 已完成 {} 项",
                manager.new_completions
            ),
            colors.accent,
        )
    } else {
        (tr("Transfers").to_owned(), colors.accent)
    };
    button(interface_text(label).color(color))
        .padding([3, 8])
        .style(quiet)
        .on_press(message(Action::Open))
        .into()
}

pub(super) fn status(
    manager: &TransferManager,
    colors: &'static Colors,
) -> Element<'static, Message> {
    let waiting = manager
        .active
        .iter()
        .filter(|task| task.conflict().is_some())
        .count();
    let queued = manager
        .active
        .iter()
        .filter(|task| matches!(task.state, TransferState::Queued(_)))
        .count();
    let running = manager.active.len() - queued - waiting;
    let (title, color) = if waiting > 0 {
        (
            tr_format!(
                "{waiting} awaiting a conflict decision · {running} running · {queued} queued",
                "{waiting} 项等待处理冲突 · {running} 项进行中 · {queued} 项排队中"
            ),
            colors.validation,
        )
    } else if let Some(task) = manager
        .active
        .iter()
        .find(|task| matches!(task.state, TransferState::Running { .. }))
    {
        let status = if matches!(task.state, TransferState::Running { cancel: None, .. }) {
            tr("Canceling…").into()
        } else {
            progress_label(task).0
        };
        (
            tr_format!(
                "{running} running · {queued} queued   ·   {status}   ·   {} / {}",
                "{running} 项进行中 · {queued} 项排队中   ·   {status}   ·   {} / {}",
                task.host,
                task.title
            ),
            colors.ink,
        )
    } else if queued > 0 {
        (
            tr_format!("{queued} queued", "{queued} 项排队中"),
            colors.secondary,
        )
    } else if let Some(task) = manager.history.back() {
        let (label, color) = match &task.state {
            TransferState::Completed(_) => (tr("Completed"), colors.ink),
            TransferState::Failed(_) => (tr("Failed"), colors.error),
            _ => (tr("Canceled"), colors.secondary),
        };
        (
            format!("{label}   ·   {} / {}", task.host, task.title),
            color,
        )
    } else {
        (String::new(), colors.secondary)
    };
    let mut bar = row![
        interface_text(tr("Transfers")).color(colors.accent),
        clipped_text(interface_text(title).color(color)),
    ]
    .spacing(12)
    .align_y(Alignment::Center);
    if manager.new_completions > 0 && (!manager.active.is_empty() || manager.new_completions > 1) {
        bar = bar.push(
            interface_text(tr_format!(
                "{} completed",
                "已完成 {} 项",
                manager.new_completions
            ))
            .color(colors.secondary),
        );
    }
    if manager.new_failures > 0 {
        bar = bar.push(
            interface_text(tr_format!("{} failed", "{} 项失败", manager.new_failures))
                .color(colors.error),
        );
    }
    button(
        bar.push(
            interface_text(if waiting > 0 {
                tr("Review")
            } else {
                tr("Details")
            })
            .color(colors.accent),
        ),
    )
    .width(Length::Fill)
    .height(24)
    .padding([3, 4])
    .style(quiet)
    .on_press(message(Action::Open))
    .into()
}

pub(super) fn center<'a>(state: &'a Workspace, colors: &'static Colors) -> Element<'a, Message> {
    use TransferFilter::*;
    let manager = &state.transfers;
    let mut toolbar = row![].align_y(Alignment::Center).spacing(6);
    for (filter, label) in [
        (All, tr("All")),
        (Active, tr("Active")),
        (Completed, tr("Completed")),
        (Failed, tr("Failed")),
    ] {
        toolbar = toolbar.push(
            button(interface_text(label))
                .padding([5, 9])
                .style(if manager.filter == filter {
                    selected
                } else {
                    quiet
                })
                .on_press(message(Action::Filter(filter))),
        );
    }
    let mut content = column![
        toolbar.push(space().width(Length::Fill)).push(
            button(interface_text(tr("Clear completed")))
                .padding([5, 9])
                .style(quiet)
                .on_press_maybe(
                    manager
                        .history
                        .iter()
                        .any(|task| matches!(task.state, TransferState::Completed(_)))
                        .then_some(message(Action::ClearCompleted))
                ),
        ),
    ]
    .spacing(10);
    let waiting = manager
        .active
        .iter()
        .filter(|task| task.conflict().is_some())
        .count();
    if waiting != 0 {
        content = content.push(
            row![
                interface_text(tr_format!(
                    "{waiting} awaiting a conflict decision",
                    "{waiting} 项等待处理冲突"
                ))
                .color(colors.validation)
                .width(Length::Fill),
                button(interface_text(tr("Review")))
                    .padding([4, 8])
                    .style(accent)
                    .on_press(message(Action::Filter(Active))),
            ]
            .align_y(Alignment::Center),
        );
    }
    if let Some(notice) = manager.notice.as_deref() {
        content = content.push(wrapped_text(notice).color(colors.validation));
    }
    let mut list = keyed_column![];
    let mut count = 0;
    let active = manager.active.iter();
    let tasks = active
        .clone()
        .filter(|task| task.conflict().is_some())
        .chain(active.filter(|task| task.conflict().is_none()))
        .chain(manager.history.iter().rev());
    for task in tasks {
        let show = match manager.filter {
            All => true,
            Active => matches!(
                task.state,
                TransferState::Queued(_) | TransferState::Running { .. }
            ),
            Completed => matches!(task.state, TransferState::Completed(_)),
            Failed => matches!(task.state, TransferState::Failed(_)),
        };
        if !show {
            continue;
        }
        count += 1;
        list = list.push(task.id, transfer_row(state, task, colors));
    }
    if count == 0 {
        content =
            content.push(interface_text(tr("No transfers in this view.")).color(colors.secondary));
    } else {
        content = content.push(
            scrollable(list)
                .id(TRANSFER_LIST)
                .width(Length::Fill)
                .height(Length::Shrink)
                .spacing(8)
                .style(scroll_thumb),
        );
    }
    editor::dialog_panel(
        tr("Transfers"),
        content,
        800,
        message(Action::Close),
        colors,
    )
}

fn wrapped_text<'a>(value: impl text::IntoFragment<'a>) -> text::Text<'a> {
    interface_text(value)
        .width(Length::Fill)
        .wrapping(text::Wrapping::WordOrGlyph)
}

fn detail(
    label: &'static str,
    value: String,
    colors: &'static Colors,
) -> Element<'static, Message> {
    row![
        interface_text(label)
            .size(12)
            .width(64)
            .color(colors.secondary),
        wrapped_text(value).size(12).color(colors.ink),
    ]
    .spacing(8)
    .into()
}

fn transfer_row<'a>(
    state: &'a Workspace,
    task: &'a Transfer,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let id = task.id;
    let expanded = state.transfers.details == Some(id);
    let (icon, direction) = if task.uploading() {
        (Icon::Upload, tr("Upload to"))
    } else {
        (Icon::Download, tr("Download from"))
    };
    let (label, color) = match &task.state {
        TransferState::Queued(_) => (tr("Queued"), colors.secondary),
        TransferState::Running { cancel: None, .. } => (tr("Canceling…"), colors.secondary),
        TransferState::Running {
            conflict: Some(_), ..
        } => (tr("Conflict"), colors.validation),
        TransferState::Running { .. } => (tr("Running"), colors.accent),
        TransferState::Completed(_) => (tr("Completed"), colors.online),
        TransferState::Failed(_) => (tr("Failed"), colors.error),
        TransferState::Canceled => (tr("Canceled"), colors.secondary),
    };
    let header = row![
        wrapped_text(task.title.to_string())
            .size(14)
            .color(colors.ink),
        interface_text(label).color(color),
    ]
    .spacing(16);
    let chevron = if expanded { Icon::Down } else { Icon::Right };
    let mut controls = row![
        icon.draw(colors.tool),
        wrapped_text(format!("{direction} {}", task.host))
            .size(12)
            .color(colors.secondary),
        button(
            row![chevron.draw(colors.tool), interface_text(tr("Paths"))]
                .align_y(Alignment::Center)
                .spacing(4)
        )
        .padding([4, 8])
        .style(if expanded { selected } else { quiet })
        .on_press(message(Action::Details(id))),
    ]
    .align_y(Alignment::Center)
    .spacing(8);
    let retryable = matches!(
        task.state,
        TransferState::Failed(_) | TransferState::Canceled
    );
    if retryable {
        controls = controls.push(
            button(interface_text(tr("Dismiss")))
                .padding([4, 8])
                .style(quiet)
                .on_press(message(Action::Dismiss(id))),
        );
    }
    let action = match &task.state {
        TransferState::Queued(_)
        | TransferState::Running {
            cancel: Some(_), ..
        } => Some((tr("Cancel"), Action::Cancel(id))),
        _ if retryable && task.remaining() != 0 => Some((
            if task.partial() {
                tr("Retry remaining")
            } else {
                tr("Retry")
            },
            Action::Retry(id, None),
        )),
        #[cfg(windows)]
        TransferState::Completed(_) if !task.uploading() => {
            Some((tr("Open folder"), Action::ShowFolder(id)))
        }
        _ => None,
    };
    if let Some((label, action)) = action {
        controls = controls.push(
            button(interface_text(label))
                .padding([4, 8])
                .style(quiet)
                .on_press(message(action)),
        );
    }
    let mut content = column![
        horizontal_rule(colors.rule),
        column![header, controls].spacing(4),
    ]
    .spacing(8);
    if let TransferState::Queued(reason) = &task.state {
        content = content.push(wrapped_text(tr(reason)).size(12).color(colors.secondary));
    }
    if retryable && task.partial() {
        content = content.push(
            wrapped_text(tr_format!(
                "Remaining: {} · Completed and skipped items are excluded.",
                "剩余 {} 项，不含已完成和已跳过的项目。",
                task.remaining()
            ))
            .size(12)
            .color(colors.secondary),
        );
    }
    if state.transfers.retry_for == Some(id) {
        let mut choices: Vec<_> = state
            .sessions
            .iter()
            .filter_map(|(&session_id, session)| {
                task.compatible_tab(session).map(|tab| (session_id, tab.id))
            })
            .collect();
        choices.sort_unstable_by_key(|&(session_id, _)| session_id);
        if choices.is_empty() {
            content = content.push(
                wrapped_text(tr(
                    "Reconnect or open a tab for the same server, port and account to retry.",
                ))
                .color(colors.validation),
            );
        } else {
            content = content.push(interface_text(tr("Choose a connected tab to retry")));
            for (session_id, tab) in choices {
                content = content.push(
                    button(interface_text(state.pane_label(session_id)))
                        .padding([4, 8])
                        .style(quiet)
                        .on_press(message(Action::Retry(id, Some(tab)))),
                );
            }
        }
    }
    if expanded {
        let (source, destination) = task.paths();
        content = content
            .push(detail(tr("From"), source, colors))
            .push(detail(tr("To"), destination, colors));
    }
    if let Some(prompt) = task.conflict() {
        let apply = matches!(
            task.state,
            TransferState::Running {
                apply_all: true,
                ..
            }
        );
        let prompt_id = prompt.id;
        let info = |size: Option<u64>, time: Option<u64>| {
            let size = size.map_or_else(|| "—".into(), size_label);
            let time = time
                .and_then(|seconds| DateTime::from_timestamp(seconds as i64, 0))
                .map(|time| {
                    time.with_timezone(&Local)
                        .format("%Y-%m-%d %H:%M:%S")
                        .to_string()
                })
                .unwrap_or_else(|| "—".into());
            format!("{size}  ·  {time}")
        };
        content = content
            .push(
                wrapped_text(tr_format!(
                    "Already exists: {}",
                    "已存在同名项目 {}",
                    prompt.path
                ))
                .color(colors.ink),
            )
            .push(detail(
                tr("Source"),
                info(prompt.source.size, prompt.source.modified),
                colors,
            ))
            .push(detail(
                tr("Existing"),
                info(prompt.existing.size, prompt.existing.modified),
                colors,
            ));
        if let Some(reason) = prompt.replace_blocked {
            content = content.push(wrapped_text(reason).color(colors.validation));
        }
        let choose = |choice| message(Action::Choose(prompt_id, choice));
        content = content.push(
            row![
                checkbox(apply)
                    .label(tr("Apply to remaining conflicts"))
                    .font(UI_FONT)
                    .size(14)
                    .text_size(13)
                    .on_toggle(move |value| message(Action::ApplyAll(prompt_id, value))),
                space().width(Length::Fill),
                button(interface_text(tr("Replace")))
                    .padding([5, 9])
                    .style(danger)
                    .on_press_maybe(
                        prompt
                            .replace_blocked
                            .is_none()
                            .then_some(choose(ConflictChoice::Replace))
                    ),
                button(interface_text(tr("Skip")))
                    .padding([5, 9])
                    .style(quiet)
                    .on_press(choose(ConflictChoice::Skip)),
                button(interface_text(tr("Keep both")))
                    .padding([5, 9])
                    .style(accent)
                    .on_press(choose(ConflictChoice::KeepBoth)),
            ]
            .align_y(Alignment::Center)
            .spacing(8),
        );
    } else {
        match &task.state {
            TransferState::Running { .. } => {
                let (label, percent) = progress_label(task);
                let mut progress = row![].align_y(Alignment::Center).spacing(10);
                if let Some(percent) = percent {
                    progress = progress.push(
                        progress_bar(0.0..=100.0, percent)
                            .length(Length::Fill)
                            .girth(6)
                            .style(move |_| progress_bar::Style {
                                background: colors.rule.into(),
                                bar: colors.accent.into(),
                                border: border::rounded(3),
                            }),
                    );
                }
                content = content
                    .push(progress.push(interface_text(label).size(12).color(colors.secondary)));
            }
            TransferState::Completed(notice) => {
                content = content.push(
                    wrapped_text(format!("{}  ·  {notice}", size_label(task.progress.bytes)))
                        .size(12)
                        .color(colors.secondary),
                );
            }
            TransferState::Failed(reason) => {
                content = content.push(wrapped_text(reason.as_str()).color(colors.error));
            }
            _ => {}
        }
    }
    content.push(space().height(3)).into()
}
