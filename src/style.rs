use iced::widget::{button, container, overlay::menu, scrollable, text, text_input};
use iced::{Color, Font, Theme, color};

use crate::i18n::{self, Language};

pub(crate) const UI_FONT: Font = Font::with_name("JetBrains Mono");
// Disable ligatures in both plain and styled terminal output.
pub(crate) const TERMINAL_FONT: Font = Font::with_name("JetBrains Mono NL");
pub(crate) const MIN_SCALE: u8 = 80;
pub(crate) const MAX_SCALE: u8 = 150;
pub(crate) const TERMINAL_FONT_SIZE: f32 = 13.0;
pub(crate) const MIN_FONT_SIZE: u8 = 8;
pub(crate) const MAX_FONT_SIZE: u8 = 32;
pub(crate) const MIN_LINE_SPACING: u8 = 80;
pub(crate) const MAX_LINE_SPACING: u8 = 150;
pub(crate) const LINE_NUMBER_FONT_SIZE: f32 = 11.0;
pub(crate) const WRAPPED_LINE_MARK: char = '-';

pub(crate) fn interface_text<'a>(value: impl text::IntoFragment<'a>) -> text::Text<'a> {
    let label = text(value).font(UI_FONT).size(interface_font_size());
    if i18n::is_chinese() {
        label.wrapping(text::Wrapping::WordOrGlyph)
    } else {
        label
    }
}

pub(crate) fn interface_font_size() -> f32 {
    if i18n::is_chinese() { 14.0 } else { 13.0 }
}

pub(crate) fn interface_ink(color: Color) -> Color {
    if i18n::is_chinese() {
        color.scale_alpha(0.9)
    } else {
        color
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ThemeChoice {
    Light,
    Dark,
    System,
}

impl ThemeChoice {
    pub fn resolve(self, system: Appearance) -> Appearance {
        match self {
            Self::Light => Appearance::Light,
            Self::Dark => Appearance::Dark,
            Self::System => system,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum CursorStyle {
    Bar,
    Block,
    Underline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub(crate) struct AppearanceSettings {
    pub language: Language,
    pub theme: ThemeChoice,
    pub interface_scale: u8,
    pub cursor_style: CursorStyle,
    pub cursor_blink: bool,
    pub font_size: u8,
    pub line_spacing: u8,
    pub show_line_numbers: bool,
    pub show_fold_buttons: bool,
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        Self {
            language: Language::default(),
            theme: ThemeChoice::Dark,
            interface_scale: 100,
            cursor_style: CursorStyle::Bar,
            cursor_blink: true,
            font_size: TERMINAL_FONT_SIZE as u8,
            line_spacing: 100,
            show_line_numbers: true,
            show_fold_buttons: true,
        }
    }
}

impl AppearanceSettings {
    pub fn scale(&self) -> f32 {
        f32::from(self.interface_scale) / 100.0
    }

    pub fn normalized(mut self) -> Self {
        self.interface_scale = self.interface_scale.clamp(MIN_SCALE, MAX_SCALE);
        self.font_size = self.font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        self.line_spacing = self.line_spacing.clamp(MIN_LINE_SPACING, MAX_LINE_SPACING);
        self
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Appearance {
    #[default]
    Light,
    Dark,
}

impl Appearance {
    pub fn theme(self) -> Theme {
        match self {
            Self::Light => Theme::Light,
            Self::Dark => Theme::Dark,
        }
    }

    pub fn colors(self) -> &'static Colors {
        match self {
            Self::Light => &LIGHT,
            Self::Dark => &DARK,
        }
    }
}

pub(crate) struct Colors {
    pub window: Color,
    pub title_bar: Color,
    pub sidebar: Color,
    pub panel: Color,
    pub terminal: Color,
    pub terminal_foreground: Color,
    pub terminal_cursor: Color,
    pub tab_bar: Color,
    pub tab_activity: Color,
    pub status_bar: Color,
    pub ink: Color,
    pub secondary: Color,
    pub terminal_muted: Color,
    pub accent: Color,
    pub selected: Color,
    pub online: Color,
    pub error: Color,
    pub validation: Color,
    pub rule: Color,
    pub tool: Color,
    pub focus: Color,
    pub offline: Color,
    pub tooltip: Color,
    pub tooltip_ink: Color,
    hover: Color,
    panel_toggle_active: Color,
    accent_background: Color,
    accent_border: Color,
}

const LIGHT: Colors = Colors {
    window: Color::WHITE,
    title_bar: color!(0xf6f8fa),
    sidebar: Color::WHITE,
    panel: Color::WHITE,
    terminal: Color::WHITE,
    terminal_foreground: Color::BLACK,
    terminal_cursor: Color::BLACK,
    tab_bar: color!(0xedf2f7),
    tab_activity: color!(0x005aff),
    status_bar: color!(0xf2f5f8),
    ink: color!(0x243249),
    secondary: color!(0x5d6e80),
    terminal_muted: color!(0x64748b),
    accent: color!(0x205b9b),
    selected: color!(0xdeedfc),
    online: color!(0x28795f),
    error: color!(0xb42318),
    validation: color!(0x963c31),
    rule: color!(0xd4dee7),
    tool: color!(0x5d6f82),
    focus: color!(0x79a9d8),
    offline: color!(0x8a98a6),
    tooltip: color!(0x243249),
    tooltip_ink: Color::WHITE,
    hover: color!(0xe7eef5),
    panel_toggle_active: color!(0xdfe5eb),
    accent_background: color!(0xe2effc),
    accent_border: color!(0xc4dbf1),
};

const DARK_BACKGROUND: Color = color!(0x191a1c);

const DARK: Colors = Colors {
    window: DARK_BACKGROUND,
    title_bar: color!(0x26282c),
    sidebar: DARK_BACKGROUND,
    panel: color!(0x202124),
    terminal: DARK_BACKGROUND,
    terminal_foreground: color!(0xbcbec4),
    terminal_cursor: color!(0xced0d6),
    tab_bar: DARK_BACKGROUND,
    tab_activity: color!(0x38d8ff),
    status_bar: DARK_BACKGROUND,
    ink: color!(0xe0e8f1),
    secondary: color!(0xa6b5c5),
    terminal_muted: color!(0x94a3b8),
    accent: color!(0x93c5fd),
    selected: color!(0x243c55),
    online: color!(0x72d8b6),
    error: color!(0xfca5a5),
    validation: color!(0xf8a9a1),
    rule: color!(0x393b40),
    tool: color!(0xaab9c9),
    focus: color!(0x79b8f4),
    offline: color!(0x8495a8),
    tooltip: color!(0x2b2d31),
    tooltip_ink: color!(0xf4f8fc),
    hover: color!(0x2b2e33),
    panel_toggle_active: color!(0x40454c),
    accent_background: color!(0x20374e),
    accent_border: color!(0x385676),
};

pub(crate) fn colors(theme: &Theme) -> &'static Colors {
    if matches!(theme, Theme::Dark) {
        &DARK
    } else {
        &LIGHT
    }
}

pub(crate) fn surface(color: Color) -> container::Style {
    container::Style {
        background: Some(color.into()),
        ..Default::default()
    }
}

pub(crate) fn quiet(theme: &Theme, status: button::Status) -> button::Style {
    let colors = colors(theme);
    let background = match status {
        button::Status::Hovered => Some(colors.hover.into()),
        button::Status::Pressed => Some(colors.selected.into()),
        _ => None,
    };
    button::Style {
        background,
        text_color: interface_ink(if status == button::Status::Disabled {
            colors.secondary
        } else {
            colors.ink
        }),
        border: iced::border::rounded(7),
        ..Default::default()
    }
}

pub(crate) fn selected(theme: &Theme, status: button::Status) -> button::Style {
    button::Style {
        background: Some(colors(theme).selected.into()),
        ..quiet(theme, status)
    }
}

pub(crate) fn panel_open(theme: &Theme, status: button::Status) -> button::Style {
    button::Style {
        background: Some(colors(theme).panel_toggle_active.into()),
        ..quiet(theme, status)
    }
}

pub(crate) fn panel_closed(theme: &Theme, status: button::Status) -> button::Style {
    match status {
        button::Status::Pressed => panel_open(theme, status),
        button::Status::Hovered => button::Style {
            background: Some(colors(theme).rule.into()),
            ..quiet(theme, status)
        },
        _ => quiet(theme, status),
    }
}

pub(crate) fn accent(theme: &Theme, status: button::Status) -> button::Style {
    let mut style = quiet(theme, status);
    let colors = colors(theme);
    style
        .background
        .get_or_insert(colors.accent_background.into());
    style.border = iced::border::rounded(7)
        .width(1)
        .color(colors.accent_border);
    if status != button::Status::Disabled {
        style.text_color = interface_ink(colors.accent);
    }
    style
}

pub(crate) fn danger(theme: &Theme, status: button::Status) -> button::Style {
    let color = colors(theme).error;
    let mut style = quiet(theme, status);
    let opacity = match status {
        button::Status::Hovered | button::Status::Pressed => 0.23,
        _ => 0.12,
    };
    style.background = Some(color.scale_alpha(opacity).into());
    style.text_color = interface_ink(color);
    style.border = iced::border::rounded(7)
        .width(1)
        .color(color.scale_alpha(0.5));
    style
}

pub(crate) fn connection_input(theme: &Theme, status: text_input::Status) -> text_input::Style {
    let colors = colors(theme);
    let edge = match status {
        text_input::Status::Focused { .. } => colors.focus,
        text_input::Status::Hovered => colors.secondary,
        _ => colors.rule,
    };
    text_input::Style {
        background: colors.window.into(),
        border: iced::border::rounded(5).width(1).color(edge),
        icon: colors.secondary,
        placeholder: interface_ink(colors.secondary),
        value: colors.ink,
        selection: colors.selected,
    }
}

pub(crate) fn group_menu(theme: &Theme) -> menu::Style {
    let colors = colors(theme);
    menu::Style {
        background: colors.panel.into(),
        border: iced::border::rounded(5).width(1).color(colors.rule),
        text_color: interface_ink(colors.ink),
        selected_text_color: interface_ink(colors.accent),
        selected_background: colors.selected.into(),
        shadow: Default::default(),
    }
}

pub(crate) fn scroll_thumb(theme: &Theme, status: scrollable::Status) -> scrollable::Style {
    let mut style = scrollable::default(theme, status);
    style.vertical_rail.background = None;
    style.vertical_rail.scroller.background = colors(theme).secondary.scale_alpha(0.45).into();
    style
}
