use std::sync::atomic::{AtomicBool, Ordering};

mod zh_cn;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum Language {
    #[serde(rename = "zh-CN")]
    SimplifiedChinese,
    #[default]
    #[serde(rename = "en", other)]
    English,
}

// The app has one workspace. Native dialogs and background tasks share its
// applied language, never the pending selection in the settings dialog.
static CHINESE: AtomicBool = AtomicBool::new(false);

impl Language {
    pub(crate) fn apply(self) {
        CHINESE.store(self == Self::SimplifiedChinese, Ordering::Relaxed);
    }
}

pub(crate) fn is_chinese() -> bool {
    CHINESE.load(Ordering::Relaxed)
}

// Only pass application messages here. User data and server responses are
// inserted as arguments after the template has been selected.
pub(crate) fn tr(message: &str) -> &str {
    if is_chinese() {
        zh_cn::translate(message)
    } else {
        message
    }
}

// Keep both templates literal so Rust checks the arguments in both languages.
macro_rules! tr_format {
    ($en:literal, $zh:literal $($args:tt)*) => {
        if $crate::i18n::is_chinese() {
            format!($zh $($args)*)
        } else {
            format!($en $($args)*)
        }
    };
}

macro_rules! tr_write {
    ($out:expr, $en:literal, $zh:literal $($args:tt)*) => {
        if $crate::i18n::is_chinese() {
            write!($out, $zh $($args)*)
        } else {
            write!($out, $en $($args)*)
        }
    };
}

pub(crate) use {tr_format, tr_write};
