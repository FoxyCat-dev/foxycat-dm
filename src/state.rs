//! Persistent greeter state (`SPEC-DM-001` FR-DM-015).
//!
//! State lives in `$XDG_STATE_HOME/foxycat-dm/state.toml` (falling back to
//! `$HOME/.local/state/foxycat-dm/state.toml`) and records at least
//! `last_session` and `last_user`. Writes are atomic (temporary file + rename)
//! with private permissions; missing/corrupt state falls back to defaults.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

static STATE_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DmState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_user: Option<String>,
}

/// Resolves the state file path from XDG state/home environment variables.
pub fn resolve_state_path(env: impl Fn(&str) -> Option<OsString>) -> PathBuf {
    if let Some(state_home) = env("XDG_STATE_HOME") {
        let path = PathBuf::from(state_home);
        if path.is_absolute() && !path.as_os_str().is_empty() {
            return path.join("foxycat-dm").join("state.toml");
        }
    }
    if let Some(home) = env("HOME") {
        let home = PathBuf::from(home);
        if home.is_absolute() && !home.as_os_str().is_empty() {
            return home
                .join(".local")
                .join("state")
                .join("foxycat-dm")
                .join("state.toml");
        }
    }
    PathBuf::from(".local/state/foxycat-dm/state.toml")
}

/// Resolves the state file path from the current process environment.
pub fn current_state_path() -> PathBuf {
    resolve_state_path(|key| std::env::var_os(key))
}

/// Atomic greeter state store.
#[derive(Debug, Clone)]
pub struct StateStore {
    path: PathBuf,
}

impl StateStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn from_env() -> Self {
        Self::new(current_state_path())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Loads state, tolerating missing or corrupt files and returning defaults
    /// with a diagnostic that never includes file contents.
    pub fn load(&self) -> DmState {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return DmState::default(),
            Err(_) => {
                tracing::warn!("could not read greeter state; using defaults");
                return DmState::default();
            }
        };
        let text = match String::from_utf8(bytes) {
            Ok(text) => text,
            Err(_) => {
                tracing::warn!("greeter state is not valid UTF-8; using defaults");
                return DmState::default();
            }
        };
        match toml::from_str::<DmState>(&text) {
            Ok(mut state) => {
                sanitize_optional(&mut state.last_session);
                sanitize_optional(&mut state.last_user);
                state
            }
            Err(_) => {
                tracing::warn!("greeter state is corrupt; using defaults");
                DmState::default()
            }
        }
    }

    /// Atomically records the last authenticated/started session and user.
    pub fn save(&self, last_session: &str, last_user: &str) -> Result<(), String> {
        if last_session.trim().is_empty()
            || last_session.chars().any(char::is_control)
            || last_session.contains('/')
        {
            return Err("last_session is invalid".to_owned());
        }
        if last_user.trim().is_empty() || last_user.chars().any(char::is_control) {
            return Err("last_user is invalid".to_owned());
        }
        let state = DmState {
            last_session: Some(last_session.to_owned()),
            last_user: Some(last_user.to_owned()),
        };
        let serialized =
            toml::to_string(&state).map_err(|error| format!("failed to encode state: {error}"))?;
        self.write_atomic(serialized.as_bytes())
    }

    fn write_atomic(&self, bytes: &[u8]) -> Result<(), String> {
        let parent = self
            .path
            .parent()
            .ok_or_else(|| "state file path has no parent directory".to_owned())?;
        fs::create_dir_all(parent)
            .map_err(|error| format!("failed to create state directory: {error}"))?;
        let (temp_path, mut file) = self
            .create_temp_file(parent)
            .map_err(|error| format!("failed to create temporary state file: {error}"))?;
        let result = (|| -> io::Result<()> {
            file.write_all(bytes)?;
            file.sync_all()?;
            Ok(())
        })();
        drop(file);
        if let Err(error) = result {
            let _ = fs::remove_file(&temp_path);
            return Err(format!("failed to write state file: {error}"));
        }
        if let Err(error) = fs::rename(&temp_path, &self.path) {
            let _ = fs::remove_file(&temp_path);
            return Err(format!("failed to publish state file: {error}"));
        }
        if let Ok(directory) = File::open(parent) {
            let _ = directory.sync_all();
        }
        Ok(())
    }

    fn create_temp_file(&self, parent: &Path) -> io::Result<(PathBuf, File)> {
        for _ in 0..64 {
            let counter = STATE_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let name = format!(".state-{}-{counter}.tmp", std::process::id());
            let path = parent.join(name);
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(file) => return Ok((path, file)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate a temporary state file",
        ))
    }
}

fn sanitize_optional(value: &mut Option<String>) {
    if value.as_deref().is_some_and(|text| {
        text.trim().is_empty() || text.chars().any(char::is_control) || text.contains('/')
    }) {
        *value = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// REQ: FR-DM-015 — state path follows XDG_STATE_HOME then HOME.
    #[test]
    fn resolves_state_path_with_xdg_precedence() {
        let env = |key: &str| match key {
            "XDG_STATE_HOME" => Some(OsString::from("/state/base")),
            "HOME" => Some(OsString::from("/home/alice")),
            _ => None,
        };
        assert_eq!(
            resolve_state_path(env),
            PathBuf::from("/state/base/foxycat-dm/state.toml")
        );
        let home_only = |key: &str| match key {
            "HOME" => Some(OsString::from("/home/alice")),
            _ => None,
        };
        assert_eq!(
            resolve_state_path(home_only),
            PathBuf::from("/home/alice/.local/state/foxycat-dm/state.toml")
        );
        let relative = |key: &str| match key {
            "XDG_STATE_HOME" => Some(OsString::from("relative")),
            "HOME" => Some(OsString::from("/home/alice")),
            _ => None,
        };
        assert_eq!(
            resolve_state_path(relative),
            PathBuf::from("/home/alice/.local/state/foxycat-dm/state.toml")
        );
    }

    /// REQ: FR-DM-015 — missing, corrupt or malformed state falls back to
    /// defaults.
    #[test]
    fn missing_and_corrupt_state_fall_back_to_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::new(dir.path().join("state/foxycat-dm/state.toml"));
        assert_eq!(store.load(), DmState::default());

        fs::create_dir_all(store.path().parent().unwrap()).unwrap();
        fs::write(store.path(), "not = [valid toml").unwrap();
        assert_eq!(store.load(), DmState::default());

        fs::write(
            store.path(),
            "last_session = \"nested/id\"\nlast_user = 7\n",
        )
        .unwrap();
        assert_eq!(store.load(), DmState::default());
    }

    /// REQ: FR-DM-015 — successful saves atomically persist session/user and
    /// leave no temporary files.
    #[test]
    fn saves_state_atomically_and_reloads() {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore::new(dir.path().join("state/foxycat-dm/state.toml"));
        store.save("foxycat", "alice").unwrap();
        let state = store.load();
        assert_eq!(state.last_session.as_deref(), Some("foxycat"));
        assert_eq!(state.last_user.as_deref(), Some("alice"));
        let entries: Vec<_> = fs::read_dir(store.path().parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries, vec![OsString::from("state.toml")]);
        assert!(store.save("other", "bob").is_ok());
        assert_eq!(store.load().last_session.as_deref(), Some("other"));
        assert!(store.save("nested/id", "bob").is_err());
        assert!(store.save("foxycat", "").is_err());
    }
}
