use std::time::Duration;

use iced::advanced::{Renderer as _, Shell, renderer};
use iced::{
    Color, Event, Point, Rectangle, Renderer, Size, keyboard, mouse, time::Instant, window,
};

use super::TerminalMetrics;
use crate::Message;
use crate::style::CursorStyle;

#[derive(Clone, Copy)]
pub(crate) struct Caret {
    pub style: CursorStyle,
    pub color: Color,
    pub blink: bool,
}

impl Caret {
    pub fn draw(
        self,
        renderer: &mut Renderer,
        origin: Point,
        metrics: TerminalMetrics,
        width: f32,
    ) {
        let stroke = metrics.scaled(2.0).max(1.0);
        let height = metrics.scaled(16.0).min(metrics.cell_height);
        let top = origin.y + (metrics.cell_height - height) / 2.0;
        let (y, size, color) = match self.style {
            CursorStyle::Bar => (top, Size::new(stroke, height), self.color),
            // Let the character under the cursor remain legible.
            CursorStyle::Block => (top, Size::new(width, height), self.color.scale_alpha(0.58)),
            CursorStyle::Underline => (top + height - stroke, Size::new(width, stroke), self.color),
        };
        renderer.fill_quad(
            renderer::Quad {
                bounds: Rectangle::new(Point::new(origin.x, y), size),
                ..Default::default()
            },
            color,
        );
    }
}

#[derive(Default)]
pub(crate) struct Blink {
    deadline: Option<Instant>,
    hidden: bool,
    unfocused: bool,
}

impl Blink {
    pub fn visible(&self) -> bool {
        !self.hidden
    }

    pub fn reset(&mut self) {
        self.deadline = None;
        self.hidden = false;
    }

    // Only request a paint at the next transition. No application message or PTY update.
    pub fn update(&mut self, event: &Event, enabled: bool, shell: &mut Shell<'_, Message>) {
        match event {
            Event::Window(window::Event::Unfocused | window::Event::Focused) => {
                self.unfocused = matches!(event, Event::Window(window::Event::Unfocused));
                self.reset();
                if enabled {
                    shell.request_redraw();
                }
            }
            Event::Keyboard(keyboard::Event::KeyPressed { .. })
            | Event::Mouse(mouse::Event::ButtonPressed(_)) => {
                if enabled {
                    self.reset();
                    shell.request_redraw();
                }
            }
            _ => {}
        }
        if !enabled || self.unfocused {
            self.reset();
        } else if let Event::Window(window::Event::RedrawRequested(now)) = event {
            const INTERVAL: Duration = Duration::from_millis(500);
            let next = self.deadline.get_or_insert(*now + INTERVAL);
            if *now >= *next {
                self.hidden = !self.hidden;
                *next = *now + INTERVAL;
            }
            shell.request_redraw_at(*next);
        }
    }
}
