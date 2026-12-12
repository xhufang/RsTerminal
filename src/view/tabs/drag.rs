use std::time::Duration;

use iced::advanced::renderer::Renderer as _;
use iced::advanced::{
    Clipboard, Layout, Shell, Widget, layout, renderer,
    widget::{Tree, tree},
};
use iced::time::Instant;
use iced::{Event, Length, Point, Rectangle, Renderer, Size, Theme, mouse, window};

use super::{Message, Workspace};
use crate::model::TabGroup;
use crate::view::panes::drop_target;

pub(super) struct TabDrag<'a> {
    pub state: &'a Workspace,
    pub group: &'a TabGroup,
    pub width: f32,
}

struct Drag {
    id: usize,
    origin: Point,
    slot: Option<usize>,
    next_scroll: Instant,
}

impl Widget<Message, Theme, Renderer> for TabDrag<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Option<Drag>>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(None::<Drag>)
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
        let state = tree.state.downcast_mut::<Option<Drag>>();
        let bounds = layout.bounds();
        let workspace = self.state;
        if state
            .as_ref()
            .is_some_and(|drag| !self.group.contains(drag.id))
            || workspace.close_prompt.is_some()
            || workspace.tab_rename.is_some()
            || !workspace.trust.is_empty()
        {
            if state.take().is_some() {
                shell.publish(Message::DragTab(None));
            }
            return;
        }
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let Some(point) = cursor.position_over(bounds) else {
                    return;
                };
                let x = point.x - bounds.x;
                let Some(tab) = self.group.tabs.get((x / self.width) as usize) else {
                    return;
                };
                // Let the close button and horizontal scrollbar handle their own presses.
                if !tab.pinned && x % self.width >= self.width - 21.0 {
                    return;
                }
                shell.publish(Message::DragTab(Some(tab.id)));
                *state = Some(Drag {
                    id: tab.id,
                    origin: Point::new(point.x - (viewport.x - bounds.x), point.y),
                    slot: None,
                    next_scroll: Instant::now(),
                });
                shell.capture_event();
            }
            Event::Mouse(mouse::Event::CursorMoved { .. })
            | Event::Window(window::Event::RedrawRequested(_)) => {
                let Some(drag) = state else { return };
                let Some(point) = cursor.land().position() else {
                    return;
                };
                if point.y < bounds.y
                    || point.y > bounds.y + bounds.height
                    || point.x < viewport.x - 12.0
                    || point.x > viewport.x + viewport.width + 12.0
                {
                    if drag.slot.take().is_some() {
                        shell.request_redraw();
                    }
                    return;
                }
                let x = point.x - bounds.x;
                if drag.slot.is_none()
                    && (point.x - (viewport.x - bounds.x) - drag.origin.x).abs() < 5.0
                {
                    return;
                }
                // Scrollable supplies both the cursor and viewport in content coordinates.
                let slot = self
                    .group
                    .tab_slot(drag.id, (x / self.width).round() as usize);
                if drag.slot != Some(slot) {
                    drag.slot = Some(slot);
                    shell.request_redraw();
                }
                let offset = viewport.x - bounds.x;
                let boundary = self.group.pinned_count() as f32 * self.width;
                let (first, last) = if workspace.tab(drag.id).is_some_and(|t| t.pinned) {
                    (0.0, boundary)
                } else {
                    (boundary, bounds.width)
                };
                let max = (last - viewport.width).max(0.0);
                let target = if point.x < viewport.x + 28.0 && offset > first {
                    (offset - 12.0).max(first)
                } else if point.x > viewport.x + viewport.width - 28.0 && offset < max {
                    (offset + 12.0).min(max)
                } else {
                    return;
                };
                let now = Instant::now();
                if now >= drag.next_scroll {
                    shell.publish(Message::ScrollTabs(self.group.id, target));
                    drag.next_scroll = now + Duration::from_millis(16);
                }
                shell.request_redraw_at(drag.next_scroll);
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if let Some(drag) = state.take() {
                    shell.publish(Message::DragTab(None));
                    let point = cursor.land().position().map(|mut point| {
                        point.x -= viewport.x - bounds.x;
                        point
                    });
                    if let Some(point) = point {
                        if drag.origin.distance(point) < 5.0 {
                            shell.publish(Message::SelectTab(drag.id));
                        } else if let Some((_, action)) = drop_target(workspace, drag.id, point) {
                            shell.publish(action);
                        } else if workspace.group_bounds(self.group.id).is_some_and(|r| {
                            r.contains(point) && point.y < r.y + crate::model::TAB_HEIGHT
                        }) {
                            if let Some(slot) = drag.slot {
                                shell.publish(Message::ReorderTab { id: drag.id, slot });
                            } else {
                                shell.publish(Message::SelectTab(drag.id));
                            }
                        }
                    }
                    shell.capture_event();
                    shell.request_redraw();
                }
            }
            Event::Window(window::Event::Unfocused)
            | Event::Mouse(mouse::Event::CursorLeft | mouse::Event::ButtonPressed(_)) => {
                if state.take().is_some() {
                    shell.publish(Message::DragTab(None));
                    shell.request_redraw();
                }
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        _layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &Renderer,
    ) -> mouse::Interaction {
        if tree
            .state
            .downcast_ref::<Option<Drag>>()
            .as_ref()
            .is_some_and(|d| d.slot.is_some())
        {
            mouse::Interaction::Grabbing
        } else {
            mouse::Interaction::None
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        _theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        let Some(slot) = tree
            .state
            .downcast_ref::<Option<Drag>>()
            .as_ref()
            .and_then(|d| d.slot)
        else {
            return;
        };
        let bounds = layout.bounds();
        let x = (slot as f32 * self.width - 1.5).clamp(0.0, (bounds.width - 3.0).max(0.0));
        renderer.fill_quad(
            renderer::Quad {
                bounds: Rectangle {
                    x: bounds.x + x,
                    width: 3.0,
                    ..bounds
                },
                ..renderer::Quad::default()
            },
            self.state.appearance.colors().accent,
        );
    }
}
