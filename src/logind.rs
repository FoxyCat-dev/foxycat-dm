//! logind power actions (`SPEC-DM-001` FR-DM-019).
//!
//! Calls `org.freedesktop.login1.Manager` `PowerOff`, `Reboot` and `Suspend`
//! with `interactive=false` over the system bus. Failures are returned as
//! strings so the greeter can show them and remain usable. Packaging supplies
//! a polkit rule authorizing only the `greeter` account for these actions.

use futures::channel::mpsc::UnboundedSender;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerAction {
    Shutdown,
    Restart,
    Suspend,
}

impl PowerAction {
    pub fn method_name(self) -> &'static str {
        match self {
            Self::Shutdown => "PowerOff",
            Self::Restart => "Reboot",
            Self::Suspend => "Suspend",
        }
    }

    pub fn action_id(self) -> &'static str {
        match self {
            Self::Shutdown => "org.freedesktop.login1.power-off",
            Self::Restart => "org.freedesktop.login1.reboot",
            Self::Suspend => "org.freedesktop.login1.suspend",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PowerResult {
    pub action: PowerAction,
    pub result: Result<(), String>,
}

/// Performs a power action against an existing D-Bus connection (used for the
/// system bus at runtime and a private mock bus in tests).
pub async fn perform_action_on(
    connection: &zbus::Connection,
    action: PowerAction,
) -> Result<(), String> {
    let reply = connection
        .call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1",
            Some("org.freedesktop.login1.Manager"),
            action.method_name(),
            &(false,),
        )
        .await
        .map_err(|error| error.to_string())?;
    reply
        .body()
        .deserialize::<()>()
        .map_err(|error| error.to_string())
}

/// Connects to the system bus and performs `action`.
pub async fn perform_action(action: PowerAction) -> Result<(), String> {
    let connection = zbus::Connection::system()
        .await
        .map_err(|error| format!("system bus unavailable: {error}"))?;
    perform_action_on(&connection, action).await
}

/// Spawns a worker thread for one power action and reports the result on
/// `results`.
pub fn spawn_action(action: PowerAction, results: UnboundedSender<PowerResult>) {
    let _ = std::thread::Builder::new()
        .name("foxycat-dm-power".to_owned())
        .spawn(move || {
            let result = zbus::block_on(perform_action(action));
            let _ = results.unbounded_send(PowerResult { action, result });
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// REQ: FR-DM-019 — each power action maps to its logind method and
    /// polkit action identifier.
    #[test]
    fn actions_map_to_logind_methods() {
        assert_eq!(PowerAction::Shutdown.method_name(), "PowerOff");
        assert_eq!(PowerAction::Restart.method_name(), "Reboot");
        assert_eq!(PowerAction::Suspend.method_name(), "Suspend");
        assert_eq!(
            PowerAction::Shutdown.action_id(),
            "org.freedesktop.login1.power-off"
        );
        assert_eq!(
            PowerAction::Restart.action_id(),
            "org.freedesktop.login1.reboot"
        );
        assert_eq!(
            PowerAction::Suspend.action_id(),
            "org.freedesktop.login1.suspend"
        );
    }
}
