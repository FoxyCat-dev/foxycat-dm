//! greetd IPC worker integration tests against a mock Unix socket server
//! (`SPEC-DM-001` FR-DM-001, FR-DM-009..014).

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::{Duration, Instant};

use foxycat_dm::greetd::{
    AuthMessageType, ErrorType, Request, Response, WorkerCommand, WorkerEvent, spawn_worker,
};
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use serde_json::{Value, json};

fn read_frame(stream: &mut UnixStream) -> Value {
    let mut length = [0u8; 4];
    stream.read_exact(&mut length).expect("read length");
    let length = u32::from_ne_bytes(length) as usize;
    let mut payload = vec![0u8; length];
    stream.read_exact(&mut payload).expect("read payload");
    serde_json::from_slice(&payload).expect("valid request JSON")
}

fn write_frame(stream: &mut UnixStream, value: &Value) {
    let payload = serde_json::to_vec(value).unwrap();
    stream
        .write_all(&(payload.len() as u32).to_ne_bytes())
        .unwrap();
    stream.write_all(&payload).unwrap();
    stream.flush().unwrap();
}

fn next_event(receiver: &mut UnboundedReceiver<WorkerEvent>) -> WorkerEvent {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match receiver.try_recv() {
            Ok(event) => return event,
            Err(futures::channel::mpsc::TryRecvError::Empty) => {
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for worker event"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(futures::channel::mpsc::TryRecvError::Closed) => {
                panic!("greetd worker event channel closed unexpectedly")
            }
        }
    }
}

fn send_command(sender: &UnboundedSender<WorkerCommand>, command: WorkerCommand) {
    sender.unbounded_send(command).expect("send worker command");
}

/// REQ: FR-DM-001, FR-DM-009, FR-DM-012, FR-DM-014 — the worker reports a
/// missing socket, reconnects on Retry, exchanges create_session/auth-message/
/// post-response/start_session frames, and reports connection loss.
#[test]
fn worker_connects_retries_exchanges_and_reports_disconnect() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("greetd.sock");
    let (command_tx, command_rx) = unbounded();
    let (event_tx, mut event_rx) = unbounded();
    spawn_worker(Some(socket.clone().into_os_string()), command_rx, event_tx).unwrap();

    match next_event(&mut event_rx) {
        WorkerEvent::ConnectionFailed(message) => {
            assert!(message.contains("could not connect to greetd"), "{message}");
        }
        other => panic!("expected connection failure, got {other:?}"),
    }

    let listener = UnixListener::bind(&socket).unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept worker");
        let create = read_frame(&mut stream);
        assert_eq!(create["type"], "create_session");
        assert_eq!(create["username"], "alice");
        write_frame(
            &mut stream,
            &json!({
                "type": "auth_message",
                "auth_message_type": "secret",
                "auth_message": "Password:"
            }),
        );

        let post = read_frame(&mut stream);
        assert_eq!(post["type"], "post_auth_message_response");
        assert_eq!(post["response"], "s3cret");
        write_frame(&mut stream, &json!({"type": "success"}));

        let start = read_frame(&mut stream);
        assert_eq!(start["type"], "start_session");
        assert_eq!(start["cmd"], json!(["foxycat-wm"]));
        assert_eq!(
            start["env"],
            json!([
                "XDG_SESSION_TYPE=wayland",
                "XDG_SESSION_DESKTOP=foxycat",
                "DESKTOP_SESSION=foxycat",
                "XDG_CURRENT_DESKTOP=FoxyCat"
            ])
        );
        write_frame(&mut stream, &json!({"type": "success"}));
    });

    send_command(&command_tx, WorkerCommand::Retry);
    assert_eq!(next_event(&mut event_rx), WorkerEvent::Connected);

    send_command(
        &command_tx,
        WorkerCommand::Request(Request::CreateSession {
            username: "alice".to_owned(),
        }),
    );
    assert_eq!(
        next_event(&mut event_rx),
        WorkerEvent::Response(Response::AuthMessage {
            auth_message_type: AuthMessageType::Secret,
            auth_message: Some("Password:".to_owned()),
        })
    );

    send_command(
        &command_tx,
        WorkerCommand::Request(Request::PostAuthMessageResponse {
            response: Some("s3cret".to_owned()),
        }),
    );
    assert_eq!(
        next_event(&mut event_rx),
        WorkerEvent::Response(Response::Success)
    );

    send_command(
        &command_tx,
        WorkerCommand::Request(Request::StartSession {
            cmd: vec!["foxycat-wm".to_owned()],
            env: vec![
                "XDG_SESSION_TYPE=wayland".to_owned(),
                "XDG_SESSION_DESKTOP=foxycat".to_owned(),
                "DESKTOP_SESSION=foxycat".to_owned(),
                "XDG_CURRENT_DESKTOP=FoxyCat".to_owned(),
            ],
        }),
    );
    assert_eq!(
        next_event(&mut event_rx),
        WorkerEvent::Response(Response::Success)
    );
    server.join().unwrap();

    // The mock server closed the connection; the next request must report
    // Disconnected rather than panicking or hanging.
    send_command(&command_tx, WorkerCommand::Request(Request::CancelSession));
    match next_event(&mut event_rx) {
        WorkerEvent::Disconnected(_) => {}
        other => panic!("expected disconnect event, got {other:?}"),
    }
}

/// REQ: FR-DM-010, FR-DM-014 — auth_error and generic error payloads decode
/// and malformed greetd JSON becomes a disconnect instead of a crash, with a
/// fresh Retry able to reconnect.
#[test]
fn worker_surfaces_malformed_responses_and_recovers_on_retry() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("greetd.sock");
    let listener = UnixListener::bind(&socket).unwrap();

    let (command_tx, command_rx) = unbounded();
    let (event_tx, mut event_rx) = unbounded();
    spawn_worker(Some(socket.clone().into_os_string()), command_rx, event_tx).unwrap();
    assert_eq!(next_event(&mut event_rx), WorkerEvent::Connected);

    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept worker");
        let create = read_frame(&mut stream);
        assert_eq!(create["type"], "create_session");
        let invalid = b"not json";
        stream
            .write_all(&(invalid.len() as u32).to_ne_bytes())
            .unwrap();
        stream.write_all(invalid).unwrap();
        stream.flush().unwrap();
    });

    send_command(
        &command_tx,
        WorkerCommand::Request(Request::CreateSession {
            username: "alice".to_owned(),
        }),
    );
    match next_event(&mut event_rx) {
        WorkerEvent::Disconnected(message) => {
            assert!(
                message.contains("failed to decode greetd response"),
                "{message}"
            );
        }
        other => panic!("expected invalid message disconnect, got {other:?}"),
    }
    server.join().unwrap();

    // A new server on the same path accepts the retry.
    std::fs::remove_file(&socket).unwrap();
    let listener = UnixListener::bind(&socket).unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept retried worker");
        let cancel = read_frame(&mut stream);
        assert_eq!(cancel["type"], "cancel_session");
        write_frame(
            &mut stream,
            &json!({
                "type": "error",
                "error_type": "auth_error",
                "description": "Wrong password"
            }),
        );
    });
    send_command(&command_tx, WorkerCommand::Retry);
    assert_eq!(next_event(&mut event_rx), WorkerEvent::Connected);
    send_command(&command_tx, WorkerCommand::Request(Request::CancelSession));
    assert_eq!(
        next_event(&mut event_rx),
        WorkerEvent::Response(Response::Error {
            error_type: ErrorType::AuthError,
            description: "Wrong password".to_owned(),
        })
    );
    server.join().unwrap();

    // Missing GREETD_SOCK produces a typed error before any connection attempt.
    let (_tx, rx) = unbounded();
    let (events_tx, mut events_rx) = unbounded();
    spawn_worker(Some(std::ffi::OsString::new()), rx, events_tx).unwrap();
    match next_event(&mut events_rx) {
        WorkerEvent::ConnectionFailed(message) => {
            assert!(message.contains("GREETD_SOCK is not set"), "{message}");
        }
        other => panic!("expected socket-unset failure, got {other:?}"),
    }
}
