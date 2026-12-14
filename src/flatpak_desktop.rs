//! Cleans up after the workaround 0.1.5 and 0.1.6 shipped.
//!
//! Those versions wrote a corrected copy of the desktop entry to
//! `~/.local/share/applications` to defeat Flatpak stripping the `X-Cosmic*`
//! keys from the export (<https://github.com/flatpak/flatpak/pull/6936>).
//! Fighting that from inside the sandbox turned out to break cosmic-panel's
//! launch path instead
//! (<https://github.com/codevardhan/caffeine-applet/issues/25>), so the
//! workaround is gone and the bug stays upstream where it belongs.
//!
//! What cannot stay gone is the file itself. It lives on the host, so
//! uninstalling the Flatpak never removes it, and it outranks the Flatpak
//! export on `XDG_DATA_DIRS` forever. Left alone, every 0.1.5 user keeps a
//! desktop entry whose `Exec` line cannot reach the panel. So this deletes it,
//! and only it: a file whose contents differ from what those two versions
//! wrote belongs to the user and is left alone.
//!
//! This module is deliberately a one-shot migration. Once 0.1.5 and 0.1.6 are
//! far enough back, delete it.

use std::io;
use std::path::Path;

const FILE_NAME: &str = "com.github.codevardhan.caffeine-applet.desktop";

/// Verbatim what 0.1.5 wrote, from `be028c3`.
const ENTRY_0_1_5: &str = "\
[Desktop Entry]
Name=Caffeine Applet
Type=Application
Exec=flatpak run com.github.codevardhan.caffeine-applet
Terminal=false
Categories=COSMIC;
Keywords=COSMIC;Iced;
Icon=com.github.codevardhan.caffeine-applet-symbolic
StartupNotify=true
NoDisplay=true
X-CosmicApplet=true
X-CosmicShrinkable=true
X-HostWaylandDisplay=true
X-OverflowPriority=10
";

/// Verbatim what 0.1.6 wrote, from `63ed637`.
const ENTRY_0_1_6: &str = "\
[Desktop Entry]
Name=Caffeine Applet
Comment=Keep your system awake on demand
Type=Application
Exec=flatpak run --socket=inherit-wayland-socket --die-with-parent com.github.codevardhan.caffeine-applet
Terminal=false
Categories=COSMIC;
Keywords=COSMIC;Iced;
Icon=com.github.codevardhan.caffeine-applet-symbolic
StartupNotify=true
NoDisplay=true
X-CosmicApplet=true
X-CosmicShrinkable=true
X-HostWaylandDisplay=true
X-OverflowPriority=10
X-Flatpak=com.github.codevardhan.caffeine-applet
";

/// Every entry this applet has ever written to the host. Matching on exact
/// contents rather than on the file name is what keeps a hand-written entry
/// safe: the user may well have made their own copy, and that one is theirs.
const WRITTEN_BY_US: &[&str] = &[ENTRY_0_1_5, ENTRY_0_1_6];

/// Removes the stale copy, but only under Flatpak (`FLATPAK_ID` set). Native
/// installs never had one written for them.
pub fn remove_stale_desktop_entry() -> io::Result<()> {
    if std::env::var_os("FLATPAK_ID").is_none() {
        return Ok(());
    }
    let Some(home) = dirs::home_dir() else {
        return Ok(());
    };
    remove_entry(&home.join(".local/share/applications"))
}

fn remove_entry(dir: &Path) -> io::Result<()> {
    let path = dir.join(FILE_NAME);
    let contents = match std::fs::read_to_string(&path) {
        Ok(contents) => contents,
        // Nothing to clean up, which is the steady state: either the user
        // never ran 0.1.5, or a previous launch already removed it.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };

    if WRITTEN_BY_US.contains(&contents.as_str()) {
        std::fs::remove_file(&path)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/unit/flatpak_desktop.rs"]
mod tests;
