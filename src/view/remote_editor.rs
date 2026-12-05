use std::ops::Range;

use iced::advanced::text::highlighter::{Format, Highlighter};
use iced::widget::{
    button, checkbox, column, container, opaque, pin, responsive, row, space, stack, text,
    text_editor,
};
use iced::{Alignment, Color, Element, Length, Point, Rectangle, Size, Theme, border};

use super::resize::{EditorEdge, ResizeEdge, ResizeTarget};
use super::{control, editor};
use crate::editor_caret::with_selection_caret;
use crate::icons::Icon;
use crate::model::{EditorConfirmation, RemoteEditor, RemoteEditorAction};
use crate::style::{
    Colors, TERMINAL_FONT, TERMINAL_FONT_SIZE, UI_FONT, accent, interface_text, quiet, surface,
};
use crate::{Message, REMOTE_EDITOR_TEXT};

pub(super) fn dialog<'a>(
    file: &'a RemoteEditor,
    connected: bool,
    colors: &'static Colors,
) -> Element<'a, Message> {
    opaque(responsive(move |viewport| {
        let inset = Point::new(
            12.0_f32.min(viewport.width / 2.0),
            12.0_f32.min(viewport.height / 2.0),
        );
        let area = Rectangle::new(
            inset,
            Size::new(
                viewport.width - inset.x * 2.0,
                viewport.height - inset.y * 2.0,
            ),
        );
        let preferred = file
            .bounds
            .map_or(Size::new(800.0, 550.0), |bounds| bounds.size());
        let size = Size::new(
            preferred.width.min(area.width),
            preferred.height.min(area.height),
        );
        let origin = file.bounds.map_or(
            Point::new(
                (viewport.width - size.width) / 2.0,
                (viewport.height - size.height) / 2.0,
            ),
            |bounds| bounds.position(),
        );
        let bounds = Rectangle::new(
            Point::new(
                origin.x.clamp(area.x, area.x + (area.width - size.width)),
                origin.y.clamp(area.y, area.y + (area.height - size.height)),
            ),
            size,
        );
        let edge = |edge| {
            Element::new(ResizeEdge {
                target: ResizeTarget::Editor { edge, bounds, area },
                colors,
            })
        };
        let edges = column![
            edge(EditorEdge::Top),
            row![
                edge(EditorEdge::Left),
                space().width(Length::Fill),
                edge(EditorEdge::Right),
            ]
            .height(Length::Fill),
            edge(EditorEdge::Bottom),
        ];
        let dialog = stack![panel(file, connected, size, colors), edges];
        container(pin(dialog).position(bounds.position()))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|theme| {
                let alpha = if matches!(theme, Theme::Dark) {
                    0.52
                } else {
                    0.28
                };
                surface(Color::BLACK.scale_alpha(alpha))
            })
            .into()
    }))
}

fn panel<'a>(
    file: &'a RemoteEditor,
    connected: bool,
    size: Size,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let available = !file.saving() && file.confirmation.is_none();
    let action = |label, action| {
        button(interface_text(label))
            .padding([5, 9])
            .style(quiet)
            .on_press_maybe(action)
    };
    let mut toolbar = row![
        action(
            if file.has_unconfirmed_save() {
                "Check save"
            } else {
                "Save"
            },
            (connected && file.can_save())
                .then_some(Message::RemoteEditor(RemoteEditorAction::Save))
        ),
        action(
            "Download",
            (available && connected).then_some(Message::RemoteEditor(RemoteEditorAction::Download))
        ),
    ];
    if !connected && !file.reconnecting {
        toolbar = toolbar.push(action(
            "Reconnect",
            available.then_some(Message::RemoteEditor(RemoteEditorAction::Reconnect)),
        ));
    }
    let toolbar = toolbar
        .push(space().width(Length::Fill))
        .push(control(
            Icon::Close,
            colors.tool,
            28,
            26,
            available.then_some(Message::RemoteEditor(RemoteEditorAction::Close)),
            "Close (Esc)",
            quiet,
        ))
        .align_y(Alignment::Center)
        .spacing(8);
    let body: Element<'_, Message> = if let Some(document) = &file.document {
        let read_only = !file.editable;
        let text = text_editor(&document.content)
            .id(REMOTE_EDITOR_TEXT)
            .height(Length::Fill)
            .font(TERMINAL_FONT)
            .size(TERMINAL_FONT_SIZE)
            .padding(8)
            .style(move |_, _| text_editor::Style {
                background: colors.terminal.into(),
                border: border::rounded(5).width(1).color(colors.rule),
                placeholder: colors.secondary,
                value: if read_only {
                    Color::TRANSPARENT
                } else {
                    colors.terminal_foreground
                },
                selection: colors.selected,
            })
            .highlight_with::<TextColor>(colors.terminal_foreground, |color, _| Format {
                color: Some(*color),
                font: None,
            })
            .on_action(|action| Message::RemoteEditor(RemoteEditorAction::Text(action)))
            .key_binding(move |key| key_binding(key, file.editable && available));
        with_selection_caret(text, file.editable && available, colors.terminal_foreground)
    } else {
        let label = if file.loading() {
            "Opening remote file…"
        } else {
            ""
        };
        container(interface_text(label).color(colors.secondary))
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .style(move |_| surface(colors.terminal))
            .into()
    };
    let (status, status_color) = if file.saving() && file.has_unconfirmed_save() {
        ("Checking previous save…", colors.secondary)
    } else if file.saving() {
        ("Saving to remote…", colors.secondary)
    } else if file.reconnecting {
        ("Reconnecting…", colors.secondary)
    } else {
        (file.error.as_deref().unwrap_or_default(), colors.error)
    };
    let location = container(
        interface_text(file.path_label.as_str())
            .color(colors.secondary)
            .wrapping(text::Wrapping::None),
    )
    .width(Length::Fill)
    .clip(true);
    let mut footer = row![location].align_y(Alignment::Center).spacing(8);
    if let Some(document) = &file.document {
        let lock: Element<'_, Message> = if file.editable {
            row![
                Icon::Unlock.draw(colors.tool),
                interface_text("Editable").color(colors.secondary)
            ]
            .spacing(5)
            .align_y(Alignment::Center)
            .into()
        } else {
            button(
                row![Icon::Lock.draw(colors.tool), interface_text("Read-only")]
                    .spacing(5)
                    .align_y(Alignment::Center),
            )
            .padding([4, 6])
            .style(quiet)
            .on_press_maybe(available.then_some(Message::RemoteEditor(RemoteEditorAction::Unlock)))
            .into()
        };
        footer = footer
            .push(lock)
            .push(interface_text(document.encoding()).color(colors.secondary));
    }
    let mut content = column![toolbar, body].spacing(8);
    if !status.is_empty() {
        content = content.push(interface_text(status).color(status_color));
    }
    container(content.push(footer))
        .width(size.width)
        .height(size.height)
        .padding(12)
        .clip(true)
        .style(move |_| container::Style {
            border: border::rounded(10).width(1).color(colors.rule),
            ..surface(colors.panel)
        })
        .into()
}

pub(super) fn confirmation(
    kind: EditorConfirmation,
    connected: bool,
    colors: &'static Colors,
) -> Element<'static, Message> {
    let (title, detail, accept) = match kind {
        EditorConfirmation::Unlock => (
            "Enable editing?",
            "You can edit the file, then save your changes to the server.",
            "Enable editing",
        ),
        EditorConfirmation::Save { .. } => (
            "Save to remote?",
            "Apply your changes to the remote file.",
            "Save",
        ),
        EditorConfirmation::Close { .. } => (
            "Unsaved changes",
            "Save your changes to the remote file before closing?",
            "Discard",
        ),
        EditorConfirmation::CloseWindow => (
            "Discard unsaved changes?",
            "Your changes to the remote file have not been saved.",
            "Discard",
        ),
    };
    let closing_editor = matches!(kind, EditorConfirmation::Close { .. });
    let mut actions = row![
        space().width(Length::Fill),
        button(interface_text("Cancel"))
            .padding([7, 10])
            .style(quiet)
            .on_press(Message::RemoteEditor(RemoteEditorAction::Cancel)),
        button(interface_text(accept))
            .padding([7, 10])
            .style(if closing_editor { quiet } else { accent })
            .on_press(Message::RemoteEditor(RemoteEditorAction::Confirm)),
    ]
    .spacing(8);
    if closing_editor {
        actions = actions.push(
            button(interface_text("Save"))
                .padding([7, 10])
                .style(accent)
                .on_press_maybe(
                    connected.then_some(Message::RemoteEditor(RemoteEditorAction::SaveOnClose)),
                ),
        );
    }
    let mut content = column![interface_text(detail)].spacing(12);
    if let EditorConfirmation::Save { backup } | EditorConfirmation::Close { backup } = kind {
        content = content.push(
            checkbox(backup)
                .label("Back up original file")
                .font(UI_FONT)
                .text_size(TERMINAL_FONT_SIZE)
                .size(14)
                .on_toggle(|backup| {
                    Message::RemoteEditor(RemoteEditorAction::BackupOriginal(backup))
                }),
        );
    }
    editor::dialog(
        title,
        content.push(actions),
        380,
        Message::RemoteEditor(RemoteEditorAction::Cancel),
        colors,
    )
}

fn key_binding(
    key: text_editor::KeyPress,
    editable: bool,
) -> Option<text_editor::Binding<Message>> {
    use text_editor::{Binding, Status};
    if !matches!(key.status, Status::Focused { .. }) {
        return None;
    }
    if editable && key.modifiers.command() && !key.modifiers.alt() {
        let letter = key.key.to_latin(key.physical_key);
        match letter {
            Some('s') => {
                return Some(Binding::Custom(Message::RemoteEditor(
                    RemoteEditorAction::Save,
                )));
            }
            Some('z' | 'y') => {
                let redo = key.modifiers.shift() || letter == Some('y');
                let action = if redo {
                    RemoteEditorAction::Redo
                } else {
                    RemoteEditorAction::Undo
                };
                return Some(Binding::Custom(Message::RemoteEditor(action)));
            }
            _ => {}
        }
    }
    let binding = Binding::from_key_press(key)?;
    (editable
        || matches!(
            binding,
            Binding::Copy | Binding::Move(_) | Binding::Select(_) | Binding::SelectAll
        ))
    .then_some(binding)
}

// Iced uses the same style color for text and the insertion caret. Assign glyph colors
// explicitly so hiding the read-only caret keeps both the text and selection visible.
struct TextColor {
    color: Color,
    line: usize,
}

impl Highlighter for TextColor {
    type Settings = Color;
    type Highlight = Color;
    type Iterator<'a> = std::iter::Once<(Range<usize>, Color)>;

    fn new(color: &Color) -> Self {
        Self {
            color: *color,
            line: 0,
        }
    }

    fn update(&mut self, color: &Color) {
        self.color = *color;
        self.line = 0;
    }

    fn change_line(&mut self, line: usize) {
        self.line = self.line.min(line);
    }

    fn highlight_line(&mut self, line: &str) -> Self::Iterator<'_> {
        self.line += 1;
        std::iter::once((0..line.len(), self.color))
    }

    fn current_line(&self) -> usize {
        self.line
    }
}
