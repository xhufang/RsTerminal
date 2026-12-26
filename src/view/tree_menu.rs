use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, renderer, widget::Tree};
use iced::widget::{Column, button, container, mouse_area, opaque, responsive, row, space, stack};
use iced::{
    Alignment, Color, Element, Event, Length, Padding, Point, Rectangle, Renderer, Shadow, Size,
    Theme, Vector, border, keyboard, mouse,
};

use crate::Message;
use crate::i18n::tr;
use crate::icons::Icon;
use crate::model::{
    Edge, FileAction, TabAction, TabMenu, TerminalMenu, TerminalMenuAction, TreeAction, TreeMenu,
    TreeTarget, Workspace,
};
use crate::style::{Colors, interface_text, quiet, surface};
use crate::terminal::LinkTarget;

const WIDTH: u32 = 184;
const ROW_HEIGHT: u32 = 30;
const PANEL_PADDING: f32 = 5.0;
const EDGE: f32 = 5.0;

pub(super) struct MenuItem {
    pub icon: Icon,
    pub label: &'static str,
    pub action: Option<Message>,
    pub danger: bool,
}

pub(super) fn menu(menu: TreeMenu, colors: &'static Colors) -> Element<'static, Message> {
    let items: &'static [(Icon, &str, TreeAction)] = match menu.target {
        TreeTarget::Group(_) => &[
            (Icon::Edit, "Edit", TreeAction::Edit),
            (Icon::FolderPlus, "New group", TreeAction::NewGroup),
            (
                Icon::ServerPlus,
                "New connection",
                TreeAction::NewConnection,
            ),
            (Icon::Move, "Move to…", TreeAction::Move),
            (Icon::Trash, "Delete…", TreeAction::Delete),
        ],
        TreeTarget::Connection(_) => &[
            (Icon::Edit, "Edit", TreeAction::Edit),
            (Icon::Link, "SSH tunnels", TreeAction::Tunnels),
            (Icon::Move, "Move to…", TreeAction::Move),
            (Icon::Trash, "Delete…", TreeAction::Delete),
        ],
    };
    context_menu(
        menu.position,
        items
            .iter()
            .map(|&(icon, label, action)| MenuItem {
                icon,
                label,
                action: Some(Message::RunTreeAction(action)),
                danger: matches!(action, TreeAction::Delete),
            })
            .collect(),
        Message::CloseTreeMenu,
        WIDTH,
        colors,
    )
}

pub(super) fn tab_menu(
    menu: TabMenu,
    state: &Workspace,
    colors: &'static Colors,
) -> Element<'static, Message> {
    let tab = state.tab(menu.tab).expect("open tab");
    let can_close = |action| state.tabs_to_close(menu.tab, action).next().is_some();
    let can_split = |edge| {
        state
            .tab_groups
            .iter()
            .find(|group| group.contains(menu.tab))
            .is_some_and(|group| state.can_split_group(group.id, edge))
    };
    let actions = [
        (
            Icon::Restore,
            "Duplicate session",
            TabAction::Duplicate,
            true,
        ),
        (Icon::Edit, "Rename…", TabAction::Rename, true),
        (
            Icon::Pin,
            if tab.pinned { "Unpin tab" } else { "Pin tab" },
            TabAction::TogglePin,
            true,
        ),
        (
            Icon::Detach,
            "Move to new group right",
            TabAction::MoveToSplit(Edge::Right),
            can_split(Edge::Right),
        ),
        (
            Icon::SplitDown,
            "Move to new group below",
            TabAction::MoveToSplit(Edge::Bottom),
            can_split(Edge::Bottom),
        ),
        (Icon::Close, "Close tab", TabAction::Close, true),
        (
            Icon::CloseOthers,
            "Close other tabs",
            TabAction::CloseOthers,
            can_close(TabAction::CloseOthers),
        ),
        (
            Icon::CloseRight,
            "Close tabs to the right",
            TabAction::CloseRight,
            can_close(TabAction::CloseRight),
        ),
        (
            Icon::CloseLeft,
            "Close tabs to the left",
            TabAction::CloseLeft,
            can_close(TabAction::CloseLeft),
        ),
    ];
    context_menu(
        menu.position,
        actions
            .into_iter()
            .map(|(icon, label, action, enabled)| MenuItem {
                icon,
                label,
                action: enabled.then_some(Message::RunTabAction(action)),
                danger: false,
            })
            .collect(),
        Message::CloseTabMenu,
        248,
        colors,
    )
}

pub(super) fn terminal_menu(
    menu: &TerminalMenu,
    settings: &crate::storage::SftpSettings,
    colors: &'static Colors,
) -> Element<'static, Message> {
    use TerminalMenuAction as Action;
    let mut actions = Vec::new();
    match &menu.link {
        Some(LinkTarget::Web { .. }) => actions.extend([
            (Icon::Link, "Open Link", Action::OpenLink, true),
            (Icon::Copy, "Copy Link", Action::CopyLink, true),
            (Icon::Copy, "Copy Original Text", Action::CopyOriginal, true),
        ]),
        Some(LinkTarget::Remote {
            path,
            directory_hint,
            ..
        }) => actions.extend([
            (
                Icon::Folder,
                "Open File or Directory",
                Action::OpenLink,
                true,
            ),
            (Icon::Locate, "Reveal in SFTP", Action::RevealLink, true),
            (Icon::Copy, "Copy Full Path", Action::CopyLink, true),
            (
                Icon::File,
                "Copy File Name",
                Action::CopyName,
                path.as_slice() != b"/",
            ),
            (
                Icon::Download,
                if settings.download_folder.is_some() {
                    "Download File"
                } else {
                    "Download File…"
                },
                Action::DownloadLink,
                !*directory_hint,
            ),
        ]),
        #[cfg(windows)]
        Some(LinkTarget::Local(path)) => actions.extend([
            (Icon::Folder, "Open File Location", Action::OpenLink, true),
            (Icon::Copy, "Copy Full Path", Action::CopyLink, true),
            (
                Icon::File,
                "Copy File Name",
                Action::CopyName,
                path.file_name().is_some(),
            ),
        ]),
        Some(LinkTarget::MissingDirectory) | None => {}
    }
    let width = if actions.is_empty() { WIDTH } else { 232 };
    actions.extend([
        (Icon::Copy, "Copy", TerminalMenuAction::Copy, menu.can_copy),
        (Icon::Cut, "Cut", TerminalMenuAction::Cut, menu.can_cut),
        (
            Icon::Paste,
            "Paste",
            TerminalMenuAction::Paste,
            menu.can_paste,
        ),
        (
            Icon::Terminal,
            "Send Text…",
            TerminalMenuAction::SendText,
            menu.can_paste,
        ),
        (
            Icon::SelectAll,
            "Select Command",
            TerminalMenuAction::SelectCommand,
            menu.can_select_command,
        ),
        (
            Icon::Find,
            "Find in Terminal",
            TerminalMenuAction::Find,
            menu.can_find,
        ),
    ]);
    let history = menu.can_show_history.then_some((
        Icon::Terminal,
        "Command History",
        TerminalMenuAction::History,
        true,
    ));
    context_menu(
        menu.position,
        actions
            .into_iter()
            .chain(history)
            .map(|(icon, label, action, enabled)| MenuItem {
                icon,
                label,
                action: enabled.then_some(Message::RunTerminalMenuAction(action)),
                danger: false,
            })
            .collect(),
        Message::CloseTerminalMenu,
        width,
        colors,
    )
}

pub(super) fn context_menu(
    position: Point,
    items: Vec<MenuItem>,
    close: Message,
    width: u32,
    colors: &'static Colors,
) -> Element<'static, Message> {
    responsive(move |size| {
        let mut actions = Column::new().width(Length::Fill);
        for item in &items {
            let (label_color, icon_color) = if item.action.is_none() {
                (colors.secondary, colors.secondary)
            } else if item.danger {
                (colors.error, colors.error)
            } else {
                (colors.ink, colors.tool)
            };
            let content = row![
                item.icon.draw(icon_color).width(16).height(16),
                interface_text(tr(item.label)).color(crate::style::interface_ink(label_color)),
            ]
            .spacing(8)
            .height(Length::Fill)
            .align_y(Alignment::Center);
            actions = actions.push(
                button(content)
                    .width(Length::Fill)
                    .height(ROW_HEIGHT)
                    .padding([5, 9])
                    .style(quiet)
                    .on_press_maybe(item.action.clone()),
            );
        }
        let max_height = (size.height - (EDGE + PANEL_PADDING) * 2.0).max(0.0);
        let content_height = items.len() as f32 * ROW_HEIGHT as f32;
        let actions: Element<'_, Message> = if content_height > max_height {
            iced::widget::scrollable(actions).height(max_height).into()
        } else {
            actions.into()
        };
        let panel = container(actions)
            .width(width)
            .padding(PANEL_PADDING)
            .style(move |_| container::Style {
                border: border::rounded(7).width(1).color(colors.rule),
                shadow: Shadow {
                    color: Color::BLACK.scale_alpha(0.24),
                    offset: Vector::new(0.0, 4.0),
                    blur_radius: 12.0,
                },
                ..surface(colors.panel)
            });

        let height = content_height.min(max_height) + PANEL_PADDING * 2.0;
        let x = position
            .x
            .clamp(EDGE, (size.width - width as f32 - EDGE).max(EDGE));
        let y = if position.y + height > size.height - EDGE {
            (position.y - height).max(EDGE)
        } else {
            position.y.max(EDGE)
        };

        let close_on_scroll = close.clone();
        let dismiss = mouse_area(space().width(Length::Fill).height(Length::Fill))
            .on_press(close.clone())
            .on_right_press(close.clone())
            .on_scroll(move |_| close_on_scroll.clone());
        let positioned = container(opaque(panel))
            .align_x(Alignment::Start)
            .padding(Padding::default().left(x).top(y));
        stack![dismiss, positioned].into()
    })
    .into()
}

pub(super) fn click_position(confirming_close: bool) -> Element<'static, Message> {
    Element::new(ClickPosition { confirming_close })
}

struct ClickPosition {
    confirming_close: bool,
}

impl Widget<Message, Theme, Renderer> for ClickPosition {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(limits.resolve(Length::Fill, Length::Fill, Size::ZERO))
    }

    fn update(
        &mut self,
        _tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        // An editor behind the close confirmation may still have keyboard focus.
        // Escape is handled by the window subscription even for captured key presses.
        if self.confirming_close
            && matches!(
                event,
                Event::Keyboard(keyboard::Event::KeyPressed { .. }) | Event::InputMethod(_)
            )
        {
            shell.capture_event();
            return;
        }
        // Record window coordinates before the sidebar scrollable translates its cursor.
        if matches!(
            event,
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right))
        ) && let Some(position) = cursor.position_over(layout.bounds())
        {
            shell.publish(Message::TreeClickPosition(position));
        }
        match event {
            Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)) => {
                shell.publish(Message::ModifiersChanged(*modifiers));
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
            | Event::Touch(iced::touch::Event::FingerPressed { .. }) => {
                // This layer runs before file rows, so a row press can select it again.
                shell.publish(Message::Files(FileAction::ClearSelection));
            }
            Event::Window(iced::window::Event::Unfocused) => {
                shell.publish(Message::ModifiersChanged(keyboard::Modifiers::empty()));
                shell.publish(Message::Files(FileAction::EndSelection));
                shell.publish(Message::CloseTerminalMenu);
            }
            Event::Mouse(
                mouse::Event::ButtonReleased(mouse::Button::Left) | mouse::Event::CursorLeft,
            )
            | Event::Touch(
                iced::touch::Event::FingerLifted { .. } | iced::touch::Event::FingerLost { .. },
            ) => {
                shell.publish(Message::Files(FileAction::EndSelection));
            }
            _ => {}
        }
    }

    fn draw(
        &self,
        _tree: &Tree,
        _renderer: &mut Renderer,
        _theme: &Theme,
        _style: &renderer::Style,
        _layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
    }
}
