use iced::widget::{Container, button, column, container, mouse_area, row, text_input, tooltip};
use iced::{Alignment, Element, Length, mouse};

use crate::Message;
use crate::i18n::tr;
use crate::icons::Icon;
use crate::model::{SearchAction, SearchChange, SearchInput, SearchNavigation};
use crate::style::{
    Colors, TERMINAL_FONT_SIZE, UI_FONT, connection_input, interface_font_size, interface_text,
    quiet, selected,
};
use crate::terminal::CELL_WIDTH;

pub(super) struct SearchBar<'a> {
    pub input: &'a SearchInput,
    pub placeholder: &'static str,
    pub query_id: &'static str,
    pub position_id: &'static str,
    pub matches: usize,
    pub case_sensitive: bool,
    pub searching: bool,
    pub failed: bool,
}

impl<'a> SearchBar<'a> {
    pub(super) fn floating(
        self,
        available_width: f32,
        colors: &'static Colors,
        message: impl Fn(SearchAction) -> Message + Copy + 'a,
    ) -> Element<'a, Message> {
        let width = available_width.clamp(0.0, 540.0);
        let compact = width < 430.0;
        container(self.sized_view(compact, colors, message))
            .width(width)
            .center_y(if compact { 68.0 } else { 40.0 })
            .clip(true)
            .style(move |_| super::floating_panel(colors.title_bar, colors.rule, 8.0))
            .into()
    }

    fn sized_view(
        self,
        compact: bool,
        colors: &'static Colors,
        message: impl Fn(SearchAction) -> Message + Copy + 'a,
    ) -> Container<'a, Message> {
        let query = text_input(self.placeholder, &self.input.query)
            .id(self.query_id)
            .font(UI_FONT)
            .size(interface_font_size())
            .padding([5, 8])
            .style(connection_input)
            .on_input(move |query| message(SearchAction::Change(SearchChange::Query(query))))
            .on_submit(message(SearchAction::Submit));
        let match_case = tooltip(
            button(interface_text("Aa"))
                .padding([5, 7])
                .style(if self.case_sensitive { selected } else { quiet })
                .on_press(message(SearchAction::Change(
                    SearchChange::ToggleCaseSensitivity,
                ))),
            interface_text(tr("Match case")),
            tooltip::Position::Bottom,
        );
        let icon_button = |icon: Icon, label, action| {
            tooltip(
                button(icon.draw(colors.tool))
                    .padding(5)
                    .style(quiet)
                    .on_press_maybe(action),
                interface_text(label),
                tooltip::Position::Bottom,
            )
        };
        let navigation = |icon, label, target| {
            icon_button(
                icon,
                label,
                (self.matches > 0).then(|| message(SearchAction::Navigate(target))),
            )
        };
        let count = self.count(colors, message);
        let controls = row![
            navigation(Icon::FirstMatch, tr("First match"), SearchNavigation::First),
            navigation(
                Icon::Up,
                tr("Previous match (Shift+Enter)"),
                SearchNavigation::Previous
            ),
            navigation(Icon::Down, tr("Next match (Enter)"), SearchNavigation::Next),
            navigation(Icon::LastMatch, tr("Last match"), SearchNavigation::Last),
        ]
        .align_y(Alignment::Center)
        .spacing(if compact { 2 } else { 6 });
        let close = icon_button(
            Icon::Close,
            tr("Close (Esc)"),
            Some(message(SearchAction::Close)),
        );
        let content: Element<'a, Message> = if compact {
            column![
                row![query, match_case, close]
                    .align_y(Alignment::Center)
                    .spacing(4),
                row![container(count).width(Length::Fill).clip(true), controls]
                    .align_y(Alignment::Center),
            ]
            .spacing(2)
            .into()
        } else {
            row![query, match_case, count, controls, close]
                .align_y(Alignment::Center)
                .spacing(6)
                .into()
        };
        container(content).padding([5, 8]).width(Length::Fill)
    }

    fn count(
        &self,
        colors: &'static Colors,
        message: impl Fn(SearchAction) -> Message + Copy + 'a,
    ) -> Element<'a, Message> {
        let total = if self.searching {
            "…".into()
        } else {
            self.matches.to_string()
        };
        let current: Element<'a, Message> = if let Some(value) = &self.input.position_input {
            let invalid = !value.trim().is_empty()
                && !self.searching
                && self
                    .input
                    .entered_position()
                    .is_none_or(|index| index >= self.matches);
            let max_digits = usize::MAX.ilog10() as usize + 1;
            let digits = total.len().max(value.len().min(max_digits));
            text_input("", value)
                .id(self.position_id)
                .font(UI_FONT)
                .size(TERMINAL_FONT_SIZE)
                .padding([3, 5])
                .width((digits as f32 * CELL_WIDTH + 14.0).max(38.0))
                .style(move |theme, status| {
                    let mut style = connection_input(theme, status);
                    if invalid {
                        style.border.color = colors.validation;
                    }
                    style
                })
                .on_input(move |value| message(SearchAction::ChangePosition(value)))
                .on_submit(message(SearchAction::Navigate(
                    SearchNavigation::GoToNumber,
                )))
                .into()
        } else if self.matches > 0 {
            let current = self
                .input
                .current
                .map_or_else(|| "–".into(), |index| (index + 1).to_string());
            tooltip(
                mouse_area(interface_text(current).color(colors.secondary))
                    .interaction(mouse::Interaction::Text)
                    .on_double_click(message(SearchAction::EditPosition)),
                interface_text(tr("Double-click to jump to a match")),
                tooltip::Position::Bottom,
            )
            .into()
        } else {
            let status = if self.failed {
                tr("Search failed")
            } else if self.input.query.is_empty() || self.searching {
                ""
            } else {
                tr("No matches")
            };
            return interface_text(status).color(colors.secondary).into();
        };
        row![
            current,
            interface_text(format!("/ {total}")).color(colors.secondary)
        ]
        .spacing(6)
        .align_y(Alignment::Center)
        .into()
    }
}
