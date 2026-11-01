use std::borrow::Cow;
use std::os::fd::OwnedFd;
use std::time::{Duration, Instant};

use crate::config::{Settings, SettingsStore};
use crate::fl;
use crate::session::{remaining_until, SessionStore, SharedSession, SharedState};
use cosmic::app::Core;
use cosmic::cosmic_config::CosmicConfigEntry;
use cosmic::cosmic_theme::Spacing;
use cosmic::iced::platform_specific::shell::wayland::commands::popup::{destroy_popup, get_popup};
use cosmic::iced::window::Id;
use cosmic::iced::{Subscription, Task};
use cosmic::widget::{divider, mouse_area, settings, text, toggler, Column};
use cosmic::Element;
use zbus::blocking::connection::Builder as ConnectionBuilder;
use zbus::blocking::Connection;
use zbus::zvariant::OwnedFd as ZbusFd;

const ID: &str = "com.github.codevardhan.caffeine-applet";
const ON: &str = "com.github.codevardhan.caffeine-applet.On";
const OFF: &str = "com.github.codevardhan.caffeine-applet.Off";

/// The `who`/`why` an inhibitor is registered under.
///
/// Not user-facing text and **not translatable**: `peer_holds` matches on these
/// exact bytes to decide whether another monitor's instance is still alive, and
/// two instances running under different locales would stop recognising each
/// other. Changing one means every instance must change at once.
const INHIBITOR_WHO: &str = "Caffeine Applet";
const SESSION_WHY: &str = "Caffeine session active";
const LID_WHY: &str = "Keep awake with lid closed";

/// How long a caffeine session should stay active for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaffeineDuration {
    Minutes(u32),
    Indefinite,
}

impl CaffeineDuration {
    /// Rust picks the unit; Fluent picks the plural form. Languages with more
    /// than English's two plural categories are handled by the `.ftl` alone.
    fn label(self) -> String {
        match self {
            Self::Minutes(minutes) if minutes % 60 == 0 => {
                let hours: u32 = minutes / 60;
                fl!("duration-hours", hours = hours)
            }
            Self::Minutes(minutes) => fl!("duration-minutes", minutes = minutes),
            Self::Indefinite => fl!("duration-indefinite"),
        }
    }

    fn duration(self) -> Option<Duration> {
        match self {
            Self::Minutes(minutes) => Some(Duration::from_secs(u64::from(minutes) * 60)),
            Self::Indefinite => None,
        }
    }

    /// The shape the shared state wants: `None` means indefinite.
    fn minutes(self) -> Option<u32> {
        match self {
            Self::Minutes(minutes) => Some(minutes),
            Self::Indefinite => None,
        }
    }
}

/// Round up partial minutes so an active timer never reads zero early.
fn countdown(deadline: Instant, now: Instant) -> String {
    let remaining = deadline.saturating_duration_since(now);
    let seconds = remaining.as_secs();
    let minutes =
        seconds / 60 + u64::from(!seconds.is_multiple_of(60) || remaining.subsec_nanos() != 0);
    fl!("countdown-minutes", minutes = minutes)
}

/// Inline diagnostic text, padded to line up with the rows above it.
fn error_row<'a>(message: impl Into<Cow<'a, str>> + 'a) -> Element<'a, Message> {
    cosmic::applet::padded_control(text::body(message)).into()
}

#[derive(Default)]
pub struct CaffeineApplet {
    core: Core,
    config: Option<SettingsStore>,
    settings: Settings,
    config_error: Option<String>,
    popup: Option<Id>,
    inhibit_fd: Option<OwnedFd>,
    screensaver_inhibit: Option<ScreenSaverInhibit>,
    inhibit_error: Option<String>,
    lid_inhibit_fd: Option<OwnedFd>,
    lid_inhibit_error: Option<String>,
    active_choice: Option<CaffeineDuration>,
    deadline: Option<Instant>,
    /// Shared across every monitor's applet process. `None` if it could not be
    /// opened, in which case this instance simply runs unsynced.
    state: Option<SessionStore>,
    sync_error: Option<String>,
    /// What we last wrote, so our own change event can be ignored. Without it
    /// the echo re-derives `deadline` from a second-truncated value and nudges
    /// the countdown every time the user toggles.
    last_written: Option<SharedSession>,
    /// Whether the first shared-state update has been seen. Until it has, an
    /// "active" state may just be a leftover from the previous login.
    adopted: bool,
}

#[derive(Clone, Debug)]
pub enum Message {
    PopupClosed(Id),
    TogglePopup,
    Enable(CaffeineDuration),
    Disable,
    ToggleInhibit,
    ToggleLidInhibit(bool),
    Tick,
    /// The shared state changed, here or in another monitor's instance.
    /// Carries a `Result` because `cosmic_config::Update` is not `Clone`.
    SharedUpdate(Result<SharedState, String>),
}

/// Whether a shared state claiming an active session should be adopted.
///
/// Pure so the decision is testable without a bus. The startup case is the
/// whole reason this exists: the state file outlives the login session, so a
/// fresh instance reading "active" must find out whether anyone still holds the
/// inhibitor before re-acquiring it. Later updates are trustworthy by
/// construction - a change event means a live peer just wrote the file.
fn should_adopt(first_update: bool, incoming_active: bool, peer_alive: bool) -> bool {
    !first_update || !incoming_active || peer_alive
}

/// Whether any live process still holds one of our logind inhibitors.
///
/// The fd dies with the process, so this cannot be fooled by a crash or a
/// logout. Matches on `who`/`why` rather than pid because every Flatpak
/// instance gets its own PID namespace.
///
/// A failure here answers "no". Guessing "yes" would re-acquire an inhibitor
/// nobody asked for, which is the one outcome this gate exists to prevent.
fn peer_holds(why: &str) -> bool {
    // Timed like `acquire_screensaver_inhibit`: zbus defaults to *no* method
    // timeout and this runs on the UI thread, so a wedged logind would
    // otherwise hang the panel.
    let Ok(conn) = ConnectionBuilder::system()
        .and_then(|builder| builder.method_timeout(SCREENSAVER_TIMEOUT).build())
    else {
        return false;
    };
    let Ok(reply) = conn.call_method(
        Some("org.freedesktop.login1"),
        "/org/freedesktop/login1",
        Some("org.freedesktop.login1.Manager"),
        "ListInhibitors",
        &(),
    ) else {
        return false;
    };
    let Ok(rows) = reply
        .body()
        .deserialize::<Vec<(String, String, String, String, u32, u32)>>()
    else {
        return false;
    };
    rows.iter()
        .any(|(_, who, reason, _, _, _)| who == INHIBITOR_WHO && reason == why)
}

/// Ask logind for an idle+sleep inhibit lock.
/// Returns an `OwnedFd` — the inhibit stays active as long as this fd is open.
fn acquire_inhibit() -> Result<OwnedFd, Box<dyn std::error::Error>> {
    let conn = Connection::system()?;
    let reply: ZbusFd = conn
        .call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1",
            Some("org.freedesktop.login1.Manager"),
            "Inhibit",
            &("idle:sleep", INHIBITOR_WHO, SESSION_WHY, "block"),
        )?
        .body()
        .deserialize()?;

    Ok(reply.into())
}

/// Prevent logind from suspending the system or reacting to a lid close.
fn acquire_lid_inhibit() -> Result<OwnedFd, Box<dyn std::error::Error>> {
    let conn = Connection::system()?;
    let reply: ZbusFd = conn
        .call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1",
            Some("org.freedesktop.login1.Manager"),
            "Inhibit",
            &("sleep:handle-lid-switch", INHIBITOR_WHO, LID_WHY, "block"),
        )?
        .body()
        .deserialize()?;

    Ok(reply.into())
}

const SCREENSAVER_NAME: &str = "org.freedesktop.ScreenSaver";
/// cosmic-idle serves the interface at both paths; other desktops serve one.
const SCREENSAVER_PATHS: [&str; 2] = ["/org/freedesktop/ScreenSaver", "/ScreenSaver"];
/// zbus defaults to *no* method timeout, and these calls run on the UI thread,
/// so a wedged screensaver service would otherwise hang the whole panel.
const SCREENSAVER_TIMEOUT: Duration = Duration::from_secs(5);

/// A live `org.freedesktop.ScreenSaver` inhibit.
///
/// Owns its bus connection on purpose: cosmic-idle watches `NameOwnerChanged`
/// and discards every inhibitor belonging to a unique bus name that disappears,
/// so closing this connection releases the inhibit even if `UnInhibit` fails or
/// we are killed before `Drop` runs. Deliberately not `Clone` — a clone's drop
/// would retire a cookie the original still believes it holds.
#[derive(Debug)]
struct ScreenSaverInhibit {
    conn: Connection,
    cookie: u32,
    /// Whichever of `SCREENSAVER_PATHS` answered, so `UnInhibit` goes back to
    /// the same object.
    path: &'static str,
}

impl Drop for ScreenSaverInhibit {
    fn drop(&mut self) {
        // Best effort: `conn` is dropped immediately after this returns and the
        // resulting disconnect releases the inhibit anyway.
        if let Err(err) = self.conn.call_method(
            Some(SCREENSAVER_NAME),
            self.path,
            Some(SCREENSAVER_NAME),
            "UnInhibit",
            &(self.cookie,),
        ) {
            eprintln!(
                "Failed to release the screensaver inhibit (closing the bus connection instead): {err}"
            );
        }
    }
}

/// Ask the session's screensaver service to suppress blanking, locking and sleep.
///
/// On COSMIC this is the call that actually does the work: cosmic-idle knows
/// nothing about logind inhibitors, but one screensaver inhibit makes it tear
/// down the idle timers behind screen-off, auto-lock and auto-suspend alike.
fn acquire_screensaver_inhibit() -> Result<ScreenSaverInhibit, Box<dyn std::error::Error>> {
    let conn = ConnectionBuilder::session()?
        .method_timeout(SCREENSAVER_TIMEOUT)
        .build()?;

    let mut last_err = None;
    for path in SCREENSAVER_PATHS {
        match conn.call_method(
            Some(SCREENSAVER_NAME),
            path,
            Some(SCREENSAVER_NAME),
            "Inhibit",
            &(INHIBITOR_WHO, SESSION_WHY),
        ) {
            Ok(reply) => {
                let cookie: u32 = reply.body().deserialize()?;
                return Ok(ScreenSaverInhibit { conn, cookie, path });
            }
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.expect("SCREENSAVER_PATHS is never empty").into())
}

impl cosmic::Application for CaffeineApplet {
    type Executor = cosmic::SingleThreadExecutor;
    type Flags = ();
    type Message = Message;
    const APP_ID: &'static str = ID;

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    fn init(
        core: Core,
        _flags: Self::Flags,
    ) -> (Self, cosmic::Task<cosmic::Action<Self::Message>>) {
        let mut window = CaffeineApplet {
            core,
            ..Default::default()
        };
        match SettingsStore::new(ID, 1) {
            Ok(config) => {
                window.config = Some(config);
                window.reload_settings();
            }
            Err(err) => {
                window.config_error = Some(fl!("error-open-settings", error = err));
            }
        }
        // Failing here is survivable: this instance simply runs unsynced, which
        // is exactly how the applet behaved before cross-monitor sync existed.
        match SessionStore::new(ID) {
            Ok(state) => window.state = Some(state),
            Err(err) => window.sync_error = Some(fl!("error-sync", error = err)),
        }
        (window, Task::none())
    }

    fn on_close_requested(&self, id: Id) -> Option<Message> {
        Some(Message::PopupClosed(id))
    }

    fn update(&mut self, message: Self::Message) -> cosmic::Task<cosmic::Action<Self::Message>> {
        match message {
            Message::PopupClosed(id) => {
                if self.popup == Some(id) {
                    self.popup = None;
                }
            }
            Message::TogglePopup => {
                if self.popup.is_none() {
                    self.reload_settings();
                }
                return if let Some(id) = self.popup.take() {
                    destroy_popup(id)
                } else {
                    let new_id = Id::unique();
                    self.popup = Some(new_id);
                    get_popup(self.core.applet.get_popup_settings(
                        self.core.main_window_id().unwrap(),
                        new_id,
                        None,
                        None,
                        None,
                    ))
                };
            }
            Message::Enable(choice) => {
                if !self.enable(choice) {
                    return Task::none();
                }
                self.publish_session(SharedSession::starting_now(choice.minutes()));
                if let Some(id) = self.popup.take() {
                    return destroy_popup(id);
                }
            }
            Message::Disable => {
                self.disable();
                self.publish_session(SharedSession::Off);
                if let Some(id) = self.popup.take() {
                    return destroy_popup(id);
                }
            }
            Message::ToggleInhibit => {
                if self.is_active() {
                    self.disable();
                    self.publish_session(SharedSession::Off);
                } else {
                    self.reload_settings();
                    let choice = self.default_choice();
                    if self.enable(choice) {
                        self.publish_session(SharedSession::starting_now(choice.minutes()));
                    }
                }
            }
            Message::ToggleLidInhibit(enabled) => {
                // Past the settings gate on purpose: an instance with the
                // feature off must not publish a switch it will not honour.
                if enabled && !self.settings.dangerous_enable_closed_lid_control {
                    return Task::none();
                }
                self.reconcile_lid(enabled);
                self.publish_lid(enabled);
            }
            Message::Tick => {
                if let Some(deadline) = self.deadline {
                    if Instant::now() >= deadline {
                        // Deliberately no write: the deadline is absolute, so
                        // every instance reaches "expired" on its own. Writing
                        // here would race N instances against each other once a
                        // second for no gain.
                        self.disable();
                    }
                }
            }
            Message::SharedUpdate(update) => {
                let first_update = !self.adopted;
                self.adopted = true;
                let shared = match update {
                    Ok(shared) => {
                        self.sync_error = None;
                        shared
                    }
                    // A corrupt file arrives carrying a *default*, shaped
                    // exactly like a healthy "session off". Acting on it would
                    // turn Caffeine off on every monitor at once, so report it
                    // and keep what we have.
                    Err(err) => {
                        self.sync_error = Some(fl!("error-sync", error = err));
                        return Task::none();
                    }
                };
                // Our own write echoes back. Reconciling it would re-derive the
                // deadline from a second-truncated value and jitter the
                // countdown on every toggle. Scoped to the session alone: the
                // two keys change independently, so a peer's lid change arrives
                // carrying the session value we last wrote, and bailing out of
                // the whole update here would drop it.
                let session_is_our_echo = self.last_written == Some(shared.session);
                // The state file outlives the login session, so "on" in the very
                // first update may be yesterday's leftover. `&&` short-circuits,
                // so the bus round trip only happens in the one case whose
                // answer `should_adopt` actually reads - panel startup never
                // blocks on logind.
                let session_active = shared.session.is_active();
                let session_alive = !session_is_our_echo
                    && first_update
                    && session_active
                    && peer_holds(SESSION_WHY);
                if !session_is_our_echo && should_adopt(first_update, session_active, session_alive)
                {
                    self.reconcile_session(shared.session);
                }
                // Gated separately, against the lid inhibitor's own reason
                // string. Sharing the session's answer would let a stale `lid:
                // true` open a lid inhibitor at login purely because some peer
                // happened to be running a session - and the settings file
                // promises this switch never activates on its own.
                let lid_alive = first_update
                    && shared.lid
                    && self.settings.dangerous_enable_closed_lid_control
                    && peer_holds(LID_WHY);
                if should_adopt(first_update, shared.lid, lid_alive) {
                    self.reconcile_lid(shared.lid);
                }
            }
        }
        Task::none()
    }

    fn subscription(&self) -> Subscription<Self::Message> {
        // `config_state_subscription`, not `config_subscription`: the latter
        // hardcodes `is_state: false` and would watch the config root while we
        // write to the state root - a silent no-op. Always on, so the watcher
        // survives the countdown timer being started and stopped: `batch`
        // concatenates recipes and iced diffs them by hash, so only the timer
        // half changes identity.
        let mut subscriptions = vec![cosmic::cosmic_config::config_state_subscription::<
            _,
            SharedState,
        >(
            std::any::TypeId::of::<SharedState>(),
            Cow::Borrowed(ID),
            SharedState::VERSION,
        )
        .map(|update| {
            // Mapped here because `cosmic_config::Update` is not `Clone` and
            // `Message` is. Only genuine parse failures are surfaced: `NotFound`
            // is a first run, not a fault.
            Message::SharedUpdate(match update.errors.iter().find(|err| err.is_err()) {
                Some(err) => Err(err.to_string()),
                None => Ok(update.config),
            })
        })];
        if self.deadline.is_some() {
            subscriptions
                .push(cosmic::iced::time::every(Duration::from_secs(1)).map(|_| Message::Tick));
        }
        Subscription::batch(subscriptions)
    }

    fn view(&self) -> Element<'_, Self::Message> {
        let icon = if self.is_active() || self.lid_inhibit_fd.is_some() {
            ON
        } else {
            OFF
        };
        // `icon_button` gives us the exact same geometry, symbolic recolor and
        // `Button::AppletIcon` styling the official applets use. The button only
        // captures left-click, so right-click falls through to the `mouse_area`.
        mouse_area(
            self.core
                .applet
                .icon_button(icon)
                .on_press(Message::ToggleInhibit),
        )
        .on_right_press(Message::TogglePopup)
        .into()
    }

    fn view_window(&self, _id: Id) -> Element<'_, Self::Message> {
        self.core.applet.popup_container(self.menu_content()).into()
    }

    fn style(&self) -> Option<cosmic::iced::theme::Style> {
        Some(cosmic::applet::style())
    }
}

impl CaffeineApplet {
    fn reload_settings(&mut self) {
        let Some(config) = &self.config else { return };
        match Settings::load(config) {
            Ok(settings) => {
                if !settings.dangerous_enable_closed_lid_control {
                    self.lid_inhibit_fd = None;
                    self.lid_inhibit_error = None;
                }
                self.settings = settings;
                self.config_error = None;
            }
            Err(err) => {
                self.config_error = Some(fl!("error-load-settings", error = err));
            }
        }
    }

    fn default_choice(&self) -> CaffeineDuration {
        self.settings
            .default_duration_minutes
            .map_or(CaffeineDuration::Indefinite, CaffeineDuration::Minutes)
    }

    fn choices(&self) -> Vec<CaffeineDuration> {
        let mut choices: Vec<_> = self
            .settings
            .duration_minutes
            .iter()
            .copied()
            .map(CaffeineDuration::Minutes)
            .collect();
        // Editing presets must not hide a session that is already running.
        if let Some(choice @ CaffeineDuration::Minutes(_)) = self.active_choice {
            if !choices.contains(&choice) {
                choices.insert(0, choice);
            }
        }
        choices.push(CaffeineDuration::Indefinite);
        choices
    }

    fn choice_label(&self, choice: CaffeineDuration, now: Instant) -> String {
        if self.active_choice != Some(choice) {
            return choice.label();
        }
        match self.deadline {
            Some(deadline) => fl!(
                "choice-active-timed",
                label = choice.label(),
                remaining = countdown(deadline, now)
            ),
            None => fl!("choice-active-indefinite", label = choice.label()),
        }
    }

    fn finish_lid_inhibit(&mut self, result: Result<OwnedFd, Box<dyn std::error::Error>>) {
        match result {
            Ok(fd) => {
                self.lid_inhibit_fd = Some(fd);
                self.lid_inhibit_error = None;
            }
            Err(err) => {
                let error = err.to_string();
                eprintln!("Failed to keep the system awake with lid closed: {error}");
                self.lid_inhibit_error = Some(error);
            }
        }
    }

    /// True while a Caffeine session holds at least one of its main inhibitors.
    /// The two are acquired and released together, so in practice they agree;
    /// the `||` keeps the UI honest if that ever stops being true.
    fn is_active(&self) -> bool {
        self.inhibit_fd.is_some() || self.screensaver_inhibit.is_some()
    }

    fn finish_screensaver_inhibit(
        &mut self,
        result: Result<ScreenSaverInhibit, Box<dyn std::error::Error>>,
    ) {
        match result {
            Ok(inhibit) => {
                self.screensaver_inhibit = Some(inhibit);
                self.inhibit_error = None;
            }
            Err(err) => {
                eprintln!("Failed to inhibit the screensaver (is cosmic-idle running?): {err}");
                self.inhibit_error = Some(fl!("error-screensaver", error = err.to_string()));
            }
        }
    }

    /// Take the inhibit locks unless this instance already holds them.
    /// Returns `false` if the session could not be started.
    ///
    /// Two mechanisms, acquired and released together:
    ///   * logind `idle:sleep` — portable, blocks suspend requested from
    ///     elsewhere, and is the only thing that works off COSMIC. Fatal.
    ///   * `org.freedesktop.ScreenSaver` — the only thing cosmic-idle listens
    ///     to, so it is what actually stops blanking, locking and suspending on
    ///     COSMIC. Optional: other desktops may not offer it and a logind-only
    ///     session is still worth having, so a failure degrades with a warning
    ///     rather than aborting.
    ///
    /// The early-out is what makes re-applying a session free, so reconciling
    /// to a state we are already in touches no bus at all.
    fn acquire_if_needed(&mut self) -> bool {
        if self.is_active() {
            return true;
        }
        match acquire_inhibit() {
            Ok(fd) => {
                self.inhibit_fd = Some(fd);
                self.inhibit_error = None;
            }
            Err(err) => {
                eprintln!("Failed to acquire inhibit lock (is logind/elogind running?): {err}");
                self.inhibit_error = Some(fl!("error-start-session", error = err.to_string()));
                return false;
            }
        }
        self.finish_screensaver_inhibit(acquire_screensaver_inhibit());
        true
    }

    /// Start (or re-aim) a session the *user* just asked for, so the deadline
    /// is `now + duration`. Reconciling must not use this; see
    /// `reconcile_session`.
    fn enable(&mut self, choice: CaffeineDuration) -> bool {
        if !self.acquire_if_needed() {
            return false;
        }
        self.active_choice = Some(choice);
        self.deadline = choice.duration().map(|d| Instant::now() + d);
        true
    }

    /// Bring this instance's inhibitors in line with the shared state.
    ///
    /// Idempotent, and it must never call `enable`: that recomputes the
    /// deadline as `now + duration`, so every echo would push it forward by a
    /// full session. Deriving from the absolute `deadline_unix` is stable no
    /// matter how many times the same state is applied.
    fn reconcile_session(&mut self, shared: SharedSession) {
        let (choice, deadline) = match shared {
            SharedSession::Off => {
                self.disable();
                return;
            }
            SharedSession::Indefinite => (CaffeineDuration::Indefinite, None),
            SharedSession::Timed {
                minutes,
                deadline_unix,
            } => {
                // An expired deadline is a leftover, not a session. Clearing it
                // here rather than arming it and waiting for a `Tick` keeps the
                // icon honest even if the timer never starts.
                let Some(remaining) = remaining_until(deadline_unix) else {
                    self.disable();
                    return;
                };
                // `Instant: Add<Duration>` panics on overflow, and a
                // hand-edited file can hold `u64::MAX`.
                let Some(deadline) = Instant::now().checked_add(remaining) else {
                    self.disable();
                    return;
                };
                (CaffeineDuration::Minutes(minutes), Some(deadline))
            }
        };
        if !self.acquire_if_needed() {
            return;
        }
        self.active_choice = Some(choice);
        self.deadline = deadline;
    }

    /// Mirror the shared lid switch. Gated on this instance's own setting so an
    /// in-flight settings change can never produce a surprise lid inhibitor.
    fn reconcile_lid(&mut self, lid: bool) {
        if lid {
            if self.settings.dangerous_enable_closed_lid_control && self.lid_inhibit_fd.is_none() {
                self.finish_lid_inhibit(acquire_lid_inhibit());
            }
        } else {
            self.lid_inhibit_fd = None;
            self.lid_inhibit_error = None;
        }
    }

    /// Publish the session every other monitor should reconcile to.
    ///
    /// Always called *after* the local change has been applied: a disk error
    /// must never make the user's click fail.
    fn publish_session(&mut self, session: SharedSession) {
        // Recorded even if the write fails, so a retry that succeeds later
        // cannot be mistaken for a peer's change.
        self.last_written = Some(session);
        let Some(state) = &self.state else { return };
        self.sync_error = state
            .write_session(session)
            .err()
            .map(|err| fl!("error-sync", error = err));
    }

    fn publish_lid(&mut self, lid: bool) {
        let Some(state) = &self.state else { return };
        self.sync_error = state
            .write_lid(lid)
            .err()
            .map(|err| fl!("error-sync", error = err));
    }

    /// Drop both inhibitors. `ScreenSaverInhibit::drop` sends `UnInhibit`;
    /// closing its connection is the backstop if that call fails.
    fn disable(&mut self) {
        self.inhibit_fd = None;
        self.screensaver_inhibit = None;
        self.inhibit_error = None;
        self.active_choice = None;
        self.deadline = None;
        // A timer expiring reaches here without writing anything, so what we
        // last wrote is no longer what we are doing. Clearing it keeps echo
        // suppression from swallowing a peer's later re-enable.
        self.last_written = None;
    }

    fn menu_content(&self) -> Element<'_, Message> {
        let Spacing {
            space_none,
            space_xxs,
            space_s,
            ..
        } = cosmic::theme::spacing();

        // Each inner `Vec` is one logical group. Empty groups are dropped below,
        // then survivors are joined with one divider between each adjacent pair.
        // That makes a leading, trailing or doubled divider structurally
        // impossible, whichever conditional sections happen to be present.
        let mut sections: Vec<Vec<Element<'_, Message>>> = Vec::new();

        // 1. Duration presets: a radio-like group. Always non-empty, because
        //    `choices()` always appends `Indefinitely`.
        let now = Instant::now();
        sections.push(
            self.choices()
                .into_iter()
                .map(|choice| {
                    let selected = self.active_choice == Some(choice);
                    cosmic::applet::menu_button(text::body(self.choice_label(choice, now)))
                        // `ListItem` now carries its own corner radii; `[0.0; 4]`
                        // is what it hardcoded before, and matches `AppletMenu`'s
                        // `radius_0` so the selected row keeps the same geometry.
                        .class(if selected {
                            cosmic::theme::Button::ListItem([0.0; 4])
                        } else {
                            cosmic::theme::Button::AppletMenu
                        })
                        .selected(selected)
                        .on_press(Message::Enable(choice))
                        .into()
                })
                .collect(),
        );

        // 2. Terminal action. Identical `menu_button` geometry to the durations
        //    above, so without a rule it reads as one more duration option.
        if self.is_active() {
            sections.push(vec![cosmic::applet::menu_button(text::body(fl!(
                "end-session"
            )))
            .on_press(Message::Disable)
            .into()]);
        }

        // 3. A persistent setting rather than a one-shot action, and a
        //    `padded_control` with no hover affordance. The rule signals that
        //    this row does not behave like the buttons above it.
        if self.settings.dangerous_enable_closed_lid_control {
            sections.push(vec![cosmic::applet::padded_control(settings::item(
                fl!("lid-control"),
                cosmic::widget::container(
                    toggler(self.lid_inhibit_fd.is_some()).on_toggle(Message::ToggleLidInhibit),
                ),
            ))
            .into()]);
        }

        // 4. Diagnostics, kept as one section so two simultaneous errors are not
        //    split by a rule. Pushed unconditionally; the filter below drops it
        //    when empty, so the guards are never duplicated.
        let mut errors: Vec<Element<'_, Message>> = Vec::new();
        if let Some(error) = &self.inhibit_error {
            errors.push(error_row(error.as_str()));
        }
        if self.settings.dangerous_enable_closed_lid_control {
            if let Some(error) = &self.lid_inhibit_error {
                errors.push(error_row(fl!("error-lid-control", error = error.as_str())));
            }
        }
        if let Some(error) = &self.config_error {
            errors.push(error_row(error.as_str()));
        }
        if let Some(error) = &self.sync_error {
            errors.push(error_row(error.as_str()));
        }
        sections.push(errors);

        // `menu_button`/`padded_control` already carry the horizontal menu
        // padding, so the column only needs the vertical inset.
        let mut list = Column::new().padding([space_xxs, space_none]);
        // `.filter()` MUST precede `.enumerate()` so the index counts
        // *surviving* sections; reversed, an empty section would take index 0
        // and let a leading divider through.
        for (index, section) in sections.into_iter().filter(|s| !s.is_empty()).enumerate() {
            if index > 0 {
                list = list.push(
                    cosmic::applet::padded_control(divider::horizontal::default())
                        .padding([space_xxs, space_s]),
                );
            }
            list = list.extend(section);
        }
        list.into()
    }
}

// Tests live in tests/unit/window.rs.
// #[path] lets Rust load them from there while keeping access to the
// private functions/fields above via `use super::*`.
#[cfg(test)]
#[path = "../tests/unit/window.rs"]
mod tests;
