use super::*;

/// Writes `contents` to the entry path inside a fresh temp "applications"
/// directory and returns both, so each test starts from a known host state.
fn entry_containing(contents: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let root = tempfile::tempdir().expect("should be able to create a tempdir");
    let dir = root.path().join("applications");
    std::fs::create_dir_all(&dir).expect("should be able to create the applications dir");
    let path = dir.join(FILE_NAME);
    std::fs::write(&path, contents).expect("should be able to seed the entry");
    (root, path)
}

/// The whole point of this module. 0.1.5's entry has no `flatpak run` flags,
/// so cosmic-panel launches it into a sandbox with no `WAYLAND_SOCKET` and the
/// applet never reaches the panel. It outranks the Flatpak export on
/// `XDG_DATA_DIRS`, so until it is gone the user stays broken no matter what
/// version they upgrade to.
#[test]
fn removes_the_entry_0_1_5_wrote() {
    let (root, path) = entry_containing(ENTRY_0_1_5);

    remove_entry(&root.path().join("applications")).expect("removal should succeed");

    assert!(
        !path.exists(),
        "0.1.5's entry survived; every user who ran that version stays broken"
    );
}

/// 0.1.6's entry works, but it still shadows the export and still pins an
/// `Exec` line this build no longer controls. Leaving it would mean the
/// revert never actually takes effect for anyone who ran 0.1.6.
#[test]
fn removes_the_entry_0_1_6_wrote() {
    let (root, path) = entry_containing(ENTRY_0_1_6);

    remove_entry(&root.path().join("applications")).expect("removal should succeed");

    assert!(!path.exists(), "0.1.6's entry survived the cleanup");
}

/// A file we did not write is the user's, even though it sits at the path we
/// used. They may have made their own copy deliberately, and deleting it on
/// every launch would silently fight them.
#[test]
fn leaves_an_entry_we_did_not_write_alone() {
    let mine = format!("{ENTRY_0_1_6}X-Custom=mine\n");
    let (root, path) = entry_containing(&mine);

    remove_entry(&root.path().join("applications")).expect("removal should succeed");

    assert!(
        path.exists(),
        "deleted a hand-written entry; only our own two are ours to remove"
    );
    assert_eq!(
        std::fs::read_to_string(&path).expect("the entry should still be readable"),
        mine,
        "a hand-written entry must survive untouched"
    );
}

/// The common case on a clean machine, and on every launch after the first.
#[test]
fn is_a_noop_when_there_is_no_entry() {
    let root = tempfile::tempdir().expect("should be able to create a tempdir");

    remove_entry(&root.path().join("applications"))
        .expect("a missing entry is the expected state, not an error");
}

/// Never had a copy written for it, so there is nothing to clean up and no
/// reason to touch the user's home directory at all.
#[test]
fn remove_stale_desktop_entry_is_a_noop_without_flatpak_id() {
    // SAFETY: tests in this crate do not run concurrently with code that
    // reads FLATPAK_ID, and this test restores the prior value before
    // returning.
    let prior = std::env::var_os("FLATPAK_ID");
    unsafe {
        std::env::remove_var("FLATPAK_ID");
    }

    let result = remove_stale_desktop_entry();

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

/// The grant outlived the feature that introduced it: the applet no longer
/// writes to `~/.local/share/applications`, but it still has to be able to
/// delete what it wrote there before. Dropping the grant along with the
/// workaround would strand the file permanently, since a sandbox with no
/// access to that directory cannot unlink anything in it.
#[test]
fn the_flatpak_manifest_still_grants_the_applications_directory() {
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

    assert!(
        !covering.is_empty(),
        "the Flatpak manifest grants {grants:?}, none of which reaches \
         ~/{APPLICATIONS_ROOT}. Without it the stale entry 0.1.5 wrote can \
         never be deleted. Add \"--filesystem=~/{APPLICATIONS_ROOT}:create\" \
         to finish-args."
    );
}
