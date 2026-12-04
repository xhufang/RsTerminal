use iced::advanced::renderer::Renderer as _;
use iced::advanced::{
    Clipboard, Layout, Shell, Widget, layout, renderer,
    widget::{Tree, tree},
};
use iced::{Event, Length, Rectangle, Renderer, Size, Theme, border, mouse, window};
use uuid::Uuid;

use crate::Message;
use crate::style::Colors;
use crate::terminal::ScrollPosition;

pub(super) struct TerminalScrollbar {
    pub session: usize,
    pub tab: Option<Uuid>,
    pub position: Option<ScrollPosition>,
    pub colors: &'static Colors,
}

struct Drag {
    owner: (usize, Option<Uuid>),
    grab: f32,
}

#[derive(Default)]
struct State {
    drag: Option<Drag>,
}

impl TerminalScrollbar {
    fn track(bounds: Rectangle) -> Rectangle {
        Rectangle {
            x: bounds.x + 2.0,
            y: bounds.y + 1.0,
            width: (bounds.width - 4.0).max(0.0),
            height: (bounds.height - 2.0).max(0.0),
        }
    }

    fn thumb(track: Rectangle, position: ScrollPosition) -> Rectangle {
        let ratio = position.page as f32 / (position.max_offset + position.page) as f32;
        let height = (track.height * ratio).max(24.0_f32.min(track.height / 2.0));
        let fraction = position.offset as f32 / position.max_offset as f32;
        Rectangle {
            y: track.y + (track.height - height) * fraction,
            height,
            ..track
        }
    }

    fn seek(
        &self,
        y: f32,
        grab: f32,
        track: Rectangle,
        thumb: Rectangle,
        shell: &mut Shell<'_, Message>,
    ) {
        let travel = track.height - thumb.height;
        if travel > 0.0 {
            shell.publish(Message::SeekTerminalScroll {
                session: self.session,
                tab: self.tab,
                fraction: ((y - track.y - thumb.height * grab) / travel).clamp(0.0, 1.0),
            });
        }
    }
}

impl Widget<Message, Theme, Renderer> for TerminalScrollbar {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(12.0), Length::Fill)
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let size = self.size();
        layout::Node::new(limits.resolve(size.width, size.height, Size::ZERO))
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
        let state = tree.state.downcast_mut::<State>();
        let Some(position) = self.position else {
            state.drag = None;
            return;
        };
        let bounds = layout.bounds();
        let track = Self::track(bounds);
        let thumb = Self::thumb(track, position);
        let owner = (self.session, self.tab);
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if !shell.is_event_captured()
                    && let Some(pointer) = cursor.position_over(bounds)
                    && viewport.contains(pointer)
                    && thumb.height > 0.0
                {
                    let grab = (pointer.y - thumb.y) / thumb.height;
                    let on_thumb = (0.0..=1.0).contains(&grab);
                    let grab = if on_thumb { grab } else { 0.5 };
                    state.drag = Some(Drag { owner, grab });
                    shell.publish(Message::FocusTerminal);
                    if !on_thumb {
                        self.seek(pointer.y, grab, track, thumb, shell);
                    }
                    shell.capture_event();
                    shell.request_redraw();
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                if let Some(drag) = state.drag.as_ref().filter(|drag| drag.owner == owner) {
                    self.seek(position.y, drag.grab, track, thumb, shell);
                    shell.capture_event();
                }
            }
            Event::Mouse(
                mouse::Event::ButtonReleased(mouse::Button::Left) | mouse::Event::CursorLeft,
            )
            | Event::Window(window::Event::Unfocused) => {
                if state.drag.take().is_some() {
                    shell.request_redraw();
                }
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        _renderer: &Renderer,
    ) -> mouse::Interaction {
        let state = tree.state.downcast_ref::<State>();
        if self.position.is_none() {
            mouse::Interaction::None
        } else if state
            .drag
            .as_ref()
            .is_some_and(|drag| drag.owner == (self.session, self.tab))
        {
            mouse::Interaction::Grabbing
        } else if cursor
            .position_over(layout.bounds())
            .is_some_and(|point| viewport.contains(point))
        {
            mouse::Interaction::Grab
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
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let Some(position) = self.position else {
            return;
        };
        let track = Self::track(layout.bounds());
        let thumb = Self::thumb(track, position);
        let active = self.mouse_interaction(tree, layout, cursor, viewport, renderer)
            != mouse::Interaction::None;
        let alpha = if active { 0.85 } else { 0.55 };
        for (bounds, color) in [
            (track, self.colors.rule.scale_alpha(0.65)),
            (thumb, self.colors.secondary.scale_alpha(alpha)),
        ] {
            renderer.fill_quad(
                renderer::Quad {
                    bounds,
                    border: border::rounded(4),
                    ..renderer::Quad::default()
                },
                color,
            );
        }
    }
}
