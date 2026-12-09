#[derive(Debug, Clone)]
pub(crate) enum SearchAction {
    Change(SearchChange),
    Submit,
    Navigate(SearchNavigation),
    EditPosition,
    ChangePosition(String),
    CancelPosition,
    Close,
}

#[derive(Debug, Clone)]
pub(crate) enum SearchChange {
    Query(String),
    ToggleCaseSensitivity,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum SearchNavigation {
    First,
    Previous,
    Next,
    Last,
    GoToNumber,
}

impl SearchNavigation {
    pub fn from_submit(shift: bool) -> Self {
        if shift { Self::Previous } else { Self::Next }
    }
}

#[derive(Default)]
pub(crate) struct SearchInput {
    pub query: String,
    pub current: Option<usize>,
    pub position_input: Option<String>,
}

impl SearchInput {
    pub fn edit_position(&mut self) {
        self.position_input = Some((self.current.unwrap_or(0) + 1).to_string());
    }

    pub fn entered_position(&self) -> Option<usize> {
        self.position_input
            .as_ref()?
            .trim()
            .parse::<usize>()
            .ok()?
            .checked_sub(1)
    }

    pub fn target(&self, navigation: SearchNavigation, count: usize) -> Option<usize> {
        let last = count.checked_sub(1)?;
        Some(match navigation {
            SearchNavigation::First => 0,
            SearchNavigation::Previous => self
                .current
                .filter(|&index| index < count)
                .and_then(|index| index.checked_sub(1))
                .unwrap_or(last),
            SearchNavigation::Next => self
                .current
                .filter(|&index| index < last)
                .map_or(0, |index| index + 1),
            SearchNavigation::Last => last,
            SearchNavigation::GoToNumber => {
                self.entered_position().filter(|&index| index < count)?
            }
        })
    }
}
