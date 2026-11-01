//! Unit tests for `src/window.rs`.
//!
//! Loaded by the `#[path]` declaration at the bottom of that file, so
//! `use super::*` gives access to private items like `CaffeineDuration`,
//! `acquire_inhibit`, and the private fields of `CaffeineApplet`.
//!
//! Run with: cargo test
//! Ignored (logind-dependent) tests: cargo test -- --include-ignored

use super::*;
use std::fs::File;
/// Serialises every test that counts or looks up live logind inhibitors.
/// Without it they see each other's locks and the counts drift.
static INHIBITOR_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A stand-in inhibit fd that doesn't touch D-Bus/logind at all.
/// Lets us test `update()` state transitions for an "already active"
/// applet without a real system bus / logind session.
fn dummy_fd() -> OwnedFd {
    File::open("/dev/null")
        .expect("opening /dev/null should always succeed")
        .into()
}

/// Drive one message through `update` and discard the `Task` it returns.
///
/// Nothing here runs a COSMIC runtime, so there is no one to hand the `Task`
/// to. These tests assert on the state `update` leaves behind, never on the
/// work it schedules.
fn dispatch(app: &mut CaffeineApplet, message: Message) {
    drop(cosmic::Application::update(app, message));
}

/// An instant one second in the past, for deadlines that have already expired.
///
/// `checked_sub` rather than `-`: `Instant` has no guaranteed epoch, so on a
/// machine booted moments ago the subtraction can underflow.
fn a_second_ago() -> Instant {
    Instant::now()
        .checked_sub(Duration::from_secs(1))
        .expect("monotonic clock should be at least a second past its epoch")
}

//  CaffeineDuration::label ─

#[test]
fn label_minutes15() {
    assert_eq!(CaffeineDuration::Minutes(15).label(), "15 minutes");
}

#[test]
fn label_minutes30() {
    assert_eq!(CaffeineDuration::Minutes(30).label(), "30 minutes");
}

#[test]
fn label_hour1() {
    assert_eq!(CaffeineDuration::Minutes(60).label(), "1 hour");
}

/// The singular/plural split lives in the `.ftl`, not in Rust. These cover
/// both Fluent branches for each unit, and assert the absence of the
/// directionality isolation marks Fluent inserts around placeables by default.
#[test]
fn label_picks_fluent_plural_forms_without_isolation_marks() {
    assert_eq!(CaffeineDuration::Minutes(1).label(), "1 minute");
    assert_eq!(CaffeineDuration::Minutes(2).label(), "2 minutes");
    assert_eq!(CaffeineDuration::Minutes(120).label(), "2 hours");
    for label in [
        CaffeineDuration::Minutes(1).label(),
        CaffeineDuration::Minutes(120).label(),
    ] {
        assert!(
            !label.contains('\u{2068}') && !label.contains('\u{2069}'),
            "{label:?} still carries Fluent isolation marks"
        );
    }
}

#[test]
fn label_indefinite() {
    assert_eq!(CaffeineDuration::Indefinite.label(), "Indefinitely");
}

#[test]
fn labels_are_unique() {
    let mut labels: Vec<String> = CaffeineApplet::default()
        .choices()
        .iter()
        .map(|c| c.label())
        .collect();
    let original_len = labels.len();
    labels.sort_unstable();
    labels.dedup();
    assert_eq!(labels.len(), original_len, "duplicate label found");
}

//  CaffeineDuration::duration ─

#[test]
fn duration_minutes15_is_15_minutes() {
    assert_eq!(
        CaffeineDuration::Minutes(15).duration(),
        Some(Duration::from_mins(15))
    );
}

#[test]
fn duration_minutes30_is_30_minutes() {
    assert_eq!(
        CaffeineDuration::Minutes(30).duration(),
        Some(Duration::from_mins(30))
    );
}

#[test]
fn duration_hour1_is_60_minutes() {
    assert_eq!(
        CaffeineDuration::Minutes(60).duration(),
        Some(Duration::from_mins(60))
    );
}

#[test]
fn duration_indefinite_is_none() {
    assert_eq!(CaffeineDuration::Indefinite.duration(), None);
}

#[test]
fn only_indefinite_has_no_duration() {
    for choice in CaffeineApplet::default().choices() {
        let has_duration = choice.duration().is_some();
        assert_eq!(
            has_duration,
            choice != CaffeineDuration::Indefinite,
            "{choice:?} duration()-presence disagrees with Indefinite check"
        );
    }
}

#[test]
fn timed_durations_increase_with_choice_order() {
    let m15 = CaffeineDuration::Minutes(15).duration().unwrap();
    let m30 = CaffeineDuration::Minutes(30).duration().unwrap();
    let h1 = CaffeineDuration::Minutes(60).duration().unwrap();
    assert!(m15 < m30, "15 minutes should be shorter than 30 minutes");
    assert!(m30 < h1, "30 minutes should be shorter than 1 hour");
}

//  CaffeineApplet::default().choices() ─

#[test]
fn all_contains_four_unique_variants() {
    let all = CaffeineApplet::default().choices();
    assert_eq!(all.len(), 4);
    for (i, a) in all.iter().enumerate() {
        for (j, b) in all.iter().enumerate() {
            if i != j {
                assert_ne!(a, b, "ALL contains a duplicate variant");
            }
        }
    }
}

#[test]
fn all_contains_every_expected_variant() {
    let all = CaffeineApplet::default().choices();
    assert!(all.contains(&CaffeineDuration::Minutes(15)));
    assert!(all.contains(&CaffeineDuration::Minutes(30)));
    assert!(all.contains(&CaffeineDuration::Minutes(60)));
    assert!(all.contains(&CaffeineDuration::Indefinite));
}

//  CaffeineApplet::default ─

#[test]
fn default_applet_has_no_active_session() {
    let app = CaffeineApplet::default();
    assert!(app.popup.is_none());
    assert!(app.inhibit_fd.is_none());
    assert!(app.screensaver_inhibit.is_none());
    assert!(app.inhibit_error.is_none());
    assert!(!app.is_active());
    assert_eq!(app.active_choice, None);
    assert!(app.deadline.is_none());
}

//  update(): Message::PopupClosed ─

#[test]
fn popup_closed_clears_matching_id() {
    let id = Id::unique();
    let mut app = CaffeineApplet {
        popup: Some(id),
        ..Default::default()
    };

    dispatch(&mut app, Message::PopupClosed(id));

    assert!(app.popup.is_none());
}

#[test]
fn popup_closed_ignores_mismatched_id() {
    let open_id = Id::unique();
    let other_id = Id::unique();
    let mut app = CaffeineApplet {
        popup: Some(open_id),
        ..Default::default()
    };

    dispatch(&mut app, Message::PopupClosed(other_id));

    assert_eq!(app.popup, Some(open_id));
}

#[test]
fn popup_closed_on_already_closed_popup_is_noop() {
    let mut app = CaffeineApplet::default();
    let id = Id::unique();

    dispatch(&mut app, Message::PopupClosed(id));

    assert!(app.popup.is_none());
}

//  update(): Message::Disable ─

#[test]
fn disable_clears_active_session() {
    let mut app = CaffeineApplet {
        inhibit_fd: Some(dummy_fd()),
        active_choice: Some(CaffeineDuration::Minutes(60)),
        deadline: Some(Instant::now() + Duration::from_secs(60)),
        ..Default::default()
    };

    dispatch(&mut app, Message::Disable);

    assert!(app.inhibit_fd.is_none());
    assert!(app.screensaver_inhibit.is_none());
    assert!(!app.is_active());
    assert_eq!(app.active_choice, None);
    assert!(app.deadline.is_none());
}

#[test]
fn disable_closes_open_popup() {
    let mut app = CaffeineApplet {
        inhibit_fd: Some(dummy_fd()),
        popup: Some(Id::unique()),
        ..Default::default()
    };

    dispatch(&mut app, Message::Disable);

    assert!(app.popup.is_none());
}

#[test]
fn disable_when_already_inactive_is_noop() {
    let mut app = CaffeineApplet::default();

    dispatch(&mut app, Message::Disable);

    assert!(app.inhibit_fd.is_none());
    assert_eq!(app.active_choice, None);
    assert!(app.deadline.is_none());
}

//  update(): Message::Enable, already-active fd (no D-Bus needed) ─

#[test]
fn enable_when_already_active_updates_choice_without_reacquiring() {
    let mut app = CaffeineApplet {
        inhibit_fd: Some(dummy_fd()),
        active_choice: Some(CaffeineDuration::Minutes(15)),
        deadline: Some(Instant::now() + Duration::from_mins(15)),
        ..Default::default()
    };

    dispatch(&mut app, Message::Enable(CaffeineDuration::Minutes(60)));

    assert!(
        app.inhibit_fd.is_some(),
        "existing fd should be kept, not dropped"
    );
    assert_eq!(app.active_choice, Some(CaffeineDuration::Minutes(60)));
    assert!(app.deadline.is_some());
}

#[test]
fn enable_indefinite_when_already_active_clears_deadline() {
    let mut app = CaffeineApplet {
        inhibit_fd: Some(dummy_fd()),
        active_choice: Some(CaffeineDuration::Minutes(15)),
        deadline: Some(Instant::now() + Duration::from_mins(15)),
        ..Default::default()
    };

    dispatch(&mut app, Message::Enable(CaffeineDuration::Indefinite));

    assert_eq!(app.active_choice, Some(CaffeineDuration::Indefinite));
    assert!(app.deadline.is_none());
}

#[test]
fn enable_closes_popup_when_already_active() {
    let mut app = CaffeineApplet {
        inhibit_fd: Some(dummy_fd()),
        popup: Some(Id::unique()),
        ..Default::default()
    };

    dispatch(&mut app, Message::Enable(CaffeineDuration::Minutes(30)));

    assert!(app.popup.is_none());
}

//  update(): Message::Tick ─

#[test]
fn tick_before_deadline_leaves_session_active() {
    let mut app = CaffeineApplet {
        inhibit_fd: Some(dummy_fd()),
        active_choice: Some(CaffeineDuration::Minutes(15)),
        deadline: Some(Instant::now() + Duration::from_secs(60)),
        ..Default::default()
    };

    dispatch(&mut app, Message::Tick);

    assert!(app.inhibit_fd.is_some());
    assert_eq!(app.active_choice, Some(CaffeineDuration::Minutes(15)));
    assert!(app.deadline.is_some());
}

#[test]
fn tick_after_deadline_clears_session() {
    let mut app = CaffeineApplet {
        inhibit_fd: Some(dummy_fd()),
        active_choice: Some(CaffeineDuration::Minutes(15)),
        // Deadline already in the past.
        deadline: Some(a_second_ago()),
        ..Default::default()
    };

    dispatch(&mut app, Message::Tick);

    assert!(app.inhibit_fd.is_none());
    assert!(app.screensaver_inhibit.is_none());
    assert!(!app.is_active());
    assert_eq!(app.active_choice, None);
    assert!(app.deadline.is_none());
}

#[test]
fn tick_with_no_deadline_is_noop() {
    let mut app = CaffeineApplet::default();

    dispatch(&mut app, Message::Tick);

    assert!(app.inhibit_fd.is_none());
    assert_eq!(app.active_choice, None);
    assert!(app.deadline.is_none());
}

//  Message ─

#[test]
fn message_variants_are_debug_printable() {
    // Sanity check only: make sure Debug is derivable/doesn't panic
    // for the variants that are trivial to construct in a unit test.
    assert_eq!(format!("{:?}", Message::Disable), "Disable");
    assert_eq!(format!("{:?}", Message::Tick), "Tick");
    assert!(
        format!("{:?}", Message::Enable(CaffeineDuration::Minutes(60))).contains("Minutes(60)")
    );
}

//  acquire_inhibit (logind required) ─

/// Requires a running `org.freedesktop.login1` on the system bus.
/// Run with: cargo test -- --include-ignored
#[test]
#[ignore = "requires org.freedesktop.login1 on the system bus"]
fn acquire_inhibit_returns_valid_fd() {
    let fd = acquire_inhibit().expect("should acquire inhibit fd");
    drop(fd);
}

#[test]
#[ignore = "requires org.freedesktop.login1 on the system bus"]
fn inhibit_fd_is_open_while_held_and_released_on_drop() {
    let fd = acquire_inhibit().expect("acquire");
    assert!(fd.try_clone().is_ok(), "fd should be open while held");
    drop(fd);
    // Kernel guarantees the inhibit lock is released when the fd is closed.
}

#[test]
#[ignore = "requires org.freedesktop.login1 (system bus); also touches the session bus"]
fn enable_from_scratch_acquires_inhibit_and_sets_deadline() {
    let mut app = CaffeineApplet::default();

    dispatch(&mut app, Message::Enable(CaffeineDuration::Minutes(15)));

    assert!(app.inhibit_fd.is_some());
    assert_eq!(app.active_choice, Some(CaffeineDuration::Minutes(15)));
    assert!(app.deadline.is_some());
}

//  Screensaver inhibit ─
//
// On COSMIC, cosmic-idle drives screen-off, auto-lock and auto-suspend, and it
// consults `org.freedesktop.ScreenSaver` rather than logind. These cover the
// policy around that second inhibitor; the ones needing a live bus are ignored.

#[test]
fn screensaver_failure_degrades_instead_of_aborting_the_session() {
    let mut app = CaffeineApplet {
        // Pretend logind succeeded, as `enable` guarantees before it gets here.
        inhibit_fd: Some(dummy_fd()),
        ..Default::default()
    };

    app.finish_screensaver_inhibit(Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "no such name org.freedesktop.ScreenSaver",
    )
    .into()));

    assert!(app.screensaver_inhibit.is_none());
    assert!(app
        .inhibit_error
        .as_deref()
        .expect("degraded session should warn")
        .contains("may still blank"));
    assert!(app.is_active(), "a logind-only session is still a session");
}

#[test]
fn disable_clears_a_degraded_session_error() {
    let mut app = CaffeineApplet {
        inhibit_fd: Some(dummy_fd()),
        inhibit_error: Some("stale".into()),
        ..Default::default()
    };

    dispatch(&mut app, Message::Disable);

    assert!(app.inhibit_error.is_none());
}

#[test]
fn timer_expiry_clears_a_degraded_session_error() {
    let mut app = CaffeineApplet {
        inhibit_fd: Some(dummy_fd()),
        inhibit_error: Some("stale".into()),
        deadline: Some(a_second_ago()),
        ..Default::default()
    };

    dispatch(&mut app, Message::Tick);

    assert!(app.inhibit_error.is_none());
    assert!(app.screensaver_inhibit.is_none());
}

#[test]
fn is_active_tracks_either_main_inhibitor_but_not_the_lid_one() {
    let mut app = CaffeineApplet::default();
    assert!(!app.is_active());

    app.lid_inhibit_fd = Some(dummy_fd());
    assert!(
        !app.is_active(),
        "closed-lid mode is not a Caffeine session"
    );

    app.inhibit_fd = Some(dummy_fd());
    assert!(app.is_active());
}

#[test]
#[ignore = "requires an org.freedesktop.ScreenSaver owner (cosmic-idle) on the session bus"]
fn acquire_screensaver_inhibit_returns_a_cookie_and_releases_on_drop() {
    let inhibit = acquire_screensaver_inhibit().expect("should acquire a screensaver inhibit");
    assert!(SCREENSAVER_PATHS.contains(&inhibit.path));
    assert!(
        !inhibit.conn.is_closed(),
        "connection must outlive the cookie"
    );
    // `UnInhibit` is best effort, and closing the connection is the backstop:
    // cosmic-idle drops every inhibitor owned by a vanished unique bus name.
    drop(inhibit);
}

#[test]
#[ignore = "requires org.freedesktop.login1 (system bus) and cosmic-idle (session bus)"]
fn enable_acquires_both_inhibitors_and_disable_releases_both() {
    let mut app = CaffeineApplet::default();

    assert!(app.enable(CaffeineDuration::Minutes(15)));
    assert!(app.inhibit_fd.is_some());
    assert!(app.screensaver_inhibit.is_some());
    assert!(app.inhibit_error.is_none(), "{:?}", app.inhibit_error);

    app.disable();
    assert!(app.inhibit_fd.is_none());
    assert!(app.screensaver_inhibit.is_none());
}

#[test]
#[ignore = "requires org.freedesktop.login1 (system bus) and cosmic-idle (session bus)"]
fn timer_expiry_releases_the_screensaver_inhibit_too() {
    let mut app = CaffeineApplet::default();
    assert!(app.enable(CaffeineDuration::Minutes(15)));
    app.deadline = Some(a_second_ago());

    dispatch(&mut app, Message::Tick);

    assert!(app.screensaver_inhibit.is_none());
}

// Closed-lid mode is independent of ordinary Caffeine timers.

#[test]
fn disabling_lid_mode_releases_its_fd_without_changing_timer() {
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut app = CaffeineApplet {
        lid_inhibit_fd: Some(dummy_fd()),
        inhibit_fd: Some(dummy_fd()),
        active_choice: Some(CaffeineDuration::Minutes(30)),
        deadline: Some(deadline),
        ..Default::default()
    };

    dispatch(&mut app, Message::ToggleLidInhibit(false));

    assert!(app.lid_inhibit_fd.is_none());
    assert!(app.inhibit_fd.is_some());
    assert_eq!(app.active_choice, Some(CaffeineDuration::Minutes(30)));
    assert_eq!(app.deadline, Some(deadline));
}

#[test]
fn timer_expiry_does_not_release_lid_inhibitor() {
    let mut app = CaffeineApplet {
        lid_inhibit_fd: Some(dummy_fd()),
        inhibit_fd: Some(dummy_fd()),
        active_choice: Some(CaffeineDuration::Minutes(15)),
        deadline: Some(a_second_ago()),
        ..Default::default()
    };

    dispatch(&mut app, Message::Tick);

    assert!(app.inhibit_fd.is_none());
    assert!(app.lid_inhibit_fd.is_some());
}

#[test]
fn failed_lid_request_stays_off_and_successful_retry_clears_error() {
    let mut app = CaffeineApplet::default();
    app.finish_lid_inhibit(Err(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        "Lid inhibition denied",
    )
    .into()));
    assert!(app.lid_inhibit_fd.is_none());
    assert!(app.lid_inhibit_error.as_deref().unwrap().contains("denied"));

    app.finish_lid_inhibit(Ok(dummy_fd()));
    assert!(app.lid_inhibit_fd.is_some());
    assert!(app.lid_inhibit_error.is_none());
}

/// Every row logind is currently holding: `(what, who, why, mode, uid, pid)`.
///
/// Shared by every test that needs to see the kernel's view rather than our
/// own, including the proof that two instances' inhibitors coexist.
fn inhibitors() -> Vec<(String, String, String, String, u32, u32)> {
    let conn = Connection::system().expect("system bus");
    conn.call_method(
        Some("org.freedesktop.login1"),
        "/org/freedesktop/login1",
        Some("org.freedesktop.login1.Manager"),
        "ListInhibitors",
        &(),
    )
    .expect("ListInhibitors")
    .body()
    .deserialize()
    .expect("inhibitor rows")
}

#[test]
#[ignore = "requires org.freedesktop.login1 on the system bus"]
fn lid_inhibitor_is_registered_and_released_on_drop() {
    // Declared before the guard is taken: an item after a statement reads as
    // though it runs there, when it is really hoisted to the whole scope.
    fn registered() -> bool {
        inhibitors().iter().any(|(what, who, why, mode, _, pid)| {
            what.split(':').any(|part| part == "handle-lid-switch")
                && what.split(':').any(|part| part == "sleep")
                && who == "Caffeine Applet"
                && why == "Keep awake with lid closed"
                && mode == "block"
                && *pid == std::process::id()
        })
    }

    let _guard = INHIBITOR_TEST_LOCK.lock().unwrap();
    let fd = acquire_lid_inhibit().expect("acquire lid inhibitor");
    assert!(registered(), "must hold both sleep and lid-handling locks");
    drop(fd);
    for _ in 0..100 {
        if !registered() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("inhibitor remained registered after its fd was dropped");
}

#[test]
fn countdown_uses_deadline_and_rounds_up_without_drifting() {
    let start = Instant::now();
    let deadline = start + Duration::from_mins(90);
    assert_eq!(countdown(deadline, start), "90 min");
    assert_eq!(
        countdown(deadline, start + Duration::from_secs(30 * 60 + 1)),
        "60 min"
    );
    assert_eq!(
        countdown(
            deadline,
            deadline
                .checked_sub(Duration::from_millis(1))
                .expect("deadline is 90 minutes past start")
        ),
        "1 min"
    );
    assert_eq!(countdown(deadline, deadline), "0 min");
    assert_eq!(
        countdown(deadline, deadline + Duration::from_secs(1)),
        "0 min"
    );
}

#[test]
fn selected_row_has_live_remaining_time_and_indefinite_has_no_countdown() {
    let mut app = CaffeineApplet::default();
    let now = Instant::now();
    app.active_choice = Some(CaffeineDuration::Minutes(25));
    app.deadline = Some(now + Duration::from_secs(20 * 60 + 5));
    assert_eq!(
        app.choice_label(CaffeineDuration::Minutes(25), now),
        "25 minutes - 21 min left"
    );
    assert_eq!(
        app.choice_label(CaffeineDuration::Minutes(15), now),
        "15 minutes"
    );
    app.active_choice = Some(CaffeineDuration::Indefinite);
    app.deadline = None;
    assert_eq!(
        app.choice_label(CaffeineDuration::Indefinite, now),
        "Indefinitely - active"
    );
}

#[test]
fn reloading_presets_preserves_current_session_and_keeps_it_visible() {
    let test = crate::config::tests::TestConfig::new();
    Settings {
        duration_minutes: vec![5, 90],
        dangerous_enable_closed_lid_control: false,
        ..Settings::default()
    }
    .save(&test.config)
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut app = CaffeineApplet {
        config: Some(test.config.clone()),
        inhibit_fd: Some(dummy_fd()),
        active_choice: Some(CaffeineDuration::Minutes(25)),
        deadline: Some(deadline),
        ..Default::default()
    };
    app.reload_settings();
    assert_eq!(app.deadline, Some(deadline));
    assert!(app.inhibit_fd.is_some());
    assert_eq!(
        app.choices(),
        vec![
            CaffeineDuration::Minutes(25),
            CaffeineDuration::Minutes(5),
            CaffeineDuration::Minutes(90),
            CaffeineDuration::Indefinite
        ]
    );
}

#[test]
fn disabled_feature_rejects_enable_messages_without_acquiring_an_inhibitor() {
    let mut app = CaffeineApplet::default();
    dispatch(&mut app, Message::ToggleLidInhibit(true));
    assert!(app.lid_inhibit_fd.is_none());
    assert!(!app.settings.dangerous_enable_closed_lid_control);
}

#[test]
fn invalid_config_reload_keeps_last_good_values_and_running_timer() {
    let test = crate::config::tests::TestConfig::new();
    std::fs::write(&test.path, "broken").unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut app = CaffeineApplet {
        config: Some(test.config.clone()),
        inhibit_fd: Some(dummy_fd()),
        deadline: Some(deadline),
        ..Default::default()
    };
    app.settings.duration_minutes = vec![25, 90];
    app.reload_settings();
    assert_eq!(app.settings.duration_minutes, vec![25, 90]);
    assert_eq!(app.deadline, Some(deadline));
    assert!(app.inhibit_fd.is_some());
    assert!(app.config_error.is_some());
}

#[test]
#[ignore = "requires org.freedesktop.login1 on the system bus"]
fn feature_opt_in_never_auto_activates_and_opt_out_releases_the_inhibitor() {
    let _guard = INHIBITOR_TEST_LOCK.lock().unwrap();
    let test = crate::config::tests::TestConfig::new();
    let mut settings = Settings {
        dangerous_enable_closed_lid_control: true,
        ..Settings::default()
    };
    settings.save(&test.config).unwrap();
    let mut app = CaffeineApplet {
        config: Some(test.config.clone()),
        ..Default::default()
    };
    app.reload_settings();
    assert!(app.settings.dangerous_enable_closed_lid_control);
    assert!(
        app.lid_inhibit_fd.is_none(),
        "opting in only reveals the control"
    );
    dispatch(&mut app, Message::ToggleLidInhibit(true));
    assert!(app.lid_inhibit_fd.is_some());
    assert_eq!(
        Settings::load(&test.config).unwrap(),
        settings,
        "session switch must not persist activation"
    );
    settings.dangerous_enable_closed_lid_control = false;
    settings.save(&test.config).unwrap();
    app.reload_settings();
    assert!(app.lid_inhibit_fd.is_none());
}

#[test]
fn large_configured_durations_do_not_overflow_minute_conversion() {
    let choice = CaffeineDuration::Minutes(u32::MAX);
    assert_eq!(
        choice.duration().unwrap().as_secs(),
        u64::from(u32::MAX) * 60
    );
    let mut app = CaffeineApplet {
        inhibit_fd: Some(dummy_fd()),
        ..Default::default()
    };
    assert!(app.enable(choice));
    assert!(app.deadline.unwrap() > Instant::now());
}

#[test]
fn default_duration_is_indefinite_until_configured_and_need_not_be_a_preset() {
    let mut app = CaffeineApplet::default();
    assert_eq!(app.default_choice(), CaffeineDuration::Indefinite);
    app.settings.default_duration_minutes = Some(25);
    assert_eq!(app.default_choice(), CaffeineDuration::Minutes(25));
    assert!(!app.settings.duration_minutes.contains(&25));
}

#[test]
fn explicit_menu_selection_ignores_configured_default() {
    let mut app = CaffeineApplet::default();
    app.settings.default_duration_minutes = Some(45);
    app.inhibit_fd = Some(dummy_fd());
    dispatch(&mut app, Message::Enable(CaffeineDuration::Minutes(15)));
    assert_eq!(app.active_choice, Some(CaffeineDuration::Minutes(15)));
}

#[test]
#[ignore = "requires org.freedesktop.login1 (system bus); also touches the session bus"]
fn left_click_loads_configured_default_and_next_click_ends_session() {
    let test = crate::config::tests::TestConfig::new();
    let settings = Settings {
        default_duration_minutes: Some(25),
        ..Settings::default()
    };
    settings.save(&test.config).unwrap();
    let mut app = CaffeineApplet {
        config: Some(test.config.clone()),
        ..Default::default()
    };
    let before = Instant::now();
    dispatch(&mut app, Message::ToggleInhibit);
    assert_eq!(app.active_choice, Some(CaffeineDuration::Minutes(25)));
    assert!(app.inhibit_fd.is_some());
    let deadline = app.deadline.unwrap();
    assert!(deadline >= before + Duration::from_mins(25));
    assert!(deadline <= Instant::now() + Duration::from_mins(25));
    assert!(app.choices().contains(&CaffeineDuration::Minutes(25)));
    dispatch(&mut app, Message::ToggleInhibit);
    assert!(app.inhibit_fd.is_none());
    assert!(app.screensaver_inhibit.is_none());
    assert!(app.deadline.is_none());
}

//  Cross-instance sync ─
//
//  cosmic-panel runs one applet process per output, so "the session" is really
//  N processes agreeing on one declarative state. These tests cover the half of
//  that which needs no bus: reconciling local inhibitors to an incoming state.
//
//  `dummy_fd()` makes `is_active()` true, so the acquire path short-circuits and
//  reconcile never reaches logind.

/// An applet that already holds a session, wired to its own handle on `test`'s
/// state root. `adopted` is set because the startup-adoption question is
/// answered separately, by `should_adopt`.
fn synced(test: &crate::session::tests::TestState) -> CaffeineApplet {
    CaffeineApplet {
        state: Some(test.peer()),
        adopted: true,
        inhibit_fd: Some(dummy_fd()),
        ..Default::default()
    }
}

#[test]
fn reconcile_off_clears_the_session() {
    let mut app = CaffeineApplet {
        inhibit_fd: Some(dummy_fd()),
        screensaver_inhibit: None,
        active_choice: Some(CaffeineDuration::Minutes(30)),
        deadline: Some(Instant::now() + Duration::from_mins(30)),
        ..Default::default()
    };

    app.reconcile_session(SharedSession::Off);

    assert!(app.inhibit_fd.is_none());
    assert!(app.screensaver_inhibit.is_none());
    assert!(app.active_choice.is_none());
    assert!(app.deadline.is_none());
}

#[test]
fn reconcile_indefinite_sets_choice_and_no_deadline() {
    let mut app = CaffeineApplet {
        inhibit_fd: Some(dummy_fd()),
        ..Default::default()
    };

    app.reconcile_session(SharedSession::Indefinite);

    assert_eq!(app.active_choice, Some(CaffeineDuration::Indefinite));
    assert_eq!(app.deadline, None);
    assert!(app.is_active());
}

/// The deadline crosses the process boundary as wall-clock seconds, because
/// `Instant` has no epoch. Converting it back has to land on the same moment,
/// not "now plus the duration".
#[test]
fn reconcile_timed_derives_deadline_from_wall_clock() {
    let mut app = CaffeineApplet {
        inhibit_fd: Some(dummy_fd()),
        ..Default::default()
    };
    let before = Instant::now();

    app.reconcile_session(SharedSession::Timed {
        minutes: 15,
        deadline_unix: crate::session::unix_now() + 900,
    });

    assert_eq!(app.active_choice, Some(CaffeineDuration::Minutes(15)));
    let deadline = app.deadline.expect("a timed session must arm the timer");
    assert!(
        deadline >= before + Duration::from_secs(899),
        "{deadline:?}"
    );
    assert!(
        deadline <= Instant::now() + Duration::from_secs(901),
        "{deadline:?}"
    );
}

/// A deadline that has already passed is not a session, it is a leftover.
/// Installing it and waiting for a `Tick` to clear it would leave the icon
/// showing ON for up to a second, and forever if the timer never starts.
#[test]
fn reconcile_past_deadline_disables_instead_of_arming() {
    let mut app = CaffeineApplet {
        inhibit_fd: Some(dummy_fd()),
        active_choice: Some(CaffeineDuration::Minutes(15)),
        deadline: Some(Instant::now() + Duration::from_mins(15)),
        ..Default::default()
    };

    app.reconcile_session(SharedSession::Timed {
        minutes: 15,
        deadline_unix: crate::session::unix_now() - 1,
    });

    assert!(!app.is_active());
    assert!(app.deadline.is_none());
    assert!(app.active_choice.is_none());
}

/// A hand-edited or clock-skewed file can hold anything. `Instant + Duration`
/// panics on overflow, so the conversion has to be checked.
#[test]
fn reconcile_extreme_values_do_not_panic() {
    for session in [
        SharedSession::Timed {
            minutes: u32::MAX,
            deadline_unix: u64::MAX,
        },
        SharedSession::Timed {
            minutes: 0,
            deadline_unix: 0,
        },
        SharedSession::Timed {
            minutes: u32::MAX,
            deadline_unix: 1,
        },
    ] {
        let mut app = CaffeineApplet {
            inhibit_fd: Some(dummy_fd()),
            ..Default::default()
        };
        app.reconcile_session(session);
    }
}

/// The feedback loop this design can most easily grow: our own write comes back
/// as a change event, and if it is reconciled the deadline is re-derived from a
/// second-truncated value. A range assertion would pass while the countdown
/// visibly jittered, so this asserts exact `Instant` equality.
#[test]
fn echo_of_our_own_write_leaves_the_deadline_bitwise_unchanged() {
    let test = crate::session::tests::TestState::new();
    let mut app = synced(&test);

    dispatch(&mut app, Message::Enable(CaffeineDuration::Minutes(15)));
    let deadline = app.deadline.expect("enable arms the timer");
    let ours = app.last_written.expect("enable publishes the session");

    dispatch(
        &mut app,
        Message::SharedUpdate(Ok(SharedState {
            session: ours,
            lid: false,
        })),
    );

    assert_eq!(
        app.deadline,
        Some(deadline),
        "our own echo moved the deadline"
    );
    assert_eq!(app.active_choice, Some(CaffeineDuration::Minutes(15)));
}

/// The two keys change independently, so a peer's lid change arrives carrying
/// whatever session value is currently on disk - including the one we wrote
/// ourselves. Suppressing the echo must not suppress the rest of the update.
#[test]
fn an_echoed_session_does_not_swallow_a_peers_lid_change() {
    let mut app = CaffeineApplet {
        settings: Settings {
            dangerous_enable_closed_lid_control: true,
            ..Settings::default()
        },
        adopted: true,
        inhibit_fd: Some(dummy_fd()),
        lid_inhibit_fd: Some(dummy_fd()),
        active_choice: Some(CaffeineDuration::Indefinite),
        last_written: Some(SharedSession::Indefinite),
        ..Default::default()
    };

    dispatch(
        &mut app,
        Message::SharedUpdate(Ok(SharedState {
            session: SharedSession::Indefinite,
            lid: false,
        })),
    );

    assert!(app.lid_inhibit_fd.is_none(), "the lid change was dropped");
    assert!(app.is_active(), "the echoed session must be left alone");
}

#[test]
fn reconcile_session_does_not_disturb_the_lid_inhibitor() {
    let mut app = CaffeineApplet {
        lid_inhibit_fd: Some(dummy_fd()),
        inhibit_fd: Some(dummy_fd()),
        active_choice: Some(CaffeineDuration::Indefinite),
        ..Default::default()
    };

    app.reconcile_session(SharedSession::Off);

    assert!(app.inhibit_fd.is_none());
    assert!(
        app.lid_inhibit_fd.is_some(),
        "ending a session must not reopen the lid"
    );
}

#[test]
fn reconcile_lid_does_not_disturb_the_session() {
    let deadline = Instant::now() + Duration::from_mins(30);
    let mut app = CaffeineApplet {
        settings: Settings {
            dangerous_enable_closed_lid_control: true,
            ..Settings::default()
        },
        lid_inhibit_fd: Some(dummy_fd()),
        inhibit_fd: Some(dummy_fd()),
        active_choice: Some(CaffeineDuration::Minutes(30)),
        deadline: Some(deadline),
        ..Default::default()
    };

    app.reconcile_lid(false);

    assert!(app.lid_inhibit_fd.is_none());
    assert!(app.inhibit_fd.is_some());
    assert_eq!(app.active_choice, Some(CaffeineDuration::Minutes(30)));
    assert_eq!(app.deadline, Some(deadline));
}

/// The switch is opt-in per instance. A peer that has it enabled must never be
/// able to open a lid inhibitor on a machine whose own settings say no.
#[test]
fn reconcile_lid_is_inert_when_the_setting_is_off() {
    let mut app = CaffeineApplet::default();
    assert!(!app.settings.dangerous_enable_closed_lid_control);

    app.reconcile_lid(true);

    assert!(app.lid_inhibit_fd.is_none());
    assert!(app.lid_inhibit_error.is_none());
}

/// The sharpest edge in the whole feature. A corrupt state file arrives as an
/// `Err` carrying a *default* - shaped exactly like a healthy "session off".
/// Acting on it would turn Caffeine off on every monitor at once.
#[test]
fn corrupt_shared_state_leaves_every_local_field_untouched() {
    let deadline = Instant::now() + Duration::from_mins(30);
    let mut app = CaffeineApplet {
        settings: Settings {
            dangerous_enable_closed_lid_control: true,
            ..Settings::default()
        },
        adopted: true,
        inhibit_fd: Some(dummy_fd()),
        lid_inhibit_fd: Some(dummy_fd()),
        active_choice: Some(CaffeineDuration::Minutes(30)),
        deadline: Some(deadline),
        ..Default::default()
    };

    dispatch(
        &mut app,
        Message::SharedUpdate(Err("state file is not valid RON".into())),
    );

    assert!(app.inhibit_fd.is_some());
    assert!(app.lid_inhibit_fd.is_some());
    assert_eq!(app.active_choice, Some(CaffeineDuration::Minutes(30)));
    assert_eq!(app.deadline, Some(deadline));
    assert!(
        app.sync_error.is_some(),
        "a corrupt file must still be reported"
    );
}

/// The state file outlives the login session, so "active" on the very first
/// update may just be yesterday's leftover. Only a live inhibitor proves
/// otherwise. Every later update is trustworthy by construction: a change event
/// means a peer wrote the file just now.
#[test]
fn should_adopt_truth_table() {
    for (first, active, peer, expected) in [
        (true, true, true, true),
        (true, true, false, false),
        (true, false, true, true),
        (true, false, false, true),
        (false, true, true, true),
        (false, true, false, true),
        (false, false, true, true),
        (false, false, false, true),
    ] {
        assert_eq!(
            should_adopt(first, active, peer),
            expected,
            "first={first} active={active} peer={peer}"
        );
    }
}

/// `config_state_subscription` is generic over a long bound list and its
/// mismatch diagnostic is unreadable. Asserting it here fails on this line
/// instead of inside the subscription.
#[test]
fn shared_state_satisfies_subscription_bounds() {
    fn assert_bounds<
        T: Clone + PartialEq + Send + Sync + 'static + cosmic::cosmic_config::CosmicConfigEntry,
    >() {
    }
    assert_bounds::<SharedState>();
}

/// The premise every other decision rests on: each instance holding its own
/// logind inhibitor is fine, because logind refcounts them. If this failed, the
/// design would need leader election and a window during which the machine can
/// actually suspend.
#[test]
#[ignore = "requires org.freedesktop.login1 on the system bus"]
fn two_inhibit_fds_coexist_in_listinhibitors() {
    fn ours() -> usize {
        inhibitors()
            .iter()
            .filter(|(_, who, why, _, _, pid)| {
                who == "Caffeine Applet"
                    && why == "Caffeine session active"
                    && *pid == std::process::id()
            })
            .count()
    }

    let _guard = INHIBITOR_TEST_LOCK.lock().unwrap();
    let before = ours();
    let first = acquire_inhibit().expect("first inhibitor");
    let second = acquire_inhibit().expect("second inhibitor");
    assert_eq!(ours(), before + 2, "logind must refcount, not replace");
    drop(first);
    drop(second);
}

/// The liveness oracle. `peer_holds` must be true exactly while some process
/// still has the fd open, so a logout or a crash cannot leave a state file that
/// makes every panel re-acquire at next login.
///
/// The lifetime half uses a `why` nothing else can be holding, because a
/// developer running the installed applet *does* have a live Caffeine session -
/// which is `peer_holds` answering correctly, but leaves nothing to observe.
/// The coupling half then pins the part a unique string cannot: that the
/// reason `acquire_inhibit` registers under is the one `peer_holds` looks for.
#[test]
#[ignore = "requires org.freedesktop.login1 on the system bus"]
fn peer_holds_tracks_a_real_fd_lifetime() {
    fn inhibit_because(why: &str) -> OwnedFd {
        let conn = Connection::system().expect("system bus");
        let reply: ZbusFd = conn
            .call_method(
                Some("org.freedesktop.login1"),
                "/org/freedesktop/login1",
                Some("org.freedesktop.login1.Manager"),
                "Inhibit",
                &("idle", INHIBITOR_WHO, why, "block"),
            )
            .expect("Inhibit")
            .body()
            .deserialize()
            .expect("inhibit fd");
        reply.into()
    }

    let _guard = INHIBITOR_TEST_LOCK.lock().unwrap();
    let why = format!("Caffeine liveness probe {}", std::process::id());
    assert!(!peer_holds(&why), "nothing should hold this reason yet");

    let fd = inhibit_because(&why);
    assert!(peer_holds(&why));
    drop(fd);
    let released = (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(10));
        !peer_holds(&why)
    });
    assert!(released, "peer_holds stayed true after the fd was dropped");

    // The real session's reason string, which `peer_holds` must recognise.
    let fd = acquire_inhibit().expect("inhibitor");
    assert!(peer_holds(SESSION_WHY));
    drop(fd);
}

/// Shared state outlives the login session, so the file a fresh panel reads at
/// login may describe a session nobody is holding any more. Adopting it would
/// make Caffeine switch itself on - and for the lid, break the settings file's
/// promise that the switch never activates on its own.
///
/// Needs a bus because the liveness probe *is* the thing under test; the pure
/// half of the decision is `should_adopt_truth_table`.
#[test]
#[ignore = "requires org.freedesktop.login1 on the system bus"]
fn a_stale_state_file_from_a_previous_login_is_not_adopted() {
    let _guard = INHIBITOR_TEST_LOCK.lock().unwrap();
    let test = crate::session::tests::TestState::new();
    let mut app = CaffeineApplet {
        settings: Settings {
            dangerous_enable_closed_lid_control: true,
            ..Settings::default()
        },
        state: Some(test.peer()),
        ..Default::default()
    };
    assert!(!app.adopted, "this must be the first update");

    // Asserted against the probe's answer rather than a hardcoded `false`: a
    // developer running the installed applet genuinely *does* have a live
    // session, and adopting it is then the right call. The invariant either way
    // is that the first update follows logind, not the file. In practice
    // nothing holds the lid reason, so that half is the stale case with teeth.
    let session_live = peer_holds(SESSION_WHY);
    let lid_live = peer_holds(LID_WHY);

    dispatch(
        &mut app,
        Message::SharedUpdate(Ok(SharedState {
            session: SharedSession::Indefinite,
            lid: true,
        })),
    );

    assert_eq!(
        app.is_active(),
        session_live,
        "the first update must believe logind, not the state file"
    );
    assert_eq!(app.active_choice.is_some(), session_live);
    assert_eq!(
        app.lid_inhibit_fd.is_some(),
        lid_live,
        "the lid switch must never activate on its own"
    );

    // A *later* update is trustworthy: a change event means a peer wrote it.
    dispatch(
        &mut app,
        Message::SharedUpdate(Ok(SharedState {
            session: SharedSession::Indefinite,
            lid: false,
        })),
    );
    assert!(app.is_active());
    assert_eq!(app.active_choice, Some(CaffeineDuration::Indefinite));
    app.disable();
}

/// cosmic-idle keys screensaver inhibits by unique bus name, so N instances
/// hold N independent inhibits and one releasing does not unblank the screen
/// for the others.
#[test]
#[ignore = "requires a session-bus org.freedesktop.ScreenSaver (cosmic-idle)"]
fn two_screensaver_inhibits_coexist() {
    let first = acquire_screensaver_inhibit().expect("first screensaver inhibit");
    let second = acquire_screensaver_inhibit().expect("second screensaver inhibit");
    assert_ne!(
        first.conn.unique_name(),
        second.conn.unique_name(),
        "each inhibit must own its own bus name"
    );
    drop(first);
    // The survivor must still be able to talk to the service on the same path.
    assert!(acquire_screensaver_inhibit().is_ok());
    drop(second);
}
