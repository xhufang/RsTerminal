use std::fmt::Write as _;

use alacritty_terminal::term::TermMode;
use iced::keyboard::{Key, Location, Modifiers, key};
use key::Named;

pub(crate) const ENHANCED_KEYS: TermMode = TermMode::DISAMBIGUATE_ESC_CODES
    .union(TermMode::REPORT_EVENT_TYPES)
    .union(TermMode::REPORT_ALL_KEYS_AS_ESC);

#[derive(Clone, Debug)]
pub(crate) struct KeyInput {
    pub key: Key,
    pub modified_key: Key,
    pub physical_key: key::Physical,
    pub location: Location,
    pub modifiers: Modifiers,
    pub text: Option<String>,
    pub event: KeyEvent,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyEvent {
    Press = 1,
    Repeat = 2,
    Release = 3,
}

impl KeyInput {
    pub fn is_unmodified_enter(&self) -> bool {
        self.key.as_ref() == Key::Named(Named::Enter) && self.modifiers.is_empty()
    }

    pub fn text_for_edit(&self) -> Option<&str> {
        if !(self.modifiers - Modifiers::SHIFT).is_empty() || self.event == KeyEvent::Release {
            return None;
        }
        match self.key.as_ref() {
            Key::Character(value) => {
                let fallback = match self.modified_key.as_ref() {
                    Key::Character(modified) => modified,
                    _ => value,
                };
                Some(self.text.as_deref().unwrap_or(fallback))
            }
            Key::Named(Named::Space) => Some(" "),
            _ => None,
        }
    }

    pub fn reports_release(&self, mode: TermMode) -> bool {
        mode.contains(TermMode::REPORT_EVENT_TYPES)
            && (mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC) || !self.uses_legacy_encoding())
    }

    pub fn encode(&self, mode: TermMode) -> Option<Vec<u8>> {
        self.encode_event(mode, self.event, self.modifiers)
    }

    pub fn encode_release(&self, mode: TermMode, modifiers: Modifiers) -> Option<Vec<u8>> {
        if !self.reports_release(mode) {
            return None;
        }
        self.encode_event(mode, KeyEvent::Release, modifiers)
    }

    fn uses_legacy_encoding(&self) -> bool {
        if self.location == Location::Numpad {
            return false;
        }
        let key = self.key.as_ref();
        (matches!(key, Key::Character(_) | Key::Named(Named::Space))
            && (self.modifiers - Modifiers::SHIFT).is_empty())
            || (matches!(
                key,
                Key::Named(Named::Enter | Named::Tab | Named::Backspace)
            ) && self.modifiers.is_empty())
    }

    fn encode_event(
        &self,
        mode: TermMode,
        event: KeyEvent,
        modifiers: Modifiers,
    ) -> Option<Vec<u8>> {
        if !mode.intersects(ENHANCED_KEYS) {
            return None;
        }
        let report_all = mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC);
        let report_events = mode.contains(TermMode::REPORT_EVENT_TYPES);
        let key = self.key.as_ref();
        let keypad = self.location == Location::Numpad;
        // A release uses the representation of its press even if modifiers changed.
        if !report_all && self.uses_legacy_encoding() {
            return encode_legacy(
                key,
                modifiers,
                self.text.as_deref(),
                mode.contains(TermMode::APP_CURSOR),
            );
        }

        let (code, terminator) = keypad
            .then(|| keypad_code(&key))
            .flatten()
            .map(|code| (code, 'u'))
            .or_else(|| match &key {
                Key::Named(name) => named_code(*name, report_all, self.location),
                Key::Character(value) => {
                    single_char(value).map(|character| (character.to_ascii_lowercase() as u32, 'u'))
                }
                _ => None,
            })
            .or_else(|| {
                (event != KeyEvent::Release
                    && report_all
                    && self.text.is_some()
                    && mode.contains(TermMode::REPORT_ASSOCIATED_TEXT))
                .then_some((0, 'u'))
            })?;
        let mut sequence = format!("\x1b[{code}");
        if terminator == 'u'
            && mode.contains(TermMode::REPORT_ALTERNATE_KEYS)
            && let Key::Character(value) = &key
        {
            let shifted = match self.modified_key.as_ref() {
                Key::Character(value) if self.modifiers.shift() => single_char(value),
                _ => None,
            }
            .filter(|character| *character as u32 != code);
            let base = self.key.to_latin(self.physical_key).filter(|character| {
                *character as u32 != code && Some(*character) != single_char(value)
            });
            if let Some(shifted) = shifted {
                let _ = write!(sequence, ":{}", shifted as u32);
            } else if base.is_some() {
                sequence.push(':');
            }
            if let Some(base) = base {
                let _ = write!(sequence, ":{}", base as u32);
            }
        }

        let mut bits = u8::from(modifiers.shift())
            | (u8::from(modifiers.alt()) << 1)
            | (u8::from(modifiers.control()) << 2)
            | (u8::from(modifiers.logo()) << 3);
        let modifier = match key {
            Key::Named(Named::Shift) => 1,
            Key::Named(Named::Alt) => 2,
            Key::Named(Named::Control) => 4,
            Key::Named(Named::Super) => 8,
            Key::Named(Named::Hyper) => 16,
            Key::Named(Named::Meta) => 32,
            _ => 0,
        };
        if event == KeyEvent::Release {
            bits &= !modifier;
        } else {
            bits |= modifier;
        }
        let report_event = report_events && event != KeyEvent::Press;
        let associated_text = self.text.as_deref().filter(|text| {
            event != KeyEvent::Release
                && terminator == 'u'
                && mode.contains(TermMode::REPORT_ASSOCIATED_TEXT)
                && !text.is_empty()
                && text.chars().all(|character| !character.is_control())
        });
        if bits != 0 || report_event || associated_text.is_some() {
            let _ = write!(sequence, ";{}", bits + 1);
        }
        if report_event {
            let _ = write!(sequence, ":{}", event as u8);
        }
        if let Some(text) = associated_text {
            for (index, character) in text.chars().enumerate() {
                let separator = if index == 0 { ';' } else { ':' };
                let _ = write!(sequence, "{separator}{}", character as u32);
            }
        }
        sequence.push(terminator);
        Some(sequence.into_bytes())
    }
}

pub(crate) fn encode_legacy(
    key: Key<&str>,
    modifiers: Modifiers,
    text: Option<&str>,
    application_cursor: bool,
) -> Option<Vec<u8>> {
    use Named::*;
    if modifiers.logo() {
        return None;
    }
    let mut bytes = match key {
        Key::Named(key) => match key {
            Enter => b"\r".to_vec(),
            Escape => b"\x1b".to_vec(),
            Backspace => b"\x7f".to_vec(),
            Space if modifiers.control() && !modifiers.alt() => vec![0],
            Space => b" ".to_vec(),
            Tab if modifiers.shift() => b"\x1b[Z".to_vec(),
            Tab => b"\t".to_vec(),
            ArrowUp | ArrowDown | ArrowRight | ArrowLeft | Home | End => {
                let direction = match key {
                    ArrowUp => b'A',
                    ArrowDown => b'B',
                    ArrowRight => b'C',
                    ArrowLeft => b'D',
                    Home => b'H',
                    End => b'F',
                    _ => unreachable!(),
                };
                super::cursor_key(direction, application_cursor).to_vec()
            }
            Delete => super::DELETE_KEY.to_vec(),
            Insert => b"\x1b[2~".to_vec(),
            PageUp => b"\x1b[5~".to_vec(),
            PageDown => b"\x1b[6~".to_vec(),
            F1 => b"\x1bOP".to_vec(),
            F2 => b"\x1bOQ".to_vec(),
            F3 => b"\x1bOR".to_vec(),
            F4 => b"\x1bOS".to_vec(),
            F5 => b"\x1b[15~".to_vec(),
            F6 => b"\x1b[17~".to_vec(),
            F7 => b"\x1b[18~".to_vec(),
            F8 => b"\x1b[19~".to_vec(),
            F9 => b"\x1b[20~".to_vec(),
            F10 => b"\x1b[21~".to_vec(),
            F11 => b"\x1b[23~".to_vec(),
            F12 => b"\x1b[24~".to_vec(),
            _ => return None,
        },
        Key::Character(value) if modifiers.control() && !modifiers.alt() => {
            let [byte] = value.as_bytes() else {
                return None;
            };
            let control = match byte.to_ascii_uppercase() {
                b'@'..=b'_' => byte.to_ascii_uppercase() & 0x1f,
                b' ' => 0,
                b'?' => 0x7f,
                _ => return None,
            };
            vec![control]
        }
        Key::Character(value) => text.unwrap_or(value).as_bytes().to_vec(),
        _ => return None,
    };
    if modifiers.alt() && !modifiers.control() {
        bytes.insert(0, 0x1b);
    }
    (!bytes.is_empty()).then_some(bytes)
}

fn single_char(value: &str) -> Option<char> {
    let mut characters = value.chars();
    let character = characters.next()?;
    characters.next().is_none().then_some(character)
}

fn keypad_code(key: &Key<&str>) -> Option<u32> {
    Some(match key {
        Key::Character(value) => match single_char(value)? {
            digit @ '0'..='9' => 57399 + digit as u32 - '0' as u32,
            '.' => 57409,
            '/' => 57410,
            '*' => 57411,
            '-' => 57412,
            '+' => 57413,
            '=' => 57415,
            _ => return None,
        },
        Key::Named(Named::Enter) => 57414,
        Key::Named(Named::ArrowLeft) => 57417,
        Key::Named(Named::ArrowRight) => 57418,
        Key::Named(Named::ArrowUp) => 57419,
        Key::Named(Named::ArrowDown) => 57420,
        Key::Named(Named::PageUp) => 57421,
        Key::Named(Named::PageDown) => 57422,
        Key::Named(Named::Home) => 57423,
        Key::Named(Named::End) => 57424,
        Key::Named(Named::Insert) => 57425,
        Key::Named(Named::Delete) => 57426,
        _ => return None,
    })
}

fn named_code(name: Named, report_all: bool, location: Location) -> Option<(u32, char)> {
    use Named::*;

    Some(match name {
        Enter => (13, 'u'),
        Tab => (9, 'u'),
        Escape => (27, 'u'),
        Backspace => (127, 'u'),
        Space => (32, 'u'),
        ArrowUp => (1, 'A'),
        ArrowDown => (1, 'B'),
        ArrowRight => (1, 'C'),
        ArrowLeft => (1, 'D'),
        Home => (1, 'H'),
        End => (1, 'F'),
        Insert => (2, '~'),
        Delete => (3, '~'),
        PageUp => (5, '~'),
        PageDown => (6, '~'),
        F1 => (1, 'P'),
        F2 => (1, 'Q'),
        F3 => (13, '~'),
        F4 => (1, 'S'),
        F5 => (15, '~'),
        F6 => (17, '~'),
        F7 => (18, '~'),
        F8 => (19, '~'),
        F9 => (20, '~'),
        F10 => (21, '~'),
        F11 => (23, '~'),
        F12 => (24, '~'),
        F13 => (57376, 'u'),
        F14 => (57377, 'u'),
        F15 => (57378, 'u'),
        F16 => (57379, 'u'),
        F17 => (57380, 'u'),
        F18 => (57381, 'u'),
        F19 => (57382, 'u'),
        F20 => (57383, 'u'),
        F21 => (57384, 'u'),
        F22 => (57385, 'u'),
        F23 => (57386, 'u'),
        F24 => (57387, 'u'),
        CapsLock if report_all => (57358, 'u'),
        ScrollLock if report_all => (57359, 'u'),
        NumLock if report_all => (57360, 'u'),
        PrintScreen => (57361, 'u'),
        Pause => (57362, 'u'),
        ContextMenu => (57363, 'u'),
        Shift | Control | Alt | Super | Hyper | Meta if report_all => {
            let offset = match name {
                Shift => 0,
                Control => 1,
                Alt => 2,
                Super => 3,
                Hyper => 4,
                Meta => 5,
                _ => unreachable!(),
            };
            let side = if location == Location::Right { 6 } else { 0 };
            (57441 + side + offset, 'u')
        }
        _ => return None,
    })
}
