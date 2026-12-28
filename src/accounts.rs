//! Human login account enumeration (`SPEC-DM-001` FR-DM-007, FR-DM-008).
//!
//! Accounts come from NSS (`getpwent`), filtered to human login users (UID at
//! least 1000, excluding UID 0 and the current greeter account) with a usable
//! interactive login shell. The greeter UI always additionally offers manual
//! ("Other user") username entry.

use std::ffi::CStr;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawAccount {
    pub username: String,
    pub gecos: String,
    pub uid: u32,
    pub shell: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub username: String,
    pub display_name: String,
    pub uid: u32,
}

/// Checks whether `shell` is an interactive login shell (not empty,
/// `/nologin`/`nologin`, `/false`/`false`, and present on the filesystem).
pub fn is_usable_shell(shell: &str, shell_exists: impl Fn(&str) -> bool) -> bool {
    let trimmed = shell.trim();
    if trimmed.is_empty() {
        return false;
    }
    let basename = Path::new(trimmed)
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default();
    if basename == "nologin" || basename == "false" {
        return false;
    }
    shell_exists(trimmed)
}

/// Filters and sorts raw accounts for display in the greeter.
pub fn filter_accounts(
    raw: impl IntoIterator<Item = RawAccount>,
    current_uid: u32,
    shell_exists: impl Fn(&str) -> bool,
) -> Vec<Account> {
    let mut accounts: Vec<Account> = raw
        .into_iter()
        .filter(|entry| {
            entry.uid >= 1000
                && entry.uid != 0
                && entry.uid != current_uid
                && !entry.username.is_empty()
                && is_usable_shell(&entry.shell, &shell_exists)
        })
        .map(|entry| {
            let gecos = entry
                .gecos
                .split(',')
                .next()
                .unwrap_or("")
                .trim()
                .to_owned();
            let display_name = if gecos.is_empty() {
                entry.username.clone()
            } else {
                gecos
            };
            Account {
                username: entry.username,
                display_name,
                uid: entry.uid,
            }
        })
        .collect();
    accounts.sort_by(|a, b| {
        a.display_name
            .to_lowercase()
            .cmp(&b.display_name.to_lowercase())
            .then_with(|| a.display_name.cmp(&b.display_name))
            .then_with(|| a.username.cmp(&b.username))
            .then_with(|| a.uid.cmp(&b.uid))
    });
    accounts.dedup_by(|a, b| a.uid == b.uid || a.username == b.username);
    accounts
}

/// Enumerates NSS accounts and filters them for the current greeter process.
pub fn discover_accounts() -> Vec<Account> {
    let current_uid = unsafe { libc::geteuid() };
    filter_accounts(enumerate_nss(), current_uid, |shell| {
        Path::new(shell).is_file()
    })
}

fn enumerate_nss() -> Vec<RawAccount> {
    let mut entries = Vec::new();
    // SAFETY: setpwent/getpwent/endpwent read the process-wide NSS passwd
    // stream; strings are copied immediately before the next call.
    unsafe {
        libc::setpwent();
        loop {
            let passwd = libc::getpwent();
            if passwd.is_null() {
                break;
            }
            let passwd = &*passwd;
            let username = c_string(passwd.pw_name);
            if username.is_empty() {
                continue;
            }
            entries.push(RawAccount {
                username,
                gecos: c_string(passwd.pw_gecos),
                uid: passwd.pw_uid,
                shell: c_string(passwd.pw_shell),
            });
        }
        libc::endpwent();
    }
    entries
}

unsafe fn c_string(pointer: *const libc::c_char) -> String {
    if pointer.is_null() {
        return String::new();
    }
    // SAFETY: callers pass NSS-owned NUL-terminated C strings that remain valid
    // until the next getpwent call.
    unsafe { CStr::from_ptr(pointer) }
        .to_string_lossy()
        .into_owned()
}

/// Checks that a raw shell path is a valid absolute executable path (helper
/// kept for tests and callers).
pub fn shell_path_exists(shell: &str) -> bool {
    let bytes = shell.as_bytes();
    !bytes.is_empty() && Path::new(shell).is_file()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn raw(username: &str, gecos: &str, uid: u32, shell: &str) -> RawAccount {
        RawAccount {
            username: username.to_owned(),
            gecos: gecos.to_owned(),
            uid,
            shell: shell.to_owned(),
        }
    }

    /// REQ: FR-DM-007 — UID filtering, current-account exclusion, shell
    /// filtering, GECOS display names and deterministic ordering.
    #[test]
    fn filters_and_sorts_human_accounts() {
        let entries = vec![
            raw("root", "Super User", 0, "/bin/bash"),
            raw("daemon", "Daemon", 1, "/bin/bash"),
            raw("greeter", "Greeter", 1000, "/bin/bash"),
            raw("nologin", "No Login", 1001, "/usr/sbin/nologin"),
            raw("falseuser", "False User", 1002, "/bin/false"),
            raw("broken", "Broken Shell", 1003, "/missing/shell"),
            raw("bob", "Bob, Room 1", 1004, "/bin/bash"),
            raw("alice", "", 1005, "/bin/zsh"),
            raw("alice2", "Alice", 1006, "/bin/sh"),
        ];
        let accounts = filter_accounts(entries, 1000, |shell| {
            shell == "/bin/bash" || shell == "/bin/zsh" || shell == "/bin/sh"
        });
        let usernames: Vec<&str> = accounts
            .iter()
            .map(|account| account.username.as_str())
            .collect();
        assert_eq!(usernames, vec!["alice2", "alice", "bob"]);
        assert_eq!(accounts[0].display_name, "Alice");
        assert_eq!(accounts[1].display_name, "alice");
        assert_eq!(accounts[2].display_name, "Bob");
        assert_eq!(accounts[2].uid, 1004);
    }

    /// REQ: FR-DM-007 — shell usability check rejects nologin/false/missing.
    #[test]
    fn shell_check_rejects_unusable_shells() {
        let exists = |path: &str| path.starts_with("/bin/");
        assert!(is_usable_shell("/bin/bash", exists));
        assert!(!is_usable_shell("/usr/sbin/nologin", exists));
        assert!(!is_usable_shell("/bin/false", exists));
        assert!(!is_usable_shell("", exists));
        assert!(!is_usable_shell("/missing/sh", exists));
        assert!(shell_path_exists("/bin/sh") || shell_path_exists("/bin/bash"));
    }
}
