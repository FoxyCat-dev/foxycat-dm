//! Localizable greeter catalog and locale-aware date/time text
//! (`SPEC-DM-001` FR-DM-018).
//!
//! Locale resolution follows `LC_ALL`, then `LC_MESSAGES`, then `LANG`;
//! values such as `ja_JP.UTF-8` normalize to `ja`, and `C`/`POSIX`/unsupported
//! values fall back to English. Messages supplied by greetd/PAM are shown
//! verbatim and are not part of this catalog.

/// Supported greeter locales.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Locale {
    En,
    Ja,
}

/// User-visible greeter strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DmStrings {
    pub brand: &'static str,
    pub tagline: &'static str,
    pub session: &'static str,
    pub user: &'static str,
    pub other_user: &'static str,
    pub username: &'static str,
    pub username_placeholder: &'static str,
    pub sign_in: &'static str,
    pub signing_in: &'static str,
    pub connecting: &'static str,
    pub starting_session: &'static str,
    pub cancel: &'static str,
    pub retry: &'static str,
    pub continue_action: &'static str,
    pub submit: &'static str,
    pub no_sessions: &'static str,
    pub no_sessions_detail: &'static str,
    pub select_session: &'static str,
    pub select_user: &'static str,
    pub choose_account: &'static str,
    pub choose_session: &'static str,
    pub cannot_contact_greetd: &'static str,
    pub greetd_disconnected: &'static str,
    pub power_shutdown: &'static str,
    pub power_restart: &'static str,
    pub power_suspend: &'static str,
    pub shutdown_confirm: &'static str,
    pub restart_confirm: &'static str,
    pub suspend_confirm: &'static str,
    pub confirm_action: &'static str,
    pub back_action: &'static str,
    pub power_failed: &'static str,
    pub secret_placeholder: &'static str,
    pub visible_placeholder: &'static str,
    pub waiting_for_greetd: &'static str,
}

const EN: DmStrings = DmStrings {
    brand: "FoxyCat",
    tagline: "Sign in to your desktop",
    session: "Session",
    user: "User",
    other_user: "Other user",
    username: "Username",
    username_placeholder: "Enter your username",
    sign_in: "Sign In",
    signing_in: "Signing in\u{2026}",
    connecting: "Connecting to greetd\u{2026}",
    starting_session: "Starting session\u{2026}",
    cancel: "Cancel",
    retry: "Retry",
    continue_action: "Continue",
    submit: "Submit",
    no_sessions: "No Wayland sessions available",
    no_sessions_detail: "Install a Wayland session desktop file, then restart the greeter.",
    select_session: "Select a session",
    select_user: "Select a user",
    choose_account: "Choose an account",
    choose_session: "Choose a session",
    cannot_contact_greetd: "Cannot contact greetd",
    greetd_disconnected: "The greetd connection was lost",
    power_shutdown: "Shut Down",
    power_restart: "Restart",
    power_suspend: "Suspend",
    shutdown_confirm: "Shut down this computer?",
    restart_confirm: "Restart this computer?",
    suspend_confirm: "Suspend this computer?",
    confirm_action: "Confirm",
    back_action: "Back",
    power_failed: "Power action failed",
    secret_placeholder: "Password",
    visible_placeholder: "Enter response",
    waiting_for_greetd: "Waiting for greetd\u{2026}",
};

const JA: DmStrings = DmStrings {
    brand: "FoxyCat",
    tagline: "デスクトップにサインイン",
    session: "セッション",
    user: "ユーザー",
    other_user: "別のユーザー",
    username: "ユーザー名",
    username_placeholder: "ユーザー名を入力",
    sign_in: "サインイン",
    signing_in: "サインインしています\u{2026}",
    connecting: "greetd に接続しています\u{2026}",
    starting_session: "セッションを開始しています\u{2026}",
    cancel: "キャンセル",
    retry: "再試行",
    continue_action: "続ける",
    submit: "送信",
    no_sessions: "利用できる Wayland セッションがありません",
    no_sessions_detail: "Wayland セッションの desktop ファイルをインストールしてから、グリーティング画面を再起動してください。",
    select_session: "セッションを選択",
    select_user: "ユーザーを選択",
    choose_account: "アカウントを選択",
    choose_session: "セッションを選択",
    cannot_contact_greetd: "greetd に接続できません",
    greetd_disconnected: "greetd との接続が切断されました",
    power_shutdown: "シャットダウン",
    power_restart: "再起動",
    power_suspend: "サスペンド",
    shutdown_confirm: "このコンピューターをシャットダウンしますか？",
    restart_confirm: "このコンピューターを再起動しますか？",
    suspend_confirm: "このコンピューターをサスペンドしますか？",
    confirm_action: "確認",
    back_action: "戻る",
    power_failed: "電源操作に失敗しました",
    secret_placeholder: "パスワード",
    visible_placeholder: "応答を入力",
    waiting_for_greetd: "greetd の応答を待っています\u{2026}",
};

impl DmStrings {
    pub fn for_locale(locale: Locale) -> Self {
        match locale {
            Locale::En => EN,
            Locale::Ja => JA,
        }
    }
}

/// Normalizes a raw locale environment value to a supported catalog locale.
pub fn locale_from_env_value(value: &str) -> Locale {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Locale::En;
    }
    let language = trimmed
        .split(['.', '@'])
        .next()
        .unwrap_or("")
        .split(['_', '-'])
        .next()
        .unwrap_or("");
    if language.eq_ignore_ascii_case("ja") {
        Locale::Ja
    } else {
        Locale::En
    }
}

/// Resolves the effective locale from environment variables using the
/// FR-DM-018 precedence (`LC_ALL` > `LC_MESSAGES` > `LANG`).
pub fn resolve_locale(env: impl Fn(&str) -> Option<String>) -> Locale {
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Some(value) = env(key)
            && !value.is_empty()
        {
            return locale_from_env_value(&value);
        }
    }
    Locale::En
}

/// Resolves the effective locale from the current process environment.
pub fn current_locale() -> Locale {
    resolve_locale(|key| std::env::var(key).ok())
}

/// Localized clock and date strings shown on the login UI.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DateSnapshot {
    pub time: String,
    pub date: String,
}

/// Formats clock/date text for the effective locale from broken-down local
/// time components.
pub fn format_datetime_parts(
    year: i32,
    month: u32,
    day: u32,
    weekday: u32,
    hour: u32,
    minute: u32,
    locale: Locale,
) -> DateSnapshot {
    const EN_MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    const EN_WEEKDAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    const JA_WEEKDAYS: [&str; 7] = [
        "日曜日",
        "月曜日",
        "火曜日",
        "水曜日",
        "木曜日",
        "金曜日",
        "土曜日",
    ];
    let month_index = (month.saturating_sub(1) as usize).min(11);
    let weekday_index = (weekday as usize).min(6);
    let time = format!("{hour:02}:{minute:02}");
    let date = match locale {
        Locale::En => format!(
            "{}, {} {}, {}",
            EN_WEEKDAYS[weekday_index], EN_MONTHS[month_index], day, year
        ),
        Locale::Ja => format!(
            "{}年{}月{}日 {}",
            year, month, day, JA_WEEKDAYS[weekday_index]
        ),
    };
    DateSnapshot { time, date }
}

/// Reads the local wall clock and formats it for `locale`.
pub fn now_datetime(locale: Locale) -> DateSnapshot {
    let mut time = libc::time_t::default();
    // SAFETY: `time` is a valid out-pointer for libc::time.
    unsafe {
        libc::time(&mut time);
    }
    let mut tm = std::mem::MaybeUninit::<libc::tm>::zeroed();
    // SAFETY: `time` and `tm` are valid pointers; localtime_r is reentrant.
    let result = unsafe { libc::localtime_r(&time, tm.as_mut_ptr()) };
    if result.is_null() {
        return DateSnapshot::default();
    }
    // SAFETY: localtime_r returned a non-null pointer to initialized `tm`.
    let tm = unsafe { tm.assume_init() };
    format_datetime_parts(
        tm.tm_year + 1900,
        (tm.tm_mon + 1) as u32,
        tm.tm_mday as u32,
        tm.tm_wday as u32,
        tm.tm_hour as u32,
        tm.tm_min as u32,
        locale,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// REQ: FR-DM-018 — locale precedence is LC_ALL > LC_MESSAGES > LANG and
    /// unsupported/C/POSIX values fall back to English.
    #[test]
    fn locale_environment_precedence() {
        let env = |pairs: &[(&str, &str)]| {
            let owned: Vec<(String, String)> = pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            move |key: &str| {
                owned
                    .iter()
                    .find(|(name, _)| name == key)
                    .map(|(_, value)| value.clone())
            }
        };
        assert_eq!(
            resolve_locale(env(&[
                ("LC_ALL", "ja_JP.UTF-8"),
                ("LC_MESSAGES", "en_US.UTF-8"),
                ("LANG", "C"),
            ])),
            Locale::Ja
        );
        assert_eq!(
            resolve_locale(env(&[
                ("LC_MESSAGES", "ja_JP.UTF-8"),
                ("LANG", "en_US.UTF-8"),
            ])),
            Locale::Ja
        );
        assert_eq!(resolve_locale(env(&[("LANG", "ja_JP.UTF-8")])), Locale::Ja);
        assert_eq!(resolve_locale(env(&[("LANG", "C")])), Locale::En);
        assert_eq!(resolve_locale(env(&[("LANG", "POSIX")])), Locale::En);
        assert_eq!(resolve_locale(env(&[("LANG", "fr_FR.UTF-8")])), Locale::En);
        assert_eq!(resolve_locale(env(&[])), Locale::En);
        assert_eq!(locale_from_env_value("ja"), Locale::Ja);
        assert_eq!(locale_from_env_value("ja-JP"), Locale::Ja);
        assert_eq!(locale_from_env_value("JA_jp.UTF-8@euro"), Locale::Ja);
    }

    /// REQ: FR-DM-018 — English and Japanese catalogs cover all required
    /// strings with non-empty translations.
    #[test]
    fn catalogs_cover_required_strings() {
        let en = DmStrings::for_locale(Locale::En);
        let ja = DmStrings::for_locale(Locale::Ja);
        for strings in [en, ja] {
            for value in [
                strings.brand,
                strings.tagline,
                strings.session,
                strings.user,
                strings.other_user,
                strings.username,
                strings.username_placeholder,
                strings.sign_in,
                strings.signing_in,
                strings.connecting,
                strings.starting_session,
                strings.cancel,
                strings.retry,
                strings.continue_action,
                strings.submit,
                strings.no_sessions,
                strings.no_sessions_detail,
                strings.select_session,
                strings.select_user,
                strings.choose_account,
                strings.choose_session,
                strings.cannot_contact_greetd,
                strings.greetd_disconnected,
                strings.power_shutdown,
                strings.power_restart,
                strings.power_suspend,
                strings.shutdown_confirm,
                strings.restart_confirm,
                strings.suspend_confirm,
                strings.confirm_action,
                strings.back_action,
                strings.power_failed,
                strings.secret_placeholder,
                strings.visible_placeholder,
                strings.waiting_for_greetd,
            ] {
                assert!(!value.is_empty());
            }
        }
        assert_ne!(en.sign_in, ja.sign_in);
        assert_ne!(en.power_shutdown, ja.power_shutdown);
        assert_ne!(en.confirm_action, ja.confirm_action);
    }

    /// REQ: FR-DM-018 — clock/date text is formatted per locale.
    #[test]
    fn date_time_is_formatted_per_locale() {
        let en = format_datetime_parts(2026, 12, 28, 1, 9, 5, Locale::En);
        assert_eq!(en.time, "09:05");
        assert_eq!(en.date, "Monday, December 28, 2026");
        let ja = format_datetime_parts(2026, 12, 28, 1, 21, 30, Locale::Ja);
        assert_eq!(ja.time, "21:30");
        assert_eq!(ja.date, "2026年12月28日 月曜日");
        assert!(!now_datetime(Locale::En).time.is_empty());
    }
}
