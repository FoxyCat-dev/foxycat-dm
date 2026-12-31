# foxycat-dm

FoxyCat's display-manager greeter for greetd implementing `SPEC-DM-001`, built with iced/`foxycat-ui`, FoxyCat theme tokens, and permissive dependencies (no Qt/GTK).

## Current status

Current milestone: **v1 greeter (`FR-DM-001..020`)**.

Implemented:

- **Greetd IPC client (`FR-DM-001/009..014`):** connects to `$GREETD_SOCK`, speaks the 4-byte native-endian length-prefixed JSON protocol (`create_session`, `post_auth_message_response`, `start_session`, `cancel_session`; `success`, `error`, `auth_message`), and handles secret, visible, info, and error prompts generically. A dedicated worker thread keeps the UI responsive, reports connection failures/disconnects without crashing or crash-looping, and retries on demand. Auth responses and passwords are zeroized where possible and never logged.
- **Login state machine (`FR-DM-005/006/009..014`):** pure `LoginModel` handles Sign In, arbitrary prompt sequences, auth/generic errors (clear secret, keep account/session, send `cancel_session` to clear greetd's configuring-session slot, drain the cleanup reply while preserving the original error, and retry), cancellation, switching users/sessions while auth is pending (`cancel_session`), `start_session` payloads, `start_session` error recovery back to the login UI, and successful exit. Session defaults follow configured default → last-started session → `foxycat` → first session. No sessions blocks sign-in and never sends `start_session`.
- **Session discovery (`FR-DM-003..005/012/018`):** reads `wayland-sessions/*.desktop` from `$XDG_DATA_HOME` then `$XDG_DATA_DIRS`, first directory wins per desktop file ID, ignores non-`[Desktop Entry]` groups, `Hidden`/`NoDisplay`, unusable `TryExec`, and missing `Name`/`Exec`. Supports localized `Name[locale]`/`Comment[locale]` (English/Japanese), deterministic alphabetical ordering, Desktop Entry `Exec` quoting/escaping and field-code removal (shell-quoted `cmd` elements for greetd's `join` + `/bin/sh -c`), and builds `start_session` `cmd`/`env` (`XDG_SESSION_TYPE=wayland`, `XDG_SESSION_DESKTOP`, `DESKTOP_SESSION`, and `XDG_CURRENT_DESKTOP` from `DesktopNames`).
- **Accounts (`FR-DM-007/008`):** enumerates login accounts through NSS `getpwent`, filters UID ≥ 1000, excludes root and the current greeter account, rejects missing/nologin/false shells, shows GECOS display names sorted deterministically, and always offers "Other user" manual username entry.
- **Configuration, state and locale (`FR-DM-015/016/018`):** system-only `/etc/foxycat/dm.toml` via `foxycat-config` with `default_session` and `background`; missing/invalid background falls back to the default FoxyCat background with a diagnostic. State lives at `$XDG_STATE_HOME/foxycat-dm/state.toml` (fallback `~/.local/state/foxycat-dm/state.toml`) and stores `last_session`/`last_user` atomically with private permissions. Locale resolution follows `LC_ALL` > `LC_MESSAGES` > `LANG`, with complete English and Japanese catalogs and locale-formatted clock/date text.
- **Greeter UI (`FR-DM-002/017/018/020`):** iced + `foxycat-ui` layer-shell daemon with the configured/default background on every output and an interactive login surface (overlay layer, exclusive keyboard focus, theme tokens/icons) on exactly the primary output. The clock subscription only emits when displayed minute/date text changes so the daemon does not trigger idle full-surface redraws every second. Primary output comes from the compositor IPC snapshot (`foxycat-wm --greeter`), falling back to the first connected output; output hotplug and primary changes reconcile surfaces. The card offers session/user pickers, Other user entry, secret-masked/visible prompt inputs, info/error message acknowledgement, errors, Retry, power actions with confirmation, Escape cancel, Tab/Shift+Tab focus cycling, Enter submission in inputs, and localized strings.
- **Power actions (`FR-DM-019`):** Shut Down, Restart, and Suspend each require a confirmation dialog naming the action, cancel any pending auth flow, then call `org.freedesktop.login1.Manager` `PowerOff`/`Reboot`/`Suspend(false)` on the system bus. Failures show a clear banner and keep the greeter usable. Packaging installs a polkit rule granting only the `greeter` account and only those three actions.
- **Packaging (`FR-DM-012/019`):** installs the `foxycat.desktop` Wayland session entry (`Exec=foxycat-wm`, `DesktopNames=FoxyCat`), the polkit rule, a greetd configuration example, and `/usr/bin/foxycat-dm`. `foxycat-wm --greeter` launches `foxycat-dm greeter` and propagates its exit status (0 after `start_session` success).
- **Dependencies (`NFR-DM-001/002`):** `foxycat-config`, `foxycat-ipc`, `foxycat-theme`, and `foxycat-ui` are pinned to a `foxycat-common` git revision. Default builds use the tiny-skia CPU renderer (`--features gpu` enables the wgpu renderer as well).

Partially verified on a real seat (greetd + PAM under FoxyCat greeter): the greeter launches on VT1, authenticates through greetd/PAM, and started a selected Plasma Wayland session via `start_session`. An authentication failure on a physical seat exposed a retry bug (greetd keeps the configuring session until `cancel_session` clears it, so a second attempt failed with "a session is already being configured"); the greeter now sends `cancel_session` on auth/config errors and drains its cleanup reply (covered by model tests). The full FoxyCat DRM/udev desktop session and Reference Hardware B checks remain to be verified on the physical seat.

## Configuration and state

```toml
# /etc/foxycat/dm.toml (system-only; no user layer is read)
default_session = "foxycat"          # desktop file ID without .desktop
background = "/usr/share/foxycat/backgrounds/default.png"  # optional absolute path
```

```toml
# $XDG_STATE_HOME/foxycat-dm/state.toml (greeter user)
last_session = "foxycat"
last_user = "alice"
```

Invalid configuration falls back to defaults with diagnostics; an unreadable/invalid background image emits a warning and uses the generated default FoxyCat background.

## Build and test

Requires Rust (edition 2024), Wayland and xkbcommon development libraries, and D-Bus (`dbus-daemon` for tests), for example on Arch:

```sh
sudo pacman --needed -S pkgconf wayland libxkbcommon dbus
cargo build
cargo test
```

Run the greeter under the minimal compositor with a mock/real greetd:

```sh
GREETD_SOCK=/run/greetd.sock foxycat-wm --greeter --winit
```

The greeter connects to the compositor IPC socket for primary-output selection and exits `0` only after greetd accepts `start_session`.

## Packaging and greetd setup

`packaging/` contains:

- `foxycat.desktop` → `/usr/share/wayland-sessions/foxycat.desktop`
- `50-foxycat-dm.rules` → `/usr/share/polkit-1/rules.d/50-foxycat-dm.rules`
- `greetd-config.toml` → `/usr/share/doc/foxycat-dm/greetd-config.toml`

`Makefile` targets:

```sh
make test                         # fmt check, clippy, tests
make install-files DESTDIR=...    # session entry, polkit rule, greetd example
make install DESTDIR=...          # release binary to /usr/bin/foxycat-dm + metadata
make uninstall DESTDIR=...
```

`PREFIX`, `BINDIR`, `DATADIR`, `WAYLAND_SESSION_DIR`, `POLKIT_RULES_DIR`, and `DOCDIR` can be overridden. Point greetd at the greeter with `/etc/greetd/config.toml`:

```toml
[default_session]
command = "foxycat-wm --greeter"
user = "greeter"
```

## Verification

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Tests cover greetd protocol framing/oversize/closed-socket errors and worker exchange/retry/disconnect against a mock Unix socket, login model prompt/error/cancel/start_session/exit flows, default session precedence, session discovery/shadowing/localization/TryExec/Exec field-code parsing, account filtering/sorting, config defaults/system-only loading/validation and background fallback diagnostics, state path/atomic/corrupt recovery, locale precedence/catalog completeness/date-time formatting, primary-output IPC watching and fallback, window role/primary hotplug reconciliation, layer settings, fake/default background generation, logind actions against a private mock D-Bus bus (success and denial), packaging source/polkit/session-entry/pinned-dependency checks, and `make install-files` layout.

Manual nested/greetd verification is recorded below as milestones are verified:

- The login card, power/confirm cards, banners, action buttons, and text inputs are built from shared `foxycat-ui::components` builders (FR-COMMON-024/025) with flat borderless BreezeDark-style surfaces, subtle borderless secondary actions, and a secondary-blue focused ring on the active dialog action. Started nested `foxycat-wm --greeter --winit` in a private `XDG_RUNTIME_DIR` with a mock greetd socket and `foxycat-dm greeter` resolved from `PATH`: verified the real greeter child launches, connects to greetd and the compositor IPC snapshot (`primary=Some("winit")`), and renders the Japanese FoxyCat login UI on the nested output (gradient background, clock/date, session picker defaulting to `foxycat`, Other-user username entry, Sign In, and power actions). A nested screencopy probe confirmed the rendered pixels; shutdown cleanup left no orphaned processes. Interactive pointer/keyboard auth was not injected on the live host seat; auth, cancellation, error and `start_session` exit flows are covered by pure model tests and mock-greetd IPC tests.

## License

MIT — see [LICENSE](LICENSE).
