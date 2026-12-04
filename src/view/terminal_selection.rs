use iced::advanced::{
    Clipboard, Layout, Shell, Widget, layout, mouse, renderer,
    widget::{Tree, tree},
};
use iced::{Event, Length, Point, Rectangle, Renderer, Size, Theme, keyboard, window};
use uuid::Uuid;

use crate::Message;
use crate::terminal::{CELL_HEIGHT, CELL_WIDTH, MouseSelection, ScreenRow, SelectionPoint};

const DRAG_THRESHOLD: f32 = 3.0;

pub(super) struct TerminalSelection {
    pub session: usize,
    pub tab: Option<Uuid>,
    pub revision: u64,
    pub rows: Vec<ScreenRow>,
    pub columns: usize,
    pub shift: bool,
}

struct Pointer {
    drag: Option<Drag>,
    click: Option<((usize, Option<Uuid>), mouse::Click)>,
    shift: bool,
}

struct Drag {
    owner: (usize, Option<Uuid>, u64),
    origin: Point,
    anchor: SelectionPoint,
    extend: bool,
    moved: bool,
}

impl TerminalSelection {
    fn point(&self, position: Point, bounds: Rectangle) -> Option<SelectionPoint> {
        let y = position.y - bounds.y;
        let row = (y / CELL_HEIGHT) as usize;
        let (line, column) = if y < 0.0 {
            (self.rows.first()?.line, 0)
        } else if let Some(row) = self.rows.get(row) {
            let column = ((position.x - bounds.x) / CELL_WIDTH).round() as usize;
            (row.line, column.min(self.columns))
        } else {
            (self.rows.last()?.line, self.columns)
        };
        Some(SelectionPoint { line, column })
    }

    fn select(&self, point: SelectionPoint, extend: bool) -> Message {
        Message::SelectTerminalText {
            session: self.session,
            tab: self.tab,
            revision: self.revision,
            point,
            extend,
        }
    }

    fn finish(&self, selection: Option<MouseSelection>) -> Message {
        Message::FinishTerminalSelection {
            session: self.session,
            tab: self.tab,
            revision: self.revision,
            selection,
        }
    }
}

impl Widget<Message, Theme, Renderer> for TerminalSelection {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Pointer>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Pointer {
            drag: None,
            click: None,
            shift: self.shift,
        })
    }

    fn diff(&self, tree: &mut Tree) {
        tree.state.downcast_mut::<Pointer>().shift = self.shift;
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
        let pointer = tree.state.downcast_mut::<Pointer>();
        let drag = &mut pointer.drag;
        let bounds = layout.bounds();
        match event {
            Event::Keyboard(keyboard::Event::ModifiersChanged(modifiers)) => {
                pointer.shift = modifiers.shift();
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)) => {
                if !shell.is_event_captured()
                    && let Some(position) = cursor.position_over(bounds)
                    && viewport.contains(position)
                {
                    *drag = None;
                    pointer.click = None;
                    shell.publish(Message::OpenTerminalMenu {
                        session: self.session,
                        tab: self.tab,
                        position,
                    });
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if !shell.is_event_captured()
                    && let Some(position) = cursor.position_over(bounds)
                    && viewport.contains(position)
                    && let Some(point) = self.point(position, bounds)
                {
                    let extend = pointer.shift && self.tab.is_some();
                    *drag = Some(Drag {
                        owner,
                        origin: position,
                        anchor: point,
                        extend,
                        moved: false,
                    });
                    shell.publish(if extend {
                        Message::FocusTerminal
                    } else {
                        self.select(point, false)
                    });
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                if let Some(drag) = drag.as_mut().filter(|drag| drag.owner == owner) {
                    drag.moved |= drag.origin.distance(*position) >= DRAG_THRESHOLD;
                    if drag.moved
                        && let Some(point) = self.point(*position, bounds)
                    {
                        if drag.extend {
                            shell.publish(self.select(drag.anchor, false));
                            drag.extend = false;
                        }
                        shell.publish(self.select(point, true));
                    }
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                let Some(drag) = drag
                    .take()
                    .filter(|drag| drag.owner == owner && !shell.is_event_captured())
                else {
                    return;
                };
                if drag.moved {
                    pointer.click = None;
                    if let Some(point) = cursor
                        .position()
                        .and_then(|position| self.point(position, bounds))
                    {
                        shell.publish(self.select(point, true));
                    }
                    shell.publish(self.finish(None));
                    shell.capture_event();
                    return;
                }
                let Some(position) = cursor.position_over(bounds).filter(|&position| {
                    viewport.contains(position)
                        && drag.origin.distance(position) < DRAG_THRESHOLD
                        && position.y - bounds.y < self.rows.len() as f32 * CELL_HEIGHT
                }) else {
                    pointer.click = None;
                    return;
                };
                let Some(mut point) = self.point(position, bounds) else {
                    return;
                };
                let click_owner = (self.session, self.tab);
                let previous = pointer
                    .click
                    .take()
                    .filter(|(owner, _)| *owner == click_owner)
                    .map(|(_, click)| click);
                if !drag.extend {
                    let click = mouse::Click::new(position, mouse::Button::Left, previous);
                    match click.kind() {
                        mouse::click::Kind::Single => pointer.click = Some((click_owner, click)),
                        mouse::click::Kind::Double => {
                            pointer.click = Some((click_owner, click));
                            point.column =
                                (((position.x - bounds.x) / CELL_WIDTH) as usize).min(self.columns);
                            shell.publish(self.finish(Some(MouseSelection::Word(point))));
                            shell.capture_event();
                            return;
                        }
                        mouse::click::Kind::Triple => {
                            shell.publish(self.finish(Some(MouseSelection::Line(point.line))));
                            shell.capture_event();
                            return;
                        }
                    }
                }
                if let Some(tab) = self.tab {
                    shell.publish(Message::MoveTerminalCursor {
                        session: self.session,
                        tab,
                        revision: self.revision,
                        point,
                        extend: drag.extend,
                    });
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::WheelScrolled { .. }) => {
                pointer.click = None;
                if drag.as_ref().is_some_and(|drag| !drag.moved) {
                    *drag = None;
                }
            }
            Event::Mouse(mouse::Event::CursorLeft) => {
                if drag
                    .take()
                    .is_some_and(|drag| drag.owner == owner && drag.moved)
                {
                    shell.publish(self.finish(None));
                }
                pointer.click = None;
            }
            Event::Window(window::Event::Unfocused) => {
                pointer.shift = false;
                pointer.click = None;
                *drag = None;
            }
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
