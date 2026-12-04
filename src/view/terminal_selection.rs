use iced::advanced::{
    Clipboard, Layout, Shell, Widget, layout, renderer,
    widget::{Tree, tree},
};
use iced::{Event, Length, Point, Rectangle, Renderer, Size, Theme, mouse, window};
use uuid::Uuid;

use crate::Message;
use crate::terminal::{CELL_HEIGHT, CELL_WIDTH, ScreenRow, SelectionPoint};

pub(super) struct TerminalSelection {
    pub session: usize,
    pub tab: Option<Uuid>,
    pub revision: u64,
    pub rows: Vec<ScreenRow>,
    pub columns: usize,
}

#[derive(Default)]
struct Drag(Option<(usize, Option<Uuid>, u64)>);

impl TerminalSelection {
    fn message(&self, position: Point, bounds: Rectangle, extend: bool) -> Option<Message> {
        let row = ((position.y - bounds.y) / CELL_HEIGHT).floor() as usize;
        let line = self
            .rows
            .get(row.min(self.rows.len().saturating_sub(1)))?
            .line;
        let column = (((position.x - bounds.x) / CELL_WIDTH).round() as usize).min(self.columns);
        Some(Message::SelectTerminalText {
            session: self.session,
            tab: self.tab,
            revision: self.revision,
            point: SelectionPoint { line, column },
            extend,
        })
    }
}

impl Widget<Message, Theme, Renderer> for TerminalSelection {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Drag>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Drag::default())
    }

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
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let owner = (self.session, self.tab, self.revision);
        let drag = &mut tree.state.downcast_mut::<Drag>().0;
        let bounds = layout.bounds();
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if !shell.is_event_captured()
                    && let Some(position) = cursor.position_over(bounds)
                    && viewport.contains(position)
                    && let Some(message) = self.message(position, bounds, false)
                {
                    *drag = Some(owner);
                    shell.publish(message);
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) if *drag == Some(owner) => {
                if let Some(message) = self.message(*position, bounds, true) {
                    shell.publish(message);
                    shell.capture_event();
                }
            }
            Event::Mouse(
                mouse::Event::ButtonReleased(mouse::Button::Left) | mouse::Event::CursorLeft,
            )
            | Event::Window(window::Event::Unfocused) => *drag = None,
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        _tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        _renderer: &Renderer,
    ) -> mouse::Interaction {
        if cursor
            .position_over(layout.bounds())
            .is_some_and(|point| viewport.contains(point))
            && !self.rows.is_empty()
        {
            mouse::Interaction::Text
        } else {
            mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        _: &Tree,
        _: &mut Renderer,
        _: &Theme,
        _: &renderer::Style,
        _: Layout<'_>,
        _: mouse::Cursor,
        _: &Rectangle,
    ) {
    }
}
