//! Works around Flatpak stripping the `X-Cosmic*` desktop entry keys from the
//! exported `.desktop` file at install time, which hides the applet from
//! COSMIC Settings and the panel's "Configure applets" list.
//!
//! Upstream fix: <https://github.com/flatpak/flatpak/pull/6865> (merged to
//! `main`) and <https://github.com/flatpak/flatpak/pull/6936> (stable 1.18
//! backport, open). Tracked downstream at
//! <https://github.com/pop-os/cosmic-panel/issues/694>. Until a fixed Flatpak
//! reaches users, this writes a corrected copy of the desktop entry to
//! `~/.local/share/applications`, which wins on XDG precedence over the
//! Flatpak export. Native installs already ship the keys intact and are a
//! no-op here.
//!
//! Winning that precedence has a cost, found the hard way in
//! <https://github.com/codevardhan/caffeine-applet/issues/25>: cosmic-panel
//! decides whether an applet is sandboxed from the *path* of the entry it
//! resolved, so a copy outside any `/flatpak/` directory reads as native and
//! the panel drops the `flatpak run` flags that let the applet reach its
//! embedded Wayland socket. `DESKTOP_ENTRY` passes those flags itself, which
//! is why this module can satisfy Settings discovery and panel attachment at
//! the same time rather than trading one for the other.

use std::io;
use std::path::Path;

const FILE_NAME: &str = "com.github.codevardhan.caffeine-applet.desktop";

/// Must match `resources/app.desktop`, except `Exec`: the Flatpak export
/// normally rewrites `Exec` to invoke `flatpak run`, but since this file
/// bypasses that export, `Exec` is written out the same way by hand here.
///
/// The `flatpak run` flags are the ones cosmic-panel would have added itself
/// had it recognised the applet as sandboxed. It cannot: it guesses from the
/// path of the entry it resolved, and this entry deliberately lives outside
/// any `/flatpak/` directory so it wins XDG precedence over the stripped
/// export. Passing them here covers that gap. `X-Flatpak` is on Flatpak's own
/// key allowlist and is what a path-independent panel would read instead.
const DESKTOP_ENTRY: &str = "\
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

/// Writes the override, but only under Flatpak (`FLATPAK_ID` set). Re-run on
/// every launch so it self-heals across Flatpak updates/reinstalls and stays
/// harmless once the host's Flatpak no longer needs it.
pub fn ensure_desktop_entry() -> io::Result<()> {
    if std::env::var_os("FLATPAK_ID").is_none() {
        return Ok(());
    }
    let Some(home) = dirs::home_dir() else {
        return Ok(());
    };
    write_entry(&home.join(".local/share/applications"))
}

fn write_entry(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join(FILE_NAME), DESKTOP_ENTRY)
}

#[cfg(test)]
#[path = "../tests/unit/flatpak_desktop.rs"]
mod tests;
