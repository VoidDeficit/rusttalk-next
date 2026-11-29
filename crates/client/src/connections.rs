//! Connections (experimental): the profiles a person links on their card, and the game
//! this computer is playing. The card is sealed like a bio, so only people on the same
//! servers see it and the server stores ciphertext.
//!
//! Nothing here contacts a provider: a link is made from the handle the person typed,
//! on the provider's own address, and opened only when someone taps it.

use eframe::egui::Ui;
use rusttalk_core::connections::{Card, Provider};

use crate::{audio::Settings, games, home::Home, ui};

/// The game noticed on this device and where to look for it.
#[derive(Default)]
pub struct Connections {
    /// Started only while the person shares what they play.
    games: Option<games::Games>,
    /// Starting failed here, so it is not tried again until sharing is turned back on.
    unavailable: bool,
    /// The game line as last noticed, empty while none runs.
    playing: String,
}

impl Connections {
    /// Look at what is running if `on`; returns whether the game line changed.
    pub fn poll(&mut self, on: bool) -> bool {
        if !on {
            let had = self.games.is_some() || !self.playing.is_empty();
            self.games = None;
            self.unavailable = false;
            self.playing.clear();
            return had;
        }
        if self.games.is_none() {
            if self.unavailable {
                return false;
            }
            self.games = games::Games::start();
            if self.games.is_none() {
                self.unavailable = true;
                return false;
            }
        }
        let playing = (self.games.as_ref())
            .and_then(games::Games::playing)
            .unwrap_or_default();
        let changed = playing != self.playing;
        self.playing = playing;
        changed
    }

    /// The card to show on this device's servers: the links, and the game while sharing.
    pub fn card(&self, settings: &Settings) -> Card {
        Card {
            playing: if settings.share_activity {
                self.playing.clone()
            } else {
                String::new()
            },
            links: settings.connections.clone(),
        }
        .cleaned()
    }
}

/// A provider's name, which is its own brand and stays as it is in every language.
pub(crate) fn name(provider: Provider) -> &'static str {
    match provider {
        Provider::Steam => "Steam",
        Provider::YouTube => "YouTube",
        Provider::Reddit => "Reddit",
        Provider::Spotify => "Spotify",
    }
}

/// The shape of a profile address there, so the person knows what to paste.
fn address(provider: Provider) -> &'static str {
    match provider {
        Provider::Steam => "steamcommunity.com/id/…",
        Provider::YouTube => "youtube.com/@…",
        Provider::Reddit => "reddit.com/user/…",
        Provider::Spotify => "open.spotify.com/user/…",
    }
}

/// Settings → Connections: what this device shares, and the profiles shown on the card.
pub fn page(ui: &mut Ui, home: &mut Home) {
    ui::banner(
        ui,
        "connections-experimental",
        t!("connections.experimental"),
    );
    let mut settings = home.voice.audio.settings();
    let before = settings.clone();

    ui::page_section(ui, t!("connections.playing"));
    ui::toggle_row(
        ui,
        &mut settings.share_activity,
        t!("connections.share"),
        t!("connections.share_help"),
    );
    ui.add_enabled_ui(settings.share_activity, |ui| {
        ui::toggle_row(
            ui,
            &mut settings.detect_games,
            t!("connections.detect"),
            t!("connections.detect_help"),
        );
    });
    if settings.share_activity && settings.detect_games && !games::SUPPORTED {
        ui.weak(t!("connections.detect_unsupported"));
    }

    ui::page_section(ui, t!("connections.links"));
    ui.weak(t!("connections.links_help"));
    for provider in Provider::ALL {
        let key = provider.key();
        let mut typed = settings.connections.get(key).cloned().unwrap_or_default();
        ui::setting_row(ui, name(provider), address(provider), |ui| {
            ui.add(
                ui::field(&mut typed)
                    .hint_text(t!("connections.handle_hint"))
                    .desired_width(220.0),
            );
        });
        if provider.handle(&typed).is_none() && !typed.trim().is_empty() {
            error_text(ui, t!("connections.handle_error"));
        }
        if typed.trim().is_empty() {
            settings.connections.remove(key);
        } else {
            settings.connections.insert(key.to_owned(), typed);
        }
    }

    if settings != before {
        home.voice.audio.set_settings(settings);
        home.publish_card();
    }
}

/// A field's text went wrong: the person has to fix it, and nothing is shared for it.
fn error_text(ui: &mut Ui, problem: &str) {
    ui.add_space(ui::SPACE_XS);
    ui::error_text(ui, Some(problem));
}
