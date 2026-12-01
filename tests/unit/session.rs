//! Unit tests for `src/session.rs`.
//!
//! Loaded by the `#[path]` declaration at the bottom of that file, so
//! `use super::*` reaches private items like `SessionStore::with_root` and the
//! `config` field.
//!
//! Nothing here touches D-Bus or the real XDG state root: every test gets its
//! own temp directory, the same pattern `src/config.rs` uses.
//!
//! Run with: cargo test

use super::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A `SessionStore` over a private temp root, deleted on drop.
///
/// `root` is kept so a second store can be opened over the same directory -
/// that is how these tests stand in for two applet processes without needing
/// two processes.
pub struct TestState {
    pub store: SessionStore,
    root: PathBuf,
}

impl TestState {
    pub fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "caffeine-session-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        let store = SessionStore::with_root("test.caffeine.session", &root).unwrap();
        Self { store, root }
    }

    /// A second handle on the same directory, standing in for another monitor's
    /// instance.
    pub fn peer(&self) -> SessionStore {
        SessionStore::with_root("test.caffeine.session", &self.root).unwrap()
    }

    fn key_path(&self, key: &str) -> PathBuf {
        self.root
            .join("cosmic")
            .join("test.caffeine.session")
            .join(format!("v{}", SharedState::VERSION))
            .join(key)
    }

    fn read(&self) -> SharedState {
        SharedState::get_entry(&self.store.config).expect("state should be readable")
    }
}

impl Drop for TestState {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Every variant has to survive the file, including the payload `Timed` carries.
/// Losing `minutes` would silently downgrade an adopting instance to a session
/// it cannot label.
#[test]
fn each_session_variant_round_trips() {
    let test = TestState::new();
    for session in [
        SharedSession::Off,
        SharedSession::Indefinite,
        SharedSession::Timed {
            minutes: 15,
            deadline_unix: 1_900_000_000,
        },
        SharedSession::Timed {
            minutes: u32::MAX,
            deadline_unix: u64::MAX,
        },
    ] {
        test.store.write_session(session).unwrap();
        assert_eq!(test.read().session, session, "{session:?}");
    }
    for lid in [true, false, true] {
        test.store.write_lid(lid).unwrap();
        assert_eq!(test.read().lid, lid);
    }
}

/// The first launch on a fresh machine reads a directory that does not exist.
/// `cosmic_config` reports that as `NotFound`, which `Error::is_err` deems not
/// an error - the whole first-run path depends on that, so pin it here rather
/// than rediscover it in the field.
#[test]
fn missing_state_file_reads_as_default_not_error() {
    let test = TestState::new();
    let state = SharedState::get_entry(&test.store.config)
        .expect("a missing state file is a default, not a failure");
    assert_eq!(state, SharedState::default());
    assert_eq!(state.session, SharedSession::Off);
    assert!(!state.lid);
    assert!(!test.key_path(SESSION_KEY).exists(), "must not self-create");
}

/// A hand-mangled file must surface as an error *and* still hand back a usable
/// default, so the caller can decide to keep its own state rather than adopt a
/// guess.
#[test]
fn corrupt_value_reports_error_and_keeps_default() {
    for contents in [
        "not RON at all",
        "Timed(minutes: -1, deadline_unix: 0)",
        "Timed(minutes: 15)",
        "Sideways",
        "",
    ] {
        let test = TestState::new();
        test.store.write_session(SharedSession::Indefinite).unwrap();
        std::fs::write(test.key_path(SESSION_KEY), contents).unwrap();

        let (errors, state) = SharedState::get_entry(&test.store.config)
            .expect_err(&format!("{contents:?} should not parse"));
        assert!(!errors.is_empty(), "{contents:?} must report why");
        assert_eq!(state, SharedState::default(), "{contents:?}");
        // Reporting must never repair: two instances that disagree about a
        // corrupt file must not take turns rewriting it.
        assert_eq!(
            std::fs::read_to_string(test.key_path(SESSION_KEY)).unwrap(),
            contents
        );
    }
}

/// The echo contract. Our own write comes back as a change event; if
/// `update_keys` reports a key whose value did not actually change, every
/// instance re-derives state on every notification, including its own.
#[test]
fn update_keys_reports_only_genuine_changes() {
    let test = TestState::new();
    let session = SharedSession::Timed {
        minutes: 30,
        deadline_unix: 1_900_000_000,
    };
    test.store.write_session(session).unwrap();
    test.store.write_lid(true).unwrap();

    let mut state = SharedState::default();
    let (errors, changed) = state.update_keys(&test.store.config, &[SESSION_KEY, LID_KEY]);
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(state.session, session);
    assert!(state.lid);
    assert!(changed.contains(&SESSION_KEY));
    assert!(changed.contains(&LID_KEY));

    // Same values again: nothing changed, so nothing is reported.
    let (errors, changed) = state.update_keys(&test.store.config, &[SESSION_KEY, LID_KEY]);
    assert!(errors.is_empty(), "{errors:?}");
    assert!(changed.is_empty(), "identical rewrite reported {changed:?}");

    // Only the key that moved is reported.
    test.store.write_session(SharedSession::Off).unwrap();
    let (_, changed) = state.update_keys(&test.store.config, &[SESSION_KEY, LID_KEY]);
    assert_eq!(changed, vec![SESSION_KEY]);
    assert_eq!(state.session, SharedSession::Off);
    assert!(state.lid, "lid must survive a session change");
}

/// This state is machine-written and must stay readable by an older build, so
/// unlike `Settings` it must *not* be `deny_unknown_fields`. A future field
/// added to `Timed` has to degrade, not blank the session out on every monitor
/// still running the old binary.
#[test]
fn unknown_fields_are_tolerated() {
    let test = TestState::new();
    std::fs::create_dir_all(test.key_path(SESSION_KEY).parent().unwrap()).unwrap();
    std::fs::write(
        test.key_path(SESSION_KEY),
        "Timed(minutes: 45, deadline_unix: 1900000000, snoozed: true)",
    )
    .unwrap();

    assert_eq!(
        test.read().session,
        SharedSession::Timed {
            minutes: 45,
            deadline_unix: 1_900_000_000,
        }
    );
}

/// Two keys means two files, so a timer expiring cannot disturb the lid switch.
/// If these ever collapse into one struct in one file, this fails.
#[test]
fn session_and_lid_are_independent_keys() {
    let test = TestState::new();
    test.store.write_lid(true).unwrap();
    let lid_file = std::fs::read(test.key_path(LID_KEY)).unwrap();

    test.store.write_session(SharedSession::Indefinite).unwrap();
    test.store.write_session(SharedSession::Off).unwrap();

    assert_eq!(std::fs::read(test.key_path(LID_KEY)).unwrap(), lid_file);
    assert!(test.read().lid);

    // And the converse.
    let session = SharedSession::Timed {
        minutes: 60,
        deadline_unix: 1_900_000_000,
    };
    test.store.write_session(session).unwrap();
    let session_file = std::fs::read(test.key_path(SESSION_KEY)).unwrap();
    test.store.write_lid(false).unwrap();
    assert_eq!(
        std::fs::read(test.key_path(SESSION_KEY)).unwrap(),
        session_file
    );
    assert_eq!(test.read().session, session);
}

/// The premise of the whole design: two independently opened handles on one
/// state root are one shared source of truth. Two handles rather than two
/// threads, because what we are standing in for is two *processes*.
#[test]
fn two_stores_over_one_root_see_each_others_writes() {
    let test = TestState::new();
    let peer = test.peer();

    peer.write_session(SharedSession::Indefinite).unwrap();
    assert_eq!(test.read().session, SharedSession::Indefinite);

    let session = SharedSession::Timed {
        minutes: 15,
        deadline_unix: 1_900_000_000,
    };
    test.store.write_session(session).unwrap();
    assert_eq!(
        SharedState::get_entry(&peer.config).unwrap().session,
        session
    );

    peer.write_session(SharedSession::Off).unwrap();
    assert_eq!(test.read().session, SharedSession::Off);
}

/// A peer's inotify watch can fire at any instant, including midway through our
/// write. Each key must therefore change by a single atomic rename. This is the
/// regression guard against switching to the `CosmicConfigEntry` derive, whose
/// `commit()` writes one file per field in a loop.
#[test]
fn concurrent_writes_always_leave_a_parseable_file() {
    let test = TestState::new();
    let written: Vec<SharedSession> = (0..4)
        .map(|n| SharedSession::Timed {
            minutes: n + 1,
            deadline_unix: 1_900_000_000 + u64::from(n),
        })
        .collect();

    let barrier = std::sync::Arc::new(std::sync::Barrier::new(5));
    let threads: Vec<_> = written
        .iter()
        .map(|session| {
            let store = test.peer();
            let barrier = barrier.clone();
            let session = *session;
            std::thread::spawn(move || {
                barrier.wait();
                for _ in 0..50 {
                    store.write_session(session).unwrap();
                }
            })
        })
        .collect();

    // Read while they race; every observation must be a whole value.
    barrier.wait();
    for _ in 0..200 {
        let state = test.read();
        assert!(
            state.session == SharedSession::Off || written.contains(&state.session),
            "torn or invented value: {:?}",
            state.session
        );
    }
    for thread in threads {
        thread.join().unwrap();
    }
    assert!(written.contains(&test.read().session));
}

/// Expiry is derived, never written: a `Timed` whose deadline has passed is
/// simply over, and every instance reaches that conclusion on its own. If
/// `is_active` needed a write, an instance that was asleep at the deadline
/// would come back believing the session is still running.
#[test]
fn a_past_deadline_is_inactive_without_anyone_writing_it() {
    assert!(!SharedSession::Off.is_active());
    assert!(SharedSession::Indefinite.is_active());
    assert!(SharedSession::Timed {
        minutes: 15,
        deadline_unix: unix_now() + 900,
    }
    .is_active());
    assert!(!SharedSession::Timed {
        minutes: 15,
        deadline_unix: unix_now() - 1,
    }
    .is_active());
}

/// `starting_now` is the only place a deadline is minted, and `remaining_until`
/// the only place one is read back. They have to agree, and neither may panic
/// on a value a hand-edited file can hold.
#[test]
fn starting_now_and_remaining_until_agree_and_saturate() {
    assert_eq!(SharedSession::starting_now(None), SharedSession::Indefinite);

    let SharedSession::Timed {
        minutes,
        deadline_unix,
    } = SharedSession::starting_now(Some(15))
    else {
        panic!("a duration must produce a Timed session");
    };
    assert_eq!(minutes, 15);
    let remaining = remaining_until(deadline_unix).expect("15 minutes out is still ahead of us");
    assert!(
        remaining > Duration::from_mins(14) && remaining <= Duration::from_mins(15),
        "{remaining:?}"
    );

    assert_eq!(remaining_until(unix_now() - 1), None);
    assert_eq!(remaining_until(0), None);
    assert!(remaining_until(u64::MAX).is_some());
    // u32::MAX minutes overflows u64 seconds only if nothing clamps; must not panic.
    assert!(SharedSession::starting_now(Some(u32::MAX)).is_active());
}

/// Where `Config::new_state` actually lands under Flatpak, relative to `$HOME`.
///
/// Not the sandbox's `XDG_STATE_HOME`: libcosmic's `get_state_dir` sees
/// `FLATPAK_ID`, looks for `HOST_XDG_STATE_HOME` (which flatpak does not set)
/// and then falls back to `$HOME/.local/state`, deliberately bypassing
/// `dirs::state_dir()`. The state root is therefore a *host* path, and the
/// sandbox only reaches it if the manifest says so.
const FLATPAK_STATE_ROOT: &str = ".local/state/cosmic";

/// Every `--filesystem=` value in the Flatpak manifest.
///
/// Splitting on quotes rather than parsing JSON: the grants are string literals
/// in a hand-maintained array, and one test does not justify a `serde_json`
/// dev-dependency.
fn filesystem_grants(manifest: &str) -> Vec<&str> {
    manifest
        .split('"')
        .filter_map(|token| token.strip_prefix("--filesystem="))
        .collect()
}

/// A grant's path and its modifier. Flatpak defaults to `rw` when none is given.
fn split_grant(grant: &str) -> (&str, &str) {
    match grant.rsplit_once(':') {
        Some((path, modifier @ ("ro" | "rw" | "create"))) => (path, modifier),
        _ => (grant, "rw"),
    }
}

/// Whether a grant's path contains the state root, i.e. is it or an ancestor.
fn covers_state_root(path: &str) -> bool {
    let Some(relative) = path.strip_prefix("~/") else {
        return false;
    };
    let relative = relative.trim_end_matches('/');
    FLATPAK_STATE_ROOT == relative || FLATPAK_STATE_ROOT.starts_with(&format!("{relative}/"))
}

/// The Flatpak build must be able to reach the shared state root on the host.
///
/// This is the one invariant in this module that no amount of in-process testing
/// can reach, and getting it wrong fails *silently*. Without a grant, `~/.local`
/// inside the sandbox is an unmounted tmpfs; `create_dir_all` succeeds there, so
/// `SessionStore::new` returns `Ok`, no `sync_error` is ever shown, and every
/// panel reads and writes its own private copy of the session. That shipped in
/// 0.1.3: the user sees three applets with three unrelated states and no hint as
/// to why.
///
/// `:create` and not `:rw` on purpose. Flatpak silently no-ops a `:rw` grant for
/// a directory that does not exist on the host yet, which drops straight back to
/// the tmpfs on any machine where no native COSMIC app has written state. Only
/// `:create` makes the directory and mounts it for real.
///
/// `--filesystem=xdg-state/...` is not an option: it is not a valid location,
/// which is the trap that makes this worth pinning down in a test.
#[test]
fn the_flatpak_manifest_grants_the_shared_state_root() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/com.github.codevardhan.caffeine-applet.json"
    );
    let manifest = std::fs::read_to_string(path).expect("the Flatpak manifest should be readable");
    let grants = filesystem_grants(&manifest);
    assert!(
        !grants.is_empty(),
        "no --filesystem grants found in {path}; has the manifest format changed?"
    );

    let covering: Vec<_> = grants
        .iter()
        .map(|grant| split_grant(grant))
        .filter(|(path, _)| covers_state_root(path))
        .collect();

    let (_, modifier) = covering.first().unwrap_or_else(|| {
        panic!(
            "the Flatpak manifest grants {grants:?}, none of which reaches ~/{FLATPAK_STATE_ROOT}. \
             Without it that path is a per-instance tmpfs inside the sandbox, the write succeeds, \
             nothing reports an error, and every panel runs an unsynced session of its own. \
             Add \"--filesystem=~/{FLATPAK_STATE_ROOT}:create\" to finish-args."
        )
    });
    assert_eq!(
        *modifier, "create",
        "the grant covering ~/{FLATPAK_STATE_ROOT} is :{modifier}, which flatpak silently ignores \
         when the host directory does not exist yet - leaving a fresh install back on the tmpfs. \
         It has to be :create."
    );
}
