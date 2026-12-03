//! Connections: the small card a member may show on their profile, with what they are
//! playing and links to the profiles they choose to share. It travels sealed with the
//! space key like a bio, so a server stores ciphertext and never learns either.
//!
//! A card is deliberately small and strict: only the known providers, only the
//! handle part of a link, and never a link in the playing line. Anyone can send a card
//! to everyone on a server, so what arrives is cleaned again here before it is shown.

use std::collections::BTreeMap;

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use ed25519_dalek::{Signature, Signer as _};
use serde::{Deserialize, Serialize};

use crate::identity::{DeviceCertificate, DeviceIdentity, PersonId};

/// The most characters of a playing line; room for a long game title.
pub const PLAYING_CHARS: usize = 80;
/// The card's plaintext stays under the metadata cap (`keys::IMAGE_CIPHERTEXT`): a
/// track's album picture (at most [`ART_CHARS`]) and many links fit; `Card::plaintext`
/// drops links that no longer do.
pub const MAX_BYTES: usize = 64 * 1024;
/// Cards keep at most this many links; the size cap usually bites first.
pub const MAX_LINKS: usize = 32;
/// The most characters a provider profile name keeps on the card.
pub const NAME_CHARS: usize = 40;

/// A place a member can link their profile from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Steam,
    YouTube,
    Reddit,
    Spotify,
    GitHub,
    GitLab,
    Codeberg,
    Twitch,
    Telegram,
    Bluesky,
    Mastodon,
    SoundCloud,
    X,
    Threads,
    Instagram,
    Facebook,
    LinkedIn,
    Pinterest,
    TikTok,
    LastFm,
    Letterboxd,
    AniList,
    Snapchat,
    Roblox,
}

impl Provider {
    pub const ALL: [Provider; 24] = [
        Self::Steam,
        Self::YouTube,
        Self::Reddit,
        Self::Spotify,
        Self::GitHub,
        Self::GitLab,
        Self::Codeberg,
        Self::Twitch,
        Self::Telegram,
        Self::Bluesky,
        Self::Mastodon,
        Self::SoundCloud,
        Self::X,
        Self::Threads,
        Self::Instagram,
        Self::Facebook,
        Self::LinkedIn,
        Self::Pinterest,
        Self::TikTok,
        Self::LastFm,
        Self::Letterboxd,
        Self::AniList,
        Self::Snapchat,
        Self::Roblox,
    ];

    /// How the provider is named in a card, and shown in the app.
    pub fn key(self) -> &'static str {
        match self {
            Self::Steam => "steam",
            Self::YouTube => "youtube",
            Self::Reddit => "reddit",
            Self::Spotify => "spotify",
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
            Self::Codeberg => "codeberg",
            Self::Twitch => "twitch",
            Self::Telegram => "telegram",
            Self::Bluesky => "bluesky",
            Self::Mastodon => "mastodon",
            Self::SoundCloud => "soundcloud",
            Self::X => "x",
            Self::Threads => "threads",
            Self::Instagram => "instagram",
            Self::Facebook => "facebook",
            Self::LinkedIn => "linkedin",
            Self::Pinterest => "pinterest",
            Self::TikTok => "tiktok",
            Self::LastFm => "lastfm",
            Self::Letterboxd => "letterboxd",
            Self::AniList => "anilist",
            Self::Snapchat => "snapchat",
            Self::Roblox => "roblox",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|provider| provider.key() == key)
    }

    /// The address of `handle`'s profile on the provider. Steam has two shapes: a
    /// custom name lives under `/id/`, a numeric account ID under `/profiles/`.
    pub fn url(self, handle: &str) -> String {
        match self {
            Self::Steam if is_steam_id(handle) => {
                format!("https://steamcommunity.com/profiles/{handle}")
            }
            Self::Steam => format!("https://steamcommunity.com/id/{handle}"),
            Self::YouTube => format!("https://www.youtube.com/@{handle}"),
            Self::Reddit => format!("https://www.reddit.com/user/{handle}"),
            Self::Spotify => format!("https://open.spotify.com/user/{handle}"),
            Self::GitHub => format!("https://github.com/{handle}"),
            Self::GitLab => format!("https://gitlab.com/{handle}"),
            Self::Codeberg => format!("https://codeberg.org/{handle}"),
            Self::Twitch => format!("https://www.twitch.tv/{handle}"),
            Self::Telegram => format!("https://t.me/{handle}"),
            Self::Bluesky => format!("https://bsky.app/profile/{handle}"),
            Self::Mastodon => {
                let (user, host) = handle
                    .rsplit_once('@')
                    .unwrap_or((handle, "mastodon.social"));
                format!("https://{host}/@{user}")
            }
            Self::SoundCloud => format!("https://soundcloud.com/{handle}"),
            Self::X => format!("https://x.com/{handle}"),
            Self::Threads => format!("https://www.threads.net/@{handle}"),
            Self::Instagram => format!("https://www.instagram.com/{handle}/"),
            Self::Facebook => format!("https://www.facebook.com/{handle}"),
            Self::LinkedIn => format!("https://www.linkedin.com/in/{handle}/"),
            Self::Pinterest => format!("https://www.pinterest.com/{handle}/"),
            Self::TikTok => format!("https://www.tiktok.com/@{handle}"),
            Self::LastFm => format!("https://www.last.fm/user/{handle}"),
            Self::Letterboxd => format!("https://letterboxd.com/{handle}/"),
            Self::AniList => format!("https://anilist.co/user/{handle}/"),
            Self::Snapchat => format!("https://www.snapchat.com/add/{handle}"),
            Self::Roblox => format!("https://www.roblox.com/users/profile?username={handle}"),
        }
    }

    /// The provider's own address, without `www.`. Mastodon's address is the
    /// instance in the handle, so it has none.
    fn host(self) -> &'static str {
        match self {
            Self::Steam => "steamcommunity.com",
            Self::YouTube => "youtube.com",
            Self::Reddit => "reddit.com",
            Self::Spotify => "open.spotify.com",
            Self::GitHub => "github.com",
            Self::GitLab => "gitlab.com",
            Self::Codeberg => "codeberg.org",
            Self::Twitch => "twitch.tv",
            Self::Telegram => "t.me",
            Self::Bluesky => "bsky.app",
            Self::Mastodon => "",
            Self::SoundCloud => "soundcloud.com",
            Self::X => "x.com",
            Self::Threads => "threads.net",
            Self::Instagram => "instagram.com",
            Self::Facebook => "facebook.com",
            Self::LinkedIn => "linkedin.com",
            Self::Pinterest => "pinterest.com",
            Self::TikTok => "tiktok.com",
            Self::LastFm => "last.fm",
            Self::Letterboxd => "letterboxd.com",
            Self::AniList => "anilist.co",
            Self::Snapchat => "snapchat.com",
            Self::Roblox => "roblox.com",
        }
    }

    /// The shortest and longest handle the provider has.
    fn lengths(self) -> (usize, usize) {
        match self {
            Self::Steam => (2, 40),
            Self::YouTube => (3, 30),
            Self::Reddit => (3, 20),
            Self::Spotify => (5, 40),
            Self::GitHub => (1, 39),
            Self::GitLab => (1, 64),
            Self::Codeberg => (1, 39),
            Self::Twitch => (1, 25),
            Self::Telegram => (5, 32),
            Self::Bluesky => (3, 100),
            Self::Mastodon => (3, 100),
            Self::SoundCloud => (1, 64),
            Self::X => (1, 15),
            Self::Threads => (1, 30),
            Self::Instagram => (1, 30),
            Self::Facebook => (1, 64),
            Self::LinkedIn => (1, 100),
            Self::Pinterest => (1, 64),
            Self::TikTok => (1, 24),
            Self::LastFm => (1, 64),
            Self::Letterboxd => (1, 64),
            Self::AniList => (1, 64),
            Self::Snapchat => (1, 30),
            Self::Roblox => (1, 30),
        }
    }

    /// The handle someone means by `typed`: a bare handle, or a link to a profile on
    /// this provider's own address. `None` when it is neither.
    pub fn handle(self, typed: &str) -> Option<String> {
        if self == Self::Mastodon {
            return mastodon_handle(typed);
        }
        let typed = typed.trim();
        let handle = if typed.contains('/') {
            let link = if typed.contains("://") {
                typed.to_owned()
            } else {
                format!("https://{typed}")
            };
            let url = url::Url::parse(&link).ok()?;
            if !matches!(url.scheme(), "http" | "https") {
                return None;
            }
            let host = url.host_str()?.to_ascii_lowercase();
            let host = host.strip_prefix("www.").unwrap_or(&host);
            let expected = self.host();
            if host != expected
                && !(self == Self::X && host == "twitter.com")
                && !(self == Self::Threads && host == "threads.com")
            {
                return None;
            }
            let parts: Vec<&str> = url.path().split('/').filter(|p| !p.is_empty()).collect();
            match (self, parts.as_slice()) {
                (Self::Steam, [kind, handle]) if matches!(*kind, "id" | "profiles") => {
                    (*handle).to_owned()
                }
                (Self::YouTube, [handle]) if handle.starts_with('@') => (*handle).to_owned(),
                (Self::Reddit, [kind, handle, ..]) if matches!(*kind, "user" | "u") => {
                    (*handle).to_owned()
                }
                (Self::Spotify, ["user", handle, ..]) => (*handle).to_owned(),
                (
                    Self::GitHub
                    | Self::GitLab
                    | Self::Codeberg
                    | Self::Twitch
                    | Self::Telegram
                    | Self::SoundCloud
                    | Self::X
                    | Self::Instagram
                    | Self::Facebook
                    | Self::Pinterest
                    | Self::Letterboxd,
                    [handle],
                ) => (*handle).to_owned(),
                (Self::Bluesky, ["profile", handle]) => (*handle).to_owned(),
                (Self::Threads | Self::TikTok, [handle]) if handle.starts_with('@') => {
                    (*handle).to_owned()
                }
                (Self::LinkedIn, ["in", handle, ..]) => (*handle).to_owned(),
                (Self::LastFm, ["user", handle]) => (*handle).to_owned(),
                (Self::AniList, ["user", handle, ..]) => (*handle).to_owned(),
                (Self::Snapchat, ["add", handle]) => (*handle).to_owned(),
                (Self::Roblox, ["users", "profile"]) => (url.query_pairs())
                    .find(|(key, _)| key == "username")?
                    .1
                    .into_owned(),
                _ => return None,
            }
        } else {
            typed.to_owned()
        };
        self.clean(&handle)
    }

    /// `handle` as it is stored: the provider's own characters and length only.
    fn clean(self, handle: &str) -> Option<String> {
        let handle = handle.strip_prefix('@').unwrap_or(handle);
        let (shortest, longest) = self.lengths();
        (handle.chars().count() >= shortest
            && handle.len() <= longest
            && handle
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
        .then(|| handle.to_owned())
    }
}

fn mastodon_handle(typed: &str) -> Option<String> {
    let typed = typed.trim();
    if typed.contains('/') {
        let link = if typed.contains("://") {
            typed.to_owned()
        } else {
            format!("https://{typed}")
        };
        let url = url::Url::parse(&link).ok()?;
        if !matches!(url.scheme(), "http" | "https") {
            return None;
        }
        let host = url.host_str()?.to_owned();
        let parts: Vec<&str> = url.path().split('/').filter(|p| !p.is_empty()).collect();
        let user = match parts.as_slice() {
            [user] => user.strip_prefix('@')?,
            ["users", user] => user,
            _ => return None,
        };
        return clean_mastodon(user, &host);
    }
    let rest = typed.strip_prefix('@').unwrap_or(typed);
    let (user, host) = rest.split_once('@')?;
    clean_mastodon(user, host)
}

fn clean_mastodon(user: &str, host: &str) -> Option<String> {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if user.is_empty()
        || user.len() > 64
        || !user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        || host.len() > 253
        || !host.contains('.')
        || host == "localhost"
        || host.ends_with(".local")
        || host.ends_with(".internal")
        || host.parse::<std::net::IpAddr>().is_ok()
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
    {
        return None;
    }
    Some(format!("{user}@{host}"))
}

/// A Steam account ID (SteamID64): 17 digits starting with `7656119`. Steam serves
/// those only at `/profiles/<id>`; `/id/<id>` is an error page.
pub fn is_steam_id(handle: &str) -> bool {
    handle.len() == 17
        && handle.starts_with("7656119")
        && handle.bytes().all(|byte| byte.is_ascii_digit())
}

/// One account on another site, as it travels on a card. A person may have any
/// number of them, several on the same site.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    /// The provider's key, as [`Provider::key`] writes it.
    pub provider: String,
    /// The handle part of their profile there.
    pub handle: String,
    /// The name the provider shows, when this device could read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// A Steam account this person verified with Steam OpenID, as their own device
/// signed it. The card is sealed with the space key; the proof binds the account to
/// the person's device certificate, so a server or another member cannot add one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteamProof {
    /// The device certificate, base64 (public part only).
    pub device: String,
    /// The SteamID64s this device verified, sorted.
    pub ids: Vec<String>,
    /// The device key's signature over the person and `ids`.
    pub signature: String,
}

/// What a person is listening to, as their own device sent it. Missing fields read as
/// empty, so a card written by another version still shows what it has.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Music {
    pub title: String,
    pub artist: String,
    pub position_ms: u32,
    pub duration_ms: u32,
    /// Unix milliseconds when `position_ms` was read, so a reader can move it on while
    /// the same track keeps playing.
    pub at: i64,
    /// The album picture, base64 of a small JPEG, taken and sealed by the sharer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub art: Option<String>,
}

/// What a member shares about what they are doing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Card {
    /// What they are playing, as their own device found it.
    pub playing: String,
    /// What they are listening to, when they share it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub music: Option<Music>,
    /// Their profiles, in the order they added them.
    #[serde(deserialize_with = "links_from_any")]
    pub links: Vec<Link>,
    /// The Steam accounts this person verified on their device, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam: Option<SteamProof>,
    /// The Steam profile names for those accounts, as Steam showed them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub steam_names: BTreeMap<String, String>,
}

impl Card {
    /// The bytes to seal; `None` when the card shows nothing, which clears it. Links
    /// that no longer fit the metadata cap are dropped from the end, so a card with
    /// many connections still shares the first ones instead of nothing.
    pub fn plaintext(&self) -> Option<Vec<u8>> {
        let mut card = self.clone().cleaned();
        if card.is_empty() {
            return None;
        }
        loop {
            let bytes = serde_json::to_vec(&card).ok()?;
            if bytes.len() <= MAX_BYTES {
                return Some(bytes);
            }
            if card.links.pop().is_some() {
                // The proof covers the links as they were signed; a shortened card
                // cannot keep it. Names for a dropped link go with it.
                card.steam = None;
                card.steam_names.clear();
                continue;
            }
            if card.music.take().is_some() {
                continue;
            }
            return None;
        }
    }

    /// A card as received from someone else: anything unknown, oversized or hostile
    /// is dropped, so a card sent to everyone can only show what a card may show.
    pub fn received(clear: &[u8]) -> Card {
        serde_json::from_slice::<Card>(clear)
            .map(Card::cleaned)
            .unwrap_or_default()
    }

    /// Drop what this app does not render, and cap the rest.
    pub fn cleaned(mut self) -> Card {
        self.playing = clean_playing(&self.playing);
        self.music = self.music.and_then(Music::cleaned);
        let mut seen = std::collections::BTreeSet::new();
        self.links = (self.links.into_iter())
            .filter_map(|link| {
                let provider = Provider::from_key(&link.provider)?;
                let handle = provider.handle(&link.handle)?;
                let name = link.name.and_then(|name| clean_name(&name));
                let link = Link {
                    provider: provider.key().to_owned(),
                    handle,
                    name,
                };
                seen.insert((link.provider.clone(), link.handle.clone()))
                    .then_some(link)
            })
            .take(MAX_LINKS)
            .collect();
        self.steam = self.steam.and_then(|proof| proof.cleaned(&self.links));
        // Cards from the first Steam-name build kept names in a separate map; fold
        // them onto their links so old and new cards show the same names.
        if !self.steam_names.is_empty() {
            for link in &mut self.links {
                if link.provider == "steam" && link.name.is_none() {
                    link.name = self
                        .steam_names
                        .get(&link.handle)
                        .and_then(|name| clean_name(name));
                }
            }
            self.steam_names.clear();
        }
        self
    }

    /// Add a proof for the Steam accounts this person verified, signed by this
    /// device. Only IDs with a Steam link on the card are kept. Does nothing when
    /// this device has no public certificate to show.
    pub fn prove_steam(&mut self, identity: &DeviceIdentity, ids: &[String]) {
        let mut ids: Vec<String> = (ids.iter()).filter(|id| is_steam_id(id)).cloned().collect();
        ids.sort();
        ids.dedup();
        ids.retain(|id| {
            self.links
                .iter()
                .any(|link| link.provider == "steam" && link.handle == *id)
        });
        if ids.is_empty() {
            self.steam = None;
            return;
        }
        let Ok(device) = identity.certificate.public_bytes() else {
            return;
        };
        let payload = steam_proof_payload(identity.certificate.person_id(), &ids);
        let signature = identity.signing_key.sign(&payload);
        self.steam = Some(SteamProof {
            device: BASE64.encode(device),
            ids,
            signature: BASE64.encode(signature.to_bytes()),
        });
    }

    /// Whether `handle` is a Steam account this card's proof covers for `person`.
    pub fn steam_verified(&self, person: &PersonId, handle: &str) -> bool {
        (self.steam.as_ref())
            .is_some_and(|proof| proof.ids.iter().any(|id| id == handle) && proof.verifies(person))
    }

    /// The name the provider shows for `handle`, when the card carries one.
    pub fn link_name(&self, provider: Provider, handle: &str) -> Option<&str> {
        (self.links.iter())
            .find(|link| {
                Provider::from_key(&link.provider) == Some(provider) && link.handle == handle
            })
            .and_then(|link| link.name.as_deref())
    }

    pub fn is_empty(&self) -> bool {
        self.playing.is_empty() && self.music.is_none() && self.links.is_empty()
    }

    /// Each link with the provider it is on, as this app may show it.
    pub fn shown(&self) -> impl Iterator<Item = (Provider, &str)> + '_ {
        (self.links.iter())
            .filter_map(|link| Some((Provider::from_key(&link.provider)?, link.handle.as_str())))
    }
}

impl SteamProof {
    /// Drop anything this app cannot check, and keep only accounts that still have
    /// a Steam link on the card. A proof with nothing left is dropped.
    fn cleaned(mut self, links: &[Link]) -> Option<Self> {
        if self.ids.len() > MAX_LINKS
            || self.device.len() > 512
            || self.signature.len() > 128
            || !self.device.bytes().all(base64_byte)
            || !self.signature.bytes().all(base64_byte)
        {
            return None;
        }
        self.ids.retain(|id| is_steam_id(id));
        self.ids.sort();
        self.ids.dedup();
        self.ids.retain(|id| {
            links
                .iter()
                .any(|link| link.provider == "steam" && link.handle == *id)
        });
        (!self.ids.is_empty()).then_some(self)
    }

    /// Whether this proof was made by a device certificate of `person` for exactly
    /// the IDs it names.
    pub fn verifies(&self, person: &PersonId) -> bool {
        if self.ids.len() > MAX_LINKS
            || self.ids.windows(2).any(|pair| pair[0] >= pair[1])
            || !self.ids.iter().all(|id| is_steam_id(id))
        {
            return false;
        }
        let Ok(device) = BASE64.decode(&self.device) else {
            return false;
        };
        let Ok(certificate) = DeviceCertificate::verify(*person, &device) else {
            return false;
        };
        let Ok(signature) = BASE64.decode(&self.signature) else {
            return false;
        };
        let Ok(signature) = Signature::from_slice(&signature) else {
            return false;
        };
        certificate
            .signing_key()
            .verify_strict(&steam_proof_payload(person, &self.ids), &signature)
            .is_ok()
    }
}

fn base64_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'=')
}

/// The bytes a device signs for its verified Steam accounts. The person is included,
/// so a proof cannot be moved to another person, and each ID is length-prefixed, so
/// two different lists cannot share an encoding.
fn steam_proof_payload(person: &PersonId, ids: &[String]) -> Vec<u8> {
    let mut payload = b"rusttalk-steam-proof-v1\0".to_vec();
    payload.extend_from_slice(person);
    for id in ids {
        payload.extend_from_slice(&(id.len() as u16).to_be_bytes());
        payload.extend_from_slice(id.as_bytes());
    }
    payload
}

/// Cards used to hold one handle per provider in a map; accept both shapes, so a card
/// stored by an older build still shows.
fn links_from_any<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Vec<Link>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Any {
        List(Vec<Link>),
        Map(BTreeMap<String, String>),
    }
    Ok(match Any::deserialize(input)? {
        Any::List(list) => list,
        Any::Map(map) => (map.into_iter())
            .map(|(provider, handle)| Link {
                provider,
                handle,
                name: None,
            })
            .collect(),
    })
}

/// The most a track's line and artist may hold.
pub const TITLE_CHARS: usize = 100;
pub const ARTIST_CHARS: usize = 80;
/// The most a base64 album picture may hold: about 36 KB of JPEG, enough for a 96×96
/// cover, and far under the field's own cap.
pub const ART_CHARS: usize = 48_000;

impl Music {
    /// The track as it may be shown, or `None` when nothing is left of it.
    pub fn cleaned(mut self) -> Option<Music> {
        self.title = cut(&one_line(&self.title), TITLE_CHARS);
        self.artist = cut(&one_line(&self.artist), ARTIST_CHARS);
        if self.title.is_empty() {
            return None;
        }
        // A track longer than six hours, or a position past its end, is not real.
        self.duration_ms = self.duration_ms.min(6 * 60 * 60 * 1000);
        self.position_ms = self.position_ms.min(self.duration_ms);
        if self.at <= 0 {
            self.at = 0;
        }
        self.art = (self.art.take()).filter(|art| {
            !art.is_empty()
                && art.len() <= ART_CHARS
                && art
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '-' | '_'))
        });
        Some(self)
    }

    /// How far into the track they are, moving it on by the time since it was read.
    pub fn progress_ms(&self, now_ms: i64) -> u32 {
        let moved = (now_ms - self.at).max(0).min(i64::from(self.duration_ms)) as u32;
        self.position_ms.saturating_add(moved).min(self.duration_ms)
    }
}

/// `text` on one line, without control characters, and nothing at all if it holds a
/// link, since a card is not a way to put a link on everyone's screen.
pub fn one_line(text: &str) -> String {
    if crate::names::contains_link(text) {
        return String::new();
    }
    let mut line: String = (text.chars())
        .map(|c| if c.is_control() { ' ' } else { c })
        .skip_while(|c: &char| c.is_whitespace())
        .collect();
    while line.ends_with(char::is_whitespace) {
        line.pop();
    }
    line
}

/// `text` cut to `chars` characters, without whitespace left at the end.
fn cut(text: &str, chars: usize) -> String {
    let mut line: String = text.chars().take(chars).collect();
    while line.ends_with(char::is_whitespace) {
        line.pop();
    }
    line
}

/// `text` as a playing line: one line, at most [`PLAYING_CHARS`].
pub fn clean_playing(text: &str) -> String {
    cut(&one_line(text), PLAYING_CHARS)
}

/// `text` as a provider profile name: one line, at most [`NAME_CHARS`], and
/// nothing at all when it holds a link.
pub fn clean_name(text: &str) -> Option<String> {
    let name = cut(&one_line(text), NAME_CHARS);
    (!name.is_empty()).then_some(name)
}

/// The game in a Steam library path: the folder after `steamapps/common`. Steam names
/// that folder after the game, so a running process tells which game without a list of
/// games to look in. Works for Windows and Linux paths alike.
pub fn steam_game(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.split(['/', '\\']).collect();
    let at = (parts.iter()).position(|part| part.eq_ignore_ascii_case("steamapps"))?;
    if !parts.get(at + 1)?.eq_ignore_ascii_case("common") {
        return None;
    }
    let name = clean_playing(parts.get(at + 2)?);
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_come_from_links_or_typed_handles() {
        let cases = [
            (Provider::Steam, "menno", "menno"),
            (
                Provider::Steam,
                "https://steamcommunity.com/id/menno/",
                "menno",
            ),
            (
                Provider::Steam,
                "steamcommunity.com/profiles/76561198000000000",
                "76561198000000000",
            ),
            (
                Provider::YouTube,
                "https://www.youtube.com/@RustTalkCrew",
                "RustTalkCrew",
            ),
            (Provider::YouTube, "@RustTalkCrew", "RustTalkCrew"),
            (Provider::Reddit, "some_one", "some_one"),
            (
                Provider::Reddit,
                "https://reddit.com/user/some_one/videos",
                "some_one",
            ),
            (Provider::Spotify, "open.spotify.com/user/abc123", "abc123"),
            (
                Provider::GitHub,
                "https://github.com/rust-lang",
                "rust-lang",
            ),
            (Provider::GitLab, "gitlab.com/gitlab", "gitlab"),
            (
                Provider::Codeberg,
                "https://codeberg.org/forgejo",
                "forgejo",
            ),
            (Provider::Twitch, "https://www.twitch.tv/shroud", "shroud"),
            (Provider::Telegram, "https://t.me/durov", "durov"),
            (
                Provider::Bluesky,
                "https://bsky.app/profile/bsky.app",
                "bsky.app",
            ),
            (
                Provider::Mastodon,
                "https://mastodon.social/@Gargron",
                "Gargron@mastodon.social",
            ),
            (
                Provider::Mastodon,
                "@Gargron@mastodon.social",
                "Gargron@mastodon.social",
            ),
            (
                Provider::SoundCloud,
                "https://soundcloud.com/spotify",
                "spotify",
            ),
            (Provider::X, "https://twitter.com/jack", "jack"),
            (
                Provider::Threads,
                "https://www.threads.net/@instagram",
                "instagram",
            ),
            (
                Provider::Instagram,
                "https://www.instagram.com/instagram/",
                "instagram",
            ),
            (Provider::Facebook, "https://www.facebook.com/zuck", "zuck"),
            (
                Provider::LinkedIn,
                "https://www.linkedin.com/in/williamhgates/",
                "williamhgates",
            ),
            (
                Provider::Pinterest,
                "https://www.pinterest.com/pinterest/",
                "pinterest",
            ),
            (Provider::TikTok, "https://www.tiktok.com/@tiktok", "tiktok"),
            (Provider::LastFm, "https://www.last.fm/user/RJ", "RJ"),
            (Provider::Letterboxd, "https://letterboxd.com/dave/", "dave"),
            (
                Provider::AniList,
                "https://anilist.co/user/AniList/",
                "AniList",
            ),
            (
                Provider::Snapchat,
                "https://www.snapchat.com/add/snapchat",
                "snapchat",
            ),
            (
                Provider::Roblox,
                "https://www.roblox.com/users/profile?username=Roblox",
                "Roblox",
            ),
        ];
        for (provider, typed, handle) in cases {
            assert_eq!(
                provider.handle(typed).as_deref(),
                Some(handle),
                "{typed} as {}",
                provider.key()
            );
        }
        // The address a stored handle opens.
        assert_eq!(
            Provider::Steam.url("menno"),
            "https://steamcommunity.com/id/menno"
        );
        assert_eq!(
            Provider::YouTube.url("RustTalkCrew"),
            "https://www.youtube.com/@RustTalkCrew"
        );
        assert_eq!(
            Provider::Mastodon.url("Gargron@mastodon.social"),
            "https://mastodon.social/@Gargron"
        );
        assert_eq!(
            Provider::GitHub.url("rust-lang"),
            "https://github.com/rust-lang"
        );
    }

    #[test]
    fn steam_names_from_an_older_card_move_onto_the_link() {
        let old = br#"{"playing":"","links":[{"provider":"steam","handle":"76561198000000000"}],"steam_names":{"76561198000000000":"Olive"}}"#;
        let card = Card::received(old);
        assert_eq!(
            card.link_name(Provider::Steam, "76561198000000000"),
            Some("Olive")
        );
        let sent = String::from_utf8(card.plaintext().expect("a card fits")).unwrap();
        assert!(sent.contains("\"name\":\"Olive\""));
        assert!(!sent.contains("steam_names"));
    }

    #[test]
    fn a_steam_id_opens_the_profiles_address() {
        let id = "76561198936327279";
        // The same account, typed as a profile link, the older /id/ link or its ID.
        for typed in [
            format!("https://steamcommunity.com/profiles/{id}/"),
            format!("https://steamcommunity.com/id/{id}"),
            id.to_owned(),
        ] {
            assert_eq!(Provider::Steam.handle(&typed).as_deref(), Some(id));
        }
        // Steam serves the numeric form only under /profiles/; /id/<id> is an error.
        assert_eq!(
            Provider::Steam.url(id),
            format!("https://steamcommunity.com/profiles/{id}")
        );
        // A custom name still uses /id/.
        assert_eq!(
            Provider::Steam.url("menno"),
            "https://steamcommunity.com/id/menno"
        );
        // Only a full account ID switches to /profiles/.
        assert_eq!(
            Provider::Steam.url("7656119"),
            "https://steamcommunity.com/id/7656119"
        );
    }

    #[test]
    fn a_steam_proof_is_bound_to_the_person_and_the_card() {
        let (_, identity) = DeviceIdentity::create("Desktop").expect("identity");
        let id = "76561198936327279".to_owned();
        let mut card = Card {
            links: vec![Link {
                provider: "steam".into(),
                handle: id.clone(),
                name: None,
            }],
            ..Card::default()
        };
        card.prove_steam(&identity, &[id.clone()]);
        card.links[0].name = Some("Olive".into());
        assert_eq!(card.link_name(Provider::Steam, &id), Some("Olive"));
        // A name with a link is no name at all.
        assert_eq!(clean_name("See steamcommunity.com/id/olive"), None);
        assert!(card.steam_verified(identity.certificate.person_id(), &id));
        assert!(!card.steam_verified(identity.certificate.person_id(), "76561198000000000"));

        // Another person's certificate cannot carry this proof.
        let (_, other) = DeviceIdentity::create("Other").expect("identity");
        assert!(!card.steam_verified(other.certificate.person_id(), &id));

        // It survives the sealed card, and goes away with the link it covers.
        let bytes = card.plaintext().expect("a card with a proof fits");
        let received = Card::received(&bytes);
        assert!(received.steam_verified(identity.certificate.person_id(), &id));
        assert_eq!(received.link_name(Provider::Steam, &id), Some("Olive"));
        let mut without = received.clone();
        without.links.clear();
        assert!(without.cleaned().steam.is_none());

        // A proof cannot be moved to another account.
        let mut changed = received;
        if let Some(proof) = &mut changed.steam {
            proof.ids = vec!["76561198000000000".into()];
        }
        assert!(!changed.steam_verified(identity.certificate.person_id(), "76561198000000000"));
    }

    #[test]
    fn links_to_another_site_or_another_page_are_refused() {
        let cases = [
            (Provider::Steam, "https://evil.test/id/menno"),
            (Provider::Steam, "https://steamcommunity.com/market"),
            (Provider::YouTube, "https://youtube.com/watch?v=abc"),
            (Provider::YouTube, "https://youtube.com/channel/UCabc"),
            (Provider::Reddit, "https://reddit.com/r/rust"),
            (Provider::Spotify, "https://open.spotify.com/track/abc"),
            (Provider::Spotify, "https://open.spotify.com/user/"),
            // Wrong characters or too short.
            (Provider::Steam, "a"),
            (Provider::Reddit, "a b"),
            (Provider::YouTube, "https://youtube.com/@x"),
            (Provider::Reddit, "javascript:alert(1)"),
            (Provider::Mastodon, "@user@127.0.0.1"),
            (Provider::Mastodon, "@user@localhost"),
            (Provider::Mastodon, "user"),
        ];
        for (provider, typed) in cases {
            assert_eq!(provider.handle(typed), None, "{typed}");
        }
    }

    #[test]
    fn a_card_only_carries_what_the_app_shows() {
        let card = Card {
            playing: "  Hades II\n ".into(),
            music: None,
            links: vec![
                Link {
                    provider: "steam".into(),
                    handle: "menno".into(),
                    name: None,
                },
                Link {
                    provider: "youtube".into(),
                    handle: "https://youtube.com/@crew".into(),
                    name: None,
                },
            ],
            steam: None,
            steam_names: BTreeMap::new(),
        };
        let sent = Card::received(&card.plaintext().unwrap());
        assert_eq!(sent.playing, "Hades II");
        assert_eq!(sent.links.len(), 2);
        assert_eq!(
            (sent.shown())
                .find(|(provider, _)| *provider == Provider::Steam)
                .map(|(provider, handle)| provider.url(handle))
                .as_deref(),
            Some("https://steamcommunity.com/id/menno")
        );

        // Cards saved by the first build held one handle per provider in a map.
        let old = br#"{"playing":"Hades II","links":{"steam":"menno"}}"#;
        assert_eq!(
            Card::received(old).links,
            [Link {
                provider: "steam".into(),
                handle: "menno".into(),
                name: None
            }]
        );

        // A hostile card: an unknown provider, a bad handle, a link in the line, control
        // characters and an overlong title.
        let hostile = serde_json::json!({
            "playing": format!("{}\u{7}", "x".repeat(300)),
            "links": [
                {"provider": "steam", "handle": "a/b"},
                {"provider": "mine", "handle": "abc"},
                {"provider": "spotify", "handle": "abc123"},
            ],
        });
        let card = Card::received(hostile.to_string().as_bytes());
        assert_eq!(card.playing.chars().count(), PLAYING_CHARS);
        assert!(!card.playing.contains('\u{7}'));
        assert_eq!(card.links.len(), 1);
        assert_eq!(card.links[0].provider, "spotify");

        // Several accounts on one site are fine, in order, without exact copies.
        let several = serde_json::json!({"links": [
            {"provider": "steam", "handle": "one"},
            {"provider": "steam", "handle": "two"},
            {"provider": "steam", "handle": "one"},
        ]});
        let card = Card::received(several.to_string().as_bytes());
        assert_eq!(
            (card.links.iter())
                .map(|link| link.handle.as_str())
                .collect::<Vec<_>>(),
            ["one", "two"]
        );

        // Nothing at all is not a card.
        assert!(Card::received(b"not json").is_empty());
        assert!(Card::received(b"{\"playing\":\"https://evil.test\"}").is_empty());
        assert!(Card::default().plaintext().is_none());
    }

    #[test]
    fn the_longest_card_still_fits_under_the_activity_cap() {
        let mut card = Card {
            playing: "😀".repeat(PLAYING_CHARS),
            ..Card::default()
        };
        for provider in Provider::ALL {
            let handle = if provider == Provider::Mastodon {
                format!("{}@example.social", "a".repeat(20))
            } else {
                "a".repeat(provider.lengths().1)
            };
            card.links.push(Link {
                provider: provider.key().into(),
                handle,
                name: None,
            });
        }
        let bytes = card.plaintext().expect("a full card fits");
        assert!(bytes.len() <= MAX_BYTES);
        assert!(bytes.len() < crate::keys::IMAGE_CIPHERTEXT);
        let back = Card::received(&bytes);
        assert_eq!(back.playing.chars().count(), PLAYING_CHARS);
        assert_eq!(back.links.len(), Provider::ALL.len());
    }

    #[test]
    fn a_card_with_many_links_shares_what_fits() {
        let card = Card {
            links: (0..40)
                .map(|n| Link {
                    provider: "steam".into(),
                    handle: format!("user{n}"),
                    name: None,
                })
                .collect(),
            ..Card::default()
        };
        let bytes = card.plaintext().expect("some links still fit");
        assert!(bytes.len() <= MAX_BYTES);
        let back = Card::received(&bytes);
        assert!(back.links.len() > 5, "{} links kept", back.links.len());
        assert!(back.links.len() < 40);
        assert_eq!(back.links[0].handle, "user0");
    }

    #[test]
    fn a_track_is_shown_as_sent_and_moves_on() {
        let card = Card {
            music: Some(Music {
                title: "MYSTIC STYLES".into(),
                artist: "Adi T".into(),
                position_ms: 25_000,
                duration_ms: 183_000,
                at: 1_000,
                art: None,
            }),
            ..Card::default()
        };
        let music = Card::received(&card.plaintext().unwrap())
            .music
            .expect("the track travels");
        assert_eq!(music.title, "MYSTIC STYLES");
        assert_eq!(music.artist, "Adi T");
        // Ten seconds after it was read, it is ten seconds further.
        assert_eq!(music.progress_ms(11_000), 35_000);
        // It never runs past its end, whatever the reader's clock says.
        assert_eq!(music.progress_ms(999_000), 183_000);

        // A link in the title leaves no track at all; wild lengths are cut to reality.
        let hostile = serde_json::json!({"music": {
            "title": "https://evil.test", "artist": "x",
            "position_ms": 1, "duration_ms": 999999999u64, "at": 1,
        }});
        assert!(
            Card::received(hostile.to_string().as_bytes())
                .music
                .is_none()
        );
        let long = serde_json::json!({"music": {
            "title": "x".repeat(500), "artist": "y".repeat(500),
            "position_ms": 99999999u64, "duration_ms": 100, "at": -5,
        }});
        let music = Card::received(long.to_string().as_bytes())
            .music
            .expect("a long track still shows");
        assert_eq!(music.title.chars().count(), TITLE_CHARS);
        assert_eq!(music.artist.chars().count(), ARTIST_CHARS);
        assert_eq!(music.position_ms, 100);
        assert_eq!(music.at, 0);

        // A picture travels as base64, capped, and anything else in it is dropped.
        let art = Card::received(
            serde_json::json!({"music": {"title": "x", "art": "AAAA"}})
                .to_string()
                .as_bytes(),
        );
        assert_eq!(art.music.unwrap().art.as_deref(), Some("AAAA"));
        let bad = serde_json::json!({"music": {
            "title": "x", "art": format!("aa {} bb", "a/".repeat(ART_CHARS)),
        }});
        assert!(
            Card::received(bad.to_string().as_bytes())
                .music
                .unwrap()
                .art
                .is_none()
        );
    }

    #[test]
    fn a_playing_line_never_holds_a_link() {
        assert_eq!(clean_playing("Hades II"), "Hades II");
        assert_eq!(clean_playing("  "), "");
        assert_eq!(clean_playing("join rusttalk://a.test/i/x"), "");
        assert_eq!(clean_playing("see example.com/x"), "");
        assert_eq!(clean_playing("a\tb"), "a b");
        assert_eq!(
            clean_playing(&"😀".repeat(200)).chars().count(),
            PLAYING_CHARS
        );
        assert_eq!(clean_playing(" \n Hades II \n "), "Hades II");
    }

    #[test]
    fn a_steam_library_path_names_the_game() {
        let cases = [
            (
                r"C:\Program Files (x86)\Steam\steamapps\common\Hades II\Hades2.exe",
                Some("Hades II"),
            ),
            (
                "/home/ada/.local/share/Steam/steamapps/common/Team Fortress 2/tf_osx64",
                Some("Team Fortress 2"),
            ),
            (
                r"D:\SteamLibrary\steamapps\common\RUST\rustclient.exe",
                Some("RUST"),
            ),
            // Steam itself and its library folders are not games.
            (
                r"C:\Program Files (x86)\Steam\steamapps\libraryfolders.vdf",
                None,
            ),
            (r"C:\Program Files (x86)\Steam\steam.exe", None),
            ("/usr/bin/firefox", None),
            ("", None),
        ];
        for (path, game) in cases {
            assert_eq!(steam_game(path).as_deref(), game, "{path}");
        }
    }
}
