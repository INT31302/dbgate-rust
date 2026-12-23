// GPUI dispatches a window's events and rendering on the main thread. Keep the
// locale out of database values, SQL, command history and serialized profiles.
thread_local! {
    static ENGLISH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
pub(crate) fn set_english(value: bool) {
    ENGLISH.set(value);
    gpui_component::set_locale(if value { "en" } else { "ko" });
}
pub(crate) fn english() -> bool {
    ENGLISH.get()
}

macro_rules! tr {
    ($ko:literal,$en:literal) => {
        if $crate::locale::english() { $en } else { $ko }
    };
}
macro_rules! tr_fmt {
    ($ko:literal,$en:literal $(,$arg:expr)* $(,)?) => {
        if $crate::locale::english() { format!($en $(,$arg)*) } else { format!($ko $(,$arg)*) }
    };
}

/// Keep the original values in both translations so a visible notice can
/// follow the UI language without repeating the operation that created it.
pub(crate) struct Notice {
    ko: std::borrow::Cow<'static, str>,
    en: std::borrow::Cow<'static, str>,
}

impl Notice {
    pub(crate) fn new(
        ko: impl Into<std::borrow::Cow<'static, str>>,
        en: impl Into<std::borrow::Cow<'static, str>>,
    ) -> Self {
        Self {
            ko: ko.into(),
            en: en.into(),
        }
    }

    pub(crate) fn text(&self) -> &str {
        if english() { &self.en } else { &self.ko }
    }
}

macro_rules! notice_fmt {
    ($ko:literal, $en:literal $(, $arg:expr)* $(,)?) => {
        $crate::locale::Notice::new(format!($ko $(, $arg)*), format!($en $(, $arg)*))
    };
}

#[cfg(test)]
#[test]
fn notice_follows_the_current_language_in_both_directions() {
    let updated = 12;
    let notice = notice_fmt!("수정 {updated}", "{updated} updated");
    assert_eq!(notice.text(), "수정 12");
    ENGLISH.set(true);
    assert_eq!(notice.text(), "12 updated");
    ENGLISH.set(false);
    assert_eq!(notice.text(), "수정 12");
}
