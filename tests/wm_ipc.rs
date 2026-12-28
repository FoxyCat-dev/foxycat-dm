//! Primary-output IPC watcher tests against a private `foxycat-ipc` server
//! (`SPEC-DM-001` FR-DM-020).

use std::time::{Duration, Instant};

use foxycat_dm::wm_ipc::watch_primary_socket;
use foxycat_ipc::{IpcServer, OutputInfo};
use futures::channel::mpsc::{UnboundedReceiver, unbounded};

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

fn next_value(receiver: &mut UnboundedReceiver<Option<String>>) -> Option<String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match receiver.try_recv() {
            Ok(value) => return value,
            Err(futures::channel::mpsc::TryRecvError::Empty) => {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for primary output update"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(futures::channel::mpsc::TryRecvError::Closed) => {
                panic!("primary watcher channel closed unexpectedly")
            }
        }
    }
}

/// REQ: FR-DM-020 — the watcher sends the primary output from the initial
/// snapshot, follows output updates/removal, and reports no primary when none
/// is marked.
#[test]
fn watches_primary_output_changes() {
    let dir = tempfile::tempdir().unwrap();
    let runtime_dir = dir.path().join("run");
    std::fs::create_dir(&runtime_dir).unwrap();
    let server = IpcServer::bind(&runtime_dir).unwrap();
    let socket = server.socket_path().to_path_buf();
    let handle = server.handle();
    handle.upsert_output(output(1, "DP-1", true));
    handle.upsert_output(output(2, "HDMI-A-1", false));

    let (sender, mut receiver) = unbounded();
    let watcher = std::thread::spawn(move || {
        let _ = watch_primary_socket(socket, sender);
    });
    assert_eq!(next_value(&mut receiver).as_deref(), Some("DP-1"));

    handle.upsert_output(output(1, "DP-1", false));
    assert_eq!(next_value(&mut receiver), None);
    handle.upsert_output(output(2, "HDMI-A-1", true));
    assert_eq!(next_value(&mut receiver).as_deref(), Some("HDMI-A-1"));

    assert!(handle.remove_output(2));
    assert_eq!(next_value(&mut receiver), None);

    drop(server);
    let _ = watcher.join();
}
