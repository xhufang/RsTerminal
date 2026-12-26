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
use crate::style::TERMINAL_FONT;
use crate::terminal::TerminalMetrics;
use crate::terminal::caret::Caret;
use crate::{Message, TERMINAL_FOCUS};

pub(super) fn editor(
    (session, tab): (usize, uuid::Uuid),
    content: &EditorContent,
    active: bool,
    metrics: TerminalMetrics,
    foreground: Color,
    background: Color,
    selection: Color,
    caret: Caret,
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
        .min_height(metrics.cell_height * content.line_count().clamp(1, 2) as f32)
        .font(TERMINAL_FONT)
        .size(metrics.font_size)
        .line_height(iced::advanced::text::LineHeight::Absolute(Pixels(
            metrics.cell_height,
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
    with_continuation_prompt(editor, foreground, metrics, caret)
}

pub(super) struct TerminalContinuation<'a> {
    pub grid: Element<'a, Message>,
    pub metrics: TerminalMetrics,
    pub ctrl_held: bool,
    pub editor: Element<'a, Message>,
    pub position: Option<(usize, usize)>,
    pub prompt_column: usize,
    pub reveal_editor: Option<Message>,
    pub command_rows: usize,
    pub background: Color,
}

fn editor_offset(layout: Layout<'_>, y: f32, metrics: TerminalMetrics) -> Vector {
    let input = layout.child(1).bounds();
    if y < input.y + metrics.cell_height {
        return Vector::ZERO;
    }
    let left = layout.bounds().x + 2.0 * metrics.cell_width;
    Vector::new((left - input.x).min(0.0), 0.0)
}

fn editor_cursor(
    layout: Layout<'_>,
    cursor: mouse::Cursor,
    metrics: TerminalMetrics,
) -> mouse::Cursor {
    let offset = cursor.position().map_or(Vector::ZERO, |position| {
        editor_offset(layout, position.y, metrics)
    });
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
        let width = self.metrics.cell_width;
        let height = self.metrics.cell_height;
        let x = (column.max(2) as f32 * width).min((size.width - width).max(0.0));
        let y = row as f32 * height;
        let editor = self.editor.as_widget_mut().layout(
            &mut tree.children[1],
            renderer,
            &layout::Limits::new(Size::ZERO, Size::new(size.width - x, size.height)),
        );
        // Scroll the painted grid with the editor to keep the prompt anchored near the bottom.
        let overflow = (y + editor.size().height - size.height).max(0.0);
        let shift = ((overflow / height).ceil() * height).min(y);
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
        // The draft covers the command rows. Keep links in earlier output interactive.
        let grid_cursor = if visible
            && cursor
                .position()
                .is_some_and(|point| point.y >= layout.child(1).bounds().y)
        {
            mouse::Cursor::Unavailable
        } else {
            cursor
        };
        self.grid.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout.child(0),
            grid_cursor,
            renderer,
            clipboard,
            shell,
            viewport,
        );
        if shell.is_event_captured() {
            return;
        }
        if matches!(event, Event::Mouse(mouse::Event::WheelScrolled { .. }))
            && (self.ctrl_held
                || !visible
                || layout.child(1).bounds().height < layout.bounds().height)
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
                editor_cursor(layout, cursor, self.metrics)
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
            *cursor = *cursor + editor_offset(layout, cursor.y, self.metrics);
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
        if self.grid.as_widget().mouse_interaction(
            &tree.children[0],
            layout.child(0),
            cursor,
            viewport,
            renderer,
        ) == mouse::Interaction::Pointer
        {
            return mouse::Interaction::Pointer;
        }
        if self.position.is_none() {
            return mouse::Interaction::None;
        }
        self.editor.as_widget().mouse_interaction(
            &tree.children[1],
            layout.child(1),
            editor_cursor(layout, cursor, self.metrics),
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
        let cell_height = self.metrics.cell_height;
        let height = input.height.max(self.command_rows as f32 * cell_height);
        let first_row = Rectangle::new(
            Point::new(input.x, input.y),
            Size::new(bounds.x + bounds.width - input.x, cell_height),
        );
        let rest = Rectangle::new(
            Point::new(bounds.x, input.y + cell_height),
            Size::new(bounds.width, (height - cell_height).max(0.0)),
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
                    let offset = editor_offset(layout, band.y, self.metrics);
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
