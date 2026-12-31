//! Pure greeter login state machine (`SPEC-DM-001` FR-DM-005..014).
//!
//! [`LoginModel`] owns the greetd login flow independently of iced so every
//! prompt type, cancellation, error recovery and `start_session` transition is
//! unit-testable without a Wayland display or real socket.

use zeroize::Zeroize;

use crate::accounts::Account;
use crate::greetd::{AuthMessageType, Request, Response};
use crate::sessions::{WaylandSession, choose_default_session};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UserSelection {
    Account(String),
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptKind {
    Secret,
    Visible,
    Info,
    Error,
}

impl PromptKind {
    pub fn requires_input(self) -> bool {
        matches!(self, Self::Secret | Self::Visible)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    pub kind: PromptKind,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Connecting,
    Disconnected(String),
    Idle,
    AwaitingCreate,
    Prompt(Prompt),
    AwaitingPost,
    /// Reset after an auth/config error: `cancel_session` was sent to clear
    /// greetd's configuring-session slot, and its reply is being drained.
    Cancelling,
    Starting,
    Finished,
}

/// Side effects requested by the login model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginAction {
    Send(Request),
    SaveState {
        session_id: String,
        username: String,
    },
    ExitSuccess,
}

pub struct LoginModel {
    pub sessions: Vec<WaylandSession>,
    pub accounts: Vec<Account>,
    pub selected_session: Option<String>,
    pub user_selection: UserSelection,
    pub manual_username: String,
    pub input: String,
    pub phase: Phase,
    pub error: Option<String>,
}

impl LoginModel {
    pub fn new(
        sessions: Vec<WaylandSession>,
        accounts: Vec<Account>,
        configured_default_session: Option<&str>,
        last_session: Option<&str>,
        last_user: Option<&str>,
    ) -> Self {
        let selected_session =
            choose_default_session(&sessions, configured_default_session, last_session);
        let mut manual_username = String::new();
        let user_selection = match last_user.map(str::trim).filter(|user| !user.is_empty()) {
            Some(user) if accounts.iter().any(|account| account.username == user) => {
                UserSelection::Account(user.to_owned())
            }
            Some(user) => {
                manual_username = user.to_owned();
                UserSelection::Other
            }
            None => accounts
                .first()
                .map(|account| UserSelection::Account(account.username.clone()))
                .unwrap_or(UserSelection::Other),
        };
        Self {
            sessions,
            accounts,
            selected_session,
            user_selection,
            manual_username,
            input: String::new(),
            phase: Phase::Connecting,
            error: None,
        }
    }

    pub fn has_sessions(&self) -> bool {
        !self.sessions.is_empty()
    }

    pub fn current_session(&self) -> Option<&WaylandSession> {
        let selected = self.selected_session.as_deref()?;
        self.sessions.iter().find(|session| session.id == selected)
    }

    pub fn selected_username(&self) -> Option<String> {
        match &self.user_selection {
            UserSelection::Account(username) => Some(username.clone()),
            UserSelection::Other => {
                let trimmed = self.manual_username.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }
        }
    }

    pub fn is_pending_auth(&self) -> bool {
        matches!(
            self.phase,
            Phase::AwaitingCreate | Phase::Prompt(_) | Phase::AwaitingPost
        )
    }

    pub fn selection_editable(&self) -> bool {
        !matches!(
            self.phase,
            Phase::Cancelling | Phase::Starting | Phase::Finished
        )
    }

    pub fn clear_input(&mut self) {
        self.input.zeroize();
    }

    pub fn on_connected(&mut self) -> Vec<LoginAction> {
        if matches!(self.phase, Phase::Connecting | Phase::Disconnected(_)) {
            self.phase = Phase::Idle;
            self.error = None;
        }
        Vec::new()
    }

    pub fn on_connection_failed(&mut self, message: String) -> Vec<LoginAction> {
        self.phase = Phase::Disconnected(message);
        self.clear_input();
        self.error = None;
        Vec::new()
    }

    pub fn on_disconnected(&mut self, message: String) -> Vec<LoginAction> {
        self.phase = Phase::Disconnected(message);
        self.clear_input();
        self.error = None;
        Vec::new()
    }

    /// Submits the current step: Sign In (create_session), prompt response, or
    /// info/error acknowledgement.
    pub fn submit(&mut self) -> Vec<LoginAction> {
        match &self.phase {
            Phase::Idle => {
                if self.sessions.is_empty() {
                    return Vec::new();
                }
                if self.current_session().is_none() {
                    return Vec::new();
                }
                let Some(username) = self.selected_username() else {
                    return Vec::new();
                };
                self.error = None;
                self.clear_input();
                self.phase = Phase::AwaitingCreate;
                vec![LoginAction::Send(Request::CreateSession { username })]
            }
            Phase::Prompt(prompt) => match prompt.kind {
                PromptKind::Info | PromptKind::Error => self.continue_prompt(),
                PromptKind::Secret | PromptKind::Visible => {
                    let response = std::mem::take(&mut self.input);
                    self.phase = Phase::AwaitingPost;
                    vec![LoginAction::Send(Request::PostAuthMessageResponse {
                        response: Some(response),
                    })]
                }
            },
            Phase::Connecting
            | Phase::Disconnected(_)
            | Phase::AwaitingCreate
            | Phase::AwaitingPost
            | Phase::Cancelling
            | Phase::Starting
            | Phase::Finished => Vec::new(),
        }
    }

    pub fn continue_prompt(&mut self) -> Vec<LoginAction> {
        let Phase::Prompt(prompt) = &self.phase else {
            return Vec::new();
        };
        if prompt.kind.requires_input() {
            return self.submit();
        }
        self.clear_input();
        self.phase = Phase::AwaitingPost;
        vec![LoginAction::Send(Request::PostAuthMessageResponse {
            response: None,
        })]
    }

    /// Cancels a pending authentication flow and returns to the login screen.
    pub fn cancel(&mut self) -> Vec<LoginAction> {
        if matches!(self.phase, Phase::Cancelling) {
            self.clear_input();
            return Vec::new();
        }
        let actions = if self.is_pending_auth() {
            vec![LoginAction::Send(Request::CancelSession)]
        } else {
            Vec::new()
        };
        if self.is_pending_auth() || matches!(self.phase, Phase::Prompt(_)) {
            self.phase = Phase::Idle;
        }
        self.clear_input();
        self.error = None;
        actions
    }

    pub fn select_session(&mut self, id: String) -> Vec<LoginAction> {
        if !self.selection_editable() {
            return Vec::new();
        }
        if self.selected_session.as_deref() == Some(id.as_str()) {
            return Vec::new();
        }
        if !self.sessions.iter().any(|session| session.id == id) {
            return Vec::new();
        }
        let actions = self.cancel_for_selection_change();
        self.selected_session = Some(id);
        self.error = None;
        actions
    }

    pub fn select_user(&mut self, selection: UserSelection) -> Vec<LoginAction> {
        if !self.selection_editable() {
            return Vec::new();
        }
        if self.user_selection == selection {
            return Vec::new();
        }
        if let UserSelection::Account(username) = &selection
            && !self
                .accounts
                .iter()
                .any(|account| &account.username == username)
        {
            return Vec::new();
        }
        let actions = self.cancel_for_selection_change();
        self.user_selection = selection;
        self.error = None;
        actions
    }

    pub fn set_manual_username(&mut self, value: String) -> Vec<LoginAction> {
        if !self.selection_editable() {
            return Vec::new();
        }
        if self.manual_username == value || value.len() > 256 || value.chars().any(char::is_control)
        {
            return Vec::new();
        }
        let actions = if self.is_pending_auth() && self.user_selection == UserSelection::Other {
            self.cancel_for_selection_change()
        } else {
            Vec::new()
        };
        self.manual_username = value;
        self.error = None;
        actions
    }

    fn cancel_for_selection_change(&mut self) -> Vec<LoginAction> {
        if self.is_pending_auth() {
            self.phase = Phase::Idle;
            self.clear_input();
            vec![LoginAction::Send(Request::CancelSession)]
        } else {
            self.clear_input();
            Vec::new()
        }
    }

    /// Processes one greetd response.
    pub fn on_response(&mut self, response: Response) -> Vec<LoginAction> {
        match response {
            Response::AuthMessage {
                auth_message_type,
                auth_message,
            } => {
                if matches!(
                    self.phase,
                    Phase::AwaitingCreate | Phase::AwaitingPost | Phase::Prompt(_)
                ) {
                    let kind = match auth_message_type {
                        AuthMessageType::Secret => PromptKind::Secret,
                        AuthMessageType::Visible => PromptKind::Visible,
                        AuthMessageType::Info => PromptKind::Info,
                        AuthMessageType::Error => PromptKind::Error,
                    };
                    self.phase = Phase::Prompt(Prompt {
                        kind,
                        message: auth_message.unwrap_or_default(),
                    });
                    self.clear_input();
                }
                Vec::new()
            }
            Response::Error {
                error_type: _,
                description,
            } => {
                if matches!(self.phase, Phase::Finished) {
                    return Vec::new();
                }
                if matches!(self.phase, Phase::Cancelling) {
                    // Drain the reply to the cleanup cancel_session; keep the
                    // original authentication error for the user.
                    self.phase = Phase::Idle;
                    return Vec::new();
                }
                if matches!(self.phase, Phase::Starting) {
                    // A start_session error already consumed greetd's
                    // configuring slot in Context::start; no cancel needed.
                    self.phase = Phase::Idle;
                    self.clear_input();
                    self.error = Some(description);
                    return Vec::new();
                }
                if matches!(
                    self.phase,
                    Phase::Idle | Phase::Connecting | Phase::Disconnected(_)
                ) {
                    self.error = Some(description);
                    return Vec::new();
                }
                // create_session/post_auth_message_response errors (including
                // a wrong password) leave greetd's configuring slot occupied.
                // cancel_session clears it so the next sign-in attempt is not
                // rejected with "a session is already being configured".
                self.phase = Phase::Cancelling;
                self.clear_input();
                self.error = Some(description);
                vec![LoginAction::Send(Request::CancelSession)]
            }
            Response::Success => {
                if matches!(self.phase, Phase::AwaitingCreate | Phase::AwaitingPost) {
                    let Some(session) = self.current_session().cloned() else {
                        self.phase = Phase::Idle;
                        return Vec::new();
                    };
                    let Some(username) = self.selected_username() else {
                        self.phase = Phase::Idle;
                        return Vec::new();
                    };
                    self.phase = Phase::Starting;
                    vec![
                        LoginAction::SaveState {
                            session_id: session.id.clone(),
                            username,
                        },
                        LoginAction::Send(Request::StartSession {
                            cmd: session.start_command(),
                            env: session.start_environment(),
                        }),
                    ]
                } else if matches!(self.phase, Phase::Starting) {
                    self.phase = Phase::Finished;
                    vec![LoginAction::ExitSuccess]
                } else if matches!(self.phase, Phase::Cancelling) {
                    // Cleanup cancel_session succeeded.
                    self.phase = Phase::Idle;
                    Vec::new()
                } else {
                    Vec::new()
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::greetd::ErrorType;

    fn session(id: &str, name: &str) -> WaylandSession {
        WaylandSession {
            id: id.to_owned(),
            name: name.to_owned(),
            comment: None,
            exec: vec![format!("{id}-session")],
            desktop_names: vec![id.to_owned()],
        }
    }

    fn account(username: &str, display_name: &str) -> Account {
        Account {
            username: username.to_owned(),
            display_name: display_name.to_owned(),
            uid: 1000,
        }
    }

    fn login_model() -> LoginModel {
        let mut model = LoginModel::new(
            vec![session("alpha", "Alpha"), session("foxycat", "FoxyCat")],
            vec![account("alice", "Alice"), account("bob", "Bob")],
            None,
            None,
            Some("bob"),
        );
        model.on_connected();
        model
    }

    /// REQ: FR-DM-005, FR-DM-009, FR-DM-012 — full secret-prompt login selects
    /// default user/session, sends create_session, answers every auth message,
    /// saves state, builds start_session env and exits only after success.
    #[test]
    fn full_secret_auth_flow_builds_start_session_and_exits() {
        let mut model = login_model();
        assert!(matches!(model.phase, Phase::Idle));
        assert_eq!(model.selected_session.as_deref(), Some("foxycat"));
        assert_eq!(
            model.user_selection,
            UserSelection::Account("bob".to_owned())
        );

        let actions = model.submit();
        assert_eq!(
            actions,
            vec![LoginAction::Send(Request::CreateSession {
                username: "bob".to_owned()
            })]
        );
        assert_eq!(model.phase, Phase::AwaitingCreate);

        let actions = model.on_response(Response::AuthMessage {
            auth_message_type: AuthMessageType::Secret,
            auth_message: Some("Password:".to_owned()),
        });
        assert!(actions.is_empty());
        match &model.phase {
            Phase::Prompt(prompt) => {
                assert_eq!(prompt.kind, PromptKind::Secret);
                assert_eq!(prompt.message, "Password:");
            }
            other => panic!("expected secret prompt, got {other:?}"),
        }

        model.input = "hunter2".to_owned();
        let actions = model.submit();
        assert_eq!(
            actions,
            vec![LoginAction::Send(Request::PostAuthMessageResponse {
                response: Some("hunter2".to_owned())
            })]
        );
        assert!(model.input.is_empty());
        assert_eq!(model.phase, Phase::AwaitingPost);

        let actions = model.on_response(Response::Success);
        assert_eq!(
            actions,
            vec![
                LoginAction::SaveState {
                    session_id: "foxycat".to_owned(),
                    username: "bob".to_owned(),
                },
                LoginAction::Send(Request::StartSession {
                    cmd: vec!["foxycat-session".to_owned()],
                    env: vec![
                        "XDG_SESSION_TYPE=wayland".to_owned(),
                        "XDG_SESSION_DESKTOP=foxycat".to_owned(),
                        "DESKTOP_SESSION=foxycat".to_owned(),
                        "XDG_CURRENT_DESKTOP=foxycat".to_owned(),
                    ],
                }),
            ]
        );
        assert_eq!(model.phase, Phase::Starting);
        assert!(model.submit().is_empty(), "must not submit while starting");

        let actions = model.on_response(Response::Success);
        assert_eq!(actions, vec![LoginAction::ExitSuccess]);
        assert_eq!(model.phase, Phase::Finished);
    }

    /// REQ: FR-DM-009 — visible prompts use plain input, info/error prompts are
    /// acknowledged with a null response, and arbitrary prompt sequences work.
    #[test]
    fn handles_visible_info_and_error_auth_messages() {
        let mut model = login_model();
        let _ = model.submit();
        model.on_response(Response::AuthMessage {
            auth_message_type: AuthMessageType::Visible,
            auth_message: Some("OTP:".to_owned()),
        });
        model.input = "123456".to_owned();
        let actions = model.submit();
        assert_eq!(
            actions,
            vec![LoginAction::Send(Request::PostAuthMessageResponse {
                response: Some("123456".to_owned())
            })]
        );
        model.on_response(Response::AuthMessage {
            auth_message_type: AuthMessageType::Info,
            auth_message: Some("Account unlocked".to_owned()),
        });
        model.input = "ignored".to_owned();
        let actions = model.submit();
        assert_eq!(
            actions,
            vec![LoginAction::Send(Request::PostAuthMessageResponse {
                response: None
            })]
        );
        assert!(model.input.is_empty());
        model.on_response(Response::AuthMessage {
            auth_message_type: AuthMessageType::Error,
            auth_message: Some("Password expired".to_owned()),
        });
        let actions = model.continue_prompt();
        assert_eq!(
            actions,
            vec![LoginAction::Send(Request::PostAuthMessageResponse {
                response: None
            })]
        );
        let actions = model.on_response(Response::Success);
        assert_eq!(actions.len(), 2);
        assert!(matches!(actions[0], LoginAction::SaveState { .. }));
        assert!(matches!(
            actions[1],
            LoginAction::Send(Request::StartSession { .. })
        ));
    }

    /// REQ: FR-DM-010 — auth/config errors clear secrets, keep the selected
    /// account/session, cancel greetd's configuring-session slot, drain the
    /// cleanup reply, and allow retrying without restarting the greeter.
    #[test]
    fn auth_and_generic_errors_return_to_idle_with_retry() {
        let mut model = login_model();
        let _ = model.submit();
        model.on_response(Response::AuthMessage {
            auth_message_type: AuthMessageType::Secret,
            auth_message: Some("Password:".to_owned()),
        });
        model.input = "wrong-secret".to_owned();
        let _ = model.submit();
        let actions = model.on_response(Response::Error {
            error_type: ErrorType::AuthError,
            description: "Wrong password".to_owned(),
        });
        assert_eq!(actions, vec![LoginAction::Send(Request::CancelSession)]);
        assert_eq!(model.phase, Phase::Cancelling);
        assert!(model.input.is_empty());
        assert_eq!(model.error.as_deref(), Some("Wrong password"));
        assert!(!model.selection_editable());
        assert!(model.submit().is_empty());

        // greetd replies to the cleanup cancel_session with either Success or
        // an Error (for a failed auth worker that already exited). Either way
        // the original error stays visible and the model becomes retryable.
        let actions = model.on_response(Response::Error {
            error_type: ErrorType::Error,
            description: "a session is already being configured".to_owned(),
        });
        assert!(actions.is_empty());
        assert_eq!(model.phase, Phase::Idle);
        assert_eq!(model.error.as_deref(), Some("Wrong password"));
        assert_eq!(
            model.user_selection,
            UserSelection::Account("bob".to_owned())
        );
        assert_eq!(model.selected_session.as_deref(), Some("foxycat"));
        assert_eq!(
            model.submit(),
            vec![LoginAction::Send(Request::CreateSession {
                username: "bob".to_owned()
            })]
        );

        // A generic error during create_session also cancels and drains; a
        // Success reply from the cleanup cancel returns to idle cleanly.
        let actions = model.on_response(Response::Error {
            error_type: ErrorType::Error,
            description: "Session service unavailable".to_owned(),
        });
        assert_eq!(actions, vec![LoginAction::Send(Request::CancelSession)]);
        assert_eq!(model.phase, Phase::Cancelling);
        // Cancel/selection changes during the cleanup drain are ignored so
        // the cleanup reply stays paired with the cancel request.
        assert!(model.cancel().is_empty());
        assert_eq!(model.phase, Phase::Cancelling);
        assert!(model.on_response(Response::Success).is_empty());
        assert_eq!(model.phase, Phase::Idle);
        assert_eq!(model.error.as_deref(), Some("Session service unavailable"));
        assert_eq!(
            model.select_user(UserSelection::Account("alice".to_owned())),
            Vec::new()
        );
        assert_eq!(
            model.user_selection,
            UserSelection::Account("alice".to_owned())
        );
    }

    /// REQ: FR-DM-013 — a start_session error keeps the greeter alive, shows
    /// the error and returns to the login UI rather than exiting.
    #[test]
    fn start_session_error_returns_to_login_ui() {
        let mut model = login_model();
        let _ = model.submit();
        model.on_response(Response::AuthMessage {
            auth_message_type: AuthMessageType::Secret,
            auth_message: Some("Password:".to_owned()),
        });
        model.input = "pw".to_owned();
        let _ = model.submit();
        let actions = model.on_response(Response::Success);
        assert!(
            actions
                .iter()
                .any(|action| matches!(action, LoginAction::Send(Request::StartSession { .. })))
        );
        assert_eq!(model.phase, Phase::Starting);
        let actions = model.on_response(Response::Error {
            error_type: ErrorType::Error,
            description: "Cannot start session".to_owned(),
        });
        assert!(actions.is_empty());
        assert_eq!(model.phase, Phase::Idle);
        assert_eq!(model.error.as_deref(), Some("Cannot start session"));
    }

    /// REQ: FR-DM-011 — canceling, switching users/sessions, or editing the
    /// manual username during authentication sends cancel_session.
    #[test]
    fn cancel_and_switching_accounts_cancel_pending_session() {
        let mut model = login_model();
        let _ = model.submit();
        assert_eq!(model.phase, Phase::AwaitingCreate);
        assert_eq!(
            model.cancel(),
            vec![LoginAction::Send(Request::CancelSession)]
        );
        assert_eq!(model.phase, Phase::Idle);

        let _ = model.submit();
        model.on_response(Response::AuthMessage {
            auth_message_type: AuthMessageType::Secret,
            auth_message: Some("Password:".to_owned()),
        });
        let actions = model.select_user(UserSelection::Account("alice".to_owned()));
        assert_eq!(actions, vec![LoginAction::Send(Request::CancelSession)]);
        assert_eq!(model.phase, Phase::Idle);
        assert!(model.input.is_empty());

        let _ = model.submit();
        let actions = model.select_session("alpha".to_owned());
        assert_eq!(actions, vec![LoginAction::Send(Request::CancelSession)]);
        assert_eq!(model.selected_session.as_deref(), Some("alpha"));

        let _ = model.select_user(UserSelection::Other);
        assert!(model.set_manual_username("carol".to_owned()).is_empty());
        let _ = model.submit();
        assert_eq!(model.phase, Phase::AwaitingCreate);
        let actions = model.set_manual_username("carol2".to_owned());
        assert_eq!(actions, vec![LoginAction::Send(Request::CancelSession)]);
        assert_eq!(model.phase, Phase::Idle);
        assert_eq!(model.manual_username, "carol2");
    }

    /// REQ: FR-DM-008, FR-DM-011 — "Other user" manual username validation and
    /// immutable selections once start_session is in flight.
    #[test]
    fn manual_username_other_user_and_starting_guard() {
        let mut model = login_model();
        assert!(model.select_user(UserSelection::Other).is_empty());
        assert_eq!(model.selected_username(), None);
        assert!(model.submit().is_empty());
        assert_eq!(model.phase, Phase::Idle);
        assert!(model.set_manual_username("  carol  ".to_owned()).is_empty());
        assert_eq!(model.selected_username().as_deref(), Some("carol"));
        assert_eq!(
            model.submit(),
            vec![LoginAction::Send(Request::CreateSession {
                username: "carol".to_owned()
            })]
        );

        let mut model = login_model();
        let _ = model.submit();
        model.on_response(Response::AuthMessage {
            auth_message_type: AuthMessageType::Secret,
            auth_message: Some("Password:".to_owned()),
        });
        model.input = "pw".to_owned();
        let _ = model.submit();
        let _ = model.on_response(Response::Success);
        assert_eq!(model.phase, Phase::Starting);
        assert!(!model.selection_editable());
        assert!(model.select_session("alpha".to_owned()).is_empty());
        assert_eq!(model.selected_session.as_deref(), Some("foxycat"));
        assert!(model.select_user(UserSelection::Other).is_empty());
        assert!(model.set_manual_username("dave".to_owned()).is_empty());
        assert!(model.cancel().is_empty());
        assert_eq!(model.phase, Phase::Starting);
    }

    /// REQ: FR-DM-006 — with no valid sessions, sign-in sends nothing and never
    /// calls start_session; state errors show a retry state.
    #[test]
    fn no_sessions_and_connection_loss_paths() {
        let mut model = LoginModel::new(Vec::new(), Vec::new(), Some("foxycat"), None, None);
        model.on_connected();
        assert!(!model.has_sessions());
        assert_eq!(model.user_selection, UserSelection::Other);
        assert!(model.submit().is_empty());
        assert_eq!(model.phase, Phase::Idle);

        let mut model = LoginModel::new(Vec::new(), Vec::new(), None, None, None);
        let actions = model.on_connection_failed("GREETD_SOCK is not set".to_owned());
        assert!(actions.is_empty());
        assert!(matches!(model.phase, Phase::Disconnected(_)));
        model.on_connected();
        assert_eq!(model.phase, Phase::Idle);
        model.on_disconnected("greetd closed the connection".to_owned());
        assert!(matches!(model.phase, Phase::Disconnected(_)));
        model.on_connected();
        assert_eq!(model.phase, Phase::Idle);
    }

    /// REQ: FR-DM-005, FR-DM-015 — last user not in the account list is
    /// restored through manual username entry.
    #[test]
    fn restores_last_unknown_user_as_manual_username() {
        let model = LoginModel::new(
            vec![session("foxycat", "FoxyCat")],
            vec![account("alice", "Alice")],
            Some("missing-session"),
            Some("other-session"),
            Some("ghost"),
        );
        assert_eq!(model.selected_session.as_deref(), Some("foxycat"));
        assert_eq!(model.user_selection, UserSelection::Other);
        assert_eq!(model.manual_username, "ghost");
    }
}
