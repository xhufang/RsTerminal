use iced::advanced::renderer::Renderer as _;
use iced::advanced::{
    Clipboard, Layout, Shell, Widget, layout, renderer,
    widget::{Tree, tree},
};
use iced::{Event, Length, Point, Rectangle, Renderer, Size, Theme, mouse, window};

use crate::Message;
use crate::model::{FileAction, RemoteEditorAction};
use crate::style::Colors;

const RESIZE_EDGE_HEIGHT: u32 = 6;
pub(super) const COLUMN_GAP: f32 = 10.0;

#[derive(Clone, Copy)]
pub(super) enum ResizeTarget {
    Height(f32),
    Sidebar(f32),
    Editor {
        edge: EditorEdge,
        bounds: Rectangle,
        area: Rectangle,
    },
    Column {
        index: usize,
        width: f32,
        available: f32,
    },
}

#[derive(Clone, Copy)]
pub(super) enum EditorEdge {
    Top,
    Bottom,
    Left,
    Right,
}

impl EditorEdge {
    fn vertical_drag(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }

    fn boundary(self, bounds: Rectangle) -> f32 {
        match self {
            Self::Top => bounds.y,
            Self::Bottom => bounds.y + bounds.height,
            Self::Left => bounds.x,
            Self::Right => bounds.x + bounds.width,
        }
    }

    fn resize(self, mut bounds: Rectangle, area: Rectangle, boundary: f32) -> Rectangle {
        let right = bounds.x + bounds.width;
        let bottom = bounds.y + bounds.height;
        let area_right = area.x + area.width;
        let area_bottom = area.y + area.height;
        let min_width = area.width.min(340.0);
        let min_height = area.height.min(250.0);

        match self {
            Self::Top => {
                bounds.y = boundary.clamp(area.y, (bottom - min_height).max(area.y));
                bounds.height = bottom - bounds.y;
            }
            Self::Bottom => {
                bounds.height = boundary
                    .clamp((bounds.y + min_height).min(area_bottom), area_bottom)
                    - bounds.y;
            }
            Self::Left => {
                bounds.x = boundary.clamp(area.x, (right - min_width).max(area.x));
                bounds.width = right - bounds.x;
            }
            Self::Right => {
                bounds.width =
                    boundary.clamp((bounds.x + min_width).min(area_right), area_right) - bounds.x;
            }
        }

        bounds
    }
}

impl ResizeTarget {
    fn coordinate(self, point: Point) -> f32 {
        match self {
            Self::Height(_) => -point.y,
            Self::Editor { edge, .. } if edge.vertical_drag() => point.y,
            Self::Sidebar(_) | Self::Column { .. } | Self::Editor { .. } => point.x,
        }
    }

    fn value(self) -> f32 {
        match self {
            Self::Height(height) => height,
            Self::Sidebar(width) | Self::Column { width, .. } => width,
            Self::Editor { edge, bounds, .. } => edge.boundary(bounds),
        }
    }

    fn resize(self, value: f32) -> Message {
        match self {
            Self::Height(_) => Message::Files(FileAction::Resize(value)),
            Self::Sidebar(_) => Message::ResizeSidebar(value),
            Self::Editor { edge, bounds, area } => {
                Message::RemoteEditor(RemoteEditorAction::Resize(edge.resize(bounds, area, value)))
            }
            Self::Column {
                index, available, ..
            } => Message::Files(FileAction::ResizeColumn {
                index,
                width: value,
                available,
            }),
        }
    }
}

pub(super) struct ResizeEdge {
    pub target: ResizeTarget,
    pub colors: &'static Colors,
}

#[derive(Default)]
struct ResizeDrag {
    anchor: Option<f32>,
}

impl Widget<Message, Theme, Renderer> for ResizeEdge {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<ResizeDrag>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(ResizeDrag::default())
    }

    fn size(&self) -> Size<Length> {
        match self.target {
            ResizeTarget::Height(_) => Size::new(Length::Fill, RESIZE_EDGE_HEIGHT.into()),
            ResizeTarget::Sidebar(_) => Size::new(Length::Fixed(8.0), Length::Fill),
            ResizeTarget::Editor { edge, .. } if edge.vertical_drag() => {
                Size::new(Length::Fill, RESIZE_EDGE_HEIGHT.into())
            }
            ResizeTarget::Editor { .. } => Size::new(RESIZE_EDGE_HEIGHT.into(), Length::Fill),
            ResizeTarget::Column { .. } => Size::new(COLUMN_GAP.into(), Length::Fill),
        }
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
        _viewport: &Rectangle,
    ) {
        let drag = tree.state.downcast_mut::<ResizeDrag>();
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if !shell.is_event_captured()
                    && let Some(position) = cursor.position_over(layout.bounds())
                {
                    drag.anchor = Some(self.target.value() - self.target.coordinate(position));
                    shell.capture_event();
                    shell.request_redraw();
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                if let Some(anchor) = drag.anchor {
                    let value = anchor + self.target.coordinate(*position);
                    shell.publish(self.target.resize(value));
                    shell.capture_event();
                }
            }
            Event::Mouse(
                mouse::Event::ButtonReleased(mouse::Button::Left) | mouse::Event::CursorLeft,
            )
            | Event::Window(window::Event::Unfocused) => {
                if drag.anchor.take().is_some() {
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
        _viewport: &Rectangle,
        _renderer: &Renderer,
    ) -> mouse::Interaction {
        if tree.state.downcast_ref::<ResizeDrag>().anchor.is_some()
            || cursor.is_over(layout.bounds())
        {
            match self.target {
                ResizeTarget::Height(_) => mouse::Interaction::ResizingVertically,
                ResizeTarget::Editor { edge, .. } if edge.vertical_drag() => {
                    mouse::Interaction::ResizingVertically
                }
                ResizeTarget::Editor { .. } => mouse::Interaction::ResizingHorizontally,
                ResizeTarget::Sidebar(_) | ResizeTarget::Column { .. } => {
                    mouse::Interaction::ResizingHorizontally
                }
            }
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
        let color = if self.mouse_interaction(tree, layout, cursor, viewport, renderer)
            != mouse::Interaction::None
        {
            self.colors.accent
        } else {
            self.colors.rule
        };
        let bounds = layout.bounds();
        let line = match self.target {
            ResizeTarget::Editor { .. } => return,
            ResizeTarget::Height(_) => Rectangle {
                height: 1.0,
                ..bounds
            },
            ResizeTarget::Sidebar(_) => Rectangle {
                x: bounds.x + (bounds.width - 1.0) / 2.0,
                width: 1.0,
                ..bounds
            },
            ResizeTarget::Column { .. } => Rectangle {
                x: bounds.x + (bounds.width - 1.0) / 2.0,
                y: bounds.y + 4.0,
                width: 1.0,
                height: (bounds.height - 8.0).max(0.0),
            },
        };
        renderer.fill_quad(
            renderer::Quad {
                bounds: line,
                ..renderer::Quad::default()
            },
            color,
        );
    }
}
