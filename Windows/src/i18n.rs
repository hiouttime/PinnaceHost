//! The panel's words in the languages the Mac host speaks, following the language Windows shows itself in: the Mac
//! host's string catalogs, and Windows.xcstrings for what only a PC says or says otherwise.

use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::Globalization::{
    DATE_MONTHDAY, GetDateFormatEx, GetTimeFormatEx, GetUserDefaultUILanguage, TIME_NOSECONDS,
};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::core::{HSTRING, PCWSTR};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Language {
    English,
    SimplifiedChinese,
    TraditionalChinese,
    Japanese,
    Russian,
    Turkish,
}

impl Language {
    /// The language of a Windows language ID: its primary language in the low ten bits, its region above.
    fn of(id: u16) -> Self {
        match (id & 0x3ff, id) {
            // Taiwan, Hong Kong and Macao write Traditional Chinese; the rest Simplified.
            (0x04, 0x0404 | 0x0c04 | 0x1404 | 0x7c04) => Language::TraditionalChinese,
            (0x04, _) => Language::SimplifiedChinese,
            (0x11, _) => Language::Japanese,
            (0x19, _) => Language::Russian,
            (0x1f, _) => Language::Turkish,
            _ => Language::English,
        }
    }

    fn column(self) -> usize {
        self as usize
    }

    /// Its BCP 47 tag, as the catalogs name its column.
    pub fn tag(self) -> &'static str {
        ["en", "zh-Hans", "zh-Hant", "ja", "ru", "tr"][self.column()]
    }
}

pub fn language() -> Language {
    static LANGUAGE: OnceLock<Language> = OnceLock::new();
    // SAFETY: a plain query.
    *LANGUAGE.get_or_init(|| Language::of(unsafe { GetUserDefaultUILanguage() }))
}

macro_rules! texts {
    ($($key:ident $name:literal => [$en:expr, $hans:expr, $hant:expr, $ja:expr, $ru:expr, $tr:expr],)*) => {
        /// Every string in the catalogs, the Mac host's own among them, so not every one is said here.
        #[allow(dead_code)]
        #[derive(Clone, Copy, Debug)]
        pub enum T { $($key,)* }

        /// `key` in the language Windows shows itself in. A `{}` in it stands for what `tf` fills in.
        pub fn t(key: T) -> &'static str {
            let row: [&'static str; 6] = match key { $(T::$key => [$en, $hans, $hant, $ja, $ru, $tr],)* };
            row[language().column()]
        }

        /// The key named `name` in the catalogs, as the panel's .slint files name it.
        pub fn by_name(name: &str) -> Option<T> {
            match name { $($name => Some(T::$key),)* _ => None }
        }
    };
}

/// `key` with `value` in place of its `{}`.
pub fn tf(key: T, value: impl std::fmt::Display) -> String {
    t(key).replacen("{}", &value.to_string(), 1)
}

/// A moment to come, in seconds since 1970, as `language` writes it here: its time if within a day, else its day.
pub fn moment(seconds: u64) -> String {
    let left = (SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)).duration_since(SystemTime::now());
    // Windows counts tenths of a microsecond since 1601.
    let ticks = (seconds + 11_644_473_600) * 10_000_000;
    let since_1601 = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let locale = HSTRING::from(language().tag());
    let (mut utc, mut local, mut text) = (SYSTEMTIME::default(), SYSTEMTIME::default(), [0; 64]);
    // SAFETY: each reads and fills only what is given it here.
    let length = unsafe {
        let _ = FileTimeToSystemTime(&since_1601, &mut utc);
        let _ = SystemTimeToTzSpecificLocalTime(None, &utc, &mut local);
        if left.unwrap_or_default() < Duration::from_secs(86_400) {
            GetTimeFormatEx(&locale, TIME_NOSECONDS, Some(&local), PCWSTR::null(), Some(&mut text))
        } else {
            GetDateFormatEx(&locale, DATE_MONTHDAY, Some(&local), PCWSTR::null(), Some(&mut text), PCWSTR::null())
        }
    };
    // The length counts the closing zero.
    String::from_utf16_lossy(&text[..(length as usize).saturating_sub(1)])
}

// Windows.xcstrings, then the Mac host's catalogs, made into `texts!` rows by build.rs.
include!(concat!(env!("OUT_DIR"), "/texts.rs"));

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_follow_windows() {
        assert_eq!(Language::of(0x0409), Language::English);
        assert_eq!(Language::of(0x0804), Language::SimplifiedChinese);
        assert_eq!(Language::of(0x0404), Language::TraditionalChinese);
        assert_eq!(Language::of(0x0c04), Language::TraditionalChinese);
        assert_eq!(Language::of(0x0411), Language::Japanese);
        assert_eq!(Language::of(0x0419), Language::Russian);
        assert_eq!(Language::of(0x041f), Language::Turkish);
        assert_eq!(Language::of(0x040c), Language::English);
    }
}
