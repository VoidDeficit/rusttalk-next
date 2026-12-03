//! Connections (experimental): the profiles a person links on their card, and the game
//! this computer is playing. The card is sealed like a bio, so only people on the same
//! servers see it and the server stores ciphertext.
//!
//! Shaped like Discord's Games & Apps: Activity Privacy chooses what is shared and in
//! which servers, Connected Apps holds the links and which of them show on the card.
//! Nothing here contacts a provider unless the person asks Steam to verify an account:
//! a link is made from the handle the person typed, on the provider's own address, and
//! opened only when someone taps it.

use eframe::egui::{Ui, Vec2};
use rusttalk_core::connections::{Card, Music, Provider};
use serde::{Deserialize, Serialize};

use crate::{audio::Settings, games, home::Home, spotify::State, steam_verify::Account, ui};

/// What a list shows under someone's name for what they are listening to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MusicLine {
    /// The artist, as Discord does.
    #[default]
    Artist,
    /// The track's own name.
    Title,
}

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
    /// The SteamID64 Steam confirmed on this device, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified: Option<String>,
    /// The Steam profile name Steam showed for that account, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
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
                verified: None,
                name: None,
                shown: true,
            })
            .collect(),
    })
}

/// A Steam answer waiting for the connection row that asked for it.
pub(crate) struct SteamAnswer {
    pub row: usize,
    pub handle: String,
    pub account: Result<Account, String>,
}

/// A background provider profile-name update.
pub(crate) struct NameUpdate {
    pub provider: String,
    pub handle: String,
    pub name: Option<String>,
}

/// What this device noticed, and the Steam sign-in waiting for it.
#[derive(Default)]
pub struct Connections {
    /// Started only while the person shares what they play.
    games: Option<games::Games>,
    /// Starting failed here, so it is not tried again until sharing is turned back on.
    unavailable: bool,
    /// The game line as last noticed, empty while none runs.
    playing: String,
    /// The track as last shared, so a new song reaches the servers too.
    music: Option<Music>,
    /// The Steam sign-in waiting for the browser, if any.
    steam: crate::steam_verify::Verifier,
    /// The connection row whose Steam account is being verified.
    steam_row: Option<usize>,
    /// The handle that row had when verification started, so a late answer for a
    /// changed row is ignored.
    steam_handle: String,
    /// The last verification error, with the row that asked for it.
    steam_error: Option<(usize, String)>,
    /// Names fetched in the background for connected accounts.
    names: std::sync::Arc<std::sync::Mutex<Vec<NameUpdate>>>,
    /// Provider and handle pairs already asked for this session.
    names_requested: std::collections::BTreeSet<(String, String)>,
}

impl Connections {
    /// Look at what is running if `game`; returns whether anything the card shows
    /// changed. `music` is what Spotify says is playing here.
    pub fn poll(&mut self, game: bool, music: Option<Music>) -> bool {
        // How far into a track it is moves on by itself: readers advance it from `at`,
        // so only a different track (or none) is worth telling the servers about.
        let mut changed = !Self::same_track(music.as_ref(), self.music.as_ref());
        self.music = music;
        if !game {
            let had = self.games.is_some() || !self.playing.is_empty();
            self.games = None;
            self.unavailable = false;
            self.playing.clear();
            return changed || had;
        }
        if self.games.is_none() {
            if self.unavailable {
                return changed;
            }
            self.games = games::Games::start();
            if self.games.is_none() {
                self.unavailable = true;
                return changed;
            }
        }
        let playing = (self.games.as_ref())
            .and_then(games::Games::playing)
            .unwrap_or_default();
        if playing != self.playing {
            self.playing = playing;
            changed = true;
        }
        changed
    }

    /// Ask Steam to confirm a Steam account, opening the browser. The result is
    /// applied by `take_steam_result` once Steam answers.
    pub fn start_steam_verify(&mut self, row: usize, handle: &str) -> anyhow::Result<()> {
        self.steam_error = None;
        self.steam_row = Some(row);
        self.steam_handle = handle.to_owned();
        self.steam.start()
    }

    /// Stop waiting for Steam, if a sign-in is open.
    pub fn cancel_steam_verify(&mut self) {
        self.steam.cancel();
        self.steam_row = None;
        self.steam_handle.clear();
    }

    /// The row waiting for Steam, if any.
    pub fn steam_row(&self) -> Option<usize> {
        self.steam_row
    }

    pub fn steam_waiting(&self) -> bool {
        self.steam_row.is_some()
    }

    /// The row that was waiting and what Steam answered, once. The handle from the
    /// start is included so a changed row can ignore a late answer.
    pub fn take_steam_result(&mut self) -> Option<SteamAnswer> {
        let row = self.steam_row?;
        let account = match self.steam.take_state() {
            crate::steam_verify::State::Done(account) => Ok(account),
            crate::steam_verify::State::Failed(reason) => Err(reason),
            _ => return None,
        };
        let handle = std::mem::take(&mut self.steam_handle);
        self.steam_row = None;
        Some(SteamAnswer {
            row,
            handle,
            account,
        })
    }

    /// A connection row is gone, so any wait or error for it moves with the list.
    pub fn remove_row(&mut self, row: usize) {
        match self.steam_row {
            Some(at) if at == row => self.cancel_steam_verify(),
            Some(at) if at > row => self.steam_row = Some(at - 1),
            _ => {}
        }
        if let Some((at, _)) = &mut self.steam_error {
            if *at == row {
                self.steam_error = None;
            } else if *at > row {
                *at -= 1;
            }
        }
    }

    pub fn set_steam_error(&mut self, row: usize, reason: String) {
        self.steam_error = Some((row, reason));
    }

    pub fn clear_steam_error(&mut self, row: usize) {
        if self.steam_error.as_ref().is_some_and(|(at, _)| *at == row) {
            self.steam_error = None;
        }
    }

    pub fn steam_error(&self, row: usize) -> Option<&str> {
        self.steam_error
            .as_ref()
            .filter(|(at, _)| *at == row)
            .map(|(_, reason)| reason.as_str())
    }

    /// Ask each service for the current name of its connected account, once this
    /// session. The names arrive on `take_name_updates`; a failed fetch keeps the
    /// cached one. Steam names are only read for verified accounts.
    pub fn request_names(&mut self, settings: &Settings) {
        for connection in &settings.connections {
            let Some(provider) = Provider::from_key(&connection.provider) else {
                continue;
            };
            if provider == Provider::Steam && connection.verified.is_none() {
                continue;
            }
            if !crate::connection_names::supported(provider) {
                continue;
            }
            let Some(handle) = provider.handle(&connection.handle) else {
                continue;
            };
            let key = (provider.key().to_owned(), handle.clone());
            if !self.names_requested.insert(key) {
                continue;
            }
            let names = self.names.clone();
            let _ = std::thread::Builder::new()
                .name("connection-name".into())
                .spawn(move || {
                    let name = crate::connection_names::fetch(provider, &handle);
                    lock_names(&names).push(NameUpdate {
                        provider: provider.key().to_owned(),
                        handle,
                        name,
                    });
                });
        }
    }

    /// Names that arrived since the last call.
    pub fn take_name_updates(&mut self) -> Vec<NameUpdate> {
        std::mem::take(&mut *lock_names(&self.names))
    }

    /// The Steam IDs on `card` that `settings` says this device verified.
    pub(crate) fn verified_steam(&self, settings: &Settings, card: &Card) -> Vec<String> {
        (settings.connections.iter())
            .filter_map(|connection| {
                let verified = connection.verified.as_deref()?;
                let handle = Provider::Steam.handle(&connection.handle)?;
                (handle == verified
                    && (card.links.iter())
                        .any(|link| link.provider == "steam" && link.handle == handle))
                .then_some(handle)
            })
            .collect()
    }

    /// Whether two readings show the same track: the title, the artist, the length and the
    /// cover, but not the position, which readers move on themselves.
    fn same_track(a: Option<&Music>, b: Option<&Music>) -> bool {
        match (a, b) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                a.title == b.title
                    && a.artist == b.artist
                    && a.duration_ms == b.duration_ms
                    && a.art == b.art
            }
            _ => false,
        }
    }

    /// The card to show on the server at `server`: what this device noticed, the
    /// links, and only where the person shares them. `music` is what Spotify says is
    /// playing here, if anything.
    pub fn card_for(&self, settings: &Settings, server: &str, music: Option<Music>) -> Card {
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
            music: if settings.share_activity { music } else { None },
            links: (settings.connections.iter())
                .filter(|connection| connection.shown)
                .map(|connection| rusttalk_core::connections::Link {
                    provider: connection.provider.clone(),
                    handle: connection.handle.clone(),
                    name: connection.name.clone(),
                })
                .collect(),
            steam: None,
            steam_names: Default::default(),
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
        Provider::GitHub => "GitHub",
        Provider::GitLab => "GitLab",
        Provider::Codeberg => "Codeberg",
        Provider::Twitch => "Twitch",
        Provider::Telegram => "Telegram",
        Provider::Bluesky => "Bluesky",
        Provider::Mastodon => "Mastodon",
        Provider::SoundCloud => "SoundCloud",
        Provider::X => "X",
        Provider::Threads => "Threads",
        Provider::Instagram => "Instagram",
        Provider::Facebook => "Facebook",
        Provider::LinkedIn => "LinkedIn",
        Provider::Pinterest => "Pinterest",
        Provider::TikTok => "TikTok",
        Provider::LastFm => "Last.fm",
        Provider::Letterboxd => "Letterboxd",
        Provider::AniList => "AniList",
        Provider::Snapchat => "Snapchat",
        Provider::Roblox => "Roblox",
    }
}

/// A provider's mark, as a small picture of the service's own logo. Decoded once
/// and kept for the session.
pub(crate) fn icon(ui: &mut Ui, provider: Provider, size: f32) -> egui::Response {
    let id = egui::Id::unique(("connection icon", provider.key()));
    let texture = match ui.data(|data| data.get_temp::<egui::TextureHandle>(id)) {
        Some(texture) => texture,
        None => {
            let bytes: &[u8] = match provider {
                Provider::Steam => include_bytes!("../assets/connections/steam.png"),
                Provider::YouTube => include_bytes!("../assets/connections/youtube.png"),
                Provider::Reddit => include_bytes!("../assets/connections/reddit.png"),
                Provider::Spotify => include_bytes!("../assets/connections/spotify.png"),
                Provider::GitHub => include_bytes!("../assets/connections/github.png"),
                Provider::GitLab => include_bytes!("../assets/connections/gitlab.png"),
                Provider::Codeberg => include_bytes!("../assets/connections/codeberg.png"),
                Provider::Twitch => include_bytes!("../assets/connections/twitch.png"),
                Provider::Telegram => include_bytes!("../assets/connections/telegram.png"),
                Provider::Bluesky => include_bytes!("../assets/connections/bluesky.png"),
                Provider::Mastodon => include_bytes!("../assets/connections/mastodon.png"),
                Provider::SoundCloud => include_bytes!("../assets/connections/soundcloud.png"),
                Provider::X => include_bytes!("../assets/connections/x.png"),
                Provider::Threads => include_bytes!("../assets/connections/threads.png"),
                Provider::Instagram => include_bytes!("../assets/connections/instagram.png"),
                Provider::Facebook => include_bytes!("../assets/connections/facebook.png"),
                Provider::LinkedIn => include_bytes!("../assets/connections/linkedin.png"),
                Provider::Pinterest => include_bytes!("../assets/connections/pinterest.png"),
                Provider::TikTok => include_bytes!("../assets/connections/tiktok.png"),
                Provider::LastFm => include_bytes!("../assets/connections/lastfm.png"),
                Provider::Letterboxd => include_bytes!("../assets/connections/letterboxd.png"),
                Provider::AniList => include_bytes!("../assets/connections/anilist.png"),
                Provider::Snapchat => include_bytes!("../assets/connections/snapchat.png"),
                Provider::Roblox => include_bytes!("../assets/connections/roblox.png"),
            };
            let image = image::load_from_memory(bytes)
                .expect("a bundled connection icon is an image")
                .to_rgba8();
            let size = [image.width() as usize, image.height() as usize];
            let pixels = egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw());
            let texture = ui
                .ctx()
                .load_texture(provider.key(), pixels, Default::default());
            ui.data_mut(|data| data.insert_temp(id, texture.clone()));
            texture
        }
    };
    egui::Frame::new()
        .fill(egui::Color32::WHITE)
        .corner_radius(4.0)
        .inner_margin(egui::Margin::same(2))
        .show(ui, |ui| {
            ui.add(egui::Image::new((texture.id(), Vec2::splat(size))).alt_text(name(provider)))
        })
        .inner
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
        home.publish_settings();
        home.publish_card();
    }
}

/// Settings → Connected Apps: the accounts on the card, and which of them show.
pub fn apps_page(ui: &mut Ui, home: &mut Home) {
    let mut settings = home.voice.audio.settings();
    let before = settings.clone();
    // What is typed is saved as it goes, but a card and a sync only go out once the
    // person is done with the field, or picked something.
    let mut commit = false;

    ui::page_section(ui, t!("connections.links"));
    ui.weak(t!("connections.links_help"));

    // A compact list of services to add. A long row of marks runs off the page
    // once there are more than a handful of providers.
    ui.add_space(ui::SPACE_S);
    ui::caption_label(ui, t!("connections.add"));
    egui::Grid::new("connection-provider-list")
        .num_columns(2)
        .spacing([ui::SPACE_S, ui::SPACE_XS])
        .show(ui, |ui| {
            for (index, provider) in Provider::ALL.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = ui::SPACE_S;
                    icon(ui, *provider, 24.0);
                    if ui.button(name(*provider)).clicked() {
                        settings.connections.push(Connection {
                            provider: provider.key().to_owned(),
                            handle: String::new(),
                            verified: None,
                            name: None,
                            shown: true,
                        });
                        commit = true;
                    }
                });
                if index % 2 == 1 {
                    ui.end_row();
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
                icon(ui, provider, 24.0);
                ui.add(egui::Label::new(ui::bold(name(provider))).truncate());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui::small_close(ui, t!("connections.remove")).clicked() {
                        remove = Some(index);
                    }
                });
            });
            let field = ui.add(
                ui::field(&mut connection.handle)
                    .hint_text(t!("connections.handle_hint"))
                    .desired_width(f32::INFINITY),
            );
            if field.changed() {
                connection.verified = None;
                connection.name = None;
                home.connections.clear_steam_error(index);
                if home.connections.steam_row() == Some(index) {
                    home.connections.cancel_steam_verify();
                }
            }
            if field.lost_focus() {
                commit = true;
            }
            if provider.handle(&connection.handle).is_none() && !connection.handle.trim().is_empty()
            {
                error_text(ui, t!("connections.handle_error"));
            }
            if provider == Provider::Mastodon && connection.handle.trim().is_empty() {
                ui.weak(t!("connections.mastodon_hint"));
            }
            if provider != Provider::Steam
                && let Some(name) = &connection.name
            {
                ui.label(ui::bold(name.as_str()));
            }
            if provider == Provider::Steam {
                ui.add_space(ui::SPACE_XS);
                let verified = connection.verified.clone();
                if let Some(id) = verified {
                    if Provider::Steam.handle(&connection.handle).as_deref() == Some(id.as_str()) {
                        ui.horizontal(|ui| {
                            ui::badge(ui, t!("connections.verified"), ui::colors(ui).success);
                            if let Some(name) = &connection.name {
                                ui.label(ui::bold(name.as_str()));
                            }
                        });
                        ui.weak(t!("connections.verified_help"));
                    } else {
                        connection.verified = None;
                        connection.name = None;
                    }
                } else if home.connections.steam_row() == Some(index) {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.weak(t!("connections.verifying"));
                        if ui.link(t!("common.cancel")).clicked() {
                            home.connections.cancel_steam_verify();
                        }
                    });
                } else {
                    if ui::secondary(ui, t!("connections.verify_steam")).clicked() {
                        // Save what is typed before Steam returns, so the answer is
                        // matched against the row the person is looking at.
                        commit = true;
                        if let Err(error) = home
                            .connections
                            .start_steam_verify(index, &connection.handle)
                        {
                            home.error = Some(format!("{error:#}"));
                        }
                    }
                    if let Some(error) = home.connections.steam_error(index) {
                        error_text(ui, &t!("connections.verify_failed", reason = error));
                    }
                }
            }
            let label = t!("connections.display", app = name(provider));
            let shown = ui::toggle_row(
                ui,
                &mut connection.shown,
                &label,
                t!("connections.display_help"),
            );
            if shown.changed() {
                commit = true;
            }
        });
    }
    if let Some(index) = remove {
        home.connections.remove_row(index);
        settings.connections.remove(index);
        commit = true;
    }

    // A card is one encrypted field, so only so many links fit; say how many do.
    let wanted = (settings.connections.iter())
        .filter(|connection| connection.shown)
        .count();
    let card = Card {
        playing: String::new(),
        music: None,
        links: (settings.connections.iter())
            .filter(|connection| connection.shown)
            .map(|connection| rusttalk_core::connections::Link {
                provider: connection.provider.clone(),
                handle: connection.handle.clone(),
                name: connection.name.clone(),
            })
            .collect(),
        steam: None,
        steam_names: Default::default(),
    };
    let kept = card
        .plaintext()
        .map(|bytes| Card::received(&bytes).links.len())
        .unwrap_or(0);
    if kept < wanted {
        ui.add_space(ui::SPACE_S);
        ui.weak(t!("connections.too_many", kept = kept));
    }

    // What is playing on Spotify, from the person's own Spotify app.
    ui::page_section(ui, t!("connections.spotify"));
    ui.weak(t!("connections.spotify_help"));
    let mut client_id = settings.spotify_client_id.clone();
    let mut id_done = false;
    ui::setting_row(
        ui,
        t!("connections.spotify_id"),
        t!("connections.spotify_id_help"),
        |ui| {
            id_done = ui
                .add(
                    ui::field(&mut client_id)
                        .hint_text("Client ID")
                        .desired_width(260.0),
                )
                .lost_focus();
        },
    );
    if id_done {
        commit = true;
    }
    if client_id.trim() != settings.spotify_client_id.trim() {
        settings.spotify_client_id = client_id.trim().to_owned();
    }
    let state = home.spotify.state();
    match &state {
        State::Idle => {}
        State::SigningIn => {
            ui.weak(t!("connections.spotify_signing_in"));
        }
        State::On => match home.spotify.music() {
            Some(music) => {
                ui.weak(t!(
                    "connections.spotify_playing",
                    track = music.title,
                    artist = music.artist
                ));
            }
            None => {
                ui.weak(t!("connections.spotify_on"));
            }
        },
        State::Failed(reason) => {
            let text = t!("connections.spotify_failed", reason = reason);
            ui::error_text(ui, Some(&text));
        }
    }
    ui.horizontal(|ui| {
        if home.spotify.connected() {
            if ui::secondary(ui, t!("connections.disconnect")).clicked() {
                home.spotify.disconnect();
            }
        } else if ui::primary(ui, t!("connections.connect")).clicked() {
            let settings = settings.clone();
            home.voice.audio.set_settings(settings);
            if let Err(error) = home.spotify.start(&client_id) {
                home.error = Some(format!("{error:#}"));
            }
        }
    });

    if settings != before {
        home.voice.audio.set_settings(settings);
        if commit {
            home.publish_settings();
            home.publish_card();
        }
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

fn lock_names<T>(mutex: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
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
                    verified: None,
                    name: None,
                    shown: true,
                },
                Connection {
                    provider: "steam".into(),
                    handle: "menno-alt".into(),
                    verified: None,
                    name: None,
                    shown: true,
                },
                Connection {
                    provider: "spotify".into(),
                    handle: "abc123".into(),
                    verified: None,
                    name: None,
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
        let card = connections.card_for(&settings, "https://a.test/", None);
        assert_eq!(card.playing, "Hades II");
        assert_eq!(
            (card.shown()).collect::<Vec<_>>(),
            [(Provider::Steam, "menno"), (Provider::Steam, "menno-alt"),]
        );

        // Picked: only the servers turned on.
        settings.activity_where = Where::Picked;
        assert!(
            connections
                .card_for(&settings, "https://a.test/", None)
                .is_empty()
        );
        settings
            .activity_servers
            .insert("https://a.test/".into(), true);
        assert!(
            !connections
                .card_for(&settings, "https://a.test/", None)
                .is_empty()
        );
        assert!(
            connections
                .card_for(&settings, "https://b.test/", None)
                .is_empty()
        );

        // None: nothing leaves this computer.
        settings.activity_where = Where::None;
        assert!(
            connections
                .card_for(&settings, "https://a.test/", None)
                .is_empty()
        );

        // Sharing the game off keeps the links.
        settings.activity_where = Where::All;
        settings.share_activity = false;
        let card = connections.card_for(&settings, "https://a.test/", None);
        assert!(card.playing.is_empty());
        assert_eq!(card.links.len(), 2);
        connections.playing.clear();
    }

    #[test]
    fn a_connected_profile_carries_its_name() {
        let settings = Settings {
            connections: vec![Connection {
                provider: "github".into(),
                handle: "rust-lang".into(),
                verified: None,
                name: Some("Rust Language".into()),
                shown: true,
            }],
            ..Settings::default()
        };
        let card = Connections::default().card_for(&settings, "https://a.test/", None);
        assert_eq!(
            card.link_name(Provider::GitHub, "rust-lang"),
            Some("Rust Language")
        );
    }

    #[test]
    fn a_verified_steam_card_carries_a_checkable_proof() {
        let (_, identity) = rusttalk_core::identity::DeviceIdentity::create("Desktop").unwrap();
        let settings = Settings {
            connections: vec![Connection {
                provider: "steam".into(),
                handle: "76561198936327279".into(),
                verified: Some("76561198936327279".into()),
                name: Some("Olive".into()),
                shown: true,
            }],
            ..Settings::default()
        };
        let connections = Connections::default();
        let mut card = connections.card_for(&settings, "https://a.test/", None);
        let verified = connections.verified_steam(&settings, &card);
        card.prove_steam(&identity, &verified);
        let back = Card::received(&card.plaintext().expect("a card with a proof fits"));
        assert!(back.steam_verified(identity.certificate.person_id(), "76561198936327279"));
        assert_eq!(
            back.link_name(Provider::Steam, "76561198936327279"),
            Some("Olive")
        );
    }

    #[test]
    fn only_a_verified_steam_link_gets_a_proof() {
        let mut settings = Settings {
            connections: vec![Connection {
                provider: "steam".into(),
                handle: "https://steamcommunity.com/profiles/76561198936327279/".into(),
                verified: Some("76561198936327279".into()),
                name: Some("Olive".into()),
                shown: true,
            }],
            ..Settings::default()
        };
        let connections = Connections::default();
        let card = connections.card_for(&settings, "https://a.test/", None);
        assert_eq!(
            connections.verified_steam(&settings, &card),
            ["76561198936327279"]
        );

        // A handle changed without a new Steam sign-in no longer carries the proof.
        settings.connections[0].handle = "76561198000000000".into();
        assert!(connections.verified_steam(&settings, &card).is_empty());
        settings.connections[0].verified = None;
        assert!(connections.verified_steam(&settings, &card).is_empty());
    }

    #[test]
    fn the_same_track_further_on_is_not_republished() {
        let track = |title: &str, position_ms: u32, at: i64| Music {
            title: title.into(),
            artist: "Telefon Tel Aviv".into(),
            position_ms,
            duration_ms: 214_000,
            at,
            art: None,
        };
        // Ten-second polls move the track on, which readers do themselves.
        assert!(Connections::same_track(
            Some(&track("Ttv", 1_000, 10)),
            Some(&track("Ttv", 12_000, 11_000)),
        ));
        // Another track, or none, is worth a new card.
        assert!(!Connections::same_track(
            Some(&track("Ttv", 0, 0)),
            Some(&track("The Long Return", 0, 0)),
        ));
        assert!(!Connections::same_track(None, Some(&track("Ttv", 0, 0))));
        assert!(Connections::same_track(None, None));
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
