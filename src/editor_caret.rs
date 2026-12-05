use iced::advanced::{
    Clipboard, Layout, Shell, Widget,
    graphics::text::{Editor, Paragraph},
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

pub(crate) type EditorContent = text_editor::Content<EditorRenderer>;

pub(crate) fn with_selection_caret<'a>(
    editor: impl Into<Element<'a, Message, Theme, EditorRenderer>>,
    enabled: bool,
    color: Color,
) -> Element<'a, Message> {
    Element::new(SelectionCaret {
        editor: editor.into(),
        enabled,
        color,
    })
}

struct SelectionCaret<'a> {
    editor: Element<'a, Message, Theme, EditorRenderer>,
    enabled: bool,
    color: Color,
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
        self.editor.as_widget().draw(
            &tree.children[0],
            &mut paint,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
        for draw in paint.commands {
            match draw {
                Draw::Quad(quad, background) => renderer.fill_quad(quad, background),
                Draw::Other(draw) => draw(renderer),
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
}

impl EditorRenderer {
    fn new(renderer: &Renderer, show_caret: bool) -> Self {
        Self {
            font: renderer.default_font(),
            size: renderer.default_size(),
            commands: Vec::new(),
            show_caret,
            caret: None,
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
        if self.show_caret {
            self.caret = selection_caret(editor).and_then(|caret| {
                (caret + Vector::new(position.x, position.y)).intersection(&clip_bounds)
            });
        }
        let editor = editor.downgrade();
        self.record(move |renderer| {
            if let Some(editor) = editor.upgrade() {
                renderer.fill_editor(&editor, position, color, clip_bounds);
            }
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
