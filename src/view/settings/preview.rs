use iced::advanced::{
    Clipboard, Layout, Renderer as _, Shell, Widget, layout, renderer,
    widget::{Tree, tree},
};
use iced::widget::{column, container, rich_text, row, span, text};
use iced::{
    Alignment, Element, Event, Length, Pixels, Rectangle, Renderer, Size, Theme, border, mouse,
};

use crate::Message;
use crate::i18n::tr;
use crate::model::Workspace;
use crate::style::{AppearanceSettings, TERMINAL_FONT, interface_text, surface};
use crate::terminal::{
    RowNumber, TerminalMetrics, ansi_colors,
    caret::{Blink, Caret},
};
use crate::view::terminal_gutter;

pub(super) fn terminal(
    state: &Workspace,
    settings: AppearanceSettings,
    width: f32,
) -> Element<'static, Message> {
    let theme = settings.theme.resolve(state.system_appearance);
    let ui = theme.colors();
    let (ansi, log_ansi) = ansi_colors(theme);
    // The surrounding window still has the last applied scale.
    let ratio = settings.scale() / state.appearance_settings.scale();
    let mut metrics = TerminalMetrics::from(&settings);
    metrics.font_size *= ratio;
    metrics.cell_width *= ratio;
    metrics.cell_height *= ratio;
    let title_size = 12.0 * ratio;
    let mut heading = row![
        interface_text(tr("Terminal preview"))
            .width(Length::Fill)
            .size(title_size)
            .color(ui.ink)
    ]
    .align_y(Alignment::Center);
    if width > 300.0 * ratio {
        heading = heading.push(
            interface_text(format!(
                "{} px  ·  {}%",
                settings.font_size, settings.interface_scale
            ))
            .size(title_size)
            .color(ui.secondary)
            .wrapping(text::Wrapping::None),
        );
    }
    let gutter = terminal_gutter(
        None,
        (1..=4).map(|line| {
            (
                Some(RowNumber::Logical(line)),
                (line == 1).then_some((line, false)),
            )
        }),
        2,
        metrics,
        &settings,
        ui,
    );
    let columns = (width - 90.0) / metrics.cell_width;
    let prompt = if columns >= 24.0 {
        "dev@web:~$ "
    } else if columns >= 10.0 {
        "~$ "
    } else {
        "$ "
    };
    let output = rich_text([
        span::<(), _>(prompt).color(ansi[4]),
        span("ls\n"),
        span("logs/").color(ansi[6]),
        span(if columns >= 24.0 {
            "  app.toml  配置\n"
        } else {
            "\n"
        }),
        span("INFO").color(log_ansi[2]),
        span(if columns >= 24.0 { "   Ready  " } else { " " }),
        span(if columns >= 12.0 { "WARN" } else { "" }).color(log_ansi[3]),
        span(if columns >= 24.0 { "  ERROR" } else { "" }).color(log_ansi[1]),
    ])
    .width(Length::Fill)
    .font(TERMINAL_FONT)
    .color(ui.terminal_foreground)
    .size(metrics.font_size)
    .line_height(Pixels(metrics.cell_height))
    .wrapping(text::Wrapping::None);
    let cursor = Element::new(PreviewCursor {
        metrics,
        caret: Caret {
            style: settings.cursor_style,
            color: ui.terminal_cursor,
            blink: settings.cursor_blink,
        },
    });
    let input = row![
        text(prompt)
            .font(TERMINAL_FONT)
            .size(metrics.font_size)
            .line_height(Pixels(metrics.cell_height))
            .wrapping(text::Wrapping::None)
            .color(ansi[4]),
        cursor
    ];
    let sample = row![]
        .extend(gutter)
        .push(column![output, input].width(Length::Fill))
        .spacing(6);
    let height = metrics.cell_height * 4.0 + 24.0;
    let header = container(heading)
        .padding([7, 12])
        .width(Length::Fill)
        .style(move |_| surface(ui.title_bar));
    let terminal = container(sample)
        .width(Length::Fill)
        .height(height)
        .padding(12)
        .clip(true)
        .style(move |_| surface(ui.terminal));
    container(column![header, terminal])
        .padding(1)
        .width(Length::Fill)
        .clip(true)
        .style(move |_| container::Style {
            border: border::rounded(6).width(1).color(ui.rule),
            ..surface(ui.title_bar)
        })
        .into()
}

struct PreviewCursor {
    metrics: TerminalMetrics,
    caret: Caret,
}

impl Widget<Message, Theme, Renderer> for PreviewCursor {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Blink>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Blink::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(
            self.metrics.cell_width.into(),
            self.metrics.cell_height.into(),
        )
    }

    fn layout(&mut self, _: &mut Tree, _: &Renderer, limits: &layout::Limits) -> layout::Node {
        let size = self.size();
        layout::Node::new(limits.resolve(size.width, size.height, Size::ZERO))
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        _: mouse::Cursor,
        _: &Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        tree.state.downcast_mut::<Blink>().update(
            event,
            self.caret.blink && layout.bounds().intersects(viewport),
            shell,
        );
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
        if tree.state.downcast_ref::<Blink>().visible()
            && let Some(clip) = layout.bounds().intersection(viewport)
        {
            renderer.with_layer(clip, |renderer| {
                self.caret.draw(
                    renderer,
                    layout.position(),
                    self.metrics,
                    self.metrics.cell_width,
                );
            });
        }
    }
}
