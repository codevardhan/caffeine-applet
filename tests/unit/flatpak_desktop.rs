use super::*;

use std::collections::BTreeMap;

/// Parses the `[Desktop Entry]` group into key/value pairs. Enough of the
/// desktop entry spec for these tests: the files involved are hand-written,
/// single-group, and carry no comments or localised keys.
fn parse_entry(contents: &str) -> BTreeMap<&str, &str> {
    contents
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#') && !line.starts_with('['))
        .filter_map(|line| line.split_once('='))
        .collect()
}

fn packaged_entry() -> String {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/resources/app.desktop");
    std::fs::read_to_string(path).expect("the packaged desktop entry should be readable")
}

fn written_entry() -> String {
    let root = tempfile::tempdir().expect("should be able to create a tempdir");
    let dir = root.path().join("applications");
    write_entry(&dir).expect("write_entry should succeed when the parent is writable");
    std::fs::read_to_string(dir.join(FILE_NAME)).expect("the desktop entry should be readable")
}

/// The copy exists only because Flatpak strips keys from the export, so it has
/// to say everything `resources/app.desktop` says. `Exec` is the one exception:
/// the packaged entry runs the bare binary, the copy has to go through
/// `flatpak run` because it bypasses the exporter that would rewrite it.
///
/// Without this test the two drift silently. `Comment=` was added to the
/// packaged entry in `9b94aae` for the applet picker's subtitle and never
/// reached the copy, so Flatpak users lost the subtitle that native users got.
#[test]
fn the_written_copy_says_everything_the_packaged_entry_says() {
    let packaged = packaged_entry();
    let packaged = parse_entry(&packaged);
    let written = written_entry();
    let written = parse_entry(&written);

    assert!(
        packaged.len() > 1,
        "parsed {packaged:?} out of resources/app.desktop; has the file format changed?"
    );

    let missing: Vec<_> = packaged
        .iter()
        .filter(|(key, _)| **key != "Exec")
        .filter(|(key, value)| written.get(*key) != Some(value))
        .collect();

    assert!(
        missing.is_empty(),
        "the copy written to ~/.local/share/applications has drifted from \
         resources/app.desktop. Missing or differing: {missing:?}. Update \
         DESKTOP_ENTRY in src/flatpak_desktop.rs to match."
    );
}

/// Every key COSMIC's panel/settings read off an applet's desktop entry, per
/// `cosmic-panel-bin/src/space/applets.rs` and
/// `cosmic-settings/src/pages/desktop/panel/applets_inner.rs` upstream. If
/// Flatpak's allowlist gains or drops a key, this is the line to update.
const REQUIRED_KEYS: &[&str] = &[
    "X-CosmicApplet=true",
    "X-CosmicShrinkable=true",
    "X-HostWaylandDisplay=true",
    "X-OverflowPriority=10",
];

#[test]
fn write_entry_creates_the_target_directory() {
    let root = tempfile::tempdir().expect("should be able to create a tempdir");
    let dir = root.path().join("applications");
    assert!(!dir.exists());

    write_entry(&dir).expect("write_entry should succeed when the parent is writable");

    assert!(dir.is_dir());
}

#[test]
fn write_entry_writes_every_cosmic_key_flatpak_strips() {
    let root = tempfile::tempdir().expect("should be able to create a tempdir");
    let dir = root.path().join("applications");

    write_entry(&dir).expect("write_entry should succeed when the parent is writable");

    let contents =
        std::fs::read_to_string(dir.join(FILE_NAME)).expect("the desktop entry should be readable");
    for key in REQUIRED_KEYS {
        assert!(
            contents.contains(key),
            "wrote {contents:?}, missing {key}, which Flatpak's exporter strips \
             and COSMIC needs to discover the applet"
        );
    }
}

/// `Exec` must invoke `flatpak run`, not the bare binary name: this file is
/// not going through the Flatpak exporter, which is what normally rewrites
/// `Exec` for a sandboxed app, and the bare binary name is not on `$PATH`.
#[test]
fn write_entry_exec_line_runs_through_flatpak() {
    let root = tempfile::tempdir().expect("should be able to create a tempdir");
    let dir = root.path().join("applications");

    write_entry(&dir).expect("write_entry should succeed when the parent is writable");

    let contents =
        std::fs::read_to_string(dir.join(FILE_NAME)).expect("the desktop entry should be readable");
    assert!(
        contents.contains("Exec=flatpak run com.github.codevardhan.caffeine-applet"),
        "wrote {contents:?}, expected an Exec line invoking `flatpak run`"
    );
}

#[test]
fn write_entry_overwrites_a_stale_copy() {
    let root = tempfile::tempdir().expect("should be able to create a tempdir");
    let dir = root.path().join("applications");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(FILE_NAME), "stale content").unwrap();

    write_entry(&dir).expect("write_entry should succeed when the parent is writable");

    let contents =
        std::fs::read_to_string(dir.join(FILE_NAME)).expect("the desktop entry should be readable");
    assert!(!contents.contains("stale content"));
    assert!(contents.contains("X-CosmicApplet=true"));
}

/// Every `--filesystem=` value in the Flatpak manifest.
///
/// Splitting on quotes rather than parsing JSON: the grants are string
/// literals in a hand-maintained array, and one test does not justify a
/// `serde_json` dev-dependency. Mirrors the equivalent helper in
/// `tests/unit/session.rs` for the shared-state grant.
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

const APPLICATIONS_ROOT: &str = ".local/share/applications";

/// Whether a grant's path contains the applications root, i.e. is it or an ancestor.
fn covers_applications_root(path: &str) -> bool {
    let Some(relative) = path.strip_prefix("~/") else {
        return false;
    };
    let relative = relative.trim_end_matches('/');
    APPLICATIONS_ROOT == relative || APPLICATIONS_ROOT.starts_with(&format!("{relative}/"))
}

/// The Flatpak build must be able to reach `~/.local/share/applications` on
/// the host, the same way it already must reach `~/.local/state/cosmic` (see
/// `the_flatpak_manifest_grants_the_shared_state_root` in
/// `tests/unit/session.rs`). Without a grant, `~/.local/share` inside the
/// sandbox is a private, per-instance location, `write_entry`'s
/// `create_dir_all` and `write` both succeed there anyway, and the override
/// silently never reaches the host path COSMIC Settings actually scans.
///
/// `:create` and not `:rw`, for the same reason as the state root grant:
/// Flatpak ignores a `:rw` grant for a host directory that does not exist
/// yet, which is exactly the case on a machine with no prior native COSMIC
/// app installed to have created `~/.local/share/applications`.
#[test]
fn the_flatpak_manifest_grants_the_applications_directory() {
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
        .filter(|(path, _)| covers_applications_root(path))
        .collect();

    let (_, modifier) = covering.first().unwrap_or_else(|| {
        panic!(
            "the Flatpak manifest grants {grants:?}, none of which reaches \
             ~/{APPLICATIONS_ROOT}. Without it, ensure_desktop_entry's write never reaches \
             a path COSMIC Settings scans. Add \"--filesystem=~/{APPLICATIONS_ROOT}:create\" \
             to finish-args."
        )
    });
    assert_eq!(
        *modifier, "create",
        "the grant covering ~/{APPLICATIONS_ROOT} is :{modifier}, which Flatpak silently \
         ignores when the host directory does not exist yet. It has to be :create."
    );
}

#[test]
fn ensure_desktop_entry_is_a_noop_without_flatpak_id() {
    // SAFETY: tests in this crate do not run concurrently with code that
    // reads FLATPAK_ID, and this test restores the prior value before
    // returning.
    let prior = std::env::var_os("FLATPAK_ID");
    unsafe {
        std::env::remove_var("FLATPAK_ID");
    }

    let result = ensure_desktop_entry();

    if let Some(prior) = prior {
        unsafe {
            std::env::set_var("FLATPAK_ID", prior);
        }
    }
    assert!(
        result.is_ok(),
        "a native install must not touch the filesystem at all"
    );
}
