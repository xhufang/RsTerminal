use iced::mouse::Interaction;
use iced::widget::{button, column, container, mouse_area, responsive, row, space, stack, text};
use iced::{Alignment, Element, Length, Padding, window};

use super::{SIDEBAR_RAIL_WIDTH, control, dot, horizontal_rule, vertical_rule};
use crate::i18n::tr;
use crate::icons::{Icon, project_logo};
use crate::model::WindowState;
use crate::model::settings;
use crate::style::*;
use crate::{Message, WindowAction};

fn exit_fullscreen() -> (Icon, &'static str) {
    (Icon::ExitFullscreen, tr("Exit fullscreen"))
}

pub(super) fn frame<'a>(
    body: Element<'a, Message>,
    session: Option<(&'static str, String, bool)>,
    transfers: Option<Element<'static, Message>>,
    tunnels: Option<&'a crate::model::tunnels::Manager>,
    window_state: WindowState,
    appearance: Appearance,
    can_create: bool,
) -> Element<'a, Message> {
    let colors = appearance.colors();
    let layout = column![
        container(responsive(move |size| {
            let compact = size.width - SIDEBAR_RAIL_WIDTH < 700.0;
            title_bar(
                window_state,
                appearance,
                can_create,
                tunnels.map(|manager| super::tunnels::toolbar_button(manager, colors, compact)),
                compact,
            )
        }))
        .height(40)
        .width(Length::Fill),
        body,
        horizontal_rule(colors.rule),
        status_bar(session, transfers, window_state, colors),
    ];
    let window = container(layout)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(move |_| surface(colors.title_bar));
    stack![window, resize_handles()].into()
}

fn resize_handles() -> Element<'static, Message> {
    use window::Direction::*;
    const EDGE: u32 = 4;
    let top = row![
        resize_edge(NorthWest, EDGE, EDGE),
        resize_edge(North, Length::Fill, EDGE),
        resize_edge(NorthEast, EDGE, EDGE),
    ];
    let middle = row![
        resize_edge(West, EDGE, Length::Fill),
        space().width(Length::Fill),
        resize_edge(East, EDGE, Length::Fill),
    ]
    .height(Length::Fill);
    let bottom = row![
        resize_edge(SouthWest, EDGE, EDGE),
        resize_edge(South, Length::Fill, EDGE),
        resize_edge(SouthEast, EDGE, EDGE),
    ];
    column![top, middle, bottom].into()
}

fn resize_edge(
    direction: window::Direction,
    width: impl Into<Length>,
    height: impl Into<Length>,
) -> Element<'static, Message> {
    use window::Direction::*;
    let cursor = match direction {
        North | South => Interaction::ResizingVertically,
        West | East => Interaction::ResizingHorizontally,
        NorthWest | SouthEast => Interaction::ResizingDiagonallyDown,
        NorthEast | SouthWest => Interaction::ResizingDiagonallyUp,
    };
    mouse_area(space().width(width).height(height))
        .interaction(cursor)
        .on_press(Message::Window(WindowAction::Resize(direction)))
        .into()
}

fn title_bar(
    window_state: WindowState,
    appearance: Appearance,
    can_create: bool,
    tunnels: Option<Element<'static, Message>>,
    compact: bool,
) -> Element<'static, Message> {
    const ACTION_ICON_SIZE: u32 = 17;
    const TOOL_SIZE: u32 = 36;

    let colors = appearance.colors();
    let drag_space = mouse_area(space().width(Length::Fill).height(40))
        .on_press(Message::Window(WindowAction::Drag))
        .on_double_click(Message::Window(WindowAction::MaximizeOrRestore));
    let new_action =
        |icon: Icon, label: &'static str, message: Message| -> Element<'static, Message> {
            let color = if can_create {
                colors.ink
            } else {
                colors.secondary
            };
            if compact {
                return control(
                    icon,
                    color,
                    TOOL_SIZE,
                    TOOL_SIZE,
                    can_create.then_some(message),
                    label,
                    quiet,
                );
            }
            button(
                row![
                    icon.draw(color)
                        .width(ACTION_ICON_SIZE)
                        .height(ACTION_ICON_SIZE),
                    interface_text(label).color(interface_ink(color)),
                ]
                .spacing(7)
                .align_y(Alignment::Center),
            )
            .padding([6, 8])
            .style(quiet)
            .on_press_maybe(can_create.then_some(message))
            .into()
        };
    let mut left_actions = row![
        new_action(Icon::FolderPlus, tr("New Group"), Message::OpenGroupEditor),
        new_action(
            Icon::ServerPlus,
            tr("New connection"),
            Message::OpenEditor(None),
        ),
    ]
    .spacing(10);
    if let Some(tunnels) = tunnels {
        left_actions = left_actions.push(tunnels);
    }

    let (size_icon, size_label) = match window_state {
        WindowState::Windowed => (Icon::Maximize, tr("Maximize")),
        WindowState::Maximized => (Icon::Restore, tr("Restore window")),
        WindowState::Fullscreen => exit_fullscreen(),
    };
    let action = |icon, width, message, label| {
        control(
            icon,
            colors.tool,
            width,
            36,
            Message::Window(message),
            label,
            quiet,
        )
    };
    let (theme_icon, theme_label) = match appearance {
        Appearance::Light => (Icon::Moon, tr("Switch to dark theme")),
        Appearance::Dark => (Icon::Sun, tr("Switch to light theme")),
    };
    let logo = container(project_logo().width(18).height(18)).center_x(SIDEBAR_RAIL_WIDTH);
    let title = row![logo, left_actions, drag_space];
    #[cfg(windows)]
    let title = title.push(control(
        Icon::Update,
        colors.tool,
        TOOL_SIZE,
        TOOL_SIZE,
        Message::CheckUpdate,
        tr("Check for updates"),
        quiet,
    ));
    title
        .push(control(
            theme_icon,
            colors.tool,
            TOOL_SIZE,
            TOOL_SIZE,
            Message::ToggleAppearance,
            theme_label,
            quiet,
        ))
        .push(control(
            Icon::Settings,
            colors.tool,
            TOOL_SIZE,
            TOOL_SIZE,
            Message::Settings(settings::Action::Open),
            tr("Settings"),
            quiet,
        ))
        .push(action(
            Icon::Minimize,
            46,
            WindowAction::Minimize,
            tr("Minimize"),
        ))
        .push(action(
            size_icon,
            44,
            WindowAction::MaximizeOrRestore,
            size_label,
        ))
        .push(action(
            Icon::Close,
            42,
            WindowAction::Close,
            tr("Close window"),
        ))
        .push(space().width(4))
        .align_y(Alignment::Center)
        .height(40)
        .into()
}

fn status_bar(
    session: Option<(&'static str, String, bool)>,
    transfers: Option<Element<'static, Message>>,
    window_state: WindowState,
    colors: &'static Colors,
) -> Element<'static, Message> {
    let label = |value: &'static str| text(value).size(13).color(colors.secondary);
    let separator = || vertical_rule(colors.rule, 10);
    let mut bar = row![].padding(Padding::default().left(16).right(4));
    if let Some((protocol, address, connected)) = session {
        let address = container(
            text(address)
                .size(13)
                .color(colors.secondary)
                .wrapping(text::Wrapping::None),
        )
        .width(Length::Fill)
        .clip(true);
        bar = bar
            .push(dot(connected, colors))
            .push(space().width(6))
            .push(label(protocol).width(38))
            .push(separator())
            .push(space().width(10))
            .push(address);
    } else {
        bar = bar.push(space().width(Length::Fill));
    }
    if let Some(transfers) = transfers {
        bar = bar.push(separator()).push(transfers);
    }
    let (fullscreen_icon, fullscreen_label) = match window_state {
        WindowState::Windowed | WindowState::Maximized => {
            (Icon::Fullscreen, tr("Enter fullscreen"))
        }
        WindowState::Fullscreen => exit_fullscreen(),
    };
    let fullscreen = control(
        fullscreen_icon,
        colors.tool,
        44,
        24,
        Message::Window(WindowAction::Fullscreen),
        fullscreen_label,
        quiet,
    );
    container(bar.push(fullscreen).align_y(Alignment::Center))
        .width(Length::Fill)
        .height(29)
        .align_y(Alignment::Center)
        .style(move |_| surface(colors.status_bar))
        .into()
}
