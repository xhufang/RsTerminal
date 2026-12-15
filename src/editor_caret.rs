use std::cell::RefCell;

use iced::advanced::{
    Clipboard, Layout, Shell, Widget,
    graphics::text::{Editor, Paragraph, editor::Weak},
    image, layout,
    renderer::{self, Renderer as _},
    text::{self, Renderer as _, editor::Editor as _},
    widget::{self, Operation, Tree},
};
use iced::widget::text_editor;
use iced::{
    Background, Color, Element, Event, Font, Length, Pixels, Point, Rectangle, Renderer, Size,
    Theme, Transformation, Vector, mouse, window,
};

use crate::Message;
use crate::style::TERMINAL_FONT;
use crate::terminal::{ScrollPosition, TerminalMetrics};

pub(crate) type EditorContent = text_editor::Content<EditorRenderer>;

#[derive(Clone, Copy)]
pub(crate) struct EditorHighlight {
    pub line: usize,
    pub start: usize,
    pub end: usize,
}

pub(crate) struct EditorHighlights<'a> {
    pub matches: &'a [EditorHighlight],
    pub current: Option<usize>,
    pub match_color: Color,
    pub current_color: Color,
}

impl EditorHighlights<'_> {
    fn draw(&self, editor: &Editor, position: Point, clip: Rectangle, renderer: &mut Renderer) {
        use iced::advanced::graphics::text::cosmic_text::Cursor;

        if self.matches.is_empty() {
            return;
        }
        for run in editor.buffer().layout_runs() {
            let (Some(start), Some(end)) = (
                run.glyphs.iter().map(|glyph| glyph.start).min(),
                run.glyphs.iter().map(|glyph| glyph.end).max(),
            ) else {
                continue;
            };
            let first = self
                .matches
                .partition_point(|hit| (hit.line, hit.end) <= (run.line_i, start));
            for (offset, hit) in self.matches[first..]
                .iter()
                .take_while(|hit| (hit.line, hit.start) < (run.line_i, end))
                .enumerate()
            {
                if let Some((x, width)) = run.highlight(
                    Cursor::new(hit.line, hit.start),
                    Cursor::new(hit.line, hit.end),
                ) && width > 0.0
                    && let Some(bounds) = Rectangle::new(
                        Point::new(position.x + x, position.y + run.line_top),
                        Size::new(width, run.line_height),
                    )
                    .intersection(&clip)
                {
                    let color = if self.current == Some(first + offset) {
                        self.current_color
                    } else {
                        self.match_color
                    };
                    renderer.fill_quad(
                        renderer::Quad {
                            bounds,
                            ..Default::default()
                        },
                        color,
                    );
                }
            }
        }
    }
}

const SCROLL_UNITS_PER_LINE: usize = 1024;

#[derive(Default)]
pub(crate) struct EditorScroll(RefCell<Option<EditorViewport>>);

struct EditorViewport {
    position: ScrollPosition,
    editor: Option<Weak>,
}

impl EditorScroll {
    pub fn position(&self) -> Option<ScrollPosition> {
        self.0.borrow().as_ref().map(|view| view.position)
    }

    pub fn seek(&self, fraction: f32) -> Option<text_editor::Action> {
        let mut viewport = self.0.borrow_mut();
        let view = viewport.as_mut()?;
        let editor = view.editor.as_ref()?.upgrade()?;
        let offset = (f64::from(fraction) * view.position.max_offset as f64).round() as usize;
        if offset == view.position.offset {
            return None;
        }
        let lines = if offset == 0 || offset == view.position.max_offset {
            let bound: usize = editor
                .buffer()
                .lines
                .iter()
                .map(|line| line.text().len() + 1)
                .sum();
            if offset == 0 {
                -(bound as i32)
            } else {
                bound as i32
            }
        } else {
            let buffer = editor.buffer();
            let scroll = buffer.scroll();
            let destination = offset / SCROLL_UNITS_PER_LINE;
            let steps = if destination >= scroll.line {
                (scroll.line..destination)
                    .map(|line| rendered_rows(&editor, line))
                    .sum::<f64>()
            } else {
                -(destination..scroll.line)
                    .map(|line| rendered_rows(&editor, line))
                    .sum::<f64>()
            };
            let destination_rows = (offset % SCROLL_UNITS_PER_LINE) as f64
                / SCROLL_UNITS_PER_LINE as f64
                * rendered_rows(&editor, destination);
            (steps + destination_rows - f64::from(scroll.vertical / buffer.metrics().line_height))
                .round() as i32
        };
        if lines == 0 {
            return None;
        }
        // Relative scroll actions use the position captured by the latest draw.
        view.editor = None;
        Some(text_editor::Action::Scroll { lines })
    }
}

impl EditorViewport {
    fn measure(editor: &Editor) -> Option<Self> {
        let buffer = editor.buffer();
        let line_count = buffer.lines.len();
        let scroll = buffer.scroll();
        if scroll.line >= line_count || editor.bounds().height <= 0.0 {
            return None;
        }
        let line_height = f64::from(buffer.metrics().line_height);
        // Measure the viewport in logical lines, including fractions of wrapped lines.
        let rows_before = f64::from(scroll.vertical) / line_height;
        let start = scroll.line as f64 + rows_before / rendered_rows(editor, scroll.line);
        let mut remaining = rows_before + f64::from(editor.bounds().height) / line_height;
        let mut end = line_count as f64;
        for line in scroll.line..line_count {
            let rows = rendered_rows(editor, line);
            if remaining <= rows {
                end = line as f64 + remaining / rows;
                break;
            }
            remaining -= rows;
        }
        let units = SCROLL_UNITS_PER_LINE as f64;
        let page = (((end - start) * units).round() as usize).max(1);
        let max_offset = (line_count * SCROLL_UNITS_PER_LINE).saturating_sub(page);
        (max_offset > 0).then(|| Self {
            position: ScrollPosition {
                offset: ((start * units).round() as usize).min(max_offset),
                max_offset,
                page,
            },
            editor: Some(editor.downgrade()),
        })
    }
}

fn rendered_rows(editor: &Editor, line: usize) -> f64 {
    // A line outside the viewport may not have been laid out yet.
    editor.buffer().lines[line]
        .layout_opt()
        .map_or(1, |rows| rows.len().max(1)) as f64
}

pub(crate) fn perform_editor_action(content: &mut EditorContent, action: text_editor::Action) {
    use text_editor::{Action, Motion};

    let boundary = match &action {
        Action::Select(Motion::Up) => {
            let position = content.cursor().position;
            (position.line == 0 && position.column != 0)
                .then_some((position, Motion::DocumentStart))
        }
        Action::Select(Motion::Down) => {
            let position = content.cursor().position;
            (position.line + 1 == content.line_count()).then_some((position, Motion::DocumentEnd))
        }
        _ => None,
    };
    content.perform(action);
    // Let Iced try the visual line first, including within a wrapped line.
    if let Some((position, motion)) = boundary
        && content.cursor().position == position
    {
        content.perform(Action::Select(motion));
    }
}

pub(crate) fn with_selection_caret<'a>(
    editor: impl Into<Element<'a, Message, Theme, EditorRenderer>>,
    enabled: bool,
    color: Color,
) -> Element<'a, Message> {
    Element::new(SelectionCaret {
        editor: editor.into(),
        enabled,
        color,
        continuation_prompt: None,
        scroll: None,
        highlights: None,
    })
}

pub(crate) fn with_editor_scroll<'a>(
    editor: impl Into<Element<'a, Message, Theme, EditorRenderer>>,
    enabled: bool,
    color: Color,
    scroll: &'a EditorScroll,
    highlights: Option<EditorHighlights<'a>>,
) -> Element<'a, Message> {
    Element::new(SelectionCaret {
        editor: editor.into(),
        enabled,
        color,
        continuation_prompt: None,
        scroll: Some(scroll),
        highlights,
    })
}

pub(crate) fn with_continuation_prompt<'a>(
    editor: impl Into<Element<'a, Message, Theme, EditorRenderer>>,
    color: Color,
    metrics: TerminalMetrics,
) -> Element<'a, Message> {
    Element::new(SelectionCaret {
        editor: editor.into(),
        enabled: true,
        color,
        continuation_prompt: Some(metrics),
        scroll: None,
        highlights: None,
    })
}

struct SelectionCaret<'a> {
    editor: Element<'a, Message, Theme, EditorRenderer>,
    enabled: bool,
    color: Color,
    continuation_prompt: Option<TerminalMetrics>,
    scroll: Option<&'a EditorScroll>,
    highlights: Option<EditorHighlights<'a>>,
}

#[derive(Default)]
struct EditorFocus(bool);

impl Widget<Message, Theme, Renderer> for SelectionCaret<'_> {
    fn tag(&self) -> widget::tree::Tag {
        widget::tree::Tag::of::<EditorFocus>()
    }

    fn state(&self) -> widget::tree::State {
        widget::tree::State::new(EditorFocus::default())
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.editor)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.editor));
    }

    fn size(&self) -> Size<Length> {
        self.editor.as_widget().size()
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        self.editor.as_widget_mut().layout(
            &mut tree.children[0],
            &EditorRenderer::new(renderer, false),
            limits,
        )
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        let renderer = EditorRenderer::new(renderer, false);
        self.editor
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, &renderer, operation);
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
        let renderer = EditorRenderer::new(renderer, false);
        let redraw = matches!(event, Event::Window(window::Event::RedrawRequested(_)));
        if !redraw || !self.enabled {
            self.editor.as_widget_mut().update(
                &mut tree.children[0],
                event,
                layout,
                cursor,
                &renderer,
                clipboard,
                shell,
                viewport,
            );
            return;
        }

        // TextEditor reports its own focused input method during redraw.
        let mut messages = Vec::new();
        let mut editor_shell = Shell::new(&mut messages);
        self.editor.as_widget_mut().update(
            &mut tree.children[0],
            event,
            layout,
            cursor,
            &renderer,
            clipboard,
            &mut editor_shell,
            viewport,
        );
        tree.state.downcast_mut::<EditorFocus>().0 = editor_shell.input_method().is_enabled();
        shell.merge(editor_shell, std::convert::identity);
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.editor.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            cursor,
            viewport,
            &EditorRenderer::new(renderer, false),
        )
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
        let show = self.enabled && tree.state.downcast_ref::<EditorFocus>().0;
        let mut paint = EditorRenderer::new(renderer, show);
        paint.continuation_prompt = self.continuation_prompt.is_some();
        paint.measure_scroll = self.scroll.is_some();
        self.editor.as_widget().draw(
            &tree.children[0],
            &mut paint,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
        if let Some(scroll) = self.scroll {
            *scroll.0.borrow_mut() = paint.viewport;
        }
        for draw in paint.commands {
            match draw {
                Draw::Quad(quad, background) => renderer.fill_quad(quad, background),
                Draw::Editor {
                    editor,
                    position,
                    color,
                    clip,
                } => {
                    if let Some(editor) = editor.upgrade() {
                        if let Some(highlights) = &self.highlights {
                            highlights.draw(&editor, position, clip, renderer);
                        }
                        renderer.fill_editor(&editor, position, color, clip);
                    }
                }
                Draw::Other(draw) => draw(renderer),
            }
        }
        if let Some(metrics) = self.continuation_prompt {
            let width = 2.0 * metrics.cell_width;
            let prompt_x = (layout.bounds().x - width).max(viewport.x);
            for y in paint.continuation_rows {
                renderer.fill_text(
                    text::Text {
                        content: String::from(">"),
                        bounds: Size::new(width, metrics.cell_height),
                        size: Pixels(metrics.font_size),
                        line_height: text::LineHeight::Absolute(Pixels(metrics.cell_height)),
                        font: TERMINAL_FONT,
                        align_x: text::Alignment::Default,
                        align_y: iced::alignment::Vertical::Top,
                        shaping: text::Shaping::Basic,
                        wrapping: text::Wrapping::None,
                    },
                    Point::new(prompt_x, y),
                    self.color,
                    *viewport,
                );
            }
        }
        if let Some(bounds) = paint.caret.and_then(|caret| caret.intersection(viewport)) {
            renderer.with_layer(bounds, |renderer| {
                renderer.fill_quad(
                    renderer::Quad {
                        bounds,
                        ..renderer::Quad::default()
                    },
                    self.color,
                );
            });
        }
    }
}

enum Draw {
    Quad(renderer::Quad, Background),
    Editor {
        editor: Weak,
        position: Point,
        color: Color,
        clip: Rectangle,
    },
    Other(Box<dyn FnOnce(&mut Renderer)>),
}

// TextEditor uses the same renderer type for its content and its widget. Record its
// draw calls here so we can keep the built-in selection and paint the caret above it.
pub(crate) struct EditorRenderer {
    font: Font,
    size: Pixels,
    commands: Vec<Draw>,
    show_caret: bool,
    caret: Option<Rectangle>,
    continuation_prompt: bool,
    continuation_rows: Vec<f32>,
    measure_scroll: bool,
    viewport: Option<EditorViewport>,
}

impl EditorRenderer {
    fn new(renderer: &Renderer, show_caret: bool) -> Self {
        Self {
            font: renderer.default_font(),
            size: renderer.default_size(),
            commands: Vec::new(),
            show_caret,
            caret: None,
            continuation_prompt: false,
            continuation_rows: Vec::new(),
            measure_scroll: false,
            viewport: None,
        }
    }

    fn record(&mut self, draw: impl FnOnce(&mut Renderer) + 'static) {
        self.commands.push(Draw::Other(Box::new(draw)));
    }
}

impl renderer::Renderer for EditorRenderer {
    fn start_layer(&mut self, bounds: Rectangle) {
        self.record(move |renderer| renderer.start_layer(bounds));
    }

    fn end_layer(&mut self) {
        self.record(Renderer::end_layer);
    }

    fn start_transformation(&mut self, transformation: Transformation) {
        self.record(move |renderer| renderer.start_transformation(transformation));
    }

    fn end_transformation(&mut self) {
        self.record(Renderer::end_transformation);
    }

    fn fill_quad(&mut self, quad: renderer::Quad, background: impl Into<Background>) {
        self.commands.push(Draw::Quad(quad, background.into()));
    }

    fn reset(&mut self, _new_bounds: Rectangle) {
        self.commands.clear();
        self.caret = None;
        self.continuation_rows.clear();
        self.viewport = None;
    }

    fn allocate_image(
        &mut self,
        handle: &image::Handle,
        callback: impl FnOnce(Result<image::Allocation, image::Error>) + Send + 'static,
    ) {
        let handle = handle.clone();
        self.record(move |renderer| renderer.allocate_image(&handle, callback));
    }
}

impl text::Renderer for EditorRenderer {
    type Font = Font;
    type Paragraph = Paragraph;
    type Editor = Editor;

    const ICON_FONT: Font = <Renderer as text::Renderer>::ICON_FONT;
    const CHECKMARK_ICON: char = <Renderer as text::Renderer>::CHECKMARK_ICON;
    const ARROW_DOWN_ICON: char = <Renderer as text::Renderer>::ARROW_DOWN_ICON;
    const SCROLL_UP_ICON: char = <Renderer as text::Renderer>::SCROLL_UP_ICON;
    const SCROLL_DOWN_ICON: char = <Renderer as text::Renderer>::SCROLL_DOWN_ICON;
    const SCROLL_LEFT_ICON: char = <Renderer as text::Renderer>::SCROLL_LEFT_ICON;
    const SCROLL_RIGHT_ICON: char = <Renderer as text::Renderer>::SCROLL_RIGHT_ICON;
    const ICED_LOGO: char = <Renderer as text::Renderer>::ICED_LOGO;

    fn default_font(&self) -> Font {
        self.font
    }

    fn default_size(&self) -> Pixels {
        self.size
    }

    fn fill_paragraph(
        &mut self,
        text: &Paragraph,
        position: Point,
        color: Color,
        clip_bounds: Rectangle,
    ) {
        let text = text.downgrade();
        self.record(move |renderer| {
            if let Some(text) = text.upgrade() {
                renderer.fill_paragraph(&text, position, color, clip_bounds);
            }
        });
    }

    fn fill_editor(
        &mut self,
        editor: &Editor,
        position: Point,
        color: Color,
        clip_bounds: Rectangle,
    ) {
        if self.measure_scroll {
            self.viewport = EditorViewport::measure(editor);
        }
        if self.continuation_prompt {
            let mut previous = None;
            for run in editor.buffer().layout_runs() {
                if run.line_i > 0 && previous != Some(run.line_i) {
                    self.continuation_rows.push(position.y + run.line_top);
                }
                previous = Some(run.line_i);
            }
        }
        if self.show_caret {
            self.caret = selection_caret(editor).and_then(|caret| {
                (caret + Vector::new(position.x, position.y)).intersection(&clip_bounds)
            });
        }
        self.commands.push(Draw::Editor {
            editor: editor.downgrade(),
            position,
            color,
            clip: clip_bounds,
        });
    }

    fn fill_text(
        &mut self,
        text: text::Text<String, Font>,
        position: Point,
        color: Color,
        clip_bounds: Rectangle,
    ) {
        self.record(move |renderer| renderer.fill_text(text, position, color, clip_bounds));
    }
}

fn selection_caret(editor: &Editor) -> Option<Rectangle> {
    let cursor = editor.cursor();
    let anchor = cursor.selection?;
    let active = cursor.position;
    let position = (active.line, active.column);
    let anchor = (anchor.line, anchor.column);
    if position == anchor && !matches!(editor.selection(), text_editor::Selection::Range(_)) {
        return None;
    }

    // At a wrap or a change of direction, prefer the glyph on the selected side.
    let prefer_start = position < anchor;
    let mut before = None;
    let mut after = None;
    for run in editor
        .buffer()
        .layout_runs()
        .filter(|run| run.line_i == active.line)
    {
        let caret =
            |x| Rectangle::new(Point::new(x, run.line_top), Size::new(1.0, run.line_height));
        if run.glyphs.is_empty() {
            return Some(caret(0.0));
        }
        for glyph in run.glyphs {
            let (start, end) = if glyph.level.is_rtl() {
                (glyph.x + glyph.w, glyph.x)
            } else {
                (glyph.x, glyph.x + glyph.w)
            };
            if (prefer_start && active.column == glyph.start)
                || (!prefer_start && active.column == glyph.end)
            {
                return Some(caret(if prefer_start { start } else { end }));
            }
            if glyph.start < active.column && active.column < glyph.end {
                let cluster = &run.text[glyph.start..glyph.end];
                let before = run.text[glyph.start..active.column].chars().count();
                let fraction = before as f32 / cluster.chars().count() as f32;
                return Some(caret(start + fraction * (end - start)));
            }
            for (index, x) in [(glyph.start, start), (glyph.end, end)] {
                let distance = active.column.abs_diff(index);
                let nearest = if index <= active.column {
                    &mut before
                } else {
                    &mut after
                };
                if nearest
                    .as_ref()
                    .is_none_or(|&(current, _)| distance < current)
                {
                    *nearest = Some((distance, caret(x)));
                }
            }
        }
    }
    match (before, after) {
        (Some((0, caret)), _) => Some(caret),
        // Word wrapping can omit whitespace. Both sides must be visible to
        // distinguish a gap in the layout from an endpoint outside the view.
        (Some((_, before)), Some((_, after))) => Some(if prefer_start { after } else { before }),
        _ => None,
    }
}
