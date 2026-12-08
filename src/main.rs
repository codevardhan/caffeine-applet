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

    // Best-effort: a failure here means COSMIC Settings may not list the
    // applet, not that it cannot run. See `flatpak_desktop` for why.
    let _ = flatpak_desktop::ensure_desktop_entry();

    cosmic::applet::run::<CaffeineApplet>(())?;

    Ok(())
}
