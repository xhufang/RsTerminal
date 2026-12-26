use std::borrow::Cow;

use iced::advanced::{Clipboard, Layout, Shell, Widget, layout, overlay, renderer, widget};
use iced::widget::{Column, Id, button, container, keyed, responsive, scrollable, text};
use iced::{
    Element, Event, Length, Point, Rectangle, Renderer, Size, Task, Theme, Vector, border, mouse,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::Message;
use crate::model::TerminalCompletion;
use crate::style::{Colors, TERMINAL_FONT, quiet, scroll_thumb, selected, surface};
use crate::terminal::TerminalMetrics;

const ROW_HEIGHT: f32 = 24.0;
const INSET: f32 = 3.0;

pub(super) fn anchor<'a>(
    completion: &'a TerminalCompletion,
    (row, column): (usize, usize),
    metrics: TerminalMetrics,
    row_limit: usize,
    ctrl_held: bool,
    colors: &'static Colors,
) -> Element<'a, Message> {
    let widest = completion
        .suggestions
        .iter()
        .map(|suggestion| suggestion.command().width())
        .max()
        .unwrap_or_default();
    let visible_rows = completion.suggestions.len().min(row_limit);
    let content =
        responsive(move |space| panel(completion, colors, metrics, widest, visible_rows, space))
            .width(Length::Shrink)
            .height(Length::Shrink);
    Element::new(Anchor {
        zoom_session: ctrl_held.then_some(completion.session),
        cell_height: metrics.cell_height,
        menu_height: metrics.scaled(ROW_HEIGHT) * visible_rows as f32 + 2.0 * INSET,
        offset: Vector::new(
            column as f32 * metrics.cell_width,
            (row + 1) as f32 * metrics.cell_height,
        ),
        content: content.into(),
    })
}

struct Anchor<'a> {
    zoom_session: Option<usize>,
    cell_height: f32,
    menu_height: f32,
    offset: Vector,
    content: Element<'a, Message>,
}

impl Widget<Message, Theme, Renderer> for Anchor<'_> {
    fn children(&self) -> Vec<widget::Tree> {
        vec![widget::Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut widget::Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        _: &mut widget::Tree,
        _: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(limits.resolve(Length::Fill, Length::Fill, Size::ZERO))
    }

    fn draw(
        &self,
        _: &widget::Tree,
        _: &mut Renderer,
        _: &Theme,
        _: &renderer::Style,
        _: Layout<'_>,
        _: mouse::Cursor,
        _: &Rectangle,
    ) {
    }

    fn overlay<'a>(
        &'a mut self,
        tree: &'a mut widget::Tree,
        layout: Layout<'a>,
        _: &Renderer,
        _: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'a, Message, Theme, Renderer>> {
        let bounds = layout.bounds();
        let offset = Vector::new(
            self.offset.x.min(bounds.width),
            self.offset.y.min(bounds.height),
        );
        Some(overlay::Element::new(Box::new(Popup {
            zoom_session: self.zoom_session,
            cell_height: self.cell_height,
            menu_height: self.menu_height,
            anchor: layout.position() + translation + offset,
            grid_width: bounds.width,
            content: self.content.as_widget_mut(),
            tree: &mut tree.children[0],
        })))
    }
}

struct Popup<'a> {
    zoom_session: Option<usize>,
    cell_height: f32,
    menu_height: f32,
    anchor: Point,
    grid_width: f32,
    content: &'a mut dyn Widget<Message, Theme, Renderer>,
    tree: &'a mut widget::Tree,
}

impl overlay::Overlay<Message, Theme, Renderer> for Popup<'_> {
    fn layout(&mut self, renderer: &Renderer, bounds: Size) -> layout::Node {
        let below = self.anchor.y.clamp(0.0, bounds.height);
        let above = (below - self.cell_height).max(0.0);
        let room_below = bounds.height - below;
        let open_above = room_below < self.menu_height && above > room_below;
        let space = Size::new(
            self.grid_width.min(bounds.width),
            if open_above { above } else { room_below },
        );
        let node =
            self.content
                .layout(self.tree, renderer, &layout::Limits::new(Size::ZERO, space));
        let left = self
            .anchor
            .x
            .clamp(0.0, (bounds.width - node.size().width).max(0.0));
        let top = if open_above {
            above - node.size().height
        } else {
            below
        };
        node.move_to(Point::new(left, top))
    }

    fn draw(
        &self,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
    ) {
        self.content.draw(
            self.tree,
            renderer,
            theme,
            style,
            layout,
            cursor,
            &layout.bounds(),
        );
    }

    fn operate(
        &mut self,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn widget::Operation,
    ) {
        self.content.operate(self.tree, layout, renderer, operation);
    }

    fn update(
        &mut self,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
    ) {
        let bounds = layout.bounds();
        if let Some(id) = self.zoom_session
            && let Event::Mouse(mouse::Event::WheelScrolled { delta }) = event
            && cursor.is_over(bounds)
        {
            shell.publish(Message::TerminalWheel(id, *delta));
            shell.capture_event();
            return;
        }
        self.content.update(
            self.tree, event, layout, cursor, renderer, clipboard, shell, &bounds,
        );
        // Keep clicks and wheel events at the edge of the list away from panels underneath.
        if cursor.is_over(bounds)
            && matches!(
                event,
                Event::Mouse(
                    mouse::Event::WheelScrolled { .. }
                        | mouse::Event::ButtonPressed(_)
                        | mouse::Event::ButtonReleased(_)
                )
            )
        {
            shell.capture_event();
        }
    }

    fn mouse_interaction(
        &self,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        let bounds = layout.bounds();
        if cursor.is_over(bounds) {
            self.content
                .mouse_interaction(self.tree, layout, cursor, &bounds, renderer)
                .max(mouse::Interaction::Idle)
        } else {
            mouse::Interaction::None
        }
    }
}

fn panel<'a>(
    completion: &'a TerminalCompletion,
    colors: &'static Colors,
    metrics: TerminalMetrics,
    widest: usize,
    visible_rows: usize,
    space: Size,
) -> Element<'a, Message> {
    const ROW_PADDING: f32 = 7.0;
    const SCROLLBAR_WIDTH: f32 = 6.0;
    const SCROLLBAR_SPACING: f32 = 3.0;

    let total = completion.suggestions.len();
    let row_height = metrics.scaled(ROW_HEIGHT);
    let rows_that_fit = ((space.height - 2.0 * INSET) / row_height).floor().max(1.0) as usize;
    let count = visible_rows.min(rows_that_fit);
    let height = (count as f32 * row_height + 2.0 * INSET).min(space.height);
    let scrolls = total as f32 * row_height + 2.0 * INSET > height;
    let mut text_margin = 2.0 * (INSET + ROW_PADDING + 1.0);
    if scrolls {
        text_margin += SCROLLBAR_WIDTH + SCROLLBAR_SPACING;
    }
    let width = space.width.min(
        (widest as f32 * metrics.cell_width + text_margin)
            .ceil()
            .max(360.0),
    );
    let label_columns = ((width - text_margin) / metrics.cell_width).max(0.0) as usize;

    let mut commands = Column::new();
    for (index, suggestion) in completion.suggestions.iter().enumerate() {
        let label = container(
            text(completion_label(suggestion.command(), label_columns))
                .font(TERMINAL_FONT)
                .size(metrics.font_size)
                .wrapping(iced::widget::text::Wrapping::None),
        )
        .width(Length::Fill)
        .clip(true);
        commands = commands.push(
            button(label)
                .width(Length::Fill)
                .height(row_height)
                .padding([2.0, ROW_PADDING])
                .style(if completion.selected == Some(index) {
                    selected
                } else {
                    quiet
                })
                .on_press(Message::AcceptTerminalSuggestion {
                    session: completion.session,
                    tab: completion.tab,
                    suggestion: suggestion.clone(),
                }),
        );
    }
    let commands: Element<'_, Message> = if scrolls {
        let scrollbar = scrollable::Scrollbar::new()
            .width(SCROLLBAR_WIDTH)
            .scroller_width(SCROLLBAR_WIDTH)
            .spacing(SCROLLBAR_SPACING);
        let list = scrollable(commands)
            .id(completion.scroll_id())
            .height(Length::Fill)
            .direction(scrollable::Direction::Vertical(scrollbar))
            .style(scroll_thumb);
        keyed::Column::new().push(completion.id, list).into()
    } else {
        commands.into()
    };
    container(commands)
        .width(width)
        .height(height)
        .padding(INSET)
        .clip(true)
        .style(move |_| container::Style {
            border: border::rounded(5).width(1).color(colors.rule),
            ..surface(colors.panel)
        })
        .into()
}

pub(crate) fn reveal_terminal_completion(
    id: Id,
    index: usize,
    metrics: TerminalMetrics,
) -> Task<Message> {
    use widget::{
        Operation,
        operation::scrollable::{AbsoluteOffset, Scrollable},
    };

    struct RevealRow {
        id: Id,
        top: f32,
        height: f32,
    }

    impl Operation<Message> for RevealRow {
        fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<Message>)) {
            operate(self);
        }

        fn scrollable(
            &mut self,
            id: Option<&Id>,
            bounds: Rectangle,
            content_bounds: Rectangle,
            translation: Vector,
            state: &mut dyn Scrollable,
        ) {
            if id != Some(&self.id) {
                return;
            }
            let bottom = self.top + self.height;
            let offset = if self.top < translation.y {
                self.top
            } else if bottom > translation.y + bounds.height {
                bottom - bounds.height
            } else {
                return;
            };
            state.scroll_to(AbsoluteOffset {
                x: None,
                y: Some(offset.min((content_bounds.height - bounds.height).max(0.0))),
            });
        }
    }

    let height = metrics.scaled(ROW_HEIGHT);
    widget::operate(RevealRow {
        id,
        top: index as f32 * height,
        height,
    })
}

fn completion_label(command: &str, columns: usize) -> Cow<'_, str> {
    if command.width() <= columns {
        return Cow::Borrowed(command);
    }
    if columns == 0 {
        return Cow::Borrowed("");
    }
    let mut tail_columns = columns - 1; // Reserve a cell for the ellipsis.
    let prefix = command
        .split_once(' ')
        .map(|(verb, _)| verb)
        .filter(|verb| !verb.is_empty() && verb.width() + 1 < tail_columns);
    if let Some(verb) = prefix {
        tail_columns -= verb.width() + 1;
    }

    let mut tail_start = command.len();
    for (index, character) in command.char_indices().rev() {
        let width = character.width().unwrap_or_default();
        if width > tail_columns {
            break;
        }
        tail_columns -= width;
        if width != 0 {
            tail_start = index;
        }
    }
    let tail = &command[tail_start..];
    Cow::Owned(match prefix {
        Some(verb) => format!("{verb} …{tail}"),
        None => format!("…{tail}"),
    })
}
