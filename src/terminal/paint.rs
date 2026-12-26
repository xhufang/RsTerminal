use std::ops::Range;

use alacritty_terminal::term::{
    cell::{Cell, Flags},
    color::Colors,
};
use alacritty_terminal::vte::ansi::{Color as AnsiColor, NamedColor, Rgb};
use iced::widget::text::Span;
use iced::{Color, Font, color, font};

use super::highlight::{self, Mark};
use super::search::SearchHighlights;
use super::{ScreenContent, SelectionPoint, TextColumns};
use crate::style::{Appearance, TERMINAL_FONT};

// IDEA's Islands Light console inherits these ANSI colors from Default.
const IDEA_LIGHT_ANSI: [Color; 16] = [
    color!(0x000000),
    color!(0xce0505),
    color!(0x067d17),
    color!(0xb28c00),
    color!(0x063fdb),
    color!(0xb309b3),
    color!(0x028e8e),
    color!(0x929292),
    color!(0x656565),
    color!(0xff1616),
    color!(0x16b42c),
    color!(0xecc32c),
    color!(0x2d61f0),
    color!(0xe617e6),
    color!(0x15c1c1),
    color!(0xc9c9c9),
];

// IDEA's Islands Dark console inherits these ANSI colors from Darcula.
const IDEA_DARK_ANSI: [Color; 16] = [
    color!(0x000000),
    color!(0xf0524f),
    color!(0x5c962c),
    color!(0xa68a0d),
    color!(0x3993d4),
    color!(0xa771bf),
    color!(0x00a3a3),
    color!(0x808080),
    color!(0x595959),
    color!(0xff4050),
    color!(0x4fc414),
    color!(0xe5bf00),
    color!(0x1fb0ff),
    color!(0xed7eed),
    color!(0x00e5e5),
    color!(0xffffff),
];

// Derive the terminal colors from the same palettes used by log highlighting.
const LIGHT_ANSI: [Color; 16] = {
    let mut colors = IDEA_LIGHT_ANSI;
    colors[NamedColor::Yellow as usize] = color!(0x8f6500);
    colors[NamedColor::Cyan as usize] = color!(0x007878);
    colors[NamedColor::White as usize] = color!(0x6d6d6d);
    colors[NamedColor::BrightRed as usize] = color!(0xd92d30);
    colors[NamedColor::BrightGreen as usize] = color!(0x1e851e);
    colors[NamedColor::BrightYellow as usize] = color!(0x9a6800);
    colors[NamedColor::BrightMagenta as usize] = color!(0xc917c9);
    colors[NamedColor::BrightCyan as usize] = color!(0x008181);
    colors[NamedColor::BrightWhite as usize] = color!(0x737373);
    colors
};

const DARK_ANSI: [Color; 16] = {
    let mut colors = IDEA_DARK_ANSI;
    colors[NamedColor::BrightBlack as usize] = color!(0x888888);
    colors[NamedColor::White as usize] = color!(0xa1a1aa);
    colors
};

pub(crate) fn ansi_colors(appearance: Appearance) -> (&'static [Color; 16], &'static [Color; 16]) {
    match appearance {
        Appearance::Light => (&LIGHT_ANSI, &IDEA_LIGHT_ANSI),
        Appearance::Dark => (&DARK_ANSI, &IDEA_DARK_ANSI),
    }
}

pub(super) struct Palette<'a> {
    colors: &'a Colors,
    ansi: &'static [Color; 16],
    semantic: highlight::Palette,
    selection: (Color, Color),
    search_match: (Color, Color),
    active_match: (Color, Color),
    pub foreground: Color,
    pub background: Color,
    pub cursor: Color,
}

impl<'a> Palette<'a> {
    pub fn new(colors: &'a Colors, appearance: Appearance) -> Self {
        let theme = appearance.colors();
        let (ansi, log_ansi) = ansi_colors(appearance);
        Self {
            colors,
            ansi,
            semantic: highlight::Palette::new(ansi, log_ansi, theme.terminal_muted),
            selection: (theme.ink, theme.selected),
            search_match: (theme.ink, theme.rule),
            active_match: (theme.terminal, theme.accent),
            foreground: colors[NamedColor::Foreground].map_or(theme.terminal_foreground, rgb),
            background: colors[NamedColor::Background].map_or(theme.terminal, rgb),
            cursor: colors[NamedColor::Cursor].map_or(theme.terminal_cursor, rgb),
        }
    }

    fn resolve(&self, color: AnsiColor) -> Color {
        match color {
            AnsiColor::Spec(value) => rgb(value),
            AnsiColor::Indexed(index) => self.indexed(index),
            AnsiColor::Named(name) => self.colors[name].map_or_else(
                || match name {
                    NamedColor::Foreground
                    | NamedColor::BrightForeground
                    | NamedColor::DimForeground => self.foreground,
                    NamedColor::Background => self.background,
                    NamedColor::Cursor => self.cursor,
                    NamedColor::DimBlack
                    | NamedColor::DimRed
                    | NamedColor::DimGreen
                    | NamedColor::DimYellow
                    | NamedColor::DimBlue
                    | NamedColor::DimMagenta
                    | NamedColor::DimCyan
                    | NamedColor::DimWhite => {
                        // IDEA's Run console uses the same color for faint output.
                        let index = (name as usize - NamedColor::DimBlack as usize) as u8;
                        self.indexed(index)
                    }
                    _ => self.indexed(name as u8),
                },
                rgb,
            ),
        }
    }

    fn indexed(&self, index: u8) -> Color {
        if let Some(color) = self.colors[index as usize] {
            return rgb(color);
        }
        match index {
            0..=15 => self.ansi[index as usize],
            16..=231 => {
                const CHAN: [u8; 6] = [0, 95, 135, 175, 215, 255];
                let index = (index - 16) as usize;
                Color::from_rgb8(CHAN[index / 36], CHAN[index / 6 % 6], CHAN[index % 6])
            }
            232..=255 => {
                let value = 8 + (index - 232) * 10;
                Color::from_rgb8(value, value, value)
            }
        }
    }

    fn allows_highlights(&self, cell: &Cell) -> bool {
        cell.fg == AnsiColor::Named(NamedColor::Foreground)
            && cell.bg == AnsiColor::Named(NamedColor::Background)
            && self.colors[NamedColor::Foreground].is_none()
            && self.colors[NamedColor::Background].is_none()
            && !cell.flags.intersects(Flags::INVERSE | Flags::HIDDEN)
    }

    fn decoration(&self, cell: &Cell, mark: Option<&Mark>) -> Decoration {
        let flags = cell.flags;
        let mark = mark.filter(|_| self.allows_highlights(cell));
        if cell.fg == AnsiColor::Named(NamedColor::Foreground)
            && cell.bg == AnsiColor::Named(NamedColor::Background)
            && !flags.intersects(
                Flags::INVERSE
                    | Flags::HIDDEN
                    | Flags::BOLD_ITALIC
                    | Flags::ALL_UNDERLINES
                    | Flags::STRIKEOUT,
            )
        {
            return Decoration {
                foreground: mark.map(|mark| mark.color),
                bold: mark.is_some_and(|mark| mark.bold),
                ..Decoration::default()
            };
        }
        let inverse = flags.contains(Flags::INVERSE);
        let hidden = flags.contains(Flags::HIDDEN);
        let mut background = self.resolve(cell.bg);
        let mut foreground = self.resolve(cell.fg);
        if inverse {
            std::mem::swap(&mut background, &mut foreground);
        }
        if let Some(mark) = mark {
            foreground = mark.color;
        }
        Decoration {
            foreground: (!hidden && foreground != self.foreground).then_some(foreground),
            background: (background != self.background).then_some(background),
            bold: !hidden && (flags.contains(Flags::BOLD) || mark.is_some_and(|mark| mark.bold)),
            italic: !hidden && flags.contains(Flags::ITALIC),
            underline: !hidden && flags.intersects(Flags::ALL_UNDERLINES),
            strike: !hidden && flags.contains(Flags::STRIKEOUT),
        }
    }
}

fn rgb(value: Rgb) -> Color {
    Color::from_rgb8(value.r, value.g, value.b)
}

#[derive(Default, PartialEq)]
struct Decoration {
    foreground: Option<Color>,
    background: Option<Color>,
    bold: bool,
    italic: bool,
    underline: bool,
    strike: bool,
}

impl Decoration {
    fn font(&self) -> Option<Font> {
        (self.bold || self.italic).then(|| Font {
            weight: if self.bold {
                font::Weight::Bold
            } else {
                font::Weight::Normal
            },
            style: if self.italic {
                font::Style::Italic
            } else {
                font::Style::Normal
            },
            ..TERMINAL_FONT
        })
    }

    fn span(&self, value: String) -> Span<'static> {
        Span::new(value)
            .color_maybe(self.foreground)
            .background_maybe(self.background)
            .font_maybe(self.font())
            .underline(self.underline)
            .strikethrough(self.strike)
    }
}

#[derive(Default)]
struct Runs {
    spans: Vec<Span<'static>>,
    value: String,
    decoration: Decoration,
}

impl Runs {
    fn push(&mut self, value: &str, decoration: Decoration) {
        if self.decoration != decoration {
            self.flush();
            self.decoration = decoration;
        }
        self.value.push_str(value);
    }

    fn flush(&mut self) {
        if !self.value.is_empty() {
            self.spans
                .push(self.decoration.span(std::mem::take(&mut self.value)));
        }
    }

    fn finish(mut self) -> ScreenContent {
        if self.spans.is_empty() && self.decoration == Decoration::default() {
            return ScreenContent::Plain(self.value.into());
        }
        self.flush();
        ScreenContent::Rich(self.spans.into())
    }
}

pub(super) struct Painter<'a> {
    palette: &'a Palette<'a>,
    row: String,
    offsets: Vec<usize>,
    marks: Vec<Mark>,
    top: highlight::Top,
    log_wrap: bool,
    runs: Runs,
}

impl<'a> Painter<'a> {
    pub fn new(palette: &'a Palette<'a>, columns: usize, rows: usize) -> Self {
        Self {
            palette,
            row: String::with_capacity(columns),
            offsets: Vec::with_capacity(columns + 1),
            marks: Vec::new(),
            top: highlight::Top::default(),
            log_wrap: false,
            runs: Runs {
                value: String::with_capacity(columns * rows),
                ..Runs::default()
            },
        }
    }

    pub fn newline(&mut self) {
        self.runs.push("\n", Decoration::default());
    }

    pub fn row(
        &mut self,
        cells: &[Cell],
        content_end: usize,
        prompt_end: Option<usize>,
        highlight: bool,
        adjacent: bool,
        selected: Option<Range<usize>>,
        search: SearchHighlights<'_>,
    ) -> bool {
        let wrap = cells
            .last()
            .is_some_and(|cell| cell.flags.contains(Flags::WRAPLINE));
        let end = content_end.max(prompt_end.unwrap_or_default().min(cells.len()));
        let cells = &cells[..end];
        self.row.clear();
        self.offsets.clear();
        self.marks.clear();
        for cell in cells {
            self.offsets.push(self.row.len());
            append_cell(&mut self.row, cell);
        }
        self.offsets.push(self.row.len());

        let continuation = adjacent && self.log_wrap;
        self.log_wrap = false;
        if !adjacent || prompt_end.is_some() {
            self.top = highlight::Top::default();
        }
        let top_row = prompt_end.is_none()
            && !continuation
            && self
                .top
                .row(&self.row, &self.offsets, self.palette.ansi, &mut self.marks);
        if highlight && !top_row {
            if let Some(byte) = prompt_end.and_then(|column| self.offsets.get(column).copied()) {
                highlight::prompt(&self.row[..byte], &self.palette.semantic, &mut self.marks);
            } else {
                let log = highlight::log(
                    &self.row,
                    continuation,
                    &self.palette.semantic,
                    &mut self.marks,
                );
                self.log_wrap = log && wrap;
            }
        }

        let mut marks = self.marks.iter().peekable();
        let mut matches = search.matches.iter().peekable();
        for (column, (cell, offsets)) in cells.iter().zip(self.offsets.windows(2)).enumerate() {
            let start = offsets[0];
            let end = offsets[1];
            if start == end {
                continue;
            }
            while marks.peek().is_some_and(|mark| mark.range.end <= start) {
                marks.next();
            }
            let mark = marks
                .peek()
                .copied()
                .filter(|mark| mark.range.contains(&start));
            let mut decoration = self.palette.decoration(cell, mark);
            let point = SelectionPoint {
                line: search.line,
                column,
            };
            while matches.peek().is_some_and(|item| item.end <= point) {
                matches.next();
            }
            let colors = if search
                .active
                .is_some_and(|item| item.start <= point && point < item.end)
            {
                Some(self.palette.active_match)
            } else if selected
                .as_ref()
                .is_some_and(|range| range.contains(&column))
            {
                Some(self.palette.selection)
            } else if matches.peek().is_some_and(|item| item.start <= point) {
                Some(self.palette.search_match)
            } else {
                None
            };
            if let Some((foreground, background)) = colors {
                decoration.foreground = Some(foreground);
                decoration.background = Some(background);
            }
            self.runs.push(&self.row[start..end], decoration);
        }
        !self.row.trim_end().is_empty()
    }

    pub fn text_columns(&self) -> TextColumns {
        if self.offsets.iter().copied().eq(0..self.offsets.len()) {
            TextColumns::SingleByte(self.offsets.len() - 1)
        } else {
            TextColumns::Offsets(self.offsets.as_slice().into())
        }
    }

    pub fn finish(self) -> ScreenContent {
        self.runs.finish()
    }
}

pub(super) fn content_end(cells: &[Cell]) -> usize {
    let Some(index) = cells.iter().rposition(visible) else {
        return 0;
    };
    let end = index + 1;
    end + usize::from(
        cells
            .get(end)
            .is_some_and(|cell| cell.flags.contains(Flags::WIDE_CHAR_SPACER)),
    )
}

fn visible(cell: &Cell) -> bool {
    !cell.flags.contains(Flags::WIDE_CHAR_SPACER)
        && (cell.c != ' '
            || cell
                .zerowidth()
                .is_some_and(|characters| !characters.is_empty())
            || cell.bg != AnsiColor::Named(NamedColor::Background)
            || cell
                .flags
                .intersects(Flags::INVERSE | Flags::ALL_UNDERLINES | Flags::STRIKEOUT))
}

pub(super) fn append_cell(text: &mut String, cell: &Cell) {
    if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
        return;
    }
    if cell.flags.contains(Flags::HIDDEN) {
        text.push(' ');
        if cell.flags.contains(Flags::WIDE_CHAR) {
            text.push(' ');
        }
    } else {
        text.push(cell.c);
        if let Some(combining) = cell.zerowidth() {
            text.extend(combining);
        }
    }
}
