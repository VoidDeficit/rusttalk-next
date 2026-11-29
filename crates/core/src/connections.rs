//! Connections: the small card a member may show on their profile, with what they are
//! playing and links to the profiles they choose to share. It travels sealed with the
//! space key like a bio, so a server stores ciphertext and never learns either.
//!
//! A card is deliberately small and strict: only the four known providers, only the
//! handle part of a link, and never a link in the playing line. Anyone can send a card
//! to everyone on a server, so what arrives is cleaned again here before it is shown.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The most characters of a playing line; room for a long game title.
pub const PLAYING_CHARS: usize = 80;
/// A card's plaintext stays under the metadata cap (`keys::SMALL_METADATA`), with the
/// longest line and the longest handles of every provider still fitting.
pub const MAX_BYTES: usize = 700;
/// Cards hold at most one link per provider.
pub const LINKS: usize = 4;

/// A place a member can link their profile from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Steam,
    YouTube,
    Reddit,
    Spotify,
}

impl Provider {
    pub const ALL: [Provider; LINKS] = [
        Provider::Steam,
        Provider::YouTube,
        Provider::Reddit,
        Provider::Spotify,
    ];

    /// How the provider is named in a card, and shown in the app.
    pub fn key(self) -> &'static str {
        match self {
            Self::Steam => "steam",
            Self::YouTube => "youtube",
            Self::Reddit => "reddit",
            Self::Spotify => "spotify",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|provider| provider.key() == key)
    }

    /// The address of `handle`'s profile on the provider.
    pub fn url(self, handle: &str) -> String {
        match self {
            Self::Steam => format!("https://steamcommunity.com/id/{handle}"),
            Self::YouTube => format!("https://www.youtube.com/@{handle}"),
            Self::Reddit => format!("https://www.reddit.com/user/{handle}"),
            Self::Spotify => format!("https://open.spotify.com/user/{handle}"),
        }
    }

    /// The provider's own address, without `www.`.
    fn host(self) -> &'static str {
        match self {
            Self::Steam => "steamcommunity.com",
            Self::YouTube => "youtube.com",
            Self::Reddit => "reddit.com",
            Self::Spotify => "open.spotify.com",
        }
    }

    /// The shortest and longest handle the provider has.
    fn lengths(self) -> (usize, usize) {
        match self {
            Self::Steam => (2, 40),
            Self::YouTube => (3, 30),
            Self::Reddit => (3, 20),
            Self::Spotify => (5, 40),
        }
    }

    /// The handle someone means by `typed`: a bare handle, or a link to a profile on
    /// this provider's own address. `None` when it is neither.
    pub fn handle(self, typed: &str) -> Option<String> {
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
            if host.strip_prefix("www.").unwrap_or(&host) != self.host() {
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

/// What a member shares about what they are doing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Card {
    /// What they are playing, as their own device found it.
    pub playing: String,
    /// Their profiles by provider key.
    pub links: BTreeMap<String, String>,
}

impl Card {
    /// The bytes to seal; `None` when the card shows nothing, which clears it.
    pub fn plaintext(&self) -> Option<Vec<u8>> {
        let card = self.clone().cleaned();
        if card.is_empty() {
            return None;
        }
        serde_json::to_vec(&card)
            .ok()
            .filter(|bytes| bytes.len() <= MAX_BYTES)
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
        let links = std::mem::take(&mut self.links);
        self.links = (links.into_iter())
            .filter_map(|(key, handle)| {
                let provider = Provider::from_key(&key)?;
                Some((provider.key().to_owned(), provider.handle(&handle)?))
            })
            .collect();
        self
    }

    pub fn is_empty(&self) -> bool {
        self.playing.is_empty() && self.links.is_empty()
    }

    /// A link for tapping, if the card has one for `provider`.
    pub fn link(&self, provider: Provider) -> Option<String> {
        (self.links.get(provider.key())).map(|handle| provider.url(handle))
    }
}

/// `text` as a playing line: one line, no control characters, at most
/// [`PLAYING_CHARS`], and nothing at all if it holds a link, since a card is not a way
/// to put a link on everyone's screen.
pub fn clean_playing(text: &str) -> String {
    if crate::names::contains_link(text) {
        return String::new();
    }
    let mut line: String = (text.chars())
        .map(|c| if c.is_control() { ' ' } else { c })
        .skip_while(|c: &char| c.is_whitespace())
        .take(PLAYING_CHARS)
        .collect();
    while line.ends_with(char::is_whitespace) {
        line.pop();
    }
    line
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
        ];
        for (provider, typed) in cases {
            assert_eq!(provider.handle(typed), None, "{typed}");
        }
    }

    #[test]
    fn a_card_only_carries_what_the_app_shows() {
        let mut card = Card {
            playing: "  Hades II\n ".into(),
            ..Card::default()
        };
        card.links.insert("steam".into(), "menno".into());
        card.links
            .insert("youtube".into(), "https://youtube.com/@crew".into());
        let sent = Card::received(&card.plaintext().unwrap());
        assert_eq!(sent.playing, "Hades II");
        assert_eq!(sent.links.len(), 2);
        assert_eq!(
            sent.link(Provider::Steam).as_deref(),
            Some("https://steamcommunity.com/id/menno")
        );

        // A hostile card: an unknown provider, a bad handle, a link in the line, control
        // characters and an overlong title.
        let hostile = serde_json::json!({
            "playing": format!("{}\u{7}", "x".repeat(300)),
            "links": {"steam": "a/b", "mine": "abc", "spotify": "abc123"},
        });
        let card = Card::received(hostile.to_string().as_bytes());
        assert_eq!(card.playing.chars().count(), PLAYING_CHARS);
        assert!(!card.playing.contains('\u{7}'));
        assert_eq!(
            card.links.keys().map(String::as_str).collect::<Vec<_>>(),
            ["spotify"]
        );
        // Nothing at all is not a card.
        assert!(Card::received(b"not json").is_empty());
        assert!(Card::received(b"{\"playing\":\"https://evil.test\"}").is_empty());
        assert!(Card::default().plaintext().is_none());
    }

    #[test]
    fn the_longest_card_still_fits_under_the_metadata_cap() {
        let mut card = Card {
            playing: "😀".repeat(PLAYING_CHARS),
            ..Card::default()
        };
        for provider in Provider::ALL {
            let handle = "a".repeat(provider.lengths().1);
            card.links.insert(provider.key().into(), handle);
        }
        let bytes = card.plaintext().expect("a full card fits");
        assert!(bytes.len() <= MAX_BYTES);
        assert!(bytes.len() < crate::keys::SMALL_METADATA);
        let back = Card::received(&bytes);
        assert_eq!(back.playing.chars().count(), PLAYING_CHARS);
        assert_eq!(back.links.len(), LINKS);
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
