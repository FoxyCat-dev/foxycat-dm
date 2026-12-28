//! iced + `foxycat-ui` greeter UI (`SPEC-DM-001` FR-DM-002, FR-DM-018,
//! FR-DM-020).
//!
//! The daemon renders one full-output layer-shell surface per connected output
//! through `foxycat-ui`: interactive login surfaces appear only on the primary
//! output determined by `foxycat-wm --greeter` (read from the compositor IPC
//! snapshot, falling back to the first connected output), while every other
//! output shows the configured/default background only. Layer surfaces are
//! reconciled on output hotplug and primary changes.

use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use foxycat_ui::iced::futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};
use foxycat_ui::iced::futures::{StreamExt, stream::BoxStream};
use foxycat_ui::iced::keyboard::{Event as KeyboardEvent, Key, key::Named};
use foxycat_ui::iced::widget::operation;
use foxycat_ui::iced::widget::{
    Space, button, column, container, image as image_widget, mouse_area, pick_list, row, stack,
    text, text_input,
};
use foxycat_ui::iced::{
    self, Alignment, Background, Border, Color, ContentFit, Element, Length, Subscription, Task,
    Theme, window,
};
use foxycat_ui::outputs::logical_position;
use foxycat_ui::shell::{
    ExWlSettings, ExWlShellCustomAction, ExWlShellCustomActionWithId, KeyboardInteractivity,
    LayerShellSettings, NewLayerShellSettings, OutputOption, ShellEvent, ShellReceiver, StartMode,
    channel, daemon,
};
use foxycat_ui::theme::Theme as FoxyTheme;
use foxycat_ui::{icons, style, surfaces};
use tracing::warn;

use crate::accounts::discover_accounts;
use crate::config::{DmConfig, load_dm_config};
use crate::greetd::{WorkerCommand, WorkerEvent, spawn_worker};
use crate::locale::{DateSnapshot, DmStrings, Locale, current_locale, now_datetime};
use crate::logind::{PowerAction, PowerResult, spawn_action};
use crate::model::{LoginAction, LoginModel, Phase, PromptKind, UserSelection};
use crate::sessions::discover_sessions_from_env;
use crate::state::StateStore;
use crate::wm_ipc::spawn_primary_watcher;

#[derive(Clone)]
struct ChannelSlot<T>(Arc<Mutex<Option<UnboundedReceiver<T>>>>);

impl<T> ChannelSlot<T> {
    fn new(receiver: UnboundedReceiver<T>) -> Self {
        Self(Arc::new(Mutex::new(Some(receiver))))
    }
}

impl<T> Hash for ChannelSlot<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (Arc::as_ptr(&self.0) as usize).hash(state);
    }
}

#[derive(Debug, Clone)]
struct OutputSnapshot {
    id: u32,
    name: Option<String>,
    logical_position: (i32, i32),
}

impl OutputSnapshot {
    fn from_info(info: &foxycat_ui::outputs::ExWlOutputInfo) -> Self {
        Self {
            id: info.id,
            name: info.name.clone(),
            logical_position: logical_position(info).unwrap_or((0, 0)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowRole {
    Interactive,
    Background,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WindowTarget {
    output_id: u32,
    role: WindowRole,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SessionOption {
    id: String,
    label: String,
}

impl std::fmt::Display for SessionOption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum UserOption {
    Account { username: String, label: String },
    Other { label: String },
}

impl UserOption {
    fn to_selection(&self) -> UserSelection {
        match self {
            Self::Account { username, .. } => UserSelection::Account(username.clone()),
            Self::Other { .. } => UserSelection::Other,
        }
    }
}

impl std::fmt::Display for UserOption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Account { label, .. } | Self::Other { label } => f.write_str(label),
        }
    }
}

#[derive(Debug, Clone)]
enum Message {
    NewLayerShell {
        settings: NewLayerShellSettings,
        id: window::Id,
    },
    Shell(ShellEvent),
    WindowClosed(window::Id),
    Greetd(WorkerEvent),
    PrimaryUpdate(Option<String>),
    Clock(DateSnapshot),
    Power(PowerResult),
    SessionSelected(SessionOption),
    UserSelected(UserOption),
    UsernameChanged(String),
    PromptChanged(String),
    SignIn,
    PromptSubmit,
    ContinuePrompt,
    CancelAuth,
    RetryConnection,
    RequestPower(PowerAction),
    ConfirmPower,
    CancelPower,
    Escape,
    FocusNext,
    FocusPrevious,
}

impl TryInto<ExWlShellCustomActionWithId> for Message {
    type Error = Message;

    fn try_into(self) -> Result<ExWlShellCustomActionWithId, Self::Error> {
        match self {
            Self::NewLayerShell { settings, id } => Ok(ExWlShellCustomActionWithId::new(
                None,
                ExWlShellCustomAction::NewLayerShell { settings, id },
            )),
            other => Err(other),
        }
    }
}

fn greetd_stream(slot: &ChannelSlot<WorkerEvent>) -> BoxStream<'static, Message> {
    let receiver = slot.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    futures::stream::unfold(receiver, |receiver| async move {
        let mut receiver = receiver?;
        let value = receiver.next().await?;
        Some((Message::Greetd(value), Some(receiver)))
    })
    .boxed()
}

fn primary_stream(slot: &ChannelSlot<Option<String>>) -> BoxStream<'static, Message> {
    let receiver = slot.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    futures::stream::unfold(receiver, |receiver| async move {
        let mut receiver = receiver?;
        let value = receiver.next().await?;
        Some((Message::PrimaryUpdate(value), Some(receiver)))
    })
    .boxed()
}

fn clock_stream(slot: &ChannelSlot<DateSnapshot>) -> BoxStream<'static, Message> {
    let receiver = slot.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    futures::stream::unfold(receiver, |receiver| async move {
        let mut receiver = receiver?;
        let value = receiver.next().await?;
        Some((Message::Clock(value), Some(receiver)))
    })
    .boxed()
}

fn power_stream(slot: &ChannelSlot<PowerResult>) -> BoxStream<'static, Message> {
    let receiver = slot.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    futures::stream::unfold(receiver, |receiver| async move {
        let mut receiver = receiver?;
        let value = receiver.next().await?;
        Some((Message::Power(value), Some(receiver)))
    })
    .boxed()
}

fn raw_event_filter(
    event: iced::Event,
    _status: iced::event::Status,
    _window: window::Id,
) -> Option<Message> {
    match event {
        iced::Event::Keyboard(KeyboardEvent::KeyPressed { key, modifiers, .. }) => match key {
            Key::Named(Named::Escape) => Some(Message::Escape),
            Key::Named(Named::Tab) if modifiers.shift() => Some(Message::FocusPrevious),
            Key::Named(Named::Tab) => Some(Message::FocusNext),
            _ => None,
        },
        _ => None,
    }
}

fn empty_view<'a>() -> Element<'a, Message> {
    container(column![])
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn pick_list_style(tokens: &FoxyTheme) -> impl Fn(&Theme, pick_list::Status) -> pick_list::Style {
    let tokens = tokens.clone();
    move |_, status| {
        let colors = &tokens.colors;
        let background = match status {
            pick_list::Status::Opened { .. } => colors.surface,
            pick_list::Status::Hovered => style::mix(colors.surface, colors.text, 0.06),
            pick_list::Status::Active => colors.surface,
        };
        pick_list::Style {
            text_color: style::to_iced_color(colors.text),
            placeholder_color: style::to_iced_color(colors.text_muted),
            handle_color: style::to_iced_color(colors.primary),
            background: Background::Color(style::to_iced_color(background)),
            border: Border {
                color: style::to_iced_color(colors.border),
                width: 1.0,
                radius: tokens.radii.medium.into(),
            },
        }
    }
}

fn banner<'a>(
    tokens: &FoxyTheme,
    message: impl Into<String>,
    color: foxycat_ui::theme::Color,
) -> Element<'a, Message> {
    let tokens = tokens.clone();
    let message = message.into();
    container(
        text(message)
            .size(tokens.typography.font_size_body)
            .style(move |_| style::colored_text_style(color)),
    )
    .padding(tokens.spacing.small)
    .width(Length::Fill)
    .style(move |_| iced::widget::container::Style {
        text_color: None,
        background: Some(Background::Color(style::to_iced_color(style::mix(
            tokens.colors.surface,
            color,
            0.18,
        )))),
        border: Border {
            color: style::to_iced_color(style::mix(tokens.colors.border, color, 0.4)),
            width: 1.0,
            radius: tokens.radii.small.into(),
        },
        ..Default::default()
    })
    .into()
}

pub fn default_background_rgba(width: u32, height: u32, tokens: &FoxyTheme) -> Vec<u8> {
    let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
    let width_f = (width.max(1) - 1) as f32;
    let height_f = (height.max(1) - 1) as f32;
    for y in 0..height {
        let ny = y as f32 / height_f;
        for x in 0..width {
            let nx = x as f32 / width_f;
            let mut color = style::mix(
                tokens.colors.background,
                tokens.colors.surface,
                0.10 + 0.25 * ny,
            );
            let primary_glow = ((1.0 - nx) * 0.65 + ny * 0.35) * 0.22;
            let secondary_glow = (nx * 0.45 + (1.0 - ny) * 0.55) * 0.16;
            color = style::mix(color, tokens.colors.primary, primary_glow);
            color = style::mix(color, tokens.colors.secondary, secondary_glow);
            pixels.extend_from_slice(&[color.r, color.g, color.b, 255]);
        }
    }
    pixels
}

fn load_background(config: &DmConfig, tokens: &FoxyTheme) -> image_widget::Handle {
    if let Some(path) = &config.background {
        if path.is_absolute() && image::image_dimensions(path).is_ok() {
            return image_widget::Handle::from_path(path);
        }
        warn!(
            path = %path.display(),
            "configured background image is unusable; using the default FoxyCat background"
        );
    }
    let width = 1280;
    let height = 720;
    image_widget::Handle::from_rgba(
        width,
        height,
        default_background_rgba(width, height, tokens),
    )
}

fn changed_clock(last: &DateSnapshot, current: DateSnapshot) -> Option<DateSnapshot> {
    (current != *last).then_some(current)
}

fn spawn_clock(sender: UnboundedSender<DateSnapshot>, locale: Locale) {
    let _ = std::thread::Builder::new()
        .name("foxycat-dm-clock".to_owned())
        .spawn(move || {
            let mut last = now_datetime(locale);
            loop {
                std::thread::sleep(Duration::from_secs(1));
                let current = now_datetime(locale);
                if let Some(next) = changed_clock(&last, current) {
                    last = next.clone();
                    if sender.unbounded_send(next).is_err() {
                        break;
                    }
                }
            }
        });
}

struct DmApp {
    shell_events: ShellReceiver,
    tokens: FoxyTheme,
    iced_theme: Theme,
    strings: DmStrings,
    model: LoginModel,
    state_store: StateStore,
    greetd_tx: UnboundedSender<WorkerCommand>,
    power_tx: UnboundedSender<PowerResult>,
    greetd_slot: ChannelSlot<WorkerEvent>,
    primary_slot: ChannelSlot<Option<String>>,
    clock_slot: ChannelSlot<DateSnapshot>,
    power_slot: ChannelSlot<PowerResult>,
    background: image_widget::Handle,
    session_options: Vec<SessionOption>,
    user_options: Vec<UserOption>,
    outputs: BTreeMap<u32, OutputSnapshot>,
    primary_name: Option<String>,
    windows: HashMap<window::Id, WindowTarget>,
    clock: DateSnapshot,
    power_confirm: Option<PowerAction>,
    power_pending: Option<PowerAction>,
    power_error: Option<String>,
    prompt_input_id: iced::widget::Id,
    username_input_id: iced::widget::Id,
}

impl DmApp {
    fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            self.shell_events.listen().map(Message::Shell),
            iced::window::close_events().map(Message::WindowClosed),
            iced::event::listen_raw(raw_event_filter),
            Subscription::run_with(self.greetd_slot.clone(), greetd_stream),
            Subscription::run_with(self.primary_slot.clone(), primary_stream),
            Subscription::run_with(self.clock_slot.clone(), clock_stream),
            Subscription::run_with(self.power_slot.clone(), power_stream),
        ])
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::NewLayerShell { .. } => Task::none(),
            Message::Shell(event) => self.handle_shell_event(event),
            Message::WindowClosed(window) => {
                self.windows.remove(&window);
                Task::none()
            }
            Message::Greetd(event) => self.handle_greetd_event(event),
            Message::PrimaryUpdate(primary) => {
                self.primary_name = primary;
                self.reconcile_windows()
            }
            Message::Clock(clock) => {
                self.clock = clock;
                Task::none()
            }
            Message::Power(result) => {
                match result.result {
                    Ok(()) => {
                        self.power_pending = Some(result.action);
                        self.power_error = None;
                    }
                    Err(error) => {
                        self.power_pending = None;
                        warn!(action = ?result.action, %error, "logind power action failed");
                        self.power_error = Some(format!("{}: {error}", self.strings.power_failed));
                    }
                }
                Task::none()
            }
            Message::SessionSelected(option) => {
                let actions = self.model.select_session(option.id);
                self.execute_actions(actions)
            }
            Message::UserSelected(option) => {
                let selection = option.to_selection();
                let actions = self.model.select_user(selection);
                self.execute_actions(actions)
            }
            Message::UsernameChanged(value) => {
                let actions = self.model.set_manual_username(value);
                self.execute_actions(actions)
            }
            Message::PromptChanged(value) => {
                if matches!(&self.model.phase, Phase::Prompt(prompt) if prompt.kind.requires_input())
                    && value.len() <= 4096
                    && !value.chars().any(char::is_control)
                {
                    self.model.input = value;
                }
                Task::none()
            }
            Message::SignIn | Message::PromptSubmit => {
                let actions = self.model.submit();
                self.execute_actions(actions)
            }
            Message::ContinuePrompt => {
                let actions = self.model.continue_prompt();
                self.execute_actions(actions)
            }
            Message::CancelAuth => {
                let actions = self.model.cancel();
                self.execute_actions(actions)
            }
            Message::RetryConnection => {
                if matches!(self.model.phase, Phase::Disconnected(_)) {
                    self.model.phase = Phase::Connecting;
                    self.model.error = None;
                    let _ = self.greetd_tx.unbounded_send(WorkerCommand::Retry);
                }
                Task::none()
            }
            Message::RequestPower(action) => {
                if self.power_pending.is_none() {
                    self.power_confirm = Some(action);
                    self.power_error = None;
                }
                Task::none()
            }
            Message::ConfirmPower => {
                if let Some(action) = self.power_confirm.take() {
                    let actions = self.model.cancel();
                    let cancel_task = self.execute_actions(actions);
                    self.power_pending = Some(action);
                    self.power_error = None;
                    spawn_action(action, self.power_tx.clone());
                    cancel_task
                } else {
                    Task::none()
                }
            }
            Message::CancelPower => {
                self.power_confirm = None;
                Task::none()
            }
            Message::Escape => {
                if self.power_confirm.take().is_some() {
                    return Task::none();
                }
                let actions = self.model.cancel();
                self.execute_actions(actions)
            }
            Message::FocusNext => operation::focus_next(),
            Message::FocusPrevious => operation::focus_previous(),
        }
    }

    fn handle_greetd_event(&mut self, event: WorkerEvent) -> Task<Message> {
        match event {
            WorkerEvent::Connected => {
                self.model.on_connected();
                Task::none()
            }
            WorkerEvent::ConnectionFailed(message) => {
                warn!(%message, "could not connect to greetd");
                self.model.on_connection_failed(message);
                Task::none()
            }
            WorkerEvent::Disconnected(message) => {
                warn!(%message, "greetd connection lost");
                self.model.on_disconnected(message);
                Task::none()
            }
            WorkerEvent::Response(response) => {
                let actions = self.model.on_response(response);
                let mut tasks = vec![self.execute_actions(actions)];
                if matches!(&self.model.phase, Phase::Prompt(prompt) if prompt.kind.requires_input())
                {
                    tasks.push(operation::focus(self.prompt_input_id.clone()));
                }
                Task::batch(tasks)
            }
        }
    }

    fn execute_actions(&mut self, actions: Vec<LoginAction>) -> Task<Message> {
        let mut tasks = Vec::new();
        for action in actions {
            match action {
                LoginAction::Send(request) => {
                    let _ = self
                        .greetd_tx
                        .unbounded_send(WorkerCommand::Request(request));
                }
                LoginAction::SaveState {
                    session_id,
                    username,
                } => {
                    if let Err(error) = self.state_store.save(&session_id, &username) {
                        warn!(%error, "failed to persist greeter state");
                    }
                }
                LoginAction::ExitSuccess => tasks.push(iced::exit()),
            }
        }
        Task::batch(tasks)
    }

    fn handle_shell_event(&mut self, event: ShellEvent) -> Task<Message> {
        match event {
            ShellEvent::OutputAdded(output) | ShellEvent::OutputUpdated(output) => {
                let snapshot = OutputSnapshot::from_info(&output);
                self.outputs.insert(snapshot.id, snapshot);
                self.reconcile_windows()
            }
            ShellEvent::OutputRemoved(output) => {
                self.outputs.remove(&output.id);
                self.reconcile_windows()
            }
            _ => Task::none(),
        }
    }

    fn primary_output_id(&self) -> Option<u32> {
        if let Some(primary) = &self.primary_name
            && let Some(output) = self
                .outputs
                .values()
                .find(|output| output.name.as_deref() == Some(primary.as_str()))
        {
            return Some(output.id);
        }
        if let Some(output) = self
            .outputs
            .values()
            .find(|output| output.logical_position == (0, 0))
        {
            return Some(output.id);
        }
        self.outputs.values().next().map(|output| output.id)
    }

    fn reconcile_windows(&mut self) -> Task<Message> {
        let desired_primary = self.primary_output_id();
        let mut tasks = Vec::new();

        let stale: Vec<window::Id> = self
            .windows
            .iter()
            .filter(|(_, target)| !self.outputs.contains_key(&target.output_id))
            .map(|(window, _)| *window)
            .collect();
        for window in stale {
            self.windows.remove(&window);
            tasks.push(iced::window::close(window));
        }

        for output_id in self.outputs.keys().copied().collect::<Vec<_>>() {
            let desired_role = if Some(output_id) == desired_primary {
                WindowRole::Interactive
            } else {
                WindowRole::Background
            };
            let existing: Vec<(window::Id, WindowRole)> = self
                .windows
                .iter()
                .filter(|(_, target)| target.output_id == output_id)
                .map(|(window, target)| (*window, target.role))
                .collect();
            if existing.len() == 1 && existing[0].1 == desired_role {
                continue;
            }
            for (window, _) in existing {
                self.windows.remove(&window);
                tasks.push(iced::window::close(window));
            }
            let output_option = OutputOption::GlobalName(output_id);
            let new_id = window::Id::unique();
            let settings = match desired_role {
                WindowRole::Interactive => {
                    let mut settings =
                        surfaces::overlay_layer(KeyboardInteractivity::Exclusive, output_option);
                    settings.layer = foxycat_ui::shell::Layer::Top;
                    settings
                }
                WindowRole::Background => surfaces::background_layer(output_option),
            };
            self.windows.insert(
                new_id,
                WindowTarget {
                    output_id,
                    role: desired_role,
                },
            );
            tasks.push(Task::done(Message::NewLayerShell {
                settings,
                id: new_id,
            }));
        }
        Task::batch(tasks)
    }

    fn selected_session_option(&self) -> Option<SessionOption> {
        self.model.selected_session.as_deref().and_then(|id| {
            self.session_options
                .iter()
                .find(|option| option.id == id)
                .cloned()
        })
    }

    fn selected_user_option(&self) -> Option<UserOption> {
        self.user_options
            .iter()
            .find(|option| option.to_selection() == self.model.user_selection)
            .cloned()
    }

    fn view(&self, window: window::Id) -> Element<'_, Message> {
        let Some(target) = self.windows.get(&window) else {
            return empty_view();
        };
        match target.role {
            WindowRole::Background => self.background_view(),
            WindowRole::Interactive => self.interactive_view(),
        }
    }

    fn background_view(&self) -> Element<'_, Message> {
        image_widget(self.background.clone())
            .width(Length::Fill)
            .height(Length::Fill)
            .content_fit(ContentFit::Cover)
            .into()
    }

    fn interactive_view(&self) -> Element<'_, Message> {
        let background = image_widget(self.background.clone())
            .width(Length::Fill)
            .height(Length::Fill)
            .content_fit(ContentFit::Cover);
        let chrome = self.chrome_view();
        let card = container(self.card_view())
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .into();
        let mut layers: Vec<Element<'_, Message>> = vec![
            container(background)
                .width(Length::Fill)
                .height(Length::Fill)
                .into(),
            chrome,
            card,
        ];
        if self.power_confirm.is_some() {
            layers.push(self.power_confirm_view());
        }
        stack(layers)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn chrome_view(&self) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let spacing = &tokens.spacing;
        let primary = tokens.colors.primary;
        let brand = text(self.strings.brand)
            .size(tokens.typography.font_size_title)
            .style(move |_| style::colored_text_style(primary));
        let clock_tokens = tokens.clone();
        let clock = column![
            text(&self.clock.time).size(tokens.typography.font_size_title),
            text(&self.clock.date)
                .size(tokens.typography.font_size_small)
                .style(move |_| style::muted_text_style(&clock_tokens)),
        ]
        .align_x(Alignment::End)
        .spacing(2.0);
        let top = row![brand, Space::new().width(Length::Fill), clock]
            .width(Length::Fill)
            .align_y(Alignment::Start);
        let bottom = row![Space::new().width(Length::Fill), self.power_bar()]
            .width(Length::Fill)
            .align_y(Alignment::End);
        container(
            column![top, Space::new().height(Length::Fill), bottom]
                .width(Length::Fill)
                .height(Length::Fill)
                .spacing(spacing.large),
        )
        .padding(spacing.xl)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    fn power_bar(&self) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let spacing = &tokens.spacing;
        let enabled = self.power_pending.is_none() && self.power_confirm.is_none();
        let mut buttons: Vec<Element<'_, Message>> = Vec::new();

        let shutdown_tokens = tokens.clone();
        let shutdown_content = row![
            icons::icon_from(tokens, |icons| &icons.power)
                .width(18)
                .height(18),
            text(self.strings.power_shutdown).size(tokens.typography.font_size_small),
        ]
        .spacing(spacing.xs)
        .align_y(Alignment::Center);
        buttons.push(
            button(shutdown_content)
                .on_press_maybe(enabled.then_some(Message::RequestPower(PowerAction::Shutdown)))
                .padding([spacing.xs, spacing.small])
                .style(move |_, status| style::secondary_button(&shutdown_tokens, status))
                .into(),
        );

        let restart_tokens = tokens.clone();
        let restart_content = row![
            icons::icon_from(tokens, |icons| &icons.reboot)
                .width(18)
                .height(18),
            text(self.strings.power_restart).size(tokens.typography.font_size_small),
        ]
        .spacing(spacing.xs)
        .align_y(Alignment::Center);
        buttons.push(
            button(restart_content)
                .on_press_maybe(enabled.then_some(Message::RequestPower(PowerAction::Restart)))
                .padding([spacing.xs, spacing.small])
                .style(move |_, status| style::secondary_button(&restart_tokens, status))
                .into(),
        );

        let suspend_tokens = tokens.clone();
        let suspend_content = row![
            icons::icon_from(tokens, |icons| &icons.suspend)
                .width(18)
                .height(18),
            text(self.strings.power_suspend).size(tokens.typography.font_size_small),
        ]
        .spacing(spacing.xs)
        .align_y(Alignment::Center);
        buttons.push(
            button(suspend_content)
                .on_press_maybe(enabled.then_some(Message::RequestPower(PowerAction::Suspend)))
                .padding([spacing.xs, spacing.small])
                .style(move |_, status| style::secondary_button(&suspend_tokens, status))
                .into(),
        );

        let mut content: Vec<Element<'_, Message>> = Vec::new();
        if let Some(error) = &self.power_error {
            content.push(banner(tokens, error.clone(), tokens.colors.error));
        }
        content.push(
            row(buttons)
                .spacing(spacing.small)
                .align_y(Alignment::Center)
                .into(),
        );
        let surface_tokens = tokens.clone();
        container(column(content).spacing(spacing.xs).align_x(Alignment::End))
            .padding(spacing.small)
            .style(move |_| style::surface(&surface_tokens))
            .into()
    }

    fn card_view(&self) -> Element<'_, Message> {
        let tokens = &self.tokens;
        let spacing = &tokens.spacing;
        let size_body = tokens.typography.font_size_body;
        let size_small = tokens.typography.font_size_small;

        let mut children: Vec<Element<'_, Message>> = Vec::new();
        children.push(
            text(self.strings.tagline)
                .size(tokens.typography.font_size_large)
                .into(),
        );

        if let Phase::Disconnected(message) = &self.model.phase {
            let error_color = tokens.colors.error;
            children.push(banner(
                tokens,
                self.strings.cannot_contact_greetd,
                error_color,
            ));
            children.push(
                text(message)
                    .size(size_small)
                    .style(move |_| style::muted_text_style(tokens))
                    .into(),
            );
            let retry_tokens = tokens.clone();
            children.push(
                button(text(self.strings.retry).size(size_body))
                    .on_press(Message::RetryConnection)
                    .padding([spacing.small, spacing.medium])
                    .width(Length::Fill)
                    .style(move |_, status| style::primary_button(&retry_tokens, status))
                    .into(),
            );
        } else if matches!(self.model.phase, Phase::Connecting) {
            children.push(
                text(self.strings.connecting)
                    .size(size_body)
                    .style(move |_| style::muted_text_style(tokens))
                    .into(),
            );
        } else if !self.model.has_sessions() {
            children.push(banner(
                tokens,
                self.strings.no_sessions,
                tokens.colors.warning,
            ));
            children.push(
                text(self.strings.no_sessions_detail)
                    .size(size_small)
                    .style(move |_| style::muted_text_style(tokens))
                    .into(),
            );
        } else {
            if let Some(error) = &self.model.error {
                children.push(banner(tokens, error.clone(), tokens.colors.error));
            }
            let editable = self.model.selection_editable();

            children.push(
                text(self.strings.session)
                    .size(size_small)
                    .style(move |_| style::muted_text_style(tokens))
                    .into(),
            );
            children.push(
                pick_list(
                    self.session_options.as_slice(),
                    self.selected_session_option(),
                    Message::SessionSelected,
                )
                .placeholder(self.strings.select_session)
                .width(Length::Fill)
                .style(pick_list_style(tokens))
                .into(),
            );
            let session_comment = self
                .model
                .current_session()
                .and_then(|session| session.comment.clone());
            if let Some(comment) = session_comment {
                children.push(
                    text(comment)
                        .size(size_small)
                        .style(move |_| style::muted_text_style(tokens))
                        .into(),
                );
            }

            children.push(
                text(self.strings.user)
                    .size(size_small)
                    .style(move |_| style::muted_text_style(tokens))
                    .into(),
            );
            children.push(
                pick_list(
                    self.user_options.as_slice(),
                    self.selected_user_option(),
                    Message::UserSelected,
                )
                .placeholder(self.strings.select_user)
                .width(Length::Fill)
                .style(pick_list_style(tokens))
                .into(),
            );

            if self.model.user_selection == UserSelection::Other {
                children.push(
                    text(self.strings.username)
                        .size(size_small)
                        .style(move |_| style::muted_text_style(tokens))
                        .into(),
                );
                let input_tokens = tokens.clone();
                let on_input = editable.then_some(Message::UsernameChanged);
                let on_submit = editable.then_some(Message::SignIn);
                children.push(
                    text_input(
                        self.strings.username_placeholder,
                        &self.model.manual_username,
                    )
                    .id(self.username_input_id.clone())
                    .width(Length::Fill)
                    .padding(spacing.small)
                    .style(move |_, status| style::text_input(&input_tokens, status))
                    .on_input_maybe(on_input)
                    .on_submit_maybe(on_submit)
                    .into(),
                );
            }

            match &self.model.phase {
                Phase::Idle => {
                    let can_sign_in = self.model.selected_username().is_some()
                        && self.model.current_session().is_some();
                    let sign_in_tokens = tokens.clone();
                    children.push(
                        button(text(self.strings.sign_in).size(size_body))
                            .on_press_maybe(can_sign_in.then_some(Message::SignIn))
                            .padding([spacing.small, spacing.medium])
                            .width(Length::Fill)
                            .style(move |_, status| style::primary_button(&sign_in_tokens, status))
                            .into(),
                    );
                }
                Phase::AwaitingCreate | Phase::AwaitingPost => {
                    children.push(
                        text(self.strings.waiting_for_greetd)
                            .size(size_body)
                            .style(move |_| style::muted_text_style(tokens))
                            .into(),
                    );
                    let cancel_tokens = tokens.clone();
                    children.push(
                        button(text(self.strings.cancel).size(size_body))
                            .on_press(Message::CancelAuth)
                            .padding([spacing.small, spacing.medium])
                            .width(Length::Fill)
                            .style(move |_, status| style::secondary_button(&cancel_tokens, status))
                            .into(),
                    );
                }
                Phase::Prompt(prompt) if prompt.kind.requires_input() => {
                    children.push(text(prompt.message.clone()).size(size_body).into());
                    let input_tokens = tokens.clone();
                    let placeholder = match prompt.kind {
                        PromptKind::Secret => self.strings.secret_placeholder,
                        PromptKind::Visible => self.strings.visible_placeholder,
                        PromptKind::Info | PromptKind::Error => "",
                    };
                    children.push(
                        text_input(placeholder, &self.model.input)
                            .id(self.prompt_input_id.clone())
                            .secure(prompt.kind == PromptKind::Secret)
                            .width(Length::Fill)
                            .padding(spacing.small)
                            .style(move |_, status| style::text_input(&input_tokens, status))
                            .on_input(Message::PromptChanged)
                            .on_submit(Message::PromptSubmit)
                            .into(),
                    );
                    let cancel_tokens = tokens.clone();
                    let submit_tokens = tokens.clone();
                    let cancel = button(text(self.strings.cancel).size(size_body))
                        .on_press(Message::CancelAuth)
                        .padding([spacing.small, spacing.medium])
                        .width(Length::Fill)
                        .style(move |_, status| style::secondary_button(&cancel_tokens, status));
                    let submit = button(text(self.strings.submit).size(size_body))
                        .on_press(Message::PromptSubmit)
                        .padding([spacing.small, spacing.medium])
                        .width(Length::Fill)
                        .style(move |_, status| style::primary_button(&submit_tokens, status));
                    children.push(row![cancel, submit].spacing(spacing.small).into());
                }
                Phase::Prompt(prompt) => {
                    let color = if prompt.kind == PromptKind::Error {
                        tokens.colors.error
                    } else {
                        tokens.colors.text
                    };
                    children.push(
                        text(prompt.message.clone())
                            .size(size_body)
                            .style(move |_| style::colored_text_style(color))
                            .into(),
                    );
                    let cancel_tokens = tokens.clone();
                    let continue_tokens = tokens.clone();
                    let cancel = button(text(self.strings.cancel).size(size_body))
                        .on_press(Message::CancelAuth)
                        .padding([spacing.small, spacing.medium])
                        .width(Length::Fill)
                        .style(move |_, status| style::secondary_button(&cancel_tokens, status));
                    let proceed = button(text(self.strings.continue_action).size(size_body))
                        .on_press(Message::ContinuePrompt)
                        .padding([spacing.small, spacing.medium])
                        .width(Length::Fill)
                        .style(move |_, status| style::primary_button(&continue_tokens, status));
                    children.push(row![cancel, proceed].spacing(spacing.small).into());
                }
                Phase::Starting => {
                    children.push(
                        text(self.strings.starting_session)
                            .size(size_body)
                            .style(move |_| style::muted_text_style(tokens))
                            .into(),
                    );
                }
                Phase::Finished => {}
                Phase::Connecting | Phase::Disconnected(_) => {}
            }
        }

        let surface_tokens = tokens.clone();
        container(column(children).spacing(spacing.medium).width(Length::Fill))
            .padding(spacing.large)
            .width(Length::Fixed(440.0))
            .style(move |_| style::surface(&surface_tokens))
            .into()
    }

    fn power_confirm_view(&self) -> Element<'_, Message> {
        let Some(action) = self.power_confirm else {
            return empty_view();
        };
        let tokens = &self.tokens;
        let spacing = &tokens.spacing;
        let title = match action {
            PowerAction::Shutdown => self.strings.shutdown_confirm,
            PowerAction::Restart => self.strings.restart_confirm,
            PowerAction::Suspend => self.strings.suspend_confirm,
        };
        let cancel_tokens = tokens.clone();
        let confirm_tokens = tokens.clone();
        let cancel = button(text(self.strings.back_action).size(tokens.typography.font_size_body))
            .on_press(Message::CancelPower)
            .padding([spacing.small, spacing.medium])
            .width(Length::Fill)
            .style(move |_, status| style::secondary_button(&cancel_tokens, status));
        let confirm =
            button(text(self.strings.confirm_action).size(tokens.typography.font_size_body))
                .on_press(Message::ConfirmPower)
                .padding([spacing.small, spacing.medium])
                .width(Length::Fill)
                .style(move |_, status| style::primary_button(&confirm_tokens, status));
        let surface_tokens = tokens.clone();
        let card = container(
            column![
                text(title).size(tokens.typography.font_size_large),
                row![cancel, confirm].spacing(spacing.small),
            ]
            .spacing(spacing.medium)
            .width(Length::Fill),
        )
        .padding(spacing.large)
        .width(Length::Fixed(380.0))
        .style(move |_| style::surface(&surface_tokens));
        let scrim = container(
            container(card)
                .width(Length::Fill)
                .height(Length::Fill)
                .center_x(Length::Fill)
                .center_y(Length::Fill),
        )
        .width(Length::Fill)
        .height(Length::Fill);
        let scrim_tokens = tokens.clone();
        mouse_area(scrim.style(move |_| style::scrim(&scrim_tokens)))
            .on_press(Message::CancelPower)
            .into()
    }
}

pub fn run_greeter() -> Result<(), String> {
    let config = load_dm_config();
    let locale = current_locale();
    let strings = DmStrings::for_locale(locale);
    let sessions = discover_sessions_from_env(locale);
    let accounts = discover_accounts();
    let state_store = StateStore::from_env();
    let state = state_store.load();
    let mut model = LoginModel::new(
        sessions,
        accounts,
        config.default_session.as_deref(),
        state.last_session.as_deref(),
        state.last_user.as_deref(),
    );
    let session_options: Vec<SessionOption> = model
        .sessions
        .iter()
        .map(|session| SessionOption {
            id: session.id.clone(),
            label: session.name.clone(),
        })
        .collect();
    let user_options: Vec<UserOption> = model
        .accounts
        .iter()
        .map(|account| UserOption::Account {
            username: account.username.clone(),
            label: account.display_name.clone(),
        })
        .chain(std::iter::once(UserOption::Other {
            label: strings.other_user.to_owned(),
        }))
        .collect();

    let (greetd_tx, greetd_rx) = iced::futures::channel::mpsc::unbounded();
    let (greetd_event_tx, greetd_event_rx) = iced::futures::channel::mpsc::unbounded();
    if let Err(error) = spawn_worker(None, greetd_rx, greetd_event_tx) {
        model.on_connection_failed(error);
    }
    let primary_rx = spawn_primary_watcher();
    let (clock_tx, clock_rx) = iced::futures::channel::mpsc::unbounded();
    spawn_clock(clock_tx, locale);
    let (power_tx, power_rx) = iced::futures::channel::mpsc::unbounded();
    let tokens = FoxyTheme::default();
    let iced_theme = style::iced_theme(&tokens);
    let background = load_background(&config, &tokens);
    let initial_clock = now_datetime(locale);
    let (shell_broadcast, shell_events) = channel();

    let greetd_slot = ChannelSlot::new(greetd_event_rx);
    let primary_slot = ChannelSlot::new(primary_rx);
    let clock_slot = ChannelSlot::new(clock_rx);
    let power_slot = ChannelSlot::new(power_rx);

    let model_slot = Arc::new(Mutex::new(Some(model)));
    let boot = move || {
        let model = model_slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .expect("greeter boot runs once");
        let app = DmApp {
            shell_events: shell_events.clone(),
            tokens: tokens.clone(),
            iced_theme: iced_theme.clone(),
            strings,
            model,
            state_store: state_store.clone(),
            greetd_tx: greetd_tx.clone(),
            power_tx: power_tx.clone(),
            greetd_slot: greetd_slot.clone(),
            primary_slot: primary_slot.clone(),
            clock_slot: clock_slot.clone(),
            power_slot: power_slot.clone(),
            background: background.clone(),
            session_options: session_options.clone(),
            user_options: user_options.clone(),
            outputs: BTreeMap::new(),
            primary_name: None,
            windows: HashMap::new(),
            clock: initial_clock.clone(),
            power_confirm: None,
            power_pending: None,
            power_error: None,
            prompt_input_id: iced::widget::Id::unique(),
            username_input_id: iced::widget::Id::unique(),
        };
        (app, Task::none())
    };

    daemon(boot, "foxycat-dm", DmApp::update, DmApp::view)
        .theme(|state: &DmApp, _| state.iced_theme.clone())
        .style(|state: &DmApp, _: &Theme| iced::theme::Style {
            background_color: Color::TRANSPARENT,
            text_color: style::to_iced_color(state.tokens.colors.text),
        })
        .subscription(DmApp::subscription)
        .wl_settings(ExWlSettings {
            layer_settings: LayerShellSettings {
                start_mode: StartMode::Background,
                ..Default::default()
            },
            shell_broadcast,
            keep_compositor_alive: true,
            ..Default::default()
        })
        .run()
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::Account;
    use crate::config::DmConfig;
    use crate::greetd::{AuthMessageType, Response};
    use crate::locale::{DmStrings, Locale};
    use crate::model::LoginModel;
    use crate::sessions::WaylandSession;
    use foxycat_ui::shell::{Anchor, Layer};

    fn test_model() -> LoginModel {
        let sessions = vec![WaylandSession {
            id: "foxycat".to_owned(),
            name: "FoxyCat".to_owned(),
            comment: None,
            exec: vec!["foxycat-wm".to_owned()],
            desktop_names: vec!["FoxyCat".to_owned()],
        }];
        let accounts = vec![Account {
            username: "alice".to_owned(),
            display_name: "Alice".to_owned(),
            uid: 1000,
        }];
        let mut model = LoginModel::new(sessions, accounts, None, None, None);
        model.on_connected();
        model
    }

    fn test_app() -> DmApp {
        let tokens = FoxyTheme::default();
        let iced_theme = style::iced_theme(&tokens);
        let strings = DmStrings::for_locale(Locale::En);
        let (shell_tx, shell_events) = channel();
        let _ = shell_tx;
        let (greetd_tx, _greetd_rx) = iced::futures::channel::mpsc::unbounded();
        let (power_tx, _power_rx) = iced::futures::channel::mpsc::unbounded();
        let (_a, a) = iced::futures::channel::mpsc::unbounded();
        let (_b, b) = iced::futures::channel::mpsc::unbounded();
        let (_c, c) = iced::futures::channel::mpsc::unbounded();
        let (_d, d) = iced::futures::channel::mpsc::unbounded();
        let model = test_model();
        let session_options = model
            .sessions
            .iter()
            .map(|s| SessionOption {
                id: s.id.clone(),
                label: s.name.clone(),
            })
            .collect();
        let user_options = model
            .accounts
            .iter()
            .map(|account| UserOption::Account {
                username: account.username.clone(),
                label: account.display_name.clone(),
            })
            .chain(std::iter::once(UserOption::Other {
                label: strings.other_user.to_owned(),
            }))
            .collect();
        DmApp {
            shell_events,
            tokens: tokens.clone(),
            iced_theme,
            strings,
            model,
            state_store: StateStore::new(std::env::temp_dir().join("foxycat-dm-test-state.toml")),
            greetd_tx,
            power_tx,
            greetd_slot: ChannelSlot::new(a),
            primary_slot: ChannelSlot::new(b),
            clock_slot: ChannelSlot::new(c),
            power_slot: ChannelSlot::new(d),
            background: load_background(&DmConfig::default(), &tokens),
            session_options,
            user_options,
            outputs: BTreeMap::new(),
            primary_name: None,
            windows: HashMap::new(),
            clock: DateSnapshot::default(),
            power_confirm: None,
            power_pending: None,
            power_error: None,
            prompt_input_id: iced::widget::Id::unique(),
            username_input_id: iced::widget::Id::unique(),
        }
    }

    fn output_snapshot(id: u32, name: &str, position: (i32, i32)) -> OutputSnapshot {
        OutputSnapshot {
            id,
            name: Some(name.to_owned()),
            logical_position: position,
        }
    }

    /// REQ: FR-DM-020 — one interactive surface is created on the primary
    /// output and background-only surfaces on all other outputs; primary
    /// changes move the interactive surface.
    #[test]
    fn windows_follow_primary_output_and_hotplug() {
        let mut app = test_app();
        app.outputs.insert(1, output_snapshot(1, "DP-1", (0, 0)));
        app.outputs
            .insert(2, output_snapshot(2, "HDMI-A-1", (1920, 0)));
        app.primary_name = Some("HDMI-A-1".to_owned());
        let _ = app.reconcile_windows();
        assert_eq!(app.windows.len(), 2);
        let roles: Vec<(u32, WindowRole)> = app
            .windows
            .values()
            .map(|target| (target.output_id, target.role))
            .collect();
        assert!(roles.contains(&(1, WindowRole::Background)));
        assert!(roles.contains(&(2, WindowRole::Interactive)));

        app.primary_name = Some("DP-1".to_owned());
        let _ = app.reconcile_windows();
        let roles: Vec<(u32, WindowRole)> = app
            .windows
            .values()
            .map(|target| (target.output_id, target.role))
            .collect();
        assert!(roles.contains(&(1, WindowRole::Interactive)));
        assert!(roles.contains(&(2, WindowRole::Background)));

        app.outputs.remove(&1);
        let _ = app.reconcile_windows();
        assert_eq!(app.windows.len(), 1);
        let target = app.windows.values().next().unwrap();
        assert_eq!(target.output_id, 2);
        assert_eq!(target.role, WindowRole::Interactive);
    }

    /// REQ: FR-DM-020 — without an IPC primary snapshot the origin output is
    /// preferred, then the first connected output.
    #[test]
    fn primary_fallback_origin_then_first() {
        let mut app = test_app();
        app.outputs.insert(7, output_snapshot(7, "DP-2", (1920, 0)));
        app.outputs.insert(9, output_snapshot(9, "DP-1", (0, 0)));
        assert_eq!(app.primary_output_id(), Some(9));
        app.outputs.remove(&9);
        assert_eq!(app.primary_output_id(), Some(7));
        app.outputs.clear();
        assert_eq!(app.primary_output_id(), None);
    }

    /// REQ: FR-DM-016, FR-DM-020 — layer settings use background/overlay
    /// templates with proper layers, anchors and keyboard interactivity.
    #[test]
    fn layer_settings_match_roles() {
        let background = surfaces::background_layer(OutputOption::GlobalName(1));
        assert_eq!(background.layer, Layer::Background);
        assert_eq!(background.anchor, Anchor::all());
        assert_eq!(background.exclusive_zone, None);
        assert_eq!(
            background.keyboard_interactivity,
            KeyboardInteractivity::None
        );
        let mut interactive = surfaces::overlay_layer(
            KeyboardInteractivity::Exclusive,
            OutputOption::GlobalName(1),
        );
        interactive.layer = foxycat_ui::shell::Layer::Top;
        assert_eq!(interactive.layer, Layer::Top);
        assert_eq!(
            interactive.keyboard_interactivity,
            KeyboardInteractivity::Exclusive
        );
    }

    /// REQ: FR-DM-018 — the clock subscription only emits when displayed text
    /// changes, avoiding idle full-surface redraws every second.
    #[test]
    fn clock_only_emits_when_displayed_text_changes() {
        let first = DateSnapshot {
            time: "12:34".to_owned(),
            date: "Monday, December 28, 2026".to_owned(),
        };
        assert_eq!(changed_clock(&first, first.clone()), None);
        let next_minute = DateSnapshot {
            time: "12:35".to_owned(),
            date: first.date.clone(),
        };
        assert_eq!(
            changed_clock(&first, next_minute.clone()),
            Some(next_minute)
        );
    }

    /// REQ: FR-DM-016 — the default theme background is a non-empty RGBA image
    /// with FoxyCat primary/secondary color influence.
    #[test]
    fn default_background_is_generated() {
        let tokens = FoxyTheme::default();
        let pixels = default_background_rgba(8, 4, &tokens);
        assert_eq!(pixels.len(), 8 * 4 * 4);
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| pixel[3] == 255)
        );
        let first = &pixels[..3];
        let last = &pixels[pixels.len() - 4..pixels.len() - 1];
        assert_ne!(first, last);
    }

    /// REQ: FR-DM-002, FR-DM-010 — app update handles greetd auth responses,
    /// sign-in, prompt input and cancel through the worker channel.
    #[test]
    fn update_handles_auth_flow_and_escape() {
        let mut app = test_app();
        let _ = app.update(Message::Greetd(WorkerEvent::Response(
            Response::AuthMessage {
                auth_message_type: AuthMessageType::Secret,
                auth_message: Some("Password:".to_owned()),
            },
        )));
        // No create_session was sent yet, so unexpected AuthMessage is ignored.
        assert!(matches!(app.model.phase, Phase::Idle));

        let _ = app.update(Message::SignIn);
        let _ = app.update(Message::Greetd(WorkerEvent::Response(
            Response::AuthMessage {
                auth_message_type: AuthMessageType::Secret,
                auth_message: Some("Password:".to_owned()),
            },
        )));
        assert!(matches!(app.model.phase, Phase::Prompt(_)));
        let _ = app.update(Message::PromptChanged("secret".to_owned()));
        assert_eq!(app.model.input, "secret");
        let _ = app.update(Message::PromptSubmit);
        assert_eq!(app.model.phase, Phase::AwaitingPost);
        assert!(app.model.input.is_empty());
        let _ = app.update(Message::Escape);
        assert_eq!(app.model.phase, Phase::Idle);

        let _ = app.update(Message::RequestPower(PowerAction::Restart));
        assert_eq!(app.power_confirm, Some(PowerAction::Restart));
        let _ = app.update(Message::Escape);
        assert_eq!(app.power_confirm, None);
        let _ = app.update(Message::RequestPower(PowerAction::Shutdown));
        let _ = app.update(Message::CancelPower);
        assert_eq!(app.power_confirm, None);

        let _ = app.update(Message::Greetd(WorkerEvent::ConnectionFailed(
            "GREETD_SOCK is not set".to_owned(),
        )));
        assert!(matches!(app.model.phase, Phase::Disconnected(_)));
        let _ = app.update(Message::RetryConnection);
        assert!(matches!(app.model.phase, Phase::Connecting));
    }
}
