use std::cell::Cell;
use std::rc::Rc;

use iced::advanced::graphics::text::Editor;
use iced::advanced::text::{self, Highlighter, LineHeight, Wrapping, highlighter::Format};
use iced::widget::text_editor::{Action, Cursor, Line, Selection};
use iced::{Font, Pixels, Size, mouse};

// The widget handles the wheel while the text editor owns hit testing.
// Share just the horizontal position, never the underlying text buffer.
#[derive(Clone, Default)]
pub(super) struct HorizontalScroll {
    offset: Rc<Cell<f32>>,
    maximum: f32,
}

impl HorizontalScroll {
    pub fn scroll(&self, delta: &mouse::ScrollDelta, shift: bool) -> bool {
        let (x, y) = match *delta {
            mouse::ScrollDelta::Lines { x, y } => (x * 60.0, y * 60.0),
            mouse::ScrollDelta::Pixels { x, y } => (x, y),
        };
        let movement = if x.abs() > y.abs() {
            x
        } else if shift {
            y
        } else {
            return false;
        };
        self.offset
            .set((self.offset.get() - movement).clamp(0.0, self.maximum));
        true
    }
}

// Cosmic Text scrolls to the active column, but Iced's editor still reports
// document-space x coordinates. Translate before Iced clips the caret and
// selection, and reverse the translation for mouse actions.
#[derive(Default)]
pub(crate) struct ViewportEditor {
    pub(super) inner: Editor,
    pub(super) horizontal: Option<HorizontalScroll>,
    reveal: bool,
}

impl ViewportEditor {
    pub fn offset(&self) -> f32 {
        self.horizontal
            .as_ref()
            .map_or(0.0, |scroll| scroll.offset.get())
    }
}

impl text::Editor for ViewportEditor {
    type Font = Font;

    fn with_text(text: &str) -> Self {
        Self {
            inner: Editor::with_text(text),
            horizontal: None,
            reveal: true,
        }
    }

    fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    fn cursor(&self) -> Cursor {
        self.inner.cursor()
    }

    fn selection(&self) -> Selection {
        let mut selection = self.inner.selection();
        let offset = self.offset();
        if offset != 0.0 {
            match &mut selection {
                Selection::Caret(point) => point.x -= offset,
                Selection::Range(regions) => {
                    for region in regions {
                        region.x -= offset;
                    }
                }
            }
        }
        selection
    }

    fn copy(&self) -> Option<String> {
        self.inner.copy()
    }

    fn line(&self, index: usize) -> Option<Line<'_>> {
        self.inner.line(index)
    }

    fn line_count(&self) -> usize {
        self.inner.line_count()
    }

    fn perform(&mut self, mut action: Action) {
        if let Action::Click(point) | Action::Drag(point) = &mut action {
            point.x += self.offset();
        }
        self.reveal |= !matches!(action, Action::Scroll { .. });
        self.inner.perform(action);
    }

    fn move_to(&mut self, cursor: Cursor) {
        self.reveal = true;
        self.inner.move_to(cursor);
    }

    fn bounds(&self) -> Size {
        self.inner.bounds()
    }

    fn min_bounds(&self) -> Size {
        self.inner.min_bounds()
    }

    fn update(
        &mut self,
        mut bounds: Size,
        font: Font,
        size: Pixels,
        line_height: LineHeight,
        wrapping: Wrapping,
        highlighter: &mut impl Highlighter,
    ) {
        if wrapping == Wrapping::None {
            // Leave room for the one-pixel caret after the last glyph.
            bounds.width = (bounds.width - 1.0).max(0.0);
        }
        let resized = bounds.width != self.inner.bounds().width;
        self.inner
            .update(bounds, font, size, line_height, wrapping, highlighter);
        if wrapping != Wrapping::None {
            self.horizontal = None;
            return;
        }
        let scroll = self
            .horizontal
            .get_or_insert_with(HorizontalScroll::default);
        let buffer = self.inner.buffer();
        let mut offset = scroll.offset.get();
        scroll.maximum = buffer
            .layout_runs()
            .map(|run| run.line_w - bounds.width)
            .fold(0.0, f32::max);
        if self.reveal || resized {
            let cursor = self.inner.cursor();
            if cursor.selection.is_some() {
                offset = super::selection_caret(&self.inner)
                    .map_or(buffer.scroll().horizontal, |caret| {
                        offset.clamp(caret.x - bounds.width, caret.x)
                    });
            } else if buffer.lines[cursor.position.line].layout_opt().is_some()
                && let Selection::Caret(point) = self.inner.selection()
            {
                offset = offset.clamp(point.x - bounds.width, point.x);
            }
            self.reveal = false;
        }
        scroll.offset.set(offset.clamp(0.0, scroll.maximum));
    }

    fn highlight<H: Highlighter>(
        &mut self,
        font: Font,
        highlighter: &mut H,
        format: impl Fn(&H::Highlight) -> Format<Font>,
    ) {
        self.inner.highlight(font, highlighter, format);
    }
}
