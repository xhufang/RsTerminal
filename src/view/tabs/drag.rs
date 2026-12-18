use std::time::Duration;

use iced::advanced::renderer::Renderer as _;
use iced::advanced::{
    Clipboard, Layout, Shell, Widget, layout, overlay, renderer,
    widget::{Operation, Tree, tree},
};
use iced::time::Instant;
use iced::{
    Animation, Element, Event, Length, Point, Rectangle, Renderer, Size, Theme, Vector, border,
    mouse, window,
};

use super::{ADD_WIDTH, Message, TabLayout, Workspace};
use crate::model::{TAB_HEIGHT, TabGroup};
use crate::view::panes::drop_target;

const SCROLL_INTERVAL: Duration = Duration::from_millis(200);
const DRAG_THRESHOLD: f32 = 5.0;

pub(super) struct TabDrag<'a> {
    pub state: &'a Workspace,
    pub group: &'a TabGroup,
    pub grid: TabLayout,
    pub selected_row: Option<usize>,
    pub children: Vec<Element<'a, Message>>,
}

#[derive(Default)]
struct Pointer {
    drag: Option<Drag>,
    selection: Option<(usize, usize, f32)>,
}

struct Drag {
    id: usize,
    source: usize,
    origin: Point,
    target: Option<usize>,
    shifts: Vec<Animation<bool>>,
    next_scroll: Instant,
}

impl Drag {
    fn update_preview(&mut self, target: usize, count: usize, now: Instant) -> bool {
        if self.target == Some(target) && self.shifts.len() == count {
            return self.shifts.iter().any(|shift| shift.is_animating(now));
        }
        self.target = Some(target);
        self.shifts
            .resize_with(count, || Animation::new(false).very_quick());
        for (index, shift) in self.shifts.iter_mut().enumerate() {
            let displaced = (self.source < index && index <= target)
                || (target <= index && index < self.source);
            shift.go_mut(displaced, now);
        }
        true
    }

    // Each displaced tab moves one cell towards the original gap.
    fn offset(&self, index: usize, layout: Layout<'_>, now: Instant) -> Vector {
        let Some(shift) = self.shifts.get(index) else {
            return Vector::ZERO;
        };
        let amount = shift.interpolate(0.0, 1.0, now);
        if amount == 0.0 {
            return Vector::ZERO;
        }
        let next = if index < self.source {
            index + 1
        } else {
            index - 1
        };
        let delta = layout.child(next).position() - layout.child(index).position();
        // Don't animate diagonally across an entire row when wrapping.
        if delta.y != 0.0 && delta.x != 0.0 {
            if shift.value() { delta } else { Vector::ZERO }
        } else {
            delta * amount
        }
    }
}

impl TabDrag<'_> {
    fn destination(&self, source: usize, point: Point, bounds: Rectangle) -> usize {
        let row = ((point.y - bounds.y) / TAB_HEIGHT) as usize;
        let col = ((point.x - bounds.x) / self.grid.width) as usize;
        let index = row * self.grid.columns + col.min(self.grid.columns - 1);
        self.group.tab_destination(source, index)
    }

    fn update_drag(
        &self,
        pointer: &mut Pointer,
        event: &Event,
        bounds: Rectangle,
        cursor: mouse::Cursor,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let workspace = self.state;
        // The scrollable gives us content coordinates. Pane drops use window coordinates.
        let offset = viewport.y - bounds.y;
        let window_point = |point: Point| Point::new(point.x, point.y - offset);
        let state = &mut pointer.drag;
        if state.is_none() && matches!(event, Event::Window(window::Event::RedrawRequested(_))) {
            let selection = self
                .group
                .selected
                .zip(self.selected_row)
                .map(|(id, row)| (id, row, viewport.height));
            // Reveal a new selection or a reflowed row without undoing manual scrolling.
            if selection != pointer.selection {
                pointer.selection = selection;
                if let Some((_, row, height)) = selection {
                    let top = row as f32 * TAB_HEIGHT;
                    let target = offset.clamp(top - (height - TAB_HEIGHT).max(0.0), top);
                    if target != offset {
                        shell.publish(Message::ScrollTabs(self.group.id, target));
                    }
                }
            }
        }
        if state.as_ref().is_some_and(|drag| {
            self.group
                .tabs
                .get(drag.source)
                .is_none_or(|tab| tab.id != drag.id)
        }) || workspace.close_prompt.is_some()
            || workspace.tab_rename.is_some()
            || !workspace.trust.is_empty()
        {
            if state.take().is_some() {
                shell.publish(Message::DragTab(None));
            }
            return;
        }
        match event {
            Event::Mouse(mouse::Event::WheelScrolled {
                delta: mouse::ScrollDelta::Lines { y, .. },
            }) if *y != 0.0 && cursor.is_over(*viewport) && bounds.height > viewport.height => {
                // Keep wheel steps on row boundaries. Touchpads retain smooth pixel scrolling.
                let row = offset / TAB_HEIGHT;
                let next = if *y > 0.0 {
                    row.ceil() - 1.0
                } else {
                    row.floor() + 1.0
                };
                let target = (next * TAB_HEIGHT).clamp(0.0, bounds.height - viewport.height);
                if target != offset {
                    shell.publish(Message::ScrollTabs(self.group.id, target));
                }
                shell.capture_event();
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let Some(point) = cursor.position_over(bounds) else {
                    return;
                };
                let x = point.x - bounds.x;
                let row = ((point.y - bounds.y) / TAB_HEIGHT) as usize;
                let col = (x / self.grid.width) as usize;
                if col >= self.grid.columns || !viewport.contains(point) {
                    return;
                }
                let source = row * self.grid.columns + col;
                let Some(tab) = self.group.tabs.get(source) else {
                    return;
                };
                if !tab.pinned && x % self.grid.width >= self.grid.width - 21.0 {
                    return;
                }
                shell.publish(Message::DragTab(Some(tab.id)));
                *state = Some(Drag {
                    id: tab.id,
                    source,
                    origin: window_point(point),
                    target: None,
                    shifts: Vec::new(),
                    next_scroll: Instant::now() + SCROLL_INTERVAL,
                });
                shell.capture_event();
            }
            Event::Mouse(mouse::Event::CursorMoved { .. })
            | Event::Window(window::Event::RedrawRequested(_)) => {
                let Some(drag) = state else { return };
                let Some(point) = cursor
                    .land()
                    .position()
                    .filter(|p| viewport.contains(*p) && bounds.contains(*p))
                else {
                    if drag.target.take().is_some() {
                        drag.shifts.clear();
                        shell.request_redraw();
                    }
                    return;
                };
                if drag.target.is_none()
                    && drag.origin.distance(window_point(point)) < DRAG_THRESHOLD
                {
                    return;
                }
                let now = Instant::now();
                let target = self.destination(drag.source, point, bounds);
                if drag.update_preview(target, self.group.tabs.len(), now) {
                    shell.request_redraw();
                }
                let range = self.group.reorder_range(drag.source);
                let min = (range.start / self.grid.columns) as f32 * TAB_HEIGHT;
                let max =
                    range.end.div_ceil(self.grid.columns) as f32 * TAB_HEIGHT - viewport.height;
                let target = if point.y < viewport.y + 10.0 && offset > min {
                    (offset - TAB_HEIGHT).max(min)
                } else if point.y > viewport.y + viewport.height - 10.0 && offset < max {
                    (offset + TAB_HEIGHT).min(max)
                } else {
                    return;
                };
                if now >= drag.next_scroll {
                    shell.publish(Message::ScrollTabs(self.group.id, target));
                    drag.next_scroll = now + SCROLL_INTERVAL;
                }
                shell.request_redraw_at(drag.next_scroll);
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if let Some(drag) = state.take() {
                    shell.publish(Message::DragTab(None));
                    if let Some(local) = cursor.land().position() {
                        let point = window_point(local);
                        if drag.target.is_none() && drag.origin.distance(point) < DRAG_THRESHOLD {
                            pointer.selection = None;
                            shell.publish(Message::SelectTab(drag.id));
                        } else if viewport.contains(local) && bounds.contains(local) {
                            let target = self.destination(drag.source, local, bounds);
                            shell.publish(Message::ReorderTab {
                                id: drag.id,
                                target,
                            });
                        } else if let Some((_, action)) = drop_target(workspace, drag.id, point) {
                            shell.publish(action);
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
                    if matches!(event, Event::Mouse(mouse::Event::ButtonPressed(_))) {
                        shell.capture_event();
                    }
                }
            }
            _ => {}
        }
    }
}

impl Widget<Message, Theme, Renderer> for TabDrag<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Pointer>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Pointer::default())
    }

    fn children(&self) -> Vec<Tree> {
        self.children.iter().map(Tree::new).collect()
    }

    fn diff(&self, tree: &mut Tree) {
        // Escape cancels the workspace drag without sending the key to the terminal.
        if self.state.drag_tab.is_none() {
            tree.state.downcast_mut::<Pointer>().drag = None;
        }
        tree.diff_children(&self.children);
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Shrink)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let count = self.group.tabs.len();
        let columns = self.grid.columns;
        let width = self.grid.width;
        let rows = count.div_ceil(columns).max(1);
        let size = limits.resolve(
            Length::Fill,
            Length::Shrink,
            Size::new(0.0, rows as f32 * TAB_HEIGHT),
        );
        let cells = self
            .children
            .iter_mut()
            .zip(&mut tree.children)
            .enumerate()
            .map(|(index, (child, state))| {
                // The inline add button belongs after the last tab, even in a full row.
                let (x, y, cell_width) = if index == count {
                    (count as f32 * width, 0.0, ADD_WIDTH as f32)
                } else {
                    (
                        (index % columns) as f32 * width,
                        (index / columns) as f32 * TAB_HEIGHT,
                        width,
                    )
                };
                let cell = layout::Limits::new(Size::ZERO, Size::new(cell_width, TAB_HEIGHT));
                child
                    .as_widget_mut()
                    .layout(state, renderer, &cell)
                    .move_to(Point::new(x, y))
            })
            .collect();
        layout::Node::with_children(size, cells)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        operation.container(None, layout.bounds());
        operation.traverse(&mut |operation| {
            for ((child, state), cell) in self
                .children
                .iter_mut()
                .zip(&mut tree.children)
                .zip(layout.children())
            {
                child
                    .as_widget_mut()
                    .operate(state, cell, renderer, operation);
            }
        });
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let pointer = tree.state.downcast_mut::<Pointer>();
        self.update_drag(pointer, event, layout.bounds(), cursor, shell, viewport);
        if shell.is_event_captured() {
            return;
        }
        let cursor = if pointer.drag.is_some() {
            mouse::Cursor::Unavailable
        } else {
            cursor
        };
        for ((child, state), cell) in self
            .children
            .iter_mut()
            .zip(&mut tree.children)
            .zip(layout.children())
        {
            child.as_widget_mut().update(
                state, event, cell, cursor, renderer, clipboard, shell, viewport,
            );
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        if tree.state.downcast_ref::<Pointer>().drag.is_some() {
            return mouse::Interaction::Grabbing;
        }
        self.children
            .iter()
            .zip(&tree.children)
            .zip(layout.children())
            .map(|((child, state), cell)| {
                child
                    .as_widget()
                    .mouse_interaction(state, cell, cursor, viewport, renderer)
            })
            .max()
            .unwrap_or_default()
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let drag = tree.state.downcast_ref::<Pointer>().drag.as_ref();
        let preview = drag
            .and_then(|drag| drag.target.map(|target| (drag, target)))
            .filter(|(drag, target)| {
                drag.source < self.group.tabs.len() && *target < self.group.tabs.len()
            });
        let cursor = if drag.is_some() {
            mouse::Cursor::Unavailable
        } else {
            cursor
        };
        let draw_cell = |renderer: &mut Renderer, index: usize, offset: Vector| {
            let cell = layout.child(index);
            let visible = *viewport - offset;
            if !cell.bounds().intersects(&visible) {
                return;
            }
            let draw = |renderer: &mut Renderer| {
                self.children[index].as_widget().draw(
                    &tree.children[index],
                    renderer,
                    theme,
                    style,
                    cell,
                    cursor,
                    &visible,
                );
            };
            if offset == Vector::ZERO {
                draw(renderer);
            } else {
                renderer.with_translation(offset, draw);
            }
        };
        let now = Instant::now();
        for index in 0..self.children.len() {
            let offset = if let Some((drag, _)) = preview {
                if index == drag.source {
                    continue;
                }
                drag.offset(index, layout, now)
            } else {
                Vector::ZERO
            };
            draw_cell(renderer, index, offset);
        }
        if let Some((drag, target)) = preview
            && let Some(clip) = layout.child(target).bounds().intersection(viewport)
        {
            let cell = layout.child(target);
            let accent = self.state.appearance.colors().accent;
            renderer.with_layer(clip, |renderer| {
                let offset = cell.position() - layout.child(drag.source).position();
                draw_cell(renderer, drag.source, offset);
                renderer.fill_quad(
                    renderer::Quad {
                        bounds: cell.bounds(),
                        border: border::rounded(3).width(1).color(accent.scale_alpha(0.8)),
                        ..renderer::Quad::default()
                    },
                    accent.scale_alpha(0.22),
                );
            });
        }
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        if tree.state.downcast_ref::<Pointer>().drag.is_some() {
            return None;
        }
        overlay::from_children(
            &mut self.children,
            tree,
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}
