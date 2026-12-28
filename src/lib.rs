//! FoxyCat display manager greeter (`SPEC-DM-001`).
//!
//! `foxycat-dm greeter` runs as an unprivileged greetd greeter: it discovers
//! Wayland sessions and human login accounts, speaks the greetd IPC protocol,
//! persists last-session/user state, offers confirmed logind power actions,
//! and renders the FoxyCat login UI through `foxycat-ui` layer-shell surfaces
//! on the greeter compositor (`foxycat-wm --greeter`).

pub mod accounts;
pub mod config;
pub mod greetd;
pub mod locale;
pub mod logind;
pub mod model;
pub mod sessions;
pub mod state;
pub mod ui;
pub mod wm_ipc;
