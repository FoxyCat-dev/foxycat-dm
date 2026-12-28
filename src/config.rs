//! `dm.toml` schema, defaults and validation (`SPEC-DM-001` FR-DM-016,
//! `SPEC-CFG-001`).
//!
//! `foxycat-dm` configuration is system-only (`/etc/foxycat/dm.toml`); the
//! `foxycat-config` loader never reads a user layer for `Component::Dm`.
//! Errors fall back to built-in defaults with diagnostics; an unreadable or
//! invalid background image emits a warning and the UI falls back to the
//! default FoxyCat background.

use std::path::PathBuf;

use foxycat_config::{
    Component, ConfigSchema, Constraint, LoadOptions, Loaded, load, load_and_log,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DmConfig {
    /// Optional Wayland session desktop file ID (without `.desktop`).
    pub default_session: Option<String>,
    /// Optional absolute path to a background image.
    pub background: Option<PathBuf>,
}

impl ConfigSchema for DmConfig {
    const COMPONENT: Component = Component::Dm;

    fn validate(&self) -> Vec<Constraint> {
        let mut issues = Vec::new();
        if let Some(session) = &self.default_session
            && (session.trim().is_empty()
                || session.chars().any(char::is_control)
                || session.contains('/')
                || session.ends_with(".desktop"))
        {
            issues.push(Constraint::error(
                "default_session",
                "must be a desktop file ID without path separators or .desktop suffix",
            ));
        }
        if let Some(background) = &self.background {
            if !background.is_absolute() {
                issues.push(Constraint::error("background", "must be an absolute path"));
            } else if image::image_dimensions(background).is_err() {
                issues.push(Constraint::warning(
                    "background",
                    "background image is missing, unreadable or not a supported image; using the default background",
                ));
            }
        }
        issues
    }
}

/// Loads `dm.toml` from `/etc/foxycat` (system-only) and logs diagnostics.
pub fn load_dm_config() -> DmConfig {
    let options = LoadOptions::for_schema::<DmConfig>();
    load_and_log(&options).config
}

/// Loads configuration without logging, for tests and explicit callers.
pub fn load_dm_config_from(options: &LoadOptions) -> Loaded<DmConfig> {
    load::<DmConfig>(options)
}

#[cfg(test)]
mod tests {
    use super::*;
    use foxycat_config::Severity;
    use std::fs;
    use std::path::Path;

    fn options(root: &Path) -> LoadOptions {
        LoadOptions::new(Component::Dm)
            .with_system_dir(root.join("etc"))
            .with_xdg_config_home(root.join("config"))
    }

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    /// REQ: FR-DM-016 — missing config yields built-in defaults with no
    /// diagnostics.
    #[test]
    fn defaults_are_stable() {
        let dir = tempfile::tempdir().unwrap();
        let loaded = load_dm_config_from(&options(dir.path()));
        assert_eq!(loaded.config, DmConfig::default());
        assert_eq!(loaded.config.default_session, None);
        assert_eq!(loaded.config.background, None);
        assert!(!loaded.has_errors());
        assert!(loaded.diagnostics.is_empty());
    }

    /// REQ: FR-DM-016 — the system configuration loads valid keys, and a user
    /// layer is never read for the greeter.
    #[test]
    fn loads_system_config_and_ignores_user_layer() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("background.png");
        let mut png = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png, 1, 1);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[255, 138, 31, 255]).unwrap();
        }
        fs::write(&image, png).unwrap();

        write(
            &dir.path().join("etc/dm.toml"),
            &format!(
                "default_session = \"foxycat\"\nbackground = \"{}\"\n",
                image.display()
            ),
        );
        write(
            &dir.path().join("config/foxycat/dm.toml"),
            "default_session = \"ignored-user-layer\"\n",
        );

        let loaded = load_dm_config_from(&options(dir.path()));
        assert!(!loaded.has_errors());
        assert!(!loaded.used_defaults);
        assert_eq!(loaded.config.default_session.as_deref(), Some("foxycat"));
        assert_eq!(loaded.config.background.as_deref(), Some(image.as_path()));
        assert!(loaded.diagnostics.is_empty());
    }

    /// REQ: FR-DM-016 — relative background and malformed default_session are
    /// configuration errors that fall back to built-in defaults with a
    /// diagnostic.
    #[test]
    fn rejects_invalid_values_and_falls_back_to_defaults() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join("etc/dm.toml"),
            "default_session = \"foxycat\"\nbackground = \"relative/bg.png\"\n",
        );
        let loaded = load_dm_config_from(&options(dir.path()));
        assert!(loaded.used_defaults);
        assert_eq!(loaded.config, DmConfig::default());
        assert!(loaded.errors().any(|diagnostic| {
            diagnostic.severity == Severity::Error
                && diagnostic.key_path.as_deref() == Some("background")
        }));

        write(
            &dir.path().join("etc/dm.toml"),
            "default_session = \"nested/session\"\n",
        );
        let loaded = load_dm_config_from(&options(dir.path()));
        assert!(loaded.used_defaults);
        assert_eq!(loaded.config, DmConfig::default());
        assert!(loaded.errors().any(|diagnostic| {
            diagnostic.severity == Severity::Error
                && diagnostic.key_path.as_deref() == Some("default_session")
        }));
    }

    /// REQ: FR-DM-016 — missing/invalid background files emit a diagnostic
    /// warning while unknown keys remain warnings that keep valid values.
    #[test]
    fn missing_background_and_unknown_keys_warn() {
        let dir = tempfile::tempdir().unwrap();
        write(
            &dir.path().join("etc/dm.toml"),
            "default_session = \"foxycat\"\nbackground = \"/does/not/exist/bg.png\"\nmystery = 1\n",
        );
        let loaded = load_dm_config_from(&options(dir.path()));
        assert!(!loaded.has_errors());
        assert!(!loaded.used_defaults);
        assert_eq!(loaded.config.default_session.as_deref(), Some("foxycat"));
        assert_eq!(
            loaded.config.background.as_deref(),
            Some(Path::new("/does/not/exist/bg.png"))
        );
        let warnings: Vec<_> = loaded.warnings().collect();
        assert_eq!(warnings.len(), 2, "warnings: {warnings:#?}");
        assert!(
            warnings
                .iter()
                .any(|diagnostic| { diagnostic.key_path.as_deref() == Some("background") })
        );
        assert!(
            warnings
                .iter()
                .any(|diagnostic| { diagnostic.key_path.as_deref() == Some("mystery") })
        );
    }
}
