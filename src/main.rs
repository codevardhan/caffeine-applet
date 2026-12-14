mod config;
mod flatpak_desktop;
mod i18n;
mod session;
mod window;

use crate::window::CaffeineApplet;

fn main() -> cosmic::iced::Result {
    // Get the system's preferred languages.
    let requested_languages = i18n_embed::DesktopLanguageRequester::requested_languages();

    // Enable localizations to be applied.
    i18n::init(&requested_languages);

    // Best-effort: failing to clean up 0.1.5's leftover desktop entry is not a
    // reason to refuse to start. See `flatpak_desktop` for what it removes.
    let _ = flatpak_desktop::remove_stale_desktop_entry();

    cosmic::applet::run::<CaffeineApplet>(())?;

    Ok(())
}
