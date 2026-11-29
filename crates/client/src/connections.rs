//! Connections (experimental): the profiles a person links on their card, and the game
//! this computer is playing. The card is sealed like a bio, so only people on the same
//! servers see it and the server stores ciphertext.
//!
//! Shaped like Discord's Games & Apps: Activity Privacy chooses what is shared and in
//! which servers, Connected Apps holds the links and which of them show on the card.
//! Nothing here contacts a provider: a link is made from the handle the person typed,
//! on the provider's own address, and opened only when someone taps it.

use eframe::egui::{Ui, Vec2};
use rusttalk_core::connections::{Card, Provider};
use serde::{Deserialize, Serialize};

use crate::{audio::Settings, games, home::Home, ui};

/// Where a person's card is shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Where {
    /// Every server that stores cards.
    #[default]
    All,
    /// Only the servers turned on in `Settings::activity_servers`.
    Picked,
    /// No server: the card stays on this computer.
    None,
}

/// One account the person added to their card. A person may have any number of them,
/// several on the same site.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Connection {
    /// The provider's key, as `Provider::key` writes it.
    pub provider: String,
    /// What they typed: a handle or a link to their profile there.
    pub handle: String,
    /// "Display on profile": off keeps it here without sharing it.
    #[serde(default = "by_default")]
    pub shown: bool,
}

fn by_default() -> bool {
    true
}

/// Reads the list of connections, and the one-handle-per-site map the first build
/// saved, so an older `voice.json` or synced copy keeps its links.
pub fn connections_from_any<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Vec<Connection>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Any {
        List(Vec<Connection>),
        Map(std::collections::BTreeMap<String, String>),
    }
    Ok(match Any::deserialize(input)? {
        Any::List(list) => list,
        Any::Map(map) => (map.into_iter())
            .map(|(provider, handle)| Connection {
                provider,
                handle,
                shown: true,
            })
            .collect(),
    })
}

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

    /// The card to show on the server at `server`: what this device noticed, the
    /// links, and only where the person shares them.
    pub fn card_for(&self, settings: &Settings, server: &str) -> Card {
        let shared = match settings.activity_where {
            Where::All => true,
            Where::Picked => settings
                .activity_servers
                .get(server)
                .copied()
                .unwrap_or(false),
            Where::None => false,
        };
        if !shared {
            return Card::default();
        }
        Card {
            playing: if settings.share_activity {
                self.playing.clone()
            } else {
                String::new()
            },
            links: (settings.connections.iter())
                .filter(|connection| connection.shown)
                .map(|connection| rusttalk_core::connections::Link {
                    provider: connection.provider.clone(),
                    handle: connection.handle.clone(),
                })
                .collect(),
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

/// The emoji standing for a provider on a card; there are no brand pictures, and these
/// say the same thing without shipping someone's logo.
pub(crate) fn glyph(provider: Provider) -> &'static str {
    match provider {
        Provider::Steam => "🎮",
        Provider::YouTube => "📺",
        Provider::Reddit => "💬",
        Provider::Spotify => "🎧",
    }
}

/// Settings → Activity Privacy: what this device shares, and where.
pub fn privacy_page(ui: &mut Ui, home: &mut Home) {
    ui::banner(
        ui,
        "connections-experimental",
        t!("connections.experimental"),
    );
    let mut settings = home.voice.audio.settings();
    let before = settings.clone();

    ui::page_section(ui, t!("connections.what_share"));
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

    ui::page_section(ui, t!("connections.where_share"));
    ui.weak(t!("connections.where_help"));
    for (place, label) in [
        (Where::All, t!("connections.where_all")),
        (Where::Picked, t!("connections.where_picked")),
        (Where::None, t!("connections.where_none")),
    ] {
        if ui.radio(settings.activity_where == place, label).clicked() {
            settings.activity_where = place;
        }
    }

    if home.servers.is_empty() {
        ui.add_space(ui::SPACE_S);
        ui.weak(t!("connections.no_servers"));
    } else {
        let pick = settings.activity_where == Where::Picked;
        let all_on = (home.servers.iter()).all(|server| {
            settings
                .activity_servers
                .get(server.address.as_str())
                .copied()
                .unwrap_or(false)
        });
        let toggle_all = if all_on {
            t!("connections.toggle_all_off")
        } else {
            t!("connections.toggle_all_on")
        };
        ui.horizontal(|ui| {
            ui.add_space(ui::SPACE_S);
            if ui.link(toggle_all).clicked() {
                for server in &home.servers {
                    settings
                        .activity_servers
                        .insert(server.address.to_string(), !all_on);
                }
            }
        });
        for server in &home.servers {
            let mut on = settings
                .activity_servers
                .get(server.address.as_str())
                .copied()
                .unwrap_or(false);
            let members = t!("connections.members", count = server.dir.members.len());
            let changed = ui::setting_row(ui, server.name(), &members, |ui| {
                ui.add_enabled(pick, Toggle(&mut on))
            });
            if pick && changed.changed() {
                settings
                    .activity_servers
                    .insert(server.address.to_string(), on);
            }
        }
    }

    if settings != before {
        home.voice.audio.set_settings(settings);
        home.publish_card();
    }
}

/// Settings → Connected Apps: the accounts on the card, and which of them show.
pub fn apps_page(ui: &mut Ui, home: &mut Home) {
    let mut settings = home.voice.audio.settings();
    let before = settings.clone();

    ui::page_section(ui, t!("connections.links"));
    ui.weak(t!("connections.links_help"));

    // A row of provider marks to add one, as Discord puts it above the accounts.
    ui.add_space(ui::SPACE_S);
    ui::caption_label(ui, t!("connections.add"));
    ui.horizontal_wrapped(|ui| {
        for provider in Provider::ALL {
            if (ui::icon_button(
                ui,
                glyph(provider),
                name(provider),
                ui::Look::Plain,
                Vec2::splat(ui::TOUCH_TARGET),
            ))
            .clicked()
            {
                settings.connections.push(Connection {
                    provider: provider.key().to_owned(),
                    handle: String::new(),
                    shown: true,
                });
            }
        }
    });

    if settings.connections.is_empty() {
        ui.add_space(ui::SPACE_S);
        ui.weak(t!("connections.none_yet"));
    }
    let mut remove = None;
    for (index, connection) in settings.connections.iter_mut().enumerate() {
        let Some(provider) = Provider::from_key(&connection.provider) else {
            // A provider this app no longer knows: drop it instead of showing nothing.
            remove = Some(index);
            continue;
        };
        ui.add_space(ui::SPACE_S);
        ui::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(crate::emoji::text(glyph(provider)).size(ui::TEXT_ICON_LARGE));
                ui.add(egui::Label::new(ui::bold(name(provider))).truncate());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui::small_close(ui, t!("connections.remove")).clicked() {
                        remove = Some(index);
                    }
                });
            });
            ui.add(
                ui::field(&mut connection.handle)
                    .hint_text(t!("connections.handle_hint"))
                    .desired_width(f32::INFINITY),
            );
            if provider.handle(&connection.handle).is_none() && !connection.handle.trim().is_empty()
            {
                error_text(ui, t!("connections.handle_error"));
            }
            let label = t!("connections.display", app = name(provider));
            ui::toggle_row(
                ui,
                &mut connection.shown,
                &label,
                t!("connections.display_help"),
            );
        });
    }
    if let Some(index) = remove {
        settings.connections.remove(index);
    }

    // A card is one encrypted field, so only so many links fit; say how many do.
    let wanted = (settings.connections.iter())
        .filter(|connection| connection.shown)
        .count();
    let card = Card {
        playing: String::new(),
        links: (settings.connections.iter())
            .filter(|connection| connection.shown)
            .map(|connection| rusttalk_core::connections::Link {
                provider: connection.provider.clone(),
                handle: connection.handle.clone(),
            })
            .collect(),
    };
    let kept = card
        .plaintext()
        .map(|bytes| Card::received(&bytes).links.len())
        .unwrap_or(0);
    if kept < wanted {
        ui.add_space(ui::SPACE_S);
        ui.weak(t!("connections.too_many", kept = kept));
    }

    if settings != before {
        home.voice.audio.set_settings(settings);
        home.publish_card();
    }
}

/// A bare switch inside a setting row, so the server list reads as a list of switches.
struct Toggle<'a>(&'a mut bool);

impl eframe::egui::Widget for Toggle<'_> {
    fn ui(self, ui: &mut Ui) -> eframe::egui::Response {
        ui::toggle(ui, self.0, "")
    }
}

/// A field's text went wrong: the person has to fix it, and nothing is shared for it.
fn error_text(ui: &mut Ui, problem: &str) {
    ui.add_space(ui::SPACE_XS);
    ui::error_text(ui, Some(problem));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_holds_what_the_person_shares_and_nothing_else() {
        let mut settings = Settings {
            share_activity: true,
            connections: vec![
                Connection {
                    provider: "steam".into(),
                    handle: "menno".into(),
                    shown: true,
                },
                Connection {
                    provider: "steam".into(),
                    handle: "menno-alt".into(),
                    shown: true,
                },
                Connection {
                    provider: "spotify".into(),
                    handle: "abc123".into(),
                    shown: false,
                },
            ],
            ..Settings::default()
        };
        let mut connections = Connections {
            playing: "Hades II".into(),
            ..Connections::default()
        };

        // Shared everywhere: the game and the links that show, several per site.
        let card = connections.card_for(&settings, "https://a.test/");
        assert_eq!(card.playing, "Hades II");
        assert_eq!(
            (card.shown()).collect::<Vec<_>>(),
            [(Provider::Steam, "menno"), (Provider::Steam, "menno-alt"),]
        );

        // Picked: only the servers turned on.
        settings.activity_where = Where::Picked;
        assert!(
            connections
                .card_for(&settings, "https://a.test/")
                .is_empty()
        );
        settings
            .activity_servers
            .insert("https://a.test/".into(), true);
        assert!(
            !connections
                .card_for(&settings, "https://a.test/")
                .is_empty()
        );
        assert!(
            connections
                .card_for(&settings, "https://b.test/")
                .is_empty()
        );

        // None: nothing leaves this computer.
        settings.activity_where = Where::None;
        assert!(
            connections
                .card_for(&settings, "https://a.test/")
                .is_empty()
        );

        // Sharing the game off keeps the links.
        settings.activity_where = Where::All;
        settings.share_activity = false;
        let card = connections.card_for(&settings, "https://a.test/");
        assert!(card.playing.is_empty());
        assert_eq!(card.links.len(), 2);
        connections.playing.clear();
    }

    #[test]
    fn the_first_builds_one_handle_per_site_still_loads() {
        // What the first build wrote to voice.json: one handle per site in a map.
        let settings: Settings = serde_json::from_value(serde_json::json!({
            "connections": {"steam": "menno", "spotify": "abc123"},
        }))
        .unwrap();
        assert_eq!(settings.connections.len(), 2);
        assert!(
            settings
                .connections
                .iter()
                .all(|connection| connection.shown)
        );
        // A map has no order of its own; both accounts keep their handles.
        assert!(
            settings
                .connections
                .iter()
                .any(|connection| connection.provider == "steam" && connection.handle == "menno")
        );
        assert!(
            settings
                .connections
                .iter()
                .any(|connection| connection.provider == "spotify" && connection.handle == "abc123")
        );
    }
}
