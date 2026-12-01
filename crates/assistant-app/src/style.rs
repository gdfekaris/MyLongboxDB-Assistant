//! How the app looks: one of its built-in styles, as picked in
//! Preferences. The styles are compiled in and no stylesheet is ever
//! read from a file, so nothing outside the app can change how it draws.

use std::cell::Cell;

use adw::prelude::*;
use gtk::gdk;

use crate::i18n::gettext;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Style {
    /// The GNOME look the app has always had, light or dark as the
    /// desktop is.
    #[default]
    Standard,
    /// A machine assistant's console: gunmetal panels with thin
    /// outlines, squared corners, labels in a fixed-width face, and cyan
    /// for whatever is lit. It has one tone, between light and dark,
    /// whatever the desktop is set to.
    Machine,
}

/// The styles in the order Preferences lists them.
pub const STYLES: [Style; 2] = [Style::Standard, Style::Machine];

impl Style {
    /// The name the settings file keeps it under.
    pub fn key(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Machine => "machine",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        STYLES.into_iter().find(|s| s.key() == key)
    }

    /// Its name in Preferences.
    pub fn label(self) -> String {
        match self {
            // Translators: the app's usual look.
            Self::Standard => gettext("Standard"),
            // Translators: a look styled after a machine's console.
            Self::Machine => gettext("Machine"),
        }
    }

    fn css(self) -> &'static str {
        match self {
            Self::Standard => "",
            Self::Machine => include_str!("styles/machine.css"),
        }
    }
}

thread_local! {
    static PROVIDER: gtk::CssProvider = gtk::CssProvider::new();
    static ADDED: Cell<bool> = const { Cell::new(false) };
}

/// Shows the app in `style`. The first call adds the style's stylesheet
/// to `display`.
pub fn apply(display: &gdk::Display, style: Style) {
    // Machine's panels are nearer dark than light, so it is drawn with
    // the dark set of icons and shades whatever the desktop asks for.
    adw::StyleManager::default().set_color_scheme(match style {
        Style::Standard => adw::ColorScheme::Default,
        Style::Machine => adw::ColorScheme::ForceDark,
    });
    PROVIDER.with(|provider| {
        provider.load_from_string(style.css());
        if !ADDED.replace(true) {
            gtk::style_context_add_provider_for_display(
                display,
                provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    });
}

/// The Preferences window: the app's style. `chosen` is told each style
/// the owner picks.
pub fn preferences(
    parent: &impl IsA<gtk::Widget>,
    current: Style,
    chosen: impl Fn(Style) + 'static,
) {
    let names: Vec<String> = STYLES.iter().map(|s| s.label()).collect();
    let row = adw::ComboRow::builder()
        .title(gettext("Style"))
        .subtitle(gettext("How the app looks"))
        .model(&gtk::StringList::new(
            &names.iter().map(String::as_str).collect::<Vec<_>>(),
        ))
        .selected(STYLES.iter().position(|s| *s == current).unwrap_or(0) as u32)
        .build();
    row.connect_selected_notify(move |row| {
        if let Some(style) = STYLES.get(row.selected() as usize) {
            chosen(*style);
        }
    });
    let group = adw::PreferencesGroup::builder()
        .title(gettext("Appearance"))
        .build();
    group.add(&row);
    let page = adw::PreferencesPage::new();
    page.add(&group);
    let dialog = adw::PreferencesDialog::builder()
        .title(gettext("Preferences"))
        .build();
    dialog.add(&page);
    dialog.present(Some(parent));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_round_trip() {
        for style in STYLES {
            assert_eq!(Style::from_key(style.key()), Some(style));
        }
        assert_eq!(Style::from_key("neon"), None);
        assert_eq!(Style::default(), Style::Standard);
    }
}
