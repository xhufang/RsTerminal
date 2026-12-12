use std::time::Duration;

use iced::advanced::renderer::Renderer as _;
use iced::advanced::{
    Clipboard, Layout, Shell, Widget, layout, renderer,
    widget::{Tree, tree},
};
use iced::time::Instant;
use iced::{Event, Length, Rectangle, Renderer, Size, Theme, mouse, window};

use super::{Message, TAB_WIDTH, Workspace};

pub(super) struct TabDrag<'a>(pub &'a Workspace);

struct Drag {
    id: usize,
    start: f32,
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
        let workspace = self.0;
        if state
            .as_ref()
            .is_some_and(|drag| !workspace.sessions.contains_key(&drag.id))
            || workspace.close_prompt.is_some()
            || workspace.tab_rename.is_some()
            || !workspace.trust.is_empty()
        {
            *state = None;
            return;
        }
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let Some(point) = cursor.position_over(bounds) else {
                    return;
                };
                let x = point.x - bounds.x;
                let Some(&id) = workspace.tabs.get((x / TAB_WIDTH) as usize) else {
                    return;
                };
                // Let the close button and horizontal scrollbar handle their own presses.
                if !workspace.sessions[&id].pinned && x % TAB_WIDTH >= TAB_WIDTH - 21.0 {
                    return;
                }
                *state = Some(Drag {
                    id,
                    start: x,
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
                let x = point.x - bounds.x;
                if drag.slot.is_none() && (x - drag.start).abs() < 5.0 {
                    return;
                }
                // Scrollable supplies both the cursor and viewport in content coordinates.
                let slot = workspace.tab_slot(drag.id, (x / TAB_WIDTH).round() as usize);
                if drag.slot != Some(slot) {
                    drag.slot = Some(slot);
                    shell.request_redraw();
                }
                let offset = viewport.x - bounds.x;
                let boundary = workspace.pinned_count() as f32 * TAB_WIDTH;
                let (first, last) = if workspace.sessions[&drag.id].pinned {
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
                    shell.publish(Message::ScrollTabs(target));
                    drag.next_scroll = now + Duration::from_millis(16);
                }
                shell.request_redraw_at(drag.next_scroll);
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if let Some(drag) = state.take() {
                    if let Some(slot) = drag.slot {
                        shell.publish(Message::ReorderTab { id: drag.id, slot });
                    } else if cursor.is_over(bounds) {
                        shell.publish(Message::SelectSession(drag.id));
                    }
                    shell.capture_event();
                    shell.request_redraw();
                }
            }
            Event::Window(window::Event::Unfocused)
            | Event::Mouse(mouse::Event::CursorLeft | mouse::Event::ButtonPressed(_)) => {
                if state.take().is_some() {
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
        let x = (slot as f32 * TAB_WIDTH - 1.5).clamp(0.0, (bounds.width - 3.0).max(0.0));
        renderer.fill_quad(
            renderer::Quad {
                bounds: Rectangle {
                    x: bounds.x + x,
                    width: 3.0,
                    ..bounds
                },
                ..renderer::Quad::default()
            },
            self.0.appearance.colors().accent,
        );
    }
}
