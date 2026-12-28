//! Wayland session discovery and desktop-entry handling (`SPEC-DM-001`
//! FR-DM-003..006, FR-DM-012, FR-DM-018).
//!
//! Sessions are discovered in `$XDG_DATA_HOME/wayland-sessions` (default
//! `~/.local/share`) followed by each `$XDG_DATA_DIRS` entry (default
//! `/usr/local/share:/usr/share`), first directory wins for duplicate IDs.
//! Only `[Desktop Entry]` groups are parsed. Hidden/NoDisplay entries and
//! entries with unusable `TryExec`/`Name`/`Exec` are skipped.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use crate::locale::Locale;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaylandSession {
    /// Desktop file ID (file name without `.desktop`).
    pub id: String,
    /// Localized display name.
    pub name: String,
    /// Localized comment when present.
    pub comment: Option<String>,
    /// `Exec` tokens with desktop field codes removed.
    pub exec: Vec<String>,
    /// `DesktopNames`, split on `;` with empty entries removed.
    pub desktop_names: Vec<String>,
}

impl WaylandSession {
    /// Shell-quoted `Exec` arguments for greetd `start_session.cmd`.
    ///
    /// greetd joins `cmd` elements with spaces and executes them through
    /// `/bin/sh -c`, so each parsed argument is quoted when necessary to
    /// preserve spaces and metacharacters from the desktop entry.
    pub fn start_command(&self) -> Vec<String> {
        self.exec
            .iter()
            .map(|arg| quote_shell_argument(arg))
            .collect()
    }

    /// Environment entries required by FR-DM-012 for `start_session`.
    pub fn start_environment(&self) -> Vec<String> {
        let mut env = vec![
            "XDG_SESSION_TYPE=wayland".to_owned(),
            format!("XDG_SESSION_DESKTOP={}", self.id),
            format!("DESKTOP_SESSION={}", self.id),
        ];
        if !self.desktop_names.is_empty() {
            env.push(format!(
                "XDG_CURRENT_DESKTOP={}",
                self.desktop_names.join(":")
            ));
        }
        env
    }
}

fn quote_shell_argument(argument: &str) -> String {
    if !argument.is_empty()
        && argument
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&byte))
    {
        return argument.to_owned();
    }
    format!("'{}'", argument.replace('\'', "'\\''"))
}

struct ParsedDesktopEntry {
    name: Option<String>,
    comment: Option<String>,
    exec: Option<String>,
    try_exec: Option<String>,
    desktop_names: Vec<String>,
    hidden: bool,
    no_display: bool,
}

/// Discovers valid Wayland session entries using the supplied environment
/// lookup.
pub fn discover_sessions(
    env: impl Fn(&str) -> Option<OsString>,
    locale: Locale,
) -> Vec<WaylandSession> {
    let mut directories: Vec<OsString> = Vec::new();
    if let Some(data_home) = env("XDG_DATA_HOME") {
        let path = Path::new(&data_home);
        if path.is_absolute() && !data_home.is_empty() {
            directories.push(data_home);
        } else if let Some(home) = env("HOME") {
            let home = Path::new(&home);
            if home.is_absolute() && !home.is_empty() {
                directories.push(home.join(".local/share").into_os_string());
            }
        }
    } else if let Some(home) = env("HOME") {
        let home = Path::new(&home);
        if home.is_absolute() && !home.is_empty() {
            directories.push(home.join(".local/share").into_os_string());
        }
    }

    let data_dirs = env("XDG_DATA_DIRS")
        .map(|value| value.to_string_lossy().into_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_owned());
    for entry in data_dirs.split(':') {
        if entry.is_empty() {
            continue;
        }
        let path = Path::new(entry);
        if path.is_absolute() {
            directories.push(OsString::from(entry));
        }
    }

    let path_var = env("PATH")
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();

    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut sessions: Vec<WaylandSession> = Vec::new();
    for data_dir in directories {
        let session_dir = Path::new(&data_dir).join("wayland-sessions");
        let entries = match fs::read_dir(&session_dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        let mut files: Vec<_> = entries.filter_map(Result::ok).collect();
        files.sort_by_key(|entry| entry.file_name());
        for file in files {
            let file_name = file.file_name();
            let name = file_name.to_string_lossy();
            let Some(id) = name.strip_suffix(".desktop") else {
                continue;
            };
            if !seen_ids.insert(id.to_owned()) {
                continue;
            }
            if !file.path().is_file() {
                continue;
            }
            let Ok(text) = fs::read_to_string(file.path()) else {
                tracing::warn!(session = %id, "could not read Wayland session desktop file");
                continue;
            };
            let parsed = parse_desktop_entry(&text, locale);
            if parsed.hidden || parsed.no_display {
                continue;
            }
            let Some(name) = parsed.name.filter(|value| !value.trim().is_empty()) else {
                continue;
            };
            let Some(exec_raw) = parsed.exec else {
                continue;
            };
            let exec = parse_exec(&exec_raw);
            if exec.is_empty() {
                continue;
            }
            if let Some(try_exec) = parsed.try_exec
                && !try_exec.is_empty()
                && !resolve_try_exec(&try_exec, &path_var)
            {
                continue;
            }
            sessions.push(WaylandSession {
                id: id.to_owned(),
                name: name.trim().to_owned(),
                comment: parsed
                    .comment
                    .filter(|value| !value.trim().is_empty())
                    .map(|value| value.trim().to_owned()),
                exec,
                desktop_names: parsed.desktop_names,
            });
        }
    }

    sessions.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.cmp(&b.id))
    });
    sessions
}

/// Discovers sessions from the process environment.
pub fn discover_sessions_from_env(locale: Locale) -> Vec<WaylandSession> {
    discover_sessions(|key| std::env::var_os(key), locale)
}

/// Selects the default session ID using FR-DM-005 precedence:
/// configured default, last successfully started session, `foxycat`, first in
/// the sorted list.
pub fn choose_default_session(
    sessions: &[WaylandSession],
    configured_default: Option<&str>,
    last_session: Option<&str>,
) -> Option<String> {
    let exists = |id: &str| sessions.iter().any(|session| session.id == id);
    if let Some(configured) = configured_default
        && exists(configured)
    {
        return Some(configured.to_owned());
    }
    if let Some(last) = last_session
        && exists(last)
    {
        return Some(last.to_owned());
    }
    if exists("foxycat") {
        return Some("foxycat".to_owned());
    }
    sessions.first().map(|session| session.id.clone())
}

/// Resolves a FoxyCat or arbitrary session's `Name[locale]`/`Name` and
/// `Comment[locale]`/`Comment` by parsing one desktop entry directly. Mainly
/// useful for packaging/desktop-entry tests.
pub fn localized_entry_values(text: &str, locale: Locale) -> (Option<String>, Option<String>) {
    let parsed = parse_desktop_entry(text, locale);
    (parsed.name, parsed.comment)
}

fn parse_desktop_entry(text: &str, locale: Locale) -> ParsedDesktopEntry {
    let locale_key = match locale {
        Locale::En => "en",
        Locale::Ja => "ja",
    };
    let mut in_desktop_entry = false;
    let mut parsed = ParsedDesktopEntry {
        name: None,
        comment: None,
        exec: None,
        try_exec: None,
        desktop_names: Vec::new(),
        hidden: false,
        no_display: false,
    };
    let mut name_localized: Option<String> = None;
    let mut comment_localized: Option<String> = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_desktop_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "Name" => parsed.name = Some(unescape_desktop_string(value)),
            "Comment" => parsed.comment = Some(unescape_desktop_string(value)),
            "Exec" => parsed.exec = Some(value.to_owned()),
            "TryExec" => parsed.try_exec = Some(value.to_owned()),
            "DesktopNames" => {
                parsed.desktop_names = value
                    .split(';')
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .collect();
            }
            "Hidden" => parsed.hidden = value.eq_ignore_ascii_case("true"),
            "NoDisplay" => parsed.no_display = value.eq_ignore_ascii_case("true"),
            _ => {
                if let Some(localized_key) = key
                    .strip_prefix("Name[")
                    .and_then(|rest| rest.strip_suffix(']'))
                    && localized_key.eq_ignore_ascii_case(locale_key)
                {
                    name_localized = Some(unescape_desktop_string(value));
                }
                if let Some(localized_key) = key
                    .strip_prefix("Comment[")
                    .and_then(|rest| rest.strip_suffix(']'))
                    && localized_key.eq_ignore_ascii_case(locale_key)
                {
                    comment_localized = Some(unescape_desktop_string(value));
                }
            }
        }
    }
    if name_localized.is_some() {
        parsed.name = name_localized;
    }
    if comment_localized.is_some() {
        parsed.comment = comment_localized;
    }
    parsed
}

fn unescape_desktop_string(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            result.push(ch);
            continue;
        }
        match chars.next() {
            Some('s') => result.push(' '),
            Some('n') => result.push('\n'),
            Some('t') => result.push('\t'),
            Some('r') => result.push('\r'),
            Some('\\') => result.push('\\'),
            Some(other) => {
                result.push('\\');
                result.push(other);
            }
            None => result.push('\\'),
        }
    }
    result
}

/// Splits a desktop-entry `Exec` command respecting quoting/escaping and
/// removes field codes (`%f`, `%F`, `%u`, `%U`, `%d`, `%D`, `%n`, `%N`, `%v`,
/// `%m`, `%i`, `%c`, `%k`; `%%` expands to `%`).
pub fn parse_exec(exec: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut token_started = false;
    let mut in_quote = false;
    let mut chars = exec.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quote {
            match ch {
                '"' => in_quote = false,
                '\\' => {
                    if let Some(next) = chars.next() {
                        if matches!(next, '"' | '`' | '$' | '\\') {
                            current.push(next);
                        } else {
                            current.push('\\');
                            current.push(next);
                        }
                    }
                }
                _ => current.push(ch),
            }
        } else {
            match ch {
                c if c.is_whitespace() => {
                    if token_started {
                        push_exec_token(&mut tokens, &mut current);
                        token_started = false;
                    }
                }
                '"' => {
                    in_quote = true;
                    token_started = true;
                }
                '\\' => {
                    token_started = true;
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                _ => {
                    token_started = true;
                    current.push(ch);
                }
            }
        }
    }
    if token_started {
        push_exec_token(&mut tokens, &mut current);
    }
    tokens
}

fn push_exec_token(tokens: &mut Vec<String>, raw: &mut String) {
    let mut expanded = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            expanded.push(ch);
            continue;
        }
        match chars.next() {
            Some('%') => expanded.push('%'),
            Some(code) if is_desktop_field_code(code) => {}
            Some(other) => {
                expanded.push('%');
                expanded.push(other);
            }
            None => expanded.push('%'),
        }
    }
    raw.clear();
    if !expanded.is_empty() {
        tokens.push(expanded);
    }
}

fn is_desktop_field_code(code: char) -> bool {
    matches!(
        code,
        'f' | 'F' | 'u' | 'U' | 'd' | 'D' | 'n' | 'N' | 'v' | 'm' | 'i' | 'c' | 'k'
    )
}

fn resolve_try_exec(command: &str, path_var: &str) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.contains('/') {
        return is_executable_file(Path::new(trimmed));
    }
    path_var.split(':').any(|dir| {
        if dir.is_empty() {
            return false;
        }
        is_executable_file(&Path::new(dir).join(trimmed))
    })
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, relative: &str, content: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn env_from<'a>(pairs: &'a [(&'a str, String)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |key| {
            pairs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| OsString::from(value))
        }
    }

    /// REQ: FR-DM-003, FR-DM-004, FR-DM-018 — discovery follows XDG data
    /// precedence, first directory shadows later IDs, invalid/hidden entries
    /// are skipped, localized names are selected, and ordering is
    /// deterministic.
    #[test]
    fn discovers_localizes_filters_and_sorts_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            "home/wayland-sessions/zeta.desktop",
            "[Desktop Entry]\nName=Zeta\nName[ja]=ゼータ\nComment=Zeta session\nComment[ja]=ゼータのセッション\nExec=zeta-compositor %F\nDesktopNames=Zeta;Other\n",
        );
        write(
            root,
            "sys/wayland-sessions/foxycat.desktop",
            "[Desktop Entry]\nName=FoxyCat\nName[ja]=FoxyCat 日本語\nComment=Default desktop\nExec=foxycat-wm\nDesktopNames=FoxyCat;\n",
        );
        write(
            root,
            "sys/wayland-sessions/beta.desktop",
            "[Desktop Entry]\nName=Beta\nExec=beta --flag\n",
        );
        // Shadowed: earlier home directory already defines zeta.desktop.
        write(
            root,
            "sys/wayland-sessions/zeta.desktop",
            "[Desktop Entry]\nName=Shadowed\nExec=shadow\n",
        );
        write(
            root,
            "sys/wayland-sessions/hidden.desktop",
            "[Desktop Entry]\nName=Hidden\nExec=hidden\nHidden=true\n",
        );
        write(
            root,
            "sys/wayland-sessions/nodisplay.desktop",
            "[Desktop Entry]\nName=NoDisplay\nExec=nodisplay\nNoDisplay=true\n",
        );
        write(
            root,
            "sys/wayland-sessions/notryexec.desktop",
            "[Desktop Entry]\nName=No TryExec\nExec=foo\nTryExec=/definitely/missing-binary\n",
        );
        write(
            root,
            "sys/wayland-sessions/other-group.desktop",
            "[Other Group]\nName=Ignored\nExec=ignored\n",
        );
        write(
            root,
            "sys/wayland-sessions/emptyname.desktop",
            "[Desktop Entry]\nName=\nExec=empty\n",
        );
        write(
            root,
            "sys/wayland-sessions/emptyexec.desktop",
            "[Desktop Entry]\nName=Empty Exec\nExec=%F %U\n",
        );
        write(root, "sys/wayland-sessions/readme.txt", "ignored");

        let pairs = [
            ("HOME", root.join("missing-home").display().to_string()),
            ("XDG_DATA_HOME", root.join("home").display().to_string()),
            ("XDG_DATA_DIRS", root.join("sys").display().to_string()),
            ("PATH", "/usr/bin".to_owned()),
        ];
        let sessions = discover_sessions(env_from(&pairs), Locale::En);
        let ids: Vec<&str> = sessions.iter().map(|session| session.id.as_str()).collect();
        assert_eq!(ids, vec!["beta", "foxycat", "zeta"]);
        let zeta = &sessions[2];
        assert_eq!(zeta.name, "Zeta");
        assert_eq!(zeta.exec, vec!["zeta-compositor"]);
        assert_eq!(zeta.start_command(), vec!["zeta-compositor"]);
        assert_eq!(zeta.desktop_names, vec!["Zeta", "Other"]);
        assert_eq!(
            zeta.start_environment(),
            vec![
                "XDG_SESSION_TYPE=wayland",
                "XDG_SESSION_DESKTOP=zeta",
                "DESKTOP_SESSION=zeta",
                "XDG_CURRENT_DESKTOP=Zeta:Other",
            ]
        );
        let foxycat = &sessions[1];
        assert_eq!(foxycat.name, "FoxyCat");
        assert_eq!(foxycat.exec, vec!["foxycat-wm"]);
        assert_eq!(foxycat.desktop_names, vec!["FoxyCat"]);

        let ja_pairs = [
            ("XDG_DATA_HOME", root.join("home").display().to_string()),
            ("XDG_DATA_DIRS", root.join("sys").display().to_string()),
            ("PATH", "/usr/bin".to_owned()),
        ];
        let ja_sessions = discover_sessions(env_from(&ja_pairs), Locale::Ja);
        let ja_zeta = ja_sessions
            .iter()
            .find(|session| session.id == "zeta")
            .unwrap();
        assert_eq!(ja_zeta.name, "ゼータ");
        assert_eq!(ja_zeta.comment.as_deref(), Some("ゼータのセッション"));
    }

    /// REQ: FR-DM-003 — relative TryExec resolves through PATH and absolute
    /// TryExec is checked directly.
    #[test]
    fn try_exec_resolution() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "bin/session-run", "#!/bin/sh\n");
        let exe = root.join("bin/session-run");
        let mut perms = fs::metadata(&exe).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&exe, perms).unwrap();
        write(
            root,
            "data/wayland-sessions/relative.desktop",
            "[Desktop Entry]\nName=Relative\nExec=relative\nTryExec=session-run\n",
        );
        write(
            root,
            "data/wayland-sessions/absolute.desktop",
            &format!(
                "[Desktop Entry]\nName=Absolute\nExec=absolute\nTryExec={}\n",
                exe.display()
            ),
        );
        write(
            root,
            "data/wayland-sessions/notexec.desktop",
            "[Desktop Entry]\nName=Not Exec\nExec=no\nTryExec=readme\n",
        );
        write(root, "bin/readme", "not executable");
        let pairs = [
            (
                "XDG_DATA_HOME",
                root.join("empty-home").display().to_string(),
            ),
            ("XDG_DATA_DIRS", root.join("data").display().to_string()),
            ("PATH", root.join("bin").display().to_string()),
        ];
        let sessions = discover_sessions(env_from(&pairs), Locale::En);
        let ids: Vec<&str> = sessions.iter().map(|session| session.id.as_str()).collect();
        assert_eq!(ids, vec!["absolute", "relative"]);
    }

    /// REQ: FR-DM-005 — default selection follows configured, last, foxycat,
    /// first precedence.
    #[test]
    fn default_session_precedence() {
        let sessions = vec![
            WaylandSession {
                id: "alpha".to_owned(),
                name: "Alpha".to_owned(),
                comment: None,
                exec: vec!["alpha".to_owned()],
                desktop_names: vec![],
            },
            WaylandSession {
                id: "foxycat".to_owned(),
                name: "FoxyCat".to_owned(),
                comment: None,
                exec: vec!["foxycat-wm".to_owned()],
                desktop_names: vec!["FoxyCat".to_owned()],
            },
        ];
        assert_eq!(
            choose_default_session(&sessions, Some("alpha"), Some("foxycat")).as_deref(),
            Some("alpha")
        );
        assert_eq!(
            choose_default_session(&sessions, Some("missing"), Some("foxycat")).as_deref(),
            Some("foxycat")
        );
        assert_eq!(
            choose_default_session(&sessions, None, Some("missing")).as_deref(),
            Some("foxycat")
        );
        assert_eq!(
            choose_default_session(&sessions[..1], None, None).as_deref(),
            Some("alpha")
        );
        assert_eq!(choose_default_session(&[], None, None), None);
    }

    /// REQ: FR-DM-003, FR-DM-012 — Desktop Entry Exec parsing handles quoting,
    /// escaping and field-code removal.
    #[test]
    fn exec_parsing_handles_quotes_and_field_codes() {
        assert_eq!(
            parse_exec("foxycat-wm %F --title \"Hello World\" %U"),
            vec!["foxycat-wm", "--title", "Hello World"]
        );
        assert_eq!(
            parse_exec("cmd --path=\\\"quoted\\\" 100%% %i %c %k"),
            vec!["cmd", "--path=\"quoted\"", "100%"]
        );
        assert_eq!(parse_exec("\"a b\" c\\ d"), vec!["a b", "c d"]);
        assert_eq!(parse_exec(" %f %U "), Vec::<String>::new());
        assert_eq!(parse_exec("cmd --literal=%z"), vec!["cmd", "--literal=%z"]);
        assert_eq!(
            parse_exec("cmd \"quoted %U arg\""),
            vec!["cmd", "quoted  arg"]
        );
        let session = WaylandSession {
            id: "test".to_owned(),
            name: "Test".to_owned(),
            comment: None,
            exec: parse_exec("session --title \"Hello World\" \"a b\" \"it's\""),
            desktop_names: vec![],
        };
        assert_eq!(
            session.start_command(),
            vec!["session", "--title", "'Hello World'", "'a b'", "'it'\\''s'",]
        );
    }

    /// REQ: FR-DM-003, FR-DM-004 — no sessions yields an empty list without
    /// crashing, and XDG_DATA_DIRS defaults are used when unset.
    #[test]
    fn empty_and_default_directories_do_not_crash() {
        let dir = tempfile::tempdir().unwrap();
        let pairs = [
            ("HOME", dir.path().join("home").display().to_string()),
            (
                "XDG_DATA_DIRS",
                dir.path().join("empty").join("a").display().to_string(),
            ),
        ];
        let sessions = discover_sessions(env_from(&pairs), Locale::En);
        assert!(sessions.is_empty());
    }

    /// REQ: FR-DM-018 — localized entry helper picks locale-specific strings
    /// with base fallback.
    #[test]
    fn localized_entry_values_fall_back_to_base() {
        let text = "[Desktop Entry]\nName=FoxyCat\nName[ja]=フォキシーキャット\nComment=Base\n";
        let (name, comment) = localized_entry_values(text, Locale::Ja);
        assert_eq!(name.as_deref(), Some("フォキシーキャット"));
        assert_eq!(comment.as_deref(), Some("Base"));
    }
}
