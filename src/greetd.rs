//! greetd IPC protocol and worker (`SPEC-DM-001` FR-DM-001, FR-DM-009..014).
//!
//! Every greetd message is a 4-byte native-endian length prefix followed by
//! UTF-8 JSON: `create_session`, `post_auth_message_response`, `start_session`
//! and `cancel_session` requests; `success`, `error` and `auth_message`
//! responses. The worker owns the socket on a dedicated thread so the iced UI
//! never blocks on authentication I/O.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use futures::StreamExt;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};
use futures::executor::block_on;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

pub const MAX_MESSAGE_SIZE: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    CreateSession { username: String },
    PostAuthMessageResponse { response: Option<String> },
    StartSession { cmd: Vec<String>, env: Vec<String> },
    CancelSession,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorType {
    AuthError,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMessageType {
    Visible,
    Secret,
    Info,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Success,
    Error {
        error_type: ErrorType,
        description: String,
    },
    AuthMessage {
        auth_message_type: AuthMessageType,
        #[serde(default)]
        auth_message: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GreetdError {
    SocketUnset,
    Connect(String),
    ConnectionClosed,
    Io(String),
    InvalidMessage(String),
    MessageTooLarge { length: usize },
    Encode(String),
    Decode(String),
}

impl std::fmt::Display for GreetdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SocketUnset => f.write_str("GREETD_SOCK is not set"),
            Self::Connect(message) => write!(f, "could not connect to greetd: {message}"),
            Self::ConnectionClosed => f.write_str("greetd closed the connection"),
            Self::Io(message) => write!(f, "greetd I/O error: {message}"),
            Self::InvalidMessage(message) => write!(f, "invalid greetd message: {message}"),
            Self::MessageTooLarge { length } => {
                write!(f, "greetd message length {length} exceeds limit")
            }
            Self::Encode(message) => write!(f, "failed to encode greetd request: {message}"),
            Self::Decode(message) => write!(f, "failed to decode greetd response: {message}"),
        }
    }
}

impl std::error::Error for GreetdError {}

pub struct GreetdConnection {
    stream: UnixStream,
}

impl GreetdConnection {
    /// Connects using `socket_override` when supplied, otherwise `GREETD_SOCK`.
    pub fn connect(socket_override: Option<OsString>) -> Result<Self, GreetdError> {
        let path = resolve_socket_path(socket_override)?;
        let stream = UnixStream::connect(&path)
            .map_err(|error| GreetdError::Connect(format!("{}: {error}", path.display())))?;
        Ok(Self { stream })
    }

    pub fn send_request(&mut self, request: &Request) -> Result<(), GreetdError> {
        write_json_frame(&mut self.stream, request)
    }

    pub fn read_response(&mut self) -> Result<Response, GreetdError> {
        read_json_frame(&mut self.stream)
    }

    /// Sends one request and reads the single matching greetd response.
    pub fn exchange(&mut self, request: &Request) -> Result<Response, GreetdError> {
        self.send_request(request)?;
        self.read_response()
    }
}

fn resolve_socket_path(socket_override: Option<OsString>) -> Result<PathBuf, GreetdError> {
    let value = match socket_override {
        Some(value) => value,
        None => std::env::var_os("GREETD_SOCK").unwrap_or_default(),
    };
    if value.is_empty() {
        return Err(GreetdError::SocketUnset);
    }
    let path = PathBuf::from(value);
    if path.as_os_str().is_empty() || path.to_string_lossy().chars().any(char::is_control) {
        return Err(GreetdError::InvalidMessage(
            "GREETD_SOCK is invalid".to_owned(),
        ));
    }
    Ok(path)
}

fn write_json_frame<W: Write, T: Serialize>(writer: &mut W, value: &T) -> Result<(), GreetdError> {
    let mut payload =
        serde_json::to_vec(value).map_err(|error| GreetdError::Encode(error.to_string()))?;
    if payload.len() > MAX_MESSAGE_SIZE {
        payload.zeroize();
        return Err(GreetdError::MessageTooLarge {
            length: payload.len(),
        });
    }
    let length = payload.len() as u32;
    let result = (|| -> io::Result<()> {
        writer.write_all(&length.to_ne_bytes())?;
        writer.write_all(&payload)?;
        writer.flush()
    })();
    payload.zeroize();
    result.map_err(|error| GreetdError::Io(error.to_string()))
}

fn read_json_frame<R: Read, T: DeserializeOwned>(reader: &mut R) -> Result<T, GreetdError> {
    let mut length_bytes = [0u8; 4];
    read_exact_or_closed(reader, &mut length_bytes)?;
    let length = u32::from_ne_bytes(length_bytes) as usize;
    if length > MAX_MESSAGE_SIZE {
        return Err(GreetdError::MessageTooLarge { length });
    }
    let mut payload = vec![0u8; length];
    read_exact_or_closed(reader, &mut payload)?;
    let decoded = serde_json::from_slice::<T>(&payload);
    payload.zeroize();
    decoded.map_err(|error| GreetdError::Decode(error.to_string()))
}

fn read_exact_or_closed<R: Read>(reader: &mut R, buffer: &mut [u8]) -> Result<(), GreetdError> {
    match reader.read_exact(buffer) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
            Err(GreetdError::ConnectionClosed)
        }
        Err(error) if error.kind() == io::ErrorKind::ConnectionReset => {
            Err(GreetdError::ConnectionClosed)
        }
        Err(error) => Err(GreetdError::Io(error.to_string())),
    }
}

/// Commands sent from the UI to the greetd worker.
pub enum WorkerCommand {
    Request(Request),
    Retry,
}

/// Events sent from the greetd worker back to the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerEvent {
    Connected,
    ConnectionFailed(String),
    Disconnected(String),
    Response(Response),
}

/// Spawns the long-lived greetd worker thread. Connection failures are
/// reported as events and retried when [`WorkerCommand::Retry`] arrives.
pub fn spawn_worker(
    socket_override: Option<OsString>,
    mut commands: UnboundedReceiver<WorkerCommand>,
    events: UnboundedSender<WorkerEvent>,
) -> Result<(), String> {
    std::thread::Builder::new()
        .name("foxycat-dm-greetd".to_owned())
        .spawn(move || {
            let mut connection: Option<GreetdConnection> = None;
            let mut should_connect = true;
            loop {
                if should_connect {
                    should_connect = false;
                    match GreetdConnection::connect(socket_override.clone()) {
                        Ok(connected) => {
                            connection = Some(connected);
                            if events.unbounded_send(WorkerEvent::Connected).is_err() {
                                break;
                            }
                        }
                        Err(error) => {
                            connection = None;
                            if events
                                .unbounded_send(WorkerEvent::ConnectionFailed(error.to_string()))
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                }

                let Some(command) = block_on(commands.next()) else {
                    break;
                };
                match command {
                    WorkerCommand::Retry => {
                        if connection.is_none() {
                            should_connect = true;
                        }
                    }
                    WorkerCommand::Request(mut request) => {
                        let Some(active) = connection.as_mut() else {
                            if events
                                .unbounded_send(WorkerEvent::ConnectionFailed(
                                    "not connected to greetd".to_owned(),
                                ))
                                .is_err()
                            {
                                break;
                            }
                            continue;
                        };
                        let result = active.exchange(&request);
                        if let Request::PostAuthMessageResponse {
                            response: Some(response),
                        } = &mut request
                        {
                            response.zeroize();
                        }
                        match result {
                            Ok(response) => {
                                if events
                                    .unbounded_send(WorkerEvent::Response(response))
                                    .is_err()
                                {
                                    break;
                                }
                            }
                            Err(error) => {
                                connection = None;
                                if events
                                    .unbounded_send(WorkerEvent::Disconnected(error.to_string()))
                                    .is_err()
                                {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        })
        .map(|_| ())
        .map_err(|error| format!("failed to spawn greetd worker: {error}"))
}

/// Returns the socket path greetd would use, for diagnostics/tests.
pub fn current_socket_path() -> Result<PathBuf, GreetdError> {
    resolve_socket_path(None)
}

/// Checks whether `path` looks like a greetd socket path (non-empty).
pub fn is_valid_socket_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// REQ: FR-DM-001 — protocol frames use native-endian 4-byte length
    /// prefixes and JSON payloads with greetd's field names.
    #[test]
    fn frames_round_trip_requests_and_responses() {
        let mut buffer = Vec::new();
        let request = Request::StartSession {
            cmd: vec!["foxycat-wm".to_owned()],
            env: vec!["XDG_SESSION_TYPE=wayland".to_owned()],
        };
        write_json_frame(&mut buffer, &request).unwrap();
        assert_eq!(
            u32::from_ne_bytes(buffer[..4].try_into().unwrap()) as usize,
            buffer.len() - 4
        );
        let json: serde_json::Value = serde_json::from_slice(&buffer[4..]).unwrap();
        assert_eq!(json["type"], "start_session");
        assert_eq!(json["cmd"][0], "foxycat-wm");

        let mut cursor = Cursor::new(buffer);
        let decoded: Request = read_json_frame(&mut cursor).unwrap();
        assert_eq!(decoded, request);

        let response = Response::AuthMessage {
            auth_message_type: AuthMessageType::Secret,
            auth_message: Some("Password:".to_owned()),
        };
        let mut buffer = Vec::new();
        write_json_frame(&mut buffer, &response).unwrap();
        let decoded: Response = read_json_frame(&mut Cursor::new(buffer)).unwrap();
        assert_eq!(decoded, response);

        let json: Response = serde_json::from_str(
            r#"{"type":"error","error_type":"auth_error","description":"Wrong password"}"#,
        )
        .unwrap();
        assert_eq!(
            json,
            Response::Error {
                error_type: ErrorType::AuthError,
                description: "Wrong password".to_owned()
            }
        );
    }

    /// REQ: FR-DM-001, FR-DM-014 — oversized frames and closed connections are
    /// rejected with typed errors instead of hanging or panicking.
    #[test]
    fn rejects_oversized_frames_and_closed_streams() {
        let oversized = ((MAX_MESSAGE_SIZE + 1) as u32).to_ne_bytes();
        let err = read_json_frame::<_, Response>(&mut Cursor::new(oversized.to_vec())).unwrap_err();
        assert_eq!(
            err,
            GreetdError::MessageTooLarge {
                length: MAX_MESSAGE_SIZE + 1
            }
        );
        let mut empty: &[u8] = &[];
        let err = read_json_frame::<_, Response>(&mut empty).unwrap_err();
        assert_eq!(err, GreetdError::ConnectionClosed);
    }

    /// REQ: FR-DM-014 — missing GREETD_SOCK produces a clear error.
    #[test]
    fn missing_socket_is_reported() {
        assert_eq!(
            resolve_socket_path(Some(OsString::new())).unwrap_err(),
            GreetdError::SocketUnset
        );
        assert!(is_valid_socket_path(Path::new("/run/greetd.sock")));
        assert!(!is_valid_socket_path(Path::new("")));
    }
}
