use iced::advanced::{
    Clipboard, InputMethod, Layout, Renderer as _, Shell, Widget, input_method, layout, renderer,
    widget,
};
use iced::keyboard::{Key, key::Named};
use iced::widget::text_editor;
use iced::{
    Color, Element, Event, Length, Pixels, Point, Rectangle, Renderer, Size, Theme, Vector, mouse,
};

use crate::editor_caret::{EditorContent, with_continuation_prompt};
use crate::model::TerminalContinuationAction;
use crate::style::{TERMINAL_FONT, TERMINAL_FONT_SIZE};
use crate::terminal::{CELL_HEIGHT, CELL_WIDTH};
use crate::{Message, TERMINAL_FOCUS};

pub(super) fn editor(
    session: usize,
    tab: uuid::Uuid,
    content: &EditorContent,
    active: bool,
    foreground: Color,
    background: Color,
    selection: Color,
) -> Element<'_, Message> {
    use text_editor::{Binding, Status};

    let message = move |action| Message::TerminalContinuation {
        session,
        tab,
        action,
    };
    let editor = text_editor(content)
        .id(if active {
            TERMINAL_FOCUS.to_owned()
        } else {
            format!("draft-{session}")
        })
        .min_height(CELL_HEIGHT * content.line_count().clamp(1, 2) as f32)
        .font(TERMINAL_FONT)
        .size(TERMINAL_FONT_SIZE)
        .line_height(iced::advanced::text::LineHeight::Absolute(Pixels(
            CELL_HEIGHT,
        )))
        .padding(0)
        .style(move |_, _| text_editor::Style {
            background: background.into(),
            border: iced::Border::default(),
            placeholder: foreground,
            value: foreground,
            selection,
        })
        .on_action(move |action| message(TerminalContinuationAction::Edit(action)))
        .key_binding(move |key| {
            if matches!(key.status, Status::Focused { .. })
                && key.key.as_ref() == Key::Named(Named::Enter)
                && key.modifiers.is_empty()
            {
                return Some(Binding::Custom(message(TerminalContinuationAction::Submit)));
            }
            Binding::from_key_press(key)
        });
    with_continuation_prompt(editor, foreground)
}

pub(super) struct TerminalContinuation<'a> {
    pub grid: Element<'a, Message>,
    pub editor: Element<'a, Message>,
    pub position: Option<(usize, usize)>,
    pub prompt_column: usize,
    pub reveal_editor: Option<Message>,
    pub command_rows: usize,
    pub background: Color,
}

fn editor_offset(layout: Layout<'_>, y: f32) -> Vector {
    let input = layout.child(1).bounds();
    if y < input.y + CELL_HEIGHT {
        return Vector::ZERO;
    }
    let left = layout.bounds().x + 2.0 * CELL_WIDTH;
    Vector::new((left - input.x).min(0.0), 0.0)
}

fn editor_cursor(layout: Layout<'_>, cursor: mouse::Cursor) -> mouse::Cursor {
    let offset = cursor
        .position()
        .map_or(Vector::ZERO, |position| editor_offset(layout, position.y));
    cursor - offset
}

impl Widget<Message, Theme, Renderer> for TerminalContinuation<'_> {
    fn children(&self) -> Vec<widget::Tree> {
        vec![
            widget::Tree::new(&self.grid),
            widget::Tree::new(&self.editor),
        ]
    }

    fn diff(&self, tree: &mut widget::Tree) {
        tree.diff_children(&[self.grid.as_widget(), self.editor.as_widget()]);
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        tree: &mut widget::Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let size = limits.resolve(Length::Fill, Length::Fill, Size::ZERO);
        let (row, column) = self.position.unwrap_or((0, self.prompt_column));
        let x = (column.max(2) as f32 * CELL_WIDTH).min((size.width - CELL_WIDTH).max(0.0));
        let y = row as f32 * CELL_HEIGHT;
        let editor = self.editor.as_widget_mut().layout(
            &mut tree.children[1],
            renderer,
            &layout::Limits::new(Size::ZERO, Size::new(size.width - x, size.height)),
        );
        // Scroll the painted grid with the editor to keep the prompt anchored near the bottom.
        let overflow = (y + editor.size().height - size.height).max(0.0);
        let shift = ((overflow / CELL_HEIGHT).ceil() * CELL_HEIGHT).min(y);
        let grid = self
            .grid
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits);
        layout::Node::with_children(
            size,
            vec![
                grid.move_to(Point::new(0.0, -shift)),
                editor.move_to(Point::new(x, y - shift)),
            ],
        )
    }

    fn operate(
        &mut self,
        tree: &mut widget::Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn widget::Operation,
    ) {
        self.editor.as_widget_mut().operate(
            &mut tree.children[1],
            layout.children().nth(1).unwrap(),
            renderer,
            operation,
        );
    }

    fn update(
        &mut self,
        tree: &mut widget::Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let visible = self.position.is_some();
        if matches!(event, Event::Mouse(mouse::Event::WheelScrolled { .. }))
            && (!visible || layout.child(1).bounds().height < layout.bounds().height)
        {
            return;
        }
        if !visible
            && matches!(event, Event::InputMethod(input_method::Event::Preedit(..)))
            && let Some(message) = &self.reveal_editor
        {
            shell.publish(message.clone());
        }
        let input_method_already_enabled = shell.input_method().is_enabled();
        self.editor.as_widget_mut().update(
            &mut tree.children[1],
            event,
            layout.child(1),
            if visible {
                editor_cursor(layout, cursor)
            } else {
                mouse::Cursor::Unavailable
            },
            renderer,
            clipboard,
            shell,
            viewport,
        );
        if !input_method_already_enabled
            && let InputMethod::Enabled { cursor, .. } = shell.input_method_mut()
        {
            *cursor = *cursor + editor_offset(layout, cursor.y);
        }
    }

    fn mouse_interaction(
        &self,
        tree: &widget::Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        if self.position.is_none() {
            return mouse::Interaction::None;
        }
        self.editor.as_widget().mouse_interaction(
            &tree.children[1],
            layout.child(1),
            editor_cursor(layout, cursor),
            viewport,
            renderer,
        )
    }

    fn draw(
        &self,
        tree: &widget::Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let Some(clip) = bounds.intersection(viewport) else {
            return;
        };
        // The grid opens its own layer. Open the editor layer afterwards so
        // the background quads cover the terminal's original command.
        self.grid.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout.child(0),
            cursor,
            &clip,
        );
        if self.position.is_none() {
            return;
        }
        let editor = layout.child(1);
        let input = editor.bounds();
        let height = input.height.max(self.command_rows as f32 * CELL_HEIGHT);
        let first_row = Rectangle::new(
            Point::new(input.x, input.y),
            Size::new(bounds.x + bounds.width - input.x, CELL_HEIGHT),
        );
        let rest = Rectangle::new(
            Point::new(bounds.x, input.y + CELL_HEIGHT),
            Size::new(bounds.width, (height - CELL_HEIGHT).max(0.0)),
        );
        renderer.with_layer(clip, |renderer| {
            for bounds in [first_row, rest] {
                renderer.fill_quad(
                    renderer::Quad {
                        bounds,
                        ..Default::default()
                    },
                    self.background,
                );
            }
            // Keep the first row after the shell prompt and move subsequent
            // rows to the left, while sharing one editor and selection.
            for band in [first_row, rest] {
                if let Some(visible) = band.intersection(&clip) {
                    let offset = editor_offset(layout, band.y);
                    renderer.with_layer(visible, |renderer| {
                        renderer.with_translation(offset, |renderer| {
                            self.editor.as_widget().draw(
                                &tree.children[1],
                                renderer,
                                theme,
                                style,
                                editor,
                                cursor - offset,
                                &(visible - offset),
                            );
                        });
                    });
                }
            }
        });
    }
}
