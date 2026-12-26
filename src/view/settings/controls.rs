use std::ops::RangeInclusive;

use iced::widget::{button, column, container, pick_list, row, slider, text_input};
use iced::{Alignment, Element, Length, border};

use crate::Message;
use crate::i18n::tr;
use crate::icons::Icon;
use crate::style::*;
use crate::view::control;

pub(super) fn number(
    label: &'static str,
    value: usize,
    maximum: usize,
    change: impl Fn(usize) -> Message + 'static,
) -> Element<'static, Message> {
    let digits = if value == 0 {
        String::new()
    } else {
        value.to_string()
    };
    let input = text_input(&format!("1–{maximum}"), &digits)
        .width(94)
        .padding([6, 8])
        .font(UI_FONT)
        .size(interface_font_size())
        .style(connection_input)
        .on_input(move |text| {
            let next = if text.is_empty() {
                0
            } else {
                text.parse().unwrap_or(value)
            };
            change(next)
        });
    row![interface_text(label).width(Length::Fill), input]
        .align_y(Alignment::Center)
        .spacing(8)
        .into()
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct Choice<T>(pub(super) &'static str, pub(super) T);

impl<T> std::fmt::Display for Choice<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(tr(self.0))
    }
}

pub(super) fn choice<'a, T: Copy + PartialEq + 'static>(
    label: &'static str,
    options: &'static [Choice<T>],
    value: T,
    width: f32,
    change: impl Fn(T) -> Message + 'a,
) -> Element<'a, Message> {
    let selected = options.iter().copied().find(|option| option.1 == value);
    let list = pick_list(options, selected, move |option: Choice<T>| change(option.1))
        .width(168)
        .padding([6, 8])
        .text_size(interface_font_size())
        .font(UI_FONT)
        .menu_style(group_menu);
    let label = interface_text(label);
    if width < 340.0 {
        column![label, list].spacing(6).into()
    } else {
        row![label.width(Length::Fill), list]
            .align_y(Alignment::Center)
            .into()
    }
}

pub(super) fn adjustment<'a>(
    label: &'static str,
    value: u8,
    default: u8,
    range: RangeInclusive<u8>,
    step: u8,
    unit: &'static str,
    compact: bool,
    colors: &'a Colors,
    edit: impl Fn(u8) -> Message + 'a,
) -> Element<'a, Message> {
    let adjust = |icon: Icon, next: u8| {
        let next = next.clamp(*range.start(), *range.end());
        let color = if next == value {
            colors.offline
        } else {
            colors.tool
        };
        button(container(icon.draw(color)).center(28))
            .padding(0)
            .style(quiet)
            .on_press_maybe((next != value).then(|| edit(next)))
    };
    let stepper = row![
        adjust(Icon::Minimize, value.saturating_sub(step)),
        interface_text(format!("{value}{unit}"))
            .width(60)
            .align_x(Alignment::Center),
        adjust(Icon::Plus, value.saturating_add(step)),
    ]
    .align_y(Alignment::Center);
    let stepper = container(stepper).style(move |_| container::Style {
        border: border::rounded(6).width(1).color(colors.rule),
        ..surface(colors.window)
    });
    let reset = control(
        Icon::Reset,
        if value == default {
            colors.offline
        } else {
            colors.tool
        },
        28,
        28,
        (value != default).then(|| edit(default)),
        tr("Reset to default"),
        quiet,
    );
    let mut line = row![interface_text(label).width(if compact {
        Length::Fill
    } else {
        Length::Fixed(170.0)
    })]
    .spacing(if compact { 8 } else { 14 })
    .align_y(Alignment::Center);
    if !compact {
        line = line.push(slider(range, value, edit).step(step).width(Length::Fill));
    }
    line.push(row![stepper, reset].spacing(4).align_y(Alignment::Center))
        .into()
}
