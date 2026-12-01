//! Session state shared between the per-monitor applet instances.
//!
//! cosmic-panel runs one applet *process per output*, so everything in
//! `CaffeineApplet` is private to one monitor. This module is the only thing
//! the instances agree on: a declarative description of the session the user
//! asked for. Each instance watches it and reconciles its own inhibitors to
//! match - nobody owns the session, so unplugging a monitor cannot take it down.
//!
//! Deliberately separate from `crate::config`, which is about *user-authored*
//! settings: a commented RON template, strict field checking and validation.
//! This state is machine-written, lives under the XDG *state* root rather than
//! the config root, and must stay readable by older builds.

use cosmic::cosmic_config::{Config, ConfigGet, ConfigSet, CosmicConfigEntry, Error};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const SESSION_KEY: &str = "session";
pub const LID_KEY: &str = "lid";

/// What the user asked for, as a sum type.
///
/// Deliberately not `{ active: Option<_>, deadline: Option<_> }`: that shape
/// admits `active = Some(..)` with no deadline and vice versa, neither of which
/// means anything, and a hand-edited file can produce both.
///
/// `minutes` rides along so an adopting instance can label the session and keep
/// a non-preset duration visible in the menu.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum SharedSession {
    #[default]
    Off,
    Indefinite,
    /// `deadline_unix` is wall-clock seconds since the epoch. `Instant` has no
    /// epoch and is not serialisable, so it cannot cross a process boundary.
    Timed {
        minutes: u32,
        deadline_unix: u64,
    },
}

impl SharedSession {
    /// Whether this still describes a running session *right now*.
    ///
    /// A `Timed` whose deadline has passed is simply over. Expiry therefore
    /// needs no write: every instance reaches the same conclusion on its own.
    pub fn is_active(self) -> bool {
        match self {
            Self::Off => false,
            Self::Indefinite => true,
            Self::Timed { deadline_unix, .. } => remaining_until(deadline_unix).is_some(),
        }
    }

    /// Build a `Timed` (or `Indefinite`) that expires `minutes` from now.
    pub fn starting_now(minutes: Option<u32>) -> Self {
        let Some(minutes) = minutes else {
            return Self::Indefinite;
        };
        Self::Timed {
            minutes,
            // Saturating throughout: `duration_minutes` is user-authored and
            // only bounded below, so a huge preset must clamp to "very far
            // away" rather than wrap around to the past.
            deadline_unix: unix_now().saturating_add(u64::from(minutes).saturating_mul(60)),
        }
    }
}

/// Both shared keys. Stored as two independent files, never one struct:
/// timer expiry clears the session but must leave the lid inhibitor alone, and
/// one key per file makes each change a single atomic rename.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SharedState {
    pub session: SharedSession,
    pub lid: bool,
}

impl CosmicConfigEntry for SharedState {
    const VERSION: u64 = 1;

    /// Written key by key on purpose. The derive would do the same thing but
    /// present it as one atomic commit, which it is not.
    fn write_entry(&self, config: &Config) -> Result<(), Error> {
        config.set(SESSION_KEY, self.session)?;
        config.set(LID_KEY, self.lid)
    }

    /// A missing key is "never set", not a failure: `Error::is_err` is false for
    /// `NotFound` and `NoConfigDirectory`, so a first run yields `Ok(default)`.
    /// Anything that genuinely failed to parse is reported *and* left on disk -
    /// two instances must not take turns rewriting a file they disagree about.
    fn get_entry(config: &Config) -> Result<Self, (Vec<Error>, Self)> {
        let mut state = Self::default();
        let mut errors = Vec::new();
        match config.get_local::<SharedSession>(SESSION_KEY) {
            Ok(session) => state.session = session,
            Err(err) if err.is_err() => errors.push(err),
            Err(_) => {}
        }
        match config.get_local::<bool>(LID_KEY) {
            Ok(lid) => state.lid = lid,
            Err(err) if err.is_err() => errors.push(err),
            Err(_) => {}
        }
        if errors.is_empty() {
            Ok(state)
        } else {
            Err((errors, state))
        }
    }

    /// Reports a key only when its value actually moved.
    ///
    /// This is the echo contract the whole design leans on: our own write comes
    /// back as a change event, and if an unchanged value were reported, every
    /// instance would re-derive its session from its own notifications.
    /// A key that fails to parse leaves `self` untouched, so a corrupt file is
    /// inert rather than destructive.
    fn update_keys<T: AsRef<str>>(
        &mut self,
        config: &Config,
        changed_keys: &[T],
    ) -> (Vec<Error>, Vec<&'static str>) {
        let mut errors = Vec::new();
        let mut changed = Vec::new();
        for key in changed_keys {
            match key.as_ref() {
                SESSION_KEY => match config.get_local::<SharedSession>(SESSION_KEY) {
                    Ok(session) if session != self.session => {
                        self.session = session;
                        changed.push(SESSION_KEY);
                    }
                    Err(err) if err.is_err() => errors.push(err),
                    _ => {}
                },
                LID_KEY => match config.get_local::<bool>(LID_KEY) {
                    Ok(lid) if lid != self.lid => {
                        self.lid = lid;
                        changed.push(LID_KEY);
                    }
                    Err(err) if err.is_err() => errors.push(err),
                    _ => {}
                },
                _ => {}
            }
        }
        (errors, changed)
    }
}

/// Handle on the shared state file, under the XDG *state* root.
#[derive(Clone, Debug)]
pub struct SessionStore {
    config: Config,
}

impl SessionStore {
    /// The state root, not the config root.
    ///
    /// Under Flatpak this is a *host* path, and the manifest has to say so.
    /// libcosmic's `get_state_dir` sees `FLATPAK_ID`, looks for
    /// `HOST_XDG_STATE_HOME` - which flatpak does not set - and falls back to
    /// `$HOME/.local/state`, deliberately bypassing the sandbox's own
    /// `XDG_STATE_HOME`. Ungranted, that path is a tmpfs private to each
    /// sandbox instance, and the failure is **silent**: `create_dir_all`
    /// succeeds on tmpfs, so this returns `Ok`, nothing surfaces an error, and
    /// every panel quietly runs a session of its own.
    ///
    /// `finish-args` therefore carries `~/.local/state/cosmic:create`. `:create`
    /// rather than `:rw` because flatpak ignores a `:rw` grant for a directory
    /// the host does not have yet, which puts a fresh install straight back on
    /// the tmpfs. Pinned by a test in `tests/unit/session.rs`.
    pub fn new(id: &str) -> Result<Self, String> {
        Config::new_state(id, SharedState::VERSION)
            .map(|config| Self { config })
            .map_err(|err| err.to_string())
    }

    #[cfg(test)]
    fn with_root(id: &str, root: &Path) -> Result<Self, String> {
        Config::with_custom_path(id, SharedState::VERSION, root.to_path_buf())
            .map(|config| Self { config })
            .map_err(|err| err.to_string())
    }

    pub fn write_session(&self, session: SharedSession) -> Result<(), String> {
        self.config
            .set(SESSION_KEY, session)
            .map_err(|err| err.to_string())
    }

    pub fn write_lid(&self, lid: bool) -> Result<(), String> {
        self.config.set(LID_KEY, lid).map_err(|err| err.to_string())
    }
}

/// Seconds since the epoch, or 0 if the clock is before it.
///
/// A wrong clock should degrade, not panic.
pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// How long is left until `deadline_unix`, or `None` once it has passed.
pub fn remaining_until(deadline_unix: u64) -> Option<Duration> {
    let seconds = deadline_unix.checked_sub(unix_now())?;
    (seconds > 0).then(|| Duration::from_secs(seconds))
}

#[cfg(test)]
#[path = "../tests/unit/session.rs"]
pub(crate) mod tests;
