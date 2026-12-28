//! Packaging contract tests (`SPEC-DM-001` FR-DM-019, NFR-DM-001).

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MANIFEST_DIR: &str = env!("CARGO_MANIFEST_DIR");

fn repo_path(relative: &str) -> PathBuf {
    Path::new(MANIFEST_DIR).join(relative)
}

fn parse_desktop_entry(text: &str) -> HashMap<String, String> {
    let mut in_desktop = false;
    let mut values = HashMap::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_desktop = line == "[Desktop Entry]";
            continue;
        }
        if in_desktop && let Some((key, value)) = line.split_once('=') {
            values.insert(key.trim().to_owned(), value.trim().to_owned());
        }
    }
    values
}

/// REQ: FR-DM-019, FR-DM-012 — the FoxyCat session desktop file declares the
/// localizable name/comment, `Exec=foxycat-wm` and `DesktopNames=FoxyCat`;
/// the polkit rule authorizes only the greeter account and only the three
/// greeter power actions.
#[test]
fn packaging_sources_match_contract() {
    let desktop = fs::read_to_string(repo_path("packaging/foxycat.desktop")).unwrap();
    let entry = parse_desktop_entry(&desktop);
    assert_eq!(entry.get("Type").map(String::as_str), Some("Application"));
    assert_eq!(entry.get("Name").map(String::as_str), Some("FoxyCat"));
    assert!(entry.get("Name[ja]").is_some_and(|name| !name.is_empty()));
    assert!(entry.get("Comment").is_some_and(|value| !value.is_empty()));
    assert!(
        entry
            .get("Comment[ja]")
            .is_some_and(|value| !value.is_empty())
    );
    assert_eq!(entry.get("Exec").map(String::as_str), Some("foxycat-wm"));
    assert_eq!(
        entry.get("DesktopNames").map(String::as_str),
        Some("FoxyCat")
    );

    let rule = fs::read_to_string(repo_path("packaging/50-foxycat-dm.rules")).unwrap();
    assert!(rule.contains("subject.user !== \"greeter\""));
    for action in [
        "org.freedesktop.login1.power-off",
        "org.freedesktop.login1.reboot",
        "org.freedesktop.login1.suspend",
    ] {
        assert!(rule.contains(action), "polkit rule missing {action}");
        let occurrences = rule.matches(action).count();
        assert_eq!(occurrences, 1, "unexpected duplicate action {action}");
    }
    for forbidden in [
        "power-off-multiple-sessions",
        "reboot-multiple-sessions",
        "suspend-multiple-sessions",
        "power-off-ignore-inhibit",
        "reboot-ignore-inhibit",
        "suspend-ignore-inhibit",
        "manage-user-sessions",
        "set-wallpaper",
    ] {
        assert!(
            !rule.contains(forbidden),
            "polkit rule must not grant {forbidden}"
        );
    }

    let greetd_example = fs::read_to_string(repo_path("packaging/greetd-config.toml")).unwrap();
    let example: toml::Value = toml::from_str(&greetd_example).unwrap();
    let default_session = example
        .get("default_session")
        .and_then(toml::Value::as_table)
        .expect("[default_session]");
    assert_eq!(
        default_session.get("command").and_then(toml::Value::as_str),
        Some("foxycat-wm --greeter")
    );
    assert_eq!(
        default_session.get("user").and_then(toml::Value::as_str),
        Some("greeter")
    );

    let makefile = fs::read_to_string(repo_path("Makefile")).unwrap();
    for required in [
        "packaging/foxycat.desktop",
        "packaging/50-foxycat-dm.rules",
        "packaging/greetd-config.toml",
        "$(WAYLAND_SESSION_DIR)/foxycat.desktop",
        "$(POLKIT_RULES_DIR)/50-foxycat-dm.rules",
        "$(BINDIR)/foxycat-dm",
    ] {
        assert!(
            makefile.contains(required),
            "Makefile is missing install wiring for {required}"
        );
    }
}

/// REQ: NFR-DM-001 — dependency manifest does not link Qt/GTK and pins every
/// `foxycat-common` shared crate to an exact git revision.
#[test]
fn dependency_audit_is_pinned_and_permissive() {
    let manifest = fs::read_to_string(repo_path("Cargo.toml")).unwrap();
    let mut pinned_foxycat_deps = 0;
    let mut in_dependencies = false;
    for raw in manifest.lines() {
        let line = raw.trim();
        if line.starts_with('[') {
            in_dependencies = line == "[dependencies]";
            continue;
        }
        if !in_dependencies || line.is_empty() || line.starts_with('#') {
            continue;
        }
        let dependency = line.split('=').next().unwrap_or("").trim();
        let lower = dependency.to_ascii_lowercase();
        assert!(
            !lower.contains("gtk") && !lower.contains("qt"),
            "forbidden GUI toolkit dependency: {dependency}"
        );
        if dependency.starts_with("foxycat-") {
            pinned_foxycat_deps += 1;
            assert!(
                line.contains("git = \"https://github.com/FoxyCat-dev/foxycat-common\"")
                    && line.contains("rev = \""),
                "shared crate must be pinned to a git revision: {line}"
            );
            assert!(
                !line.contains("branch =") && !line.contains("tag ="),
                "shared crate must not float on branch/tag: {line}"
            );
            let rev = line
                .split("rev = \"")
                .nth(1)
                .and_then(|rest| rest.split('"').next())
                .unwrap_or("");
            assert_eq!(rev.len(), 40, "expected full commit rev, got {rev:?}");
            assert!(rev.chars().all(|ch| ch.is_ascii_hexdigit()));
        }
        if lower.starts_with("image") {
            assert!(
                line.contains("default-features = false"),
                "image dependency should keep the default codec footprint deliberate"
            );
        }
    }
    assert_eq!(pinned_foxycat_deps, 4);
}

/// REQ: FR-DM-019 — `make install-files` installs the session entry, polkit
/// rule and greetd example into standard DESTDIR paths, and `make install`
/// installs `foxycat-dm` into `$BINDIR`.
#[test]
fn make_installs_packaging_files() {
    let has_make = Command::new("make")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok();
    if !has_make {
        eprintln!("skipping make install-files test: make is not installed");
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let dest = temp.path().join("dest");
    let output = Command::new("make")
        .arg("install-files")
        .arg(format!("DESTDIR={}", dest.display()))
        .arg("PREFIX=/usr")
        .current_dir(MANIFEST_DIR)
        .output()
        .expect("run make install-files");
    assert!(
        output.status.success(),
        "make install-files failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    for (installed, source) in [
        (
            "usr/share/wayland-sessions/foxycat.desktop",
            "packaging/foxycat.desktop",
        ),
        (
            "usr/share/polkit-1/rules.d/50-foxycat-dm.rules",
            "packaging/50-foxycat-dm.rules",
        ),
        (
            "usr/share/doc/foxycat-dm/greetd-config.toml",
            "packaging/greetd-config.toml",
        ),
    ] {
        let path = dest.join(installed);
        assert!(path.is_file(), "missing installed file {}", path.display());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            fs::read_to_string(repo_path(source)).unwrap()
        );
    }

    let dry_run = Command::new("make")
        .arg("-n")
        .arg("install-binary")
        .arg(format!("DESTDIR={}", dest.display()))
        .arg("PREFIX=/usr")
        .current_dir(MANIFEST_DIR)
        .output()
        .expect("run make -n install-binary");
    assert!(dry_run.status.success());
    let commands = String::from_utf8_lossy(&dry_run.stdout);
    assert!(
        commands.contains("target/release/foxycat-dm")
            && commands.contains(&format!("{}/usr/bin/foxycat-dm", dest.display())),
        "install-binary did not target BINDIR/foxycat-dm:\n{commands}"
    );
}
