use iced::advanced::renderer::Renderer as _;
use iced::advanced::{
    Clipboard, Layout, Shell, Widget, layout, renderer,
    widget::{Tree, tree},
};
use iced::widget::{column, container, opaque, pin, responsive, row, space, stack};
use iced::{Color, Element, Event, Length, Point, Rectangle, Renderer, Size, Theme, mouse, window};

use crate::Message;
use crate::model::FileAction;
use crate::style::{Colors, surface};

const RESIZE_EDGE_HEIGHT: u32 = 6;
pub(super) const COLUMN_GAP: f32 = 10.0;

#[derive(Clone, Copy)]
pub(super) enum ResizeTarget {
    Height(f32),
    Sidebar(f32),
    Dialog {
        edge: DialogEdge,
        bounds: Rectangle,
        area: Rectangle,
        minimum: Size,
        on_resize: fn(Rectangle) -> Message,
    },
    Column {
        index: usize,
        width: f32,
        available: f32,
    },
}

#[derive(Clone, Copy)]
pub(super) enum DialogEdge {
    Top,
    Bottom,
    Left,
    Right,
}

impl DialogEdge {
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

    fn resize(
        self,
        mut bounds: Rectangle,
        area: Rectangle,
        minimum: Size,
        boundary: f32,
    ) -> Rectangle {
        let right = bounds.x + bounds.width;
        let bottom = bounds.y + bounds.height;
        let area_right = area.x + area.width;
        let area_bottom = area.y + area.height;
        let min_width = area.width.min(minimum.width);
        let min_height = area.height.min(minimum.height);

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

pub(super) fn dialog<'a>(
    previous_bounds: Option<Rectangle>,
    default_size: Size,
    minimum: Size,
    fullscreen: bool,
    colors: &'static Colors,
    on_resize: fn(Rectangle) -> Message,
    panel: impl Fn(Size) -> Element<'a, Message> + 'a,
) -> Element<'a, Message> {
    opaque(responsive(move |viewport| {
        let inset = if fullscreen {
            Point::ORIGIN
        } else {
            Point::new(
                12.0_f32.min(viewport.width / 2.0),
                12.0_f32.min(viewport.height / 2.0),
            )
        };
        let area = Rectangle::new(
            inset,
            Size::new(
                viewport.width - inset.x * 2.0,
                viewport.height - inset.y * 2.0,
            ),
        );
        let preferred = if fullscreen {
            area.size()
        } else {
            previous_bounds.map_or(default_size, |bounds| bounds.size())
        };
        let size = Size::new(
            preferred.width.min(area.width),
            preferred.height.min(area.height),
        );
        let origin = previous_bounds.map_or(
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
                target: ResizeTarget::Dialog {
                    edge,
                    bounds,
                    area,
                    minimum,
                    on_resize,
                },
                colors,
            })
        };
        let mut dialog = stack![panel(size)];
        if !fullscreen {
            dialog = dialog.push(column![
                edge(DialogEdge::Top),
                row![
                    edge(DialogEdge::Left),
                    space().width(Length::Fill),
                    edge(DialogEdge::Right),
                ]
                .height(Length::Fill),
                edge(DialogEdge::Bottom),
            ]);
        }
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

impl ResizeTarget {
    fn coordinate(self, point: Point) -> f32 {
        match self {
            Self::Height(_) => -point.y,
            Self::Dialog { edge, .. } if edge.vertical_drag() => point.y,
            Self::Sidebar(_) | Self::Column { .. } | Self::Dialog { .. } => point.x,
        }
    }

    fn value(self) -> f32 {
        match self {
            Self::Height(height) => height,
            Self::Sidebar(width) | Self::Column { width, .. } => width,
            Self::Dialog { edge, bounds, .. } => edge.boundary(bounds),
        }
    }

    fn resize(self, value: f32) -> Message {
        match self {
            Self::Height(_) => Message::Files(FileAction::Resize(value)),
            Self::Sidebar(_) => Message::ResizeSidebar(value),
            Self::Dialog {
                edge,
                bounds,
                area,
                minimum,
                on_resize,
            } => on_resize(edge.resize(bounds, area, minimum, value)),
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
            ResizeTarget::Dialog { edge, .. } if edge.vertical_drag() => {
                Size::new(Length::Fill, RESIZE_EDGE_HEIGHT.into())
            }
            ResizeTarget::Dialog { .. } => Size::new(RESIZE_EDGE_HEIGHT.into(), Length::Fill),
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
                ResizeTarget::Dialog { edge, .. } if edge.vertical_drag() => {
                    mouse::Interaction::ResizingVertically
                }
                ResizeTarget::Dialog { .. } => mouse::Interaction::ResizingHorizontally,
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
        } else if matches!(self.target, ResizeTarget::Sidebar(_)) {
            return;
        } else {
            self.colors.rule
        };
        let bounds = layout.bounds();
        let line = match self.target {
            ResizeTarget::Dialog { .. } => return,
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
