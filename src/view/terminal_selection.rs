use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;

use iced::advanced::{
    Clipboard, Layout, Renderer as _, Shell, Widget,
    graphics::text::{Paragraph, cosmic_text::LayoutRun},
    layout, mouse, renderer,
    text::{self, Paragraph as _, Renderer as _},
    widget::{Tree, tree},
};
use iced::{
    Color, Event, Length, Pixels, Point, Rectangle, Renderer, Size, Theme, Vector, alignment,
    keyboard, time::Instant, window,
};
use uuid::Uuid;

use crate::Message;
use crate::style::TERMINAL_FONT;
use crate::terminal::{
    MouseSelection, ScreenContent, ScreenRow, SelectionPoint, Terminal, TerminalMetrics,
};

const DRAG_THRESHOLD: f32 = 3.0;
const CARET_ECHO_TIMEOUT: Duration = Duration::from_millis(600);

pub(super) struct TerminalSurface {
    pub session: usize,
    pub metrics: TerminalMetrics,
    pub tab: Option<Uuid>,
    pub revision: u64,
    pub rows: Arc<[ScreenRow]>,
    pub columns: usize,
    pub shift: bool,
    pub terminal: Option<Arc<Terminal>>,
    pub content: ScreenContent,
    pub foreground: Color,
    pub cursor: Option<(usize, usize, Color)>,
}

struct Pointer {
    drag: Option<Drag>,
    click: Option<((usize, Option<Uuid>), mouse::Click)>,
    shift: bool,
    content: Option<ScreenContent>,
    paragraph: Paragraph,
    pending_caret: Option<PendingCaret>,
}

struct Drag {
    owner: (usize, Option<Uuid>, u64),
    origin: Point,
    anchor: SelectionPoint,
    end: SelectionPoint,
    command: Option<RangeInclusive<SelectionPoint>>,
    word_anchor: Option<SelectionPoint>,
    extend: bool,
    moved: bool,
}

impl Drag {
    fn caret(&self) -> Option<SelectionPoint> {
        let command = self.command.as_ref().filter(|_| !self.extend)?;
        Some(self.end.clamp(*command.start(), *command.end()))
    }
}

struct PendingCaret {
    owner: (usize, Option<Uuid>, u64),
    point: SelectionPoint,
    deadline: Instant,
}

impl TerminalSurface {
    fn points(
        &self,
        paragraph: &Paragraph,
        position: Point,
        bounds: Rectangle,
    ) -> Option<(SelectionPoint, Option<SelectionPoint>)> {
        let y = position.y - bounds.y;
        if y < 0.0 {
            return Some((
                SelectionPoint {
                    line: self.rows.first()?.line,
                    column: 0,
                },
                None,
            ));
        }
        let index = (y / self.metrics.cell_height) as usize;
        let Some(row) = self.rows.get(index) else {
            return Some((
                SelectionPoint {
                    line: self.rows.last()?.line,
                    column: self.columns,
                },
                None,
            ));
        };
        let x = position.x - bounds.x;
        let mut word_column = None;
        let column = if let Some(run) = row_layout(paragraph, index) {
            if let Some(glyph) = run
                .glyphs
                .iter()
                .find(|glyph| (glyph.x..glyph.x + glyph.w).contains(&x))
            {
                let start = row.text_columns.column_at(glyph.start);
                let end = row.text_columns.column_at(glyph.end);
                let width = (end - start).max(1);
                let fraction = (x - glyph.x) / glyph.w;
                let fraction = if glyph.level.is_rtl() {
                    1.0 - fraction
                } else {
                    fraction
                };
                let offset = fraction * width as f32;
                word_column = Some(start + (offset as usize).min(width - 1));
            }
            if !run.rtl && x >= run.line_w {
                row.text_columns.column_at(run.text.len())
                    + ((x - run.line_w) / self.metrics.cell_width).round() as usize
            } else {
                paragraph
                    .buffer()
                    .hit(x, y)
                    .filter(|caret| caret.line == index)
                    .map_or(0, |caret| row.text_columns.column_at(caret.index))
            }
        } else {
            (x / self.metrics.cell_width).round() as usize
        };
        Some((
            SelectionPoint {
                line: row.line,
                column: column.min(self.columns),
            },
            word_column
                .filter(|&column| column < self.columns)
                .map(|column| SelectionPoint {
                    line: row.line,
                    column,
                }),
        ))
    }

    fn cursor_x(&self, paragraph: &Paragraph, index: usize, column: usize) -> f32 {
        let Some((row, run)) = self.rows.get(index).zip(row_layout(paragraph, index)) else {
            return column as f32 * self.metrics.cell_width;
        };
        let text_end = row.text_columns.column_at(run.text.len());
        if column > text_end {
            return run.line_w + (column - text_end) as f32 * self.metrics.cell_width;
        }
        let byte = row.text_columns.byte_at(column);
        if let Some(glyph) = run
            .glyphs
            .iter()
            .find(|glyph| glyph.start <= byte && byte <= glyph.end && glyph.w > 0.0)
        {
            let start = row.text_columns.column_at(glyph.start);
            let end = row.text_columns.column_at(glyph.end);
            let width = (end - start).max(1);
            let fraction = (column.saturating_sub(start) as f32 / width as f32).min(1.0);
            return glyph.x
                + glyph.w
                    * if glyph.level.is_rtl() {
                        1.0 - fraction
                    } else {
                        fraction
                    };
        }
        run.line_w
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

    fn finish_pointer(&self, pointer: &mut Pointer, drag: &Drag, shell: &mut Shell<'_, Message>) {
        if let Some(point) = drag.caret() {
            let deadline = Instant::now() + CARET_ECHO_TIMEOUT;
            pointer.pending_caret = Some(PendingCaret {
                owner: drag.owner,
                point,
                deadline,
            });
            shell.request_redraw_at(deadline);
        }
        shell.publish(self.finish(None));
    }

    fn drag_to(&self, drag: &mut Drag, point: SelectionPoint, shell: &mut Shell<'_, Message>) {
        if point != drag.end {
            if drag.extend {
                shell.publish(self.select(drag.anchor, false));
                drag.extend = false;
            }
            drag.end = point;
            shell.publish(self.select(point, true));
        }
    }
}

fn row_layout(paragraph: &Paragraph, index: usize) -> Option<LayoutRun<'_>> {
    paragraph
        .buffer()
        .layout_runs()
        .find(|run| run.line_i == index)
}

impl Widget<Message, Theme, Renderer> for TerminalSurface {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Pointer>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Pointer {
            drag: None,
            click: None,
            shift: self.shift,
            content: None,
            paragraph: Paragraph::default(),
            pending_caret: None,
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
        tree: &mut Tree,
        _renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let bounds = limits.resolve(Length::Fill, Length::Fill, Size::ZERO);
        let pointer = tree.state.downcast_mut::<Pointer>();
        let format = text::Text {
            content: (),
            bounds,
            size: Pixels(self.metrics.font_size),
            line_height: text::LineHeight::Absolute(Pixels(self.metrics.cell_height)),
            font: TERMINAL_FONT,
            align_x: text::Alignment::Default,
            align_y: alignment::Vertical::Top,
            shaping: match &self.content {
                ScreenContent::Plain(_) => text::Shaping::default(),
                ScreenContent::Rich(_) => text::Shaping::Advanced,
            },
            wrapping: text::Wrapping::None,
        };
        let unchanged = match (&pointer.content, &self.content) {
            (Some(ScreenContent::Rich(old)), ScreenContent::Rich(new)) => {
                Arc::ptr_eq(old, new) || old == new
            }
            (Some(ScreenContent::Plain(old)), ScreenContent::Plain(new)) => {
                Arc::ptr_eq(old, new) || old == new
            }
            _ => false,
        };
        if !unchanged
            || matches!(
                pointer.paragraph.compare(format.with_content(())),
                text::Difference::Shape
            )
        {
            pointer.paragraph = match &self.content {
                ScreenContent::Plain(value) => {
                    Paragraph::with_text(format.with_content(value.as_ref()))
                }
                ScreenContent::Rich(spans) => {
                    Paragraph::with_spans(format.with_content(spans.as_ref()))
                }
            };
            pointer.content = Some(self.content.clone());
        } else if pointer.paragraph.bounds() != bounds {
            pointer.paragraph.resize(bounds);
        }
        layout::Node::new(bounds)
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
            Event::Keyboard(keyboard::Event::KeyPressed { .. }) => {
                if pointer.pending_caret.take().is_some() {
                    shell.request_redraw();
                }
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)) => {
                if !shell.is_event_captured()
                    && !self.rows.is_empty()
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
                    && let Some((point, word_anchor)) =
                        self.points(&pointer.paragraph, position, bounds)
                {
                    let extend = pointer.shift && self.tab.is_some();
                    let command = self.terminal.as_ref().and_then(|terminal| {
                        terminal.command_drag_range(self.revision, point.line)
                    });
                    pointer.pending_caret = None;
                    *drag = Some(Drag {
                        owner,
                        origin: position,
                        anchor: point,
                        end: point,
                        command,
                        word_anchor,
                        extend,
                        moved: false,
                    });
                    shell.publish(if extend {
                        Message::FocusTerminal(self.session)
                    } else {
                        self.select(point, false)
                    });
                    shell.request_redraw();
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                if let Some(drag) = drag.as_mut().filter(|drag| drag.owner == owner) {
                    drag.moved |= drag.origin.distance(*position) >= DRAG_THRESHOLD;
                    if drag.moved
                        && let Some((point, _)) = self.points(&pointer.paragraph, *position, bounds)
                    {
                        self.drag_to(drag, point, shell);
                    }
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                let Some(mut drag) = drag
                    .take()
                    .filter(|drag| drag.owner == owner && !shell.is_event_captured())
                else {
                    return;
                };
                shell.request_redraw();
                if drag.moved {
                    pointer.click = None;
                    if let Some((point, _)) = cursor
                        .position()
                        .and_then(|position| self.points(&pointer.paragraph, position, bounds))
                    {
                        self.drag_to(&mut drag, point, shell);
                    }
                    self.finish_pointer(pointer, &drag, shell);
                    shell.capture_event();
                    return;
                }
                let Some(position) = cursor.position_over(bounds).filter(|&position| {
                    viewport.contains(position)
                        && drag.origin.distance(position) < DRAG_THRESHOLD
                        && position.y - bounds.y < self.rows.len() as f32 * self.metrics.cell_height
                }) else {
                    pointer.click = None;
                    return;
                };
                let Some((point, _)) = self.points(&pointer.paragraph, position, bounds) else {
                    return;
                };
                let click_owner = (self.session, self.tab);
                let previous = pointer
                    .click
                    .take()
                    .filter(|(owner, _)| *owner == click_owner)
                    .map(|(_, click)| click);
                if !drag.extend {
                    let click = mouse::Click::new(drag.origin, mouse::Button::Left, previous);
                    match click.kind() {
                        mouse::click::Kind::Single => pointer.click = Some((click_owner, click)),
                        mouse::click::Kind::Double => {
                            pointer.click = Some((click_owner, click));
                            if let Some(point) = drag.word_anchor {
                                shell.publish(self.finish(Some(MouseSelection::Word(point))));
                            }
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
                if drag.extend
                    && let Some(tab) = self.tab
                {
                    shell.publish(Message::ExtendTerminalSelection {
                        session: self.session,
                        tab,
                        revision: self.revision,
                        point,
                    });
                } else {
                    self.finish_pointer(pointer, &drag, shell);
                }
                shell.capture_event();
            }
            Event::Mouse(mouse::Event::WheelScrolled { .. }) => {
                pointer.click = None;
                pointer.pending_caret = None;
                if drag.as_ref().is_some_and(|drag| !drag.moved) {
                    *drag = None;
                } else if let Some(drag) = drag {
                    drag.command = None;
                }
            }
            Event::Mouse(mouse::Event::CursorLeft) => {
                if let Some(drag) = drag.take().filter(|drag| drag.owner == owner) {
                    if drag.moved {
                        self.finish_pointer(pointer, &drag, shell);
                    }
                    shell.request_redraw();
                }
                pointer.click = None;
            }
            Event::Window(window::Event::Unfocused) => {
                pointer.shift = false;
                pointer.click = None;
                *drag = None;
                pointer.pending_caret = None;
            }
            Event::Window(window::Event::RedrawRequested(now)) => {
                if let Some(pending) = &pointer.pending_caret {
                    let echoed = self.cursor.is_some_and(|(row, column, _)| {
                        self.rows
                            .get(row)
                            .is_some_and(|row| row.line == pending.point.line)
                            && column == pending.point.column
                    });
                    if pending.owner != owner || *now >= pending.deadline || echoed {
                        pointer.pending_caret = None;
                    } else {
                        shell.request_redraw_at(pending.deadline);
                    }
                }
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
        tree: &Tree,
        renderer: &mut Renderer,
        _: &Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        _: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let Some(clip) = bounds.intersection(viewport) else {
            return;
        };
        let pointer = tree.state.downcast_ref::<Pointer>();
        let paragraph = &pointer.paragraph;
        let font_size = self.metrics.font_size;
        let cell_height = self.metrics.cell_height;
        renderer.with_layer(clip, |renderer| {
            if let ScreenContent::Rich(spans) = &self.content {
                for (index, span) in spans.iter().enumerate() {
                    if span.highlight.is_none() && !span.underline && !span.strikethrough {
                        continue;
                    }
                    for region in paragraph.span_bounds(index) {
                        let region = region + Vector::new(bounds.x, bounds.y);
                        if let Some(highlight) = span.highlight {
                            renderer.fill_quad(
                                renderer::Quad {
                                    bounds: region,
                                    border: highlight.border,
                                    ..Default::default()
                                },
                                highlight.background,
                            );
                        }
                        let baseline = region.y + (cell_height + font_size) / 2.0;
                        for offset in [
                            span.underline.then_some(font_size * 0.08),
                            span.strikethrough.then_some(font_size / 2.0),
                        ]
                        .into_iter()
                        .flatten()
                        {
                            let rule = Rectangle::new(
                                Point::new(region.x, baseline - offset),
                                Size::new(region.width, 1.0),
                            );
                            renderer.fill_quad(
                                renderer::Quad {
                                    bounds: rule,
                                    ..Default::default()
                                },
                                span.color.unwrap_or(self.foreground),
                            );
                        }
                    }
                }
            }
            renderer.fill_paragraph(paragraph, bounds.position(), self.foreground, clip);
            if let Some((row, column, color)) = self.cursor {
                let owner = (self.session, self.tab, self.revision);
                let preview = pointer
                    .drag
                    .as_ref()
                    .filter(|drag| drag.owner == owner)
                    .and_then(Drag::caret)
                    .or_else(|| {
                        pointer
                            .pending_caret
                            .as_ref()
                            .filter(|pending| {
                                pending.owner == owner && Instant::now() < pending.deadline
                            })
                            .map(|pending| pending.point)
                    });
                let (row, column) = preview
                    .and_then(|point| {
                        self.rows
                            .iter()
                            .position(|row| row.line == point.line)
                            .map(|row| (row, point.column))
                    })
                    .unwrap_or((row, column));
                let height = self.metrics.scaled(16.0);
                let x = bounds.x + self.cursor_x(paragraph, row, column);
                let y = bounds.y + row as f32 * cell_height + (cell_height - height) / 2.0;
                let cursor = Rectangle::new(
                    Point::new(x, y),
                    Size::new(self.metrics.scaled(2.0), height),
                );
                renderer.fill_quad(
                    renderer::Quad {
                        bounds: cursor,
                        ..Default::default()
                    },
                    color,
                );
            }
        });
    }
}
