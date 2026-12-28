//! Primary-output discovery from the compositor IPC socket (`SPEC-DM-001`
//! FR-DM-020).
//!
//! FoxyCat's greeter compositor (`foxycat-wm --greeter`) exposes its IPC
//! server; `foxycat-dm` reads the initial snapshot and subsequent output events
//! to learn which output connector is primary. The UI falls back to the first
//! connected Wayland output when no snapshot is available.

use std::collections::BTreeMap;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use foxycat_ipc::{
    ClientMessage, OutputInfo, PROTOCOL_VERSION, ServerMessage, Snapshot, read_message,
    runtime_dir_from_env, socket_path, write_message,
};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};
use tracing::{debug, warn};

/// Returns the name of the output marked `primary`, if any.
pub fn primary_name_from_outputs(outputs: &BTreeMap<u64, OutputInfo>) -> Option<String> {
    outputs
        .values()
        .find(|output| output.primary)
        .map(|output| output.name.clone())
}

fn apply_snapshot(outputs: &mut BTreeMap<u64, OutputInfo>, snapshot: Snapshot) {
    outputs.clear();
    for output in snapshot.outputs {
        outputs.insert(output.id, output);
    }
}

/// Connects to one IPC socket, performs the client handshake, and sends the
/// primary output connector name whenever it changes.
pub fn watch_primary_socket(
    socket: PathBuf,
    sender: UnboundedSender<Option<String>>,
) -> Result<(), String> {
    let mut stream = UnixStream::connect(&socket)
        .map_err(|error| format!("could not connect to {}: {error}", socket.display()))?;
    write_message(
        &mut stream,
        &ClientMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            client: "foxycat-dm".to_owned(),
            client_version: env!("CARGO_PKG_VERSION").to_owned(),
        },
    )
    .map_err(|error| format!("failed to send IPC hello: {error}"))?;

    match read_message::<_, ServerMessage>(&mut stream)
        .map_err(|error| format!("failed to read IPC welcome: {error}"))?
    {
        Some(ServerMessage::Welcome { .. }) => {}
        Some(other) => return Err(format!("unexpected IPC handshake message: {other:?}")),
        None => return Err("compositor closed the IPC connection during handshake".to_owned()),
    }
    let mut outputs = BTreeMap::new();
    match read_message::<_, ServerMessage>(&mut stream)
        .map_err(|error| format!("failed to read IPC snapshot: {error}"))?
    {
        Some(ServerMessage::Snapshot(snapshot)) => apply_snapshot(&mut outputs, snapshot),
        Some(other) => return Err(format!("unexpected IPC snapshot message: {other:?}")),
        None => return Err("compositor closed the IPC connection before snapshot".to_owned()),
    }
    let mut last_primary = primary_name_from_outputs(&outputs);
    let _ = sender.unbounded_send(last_primary.clone());
    debug!(primary = ?last_primary, "received compositor output snapshot");

    loop {
        let message = match read_message::<_, ServerMessage>(&mut stream) {
            Ok(Some(message)) => message,
            Ok(None) => return Ok(()),
            Err(error) => return Err(format!("IPC connection lost: {error}")),
        };
        match message {
            ServerMessage::OutputUpdated { output } => {
                outputs.insert(output.id, output);
            }
            ServerMessage::OutputRemoved { id } => {
                outputs.remove(&id);
            }
            _ => continue,
        }
        let primary = primary_name_from_outputs(&outputs);
        if primary != last_primary {
            last_primary = primary.clone();
            if sender.unbounded_send(primary).is_err() {
                return Ok(());
            }
        }
    }
}

/// Spawns the background IPC watcher for the current session environment.
pub fn spawn_primary_watcher() -> UnboundedReceiver<Option<String>> {
    let (sender, receiver) = futures::channel::mpsc::unbounded();
    let socket = match runtime_dir_from_env() {
        Ok(runtime_dir) => socket_path(&runtime_dir),
        Err(error) => {
            warn!(%error, "cannot locate compositor IPC socket; using first output as primary");
            let _ = sender.unbounded_send(None);
            return receiver;
        }
    };
    let _ = std::thread::Builder::new()
        .name("foxycat-dm-wm-ipc".to_owned())
        .spawn(move || {
            if let Err(error) = watch_primary_socket(socket, sender.clone()) {
                warn!(%error, "compositor primary-output watcher stopped");
                let _ = sender.unbounded_send(None);
            }
        });
    receiver
}

#[cfg(test)]
mod tests {
    use super::*;

    fn output(id: u64, name: &str, primary: bool) -> OutputInfo {
        OutputInfo {
            id,
            name: name.to_owned(),
            primary,
            logical_width: 1920,
            logical_height: 1080,
            scale: 1.0,
        }
    }

    /// REQ: FR-DM-020 — the configured primary output is selected from a
    /// snapshot, with `None` when no output is marked primary.
    #[test]
    fn primary_name_selection() {
        let mut outputs = BTreeMap::new();
        outputs.insert(1, output(1, "DP-1", false));
        outputs.insert(2, output(2, "HDMI-A-1", true));
        assert_eq!(
            primary_name_from_outputs(&outputs).as_deref(),
            Some("HDMI-A-1")
        );
        outputs.get_mut(&2).unwrap().primary = false;
        assert_eq!(primary_name_from_outputs(&outputs), None);
    }
}
