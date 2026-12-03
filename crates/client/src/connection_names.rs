//! Public profile names for Connections. Each lookup is best effort: a service
//! that is private, blocked or rate-limited leaves the link showing its handle.
//! Nothing is fetched until the person has added the connection and the app needs
//! a name for the settings page or the card.

use std::{sync::OnceLock, time::Duration};

use regex::Regex;
use rusttalk_core::connections::{Provider, clean_name};
use serde_json::{Value, json};

const UA: &str = "Mozilla/5.0 (X11; Linux x86_64)";

/// Whether this app knows a public place to read a name for the provider.
pub fn supported(provider: Provider) -> bool {
    !matches!(
        provider,
        Provider::Reddit
            | Provider::Spotify
            | Provider::LastFm
            | Provider::Letterboxd
            | Provider::Roblox
    )
}

/// The name the provider shows for `handle`, or `None` when it has no public one.
pub fn fetch(provider: Provider, handle: &str) -> Option<String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .user_agent(UA)
        .build()
        .ok()?;
    let name = match provider {
        Provider::Steam => crate::steam_verify::fetch_name(handle)?,
        Provider::GitHub => json_name(
            &client,
            &format!("https://api.github.com/users/{handle}"),
            &["name", "login"],
        )?,
        Provider::GitLab => json_first_name(
            &client,
            &format!("https://gitlab.com/api/v4/users?username={handle}"),
            &["name", "username"],
        )?,
        Provider::Codeberg => json_name(
            &client,
            &format!("https://codeberg.org/api/v1/users/{handle}"),
            &["full_name", "login"],
        )?,
        Provider::Bluesky => json_name(
            &client,
            &format!("https://public.api.bsky.app/xrpc/app.bsky.actor.getProfile?actor={handle}"),
            &["displayName", "handle"],
        )?,
        Provider::Mastodon => mastodon_name(&client, handle)?,
        Provider::AniList => anilist_name(&client, handle)?,
        Provider::YouTube => page_title(
            &client,
            Provider::YouTube,
            &format!("https://www.youtube.com/@{handle}"),
        )?,
        Provider::Twitch => page_title(
            &client,
            Provider::Twitch,
            &format!("https://www.twitch.tv/{handle}"),
        )?,
        Provider::Telegram => page_title(
            &client,
            Provider::Telegram,
            &format!("https://t.me/{handle}"),
        )?,
        Provider::SoundCloud => page_title(
            &client,
            Provider::SoundCloud,
            &format!("https://soundcloud.com/{handle}"),
        )?,
        Provider::X => page_title(&client, Provider::X, &format!("https://x.com/{handle}"))?,
        Provider::Threads => page_title(
            &client,
            Provider::Threads,
            &format!("https://www.threads.net/@{handle}"),
        )?,
        Provider::Instagram => page_title(
            &client,
            Provider::Instagram,
            &format!("https://www.instagram.com/{handle}/"),
        )?,
        Provider::Facebook => page_title(
            &client,
            Provider::Facebook,
            &format!("https://www.facebook.com/{handle}"),
        )?,
        Provider::LinkedIn => page_title(
            &client,
            Provider::LinkedIn,
            &format!("https://www.linkedin.com/in/{handle}/"),
        )?,
        Provider::Pinterest => page_title(
            &client,
            Provider::Pinterest,
            &format!("https://www.pinterest.com/{handle}/"),
        )?,
        Provider::TikTok => page_title(
            &client,
            Provider::TikTok,
            &format!("https://www.tiktok.com/@{handle}"),
        )?,
        Provider::Snapchat => page_title(
            &client,
            Provider::Snapchat,
            &format!("https://www.snapchat.com/add/{handle}"),
        )?,
        Provider::Reddit
        | Provider::Spotify
        | Provider::LastFm
        | Provider::Letterboxd
        | Provider::Roblox => return None,
    };
    clean_name(&tidy(provider, &name))
}

fn json_name(client: &reqwest::blocking::Client, url: &str, keys: &[&str]) -> Option<String> {
    let reply: Value = client
        .get(url)
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .ok()?;
    first_string(&reply, keys)
}

fn json_first_name(client: &reqwest::blocking::Client, url: &str, keys: &[&str]) -> Option<String> {
    let reply: Value = client
        .get(url)
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .ok()?;
    first_string(reply.as_array()?.first()?, keys)
}

fn first_string(value: &Value, keys: &[&str]) -> Option<String> {
    (keys.iter())
        .find_map(|key| value.get(*key).and_then(Value::as_str))
        .map(str::to_owned)
        .filter(|name| !name.is_empty())
}

/// Mastodon handles carry their instance: `user@instance`.
fn mastodon_name(client: &reqwest::blocking::Client, handle: &str) -> Option<String> {
    let (user, instance) = handle.rsplit_once('@')?;
    let reply: Value = client
        .get(format!(
            "https://{instance}/api/v1/accounts/lookup?acct={user}"
        ))
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .ok()?;
    first_string(&reply, &["display_name", "username"])
}

/// AniList's small public GraphQL API asks for a user by name.
fn anilist_name(client: &reqwest::blocking::Client, handle: &str) -> Option<String> {
    let reply: Value = client
        .post("https://graphql.anilist.co")
        .json(&json!({
            "query": "query($name:String){User(name:$name){name}}",
            "variables": {"name": handle},
        }))
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .ok()?;
    first_string(&reply["data"]["User"], &["name"])
}

fn page_title(client: &reqwest::blocking::Client, provider: Provider, url: &str) -> Option<String> {
    let html = client
        .get(url)
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .text()
        .ok()?;
    let title = og_title(&html)?;
    if title.eq_ignore_ascii_case(crate::connections::name(provider)) {
        return None;
    }
    if title.eq_ignore_ascii_case("just a moment...")
        || title.eq_ignore_ascii_case("client challenge")
        || title.eq_ignore_ascii_case("access denied")
        || title.eq_ignore_ascii_case("attention required! | cloudflare")
    {
        return None;
    }
    Some(title)
}

/// The `og:title` (or `twitter:title`) from a page, whichever comes first.
fn og_title(html: &str) -> Option<String> {
    static META: OnceLock<Regex> = OnceLock::new();
    let meta = META.get_or_init(|| Regex::new(r"(?is)<meta\s+[^>]*>").expect("meta regex"));
    for tag in meta.find_iter(html) {
        let tag = tag.as_str();
        let lower = tag.to_ascii_lowercase();
        if !lower.contains("og:title") && !lower.contains("twitter:title") {
            continue;
        }
        if let Some(content) = attr(tag, "content") {
            return Some(decode_entities(&content));
        }
    }
    None
}

fn attr(tag: &str, name: &str) -> Option<String> {
    static CONTENT: OnceLock<Regex> = OnceLock::new();
    let content = CONTENT.get_or_init(|| {
        Regex::new(r#"(?is)\bcontent\s*=\s*(?:"([^"]*)"|'([^']*)')"#).expect("content regex")
    });
    let captures = content.captures(tag)?;
    captures
        .get(1)
        .or_else(|| captures.get(2))
        .map(|value| value.as_str().to_owned())
        .filter(|_| tag.to_ascii_lowercase().contains(name))
}

/// The few HTML entities Steam, X and the social pages put in their titles.
fn decode_entities(text: &str) -> String {
    static NUMERIC: OnceLock<Regex> = OnceLock::new();
    let numeric =
        NUMERIC.get_or_init(|| Regex::new(r"(?i)&#(x?[0-9a-f]+);").expect("numeric entity regex"));
    let text = numeric.replace_all(text, |captures: &regex::Captures| {
        let value = captures.get(1).map_or("", |value| value.as_str());
        let code = if value.starts_with('x') || value.starts_with('X') {
            u32::from_str_radix(&value[1..], 16).ok()
        } else {
            value.parse().ok()
        };
        code.and_then(char::from_u32)
            .map_or_else(|| captures[0].to_owned(), String::from)
    });
    text.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
}

/// Strip the site name and the account in brackets from a page title.
fn tidy(provider: Provider, name: &str) -> String {
    let name = name.trim();
    let name = match provider {
        Provider::Twitch => name.strip_suffix(" - Twitch").unwrap_or(name),
        Provider::X => name.split(" on X").next().unwrap_or(name),
        Provider::Threads => name.split(" • Threads").next().unwrap_or(name),
        Provider::Instagram => name.split(" • Instagram").next().unwrap_or(name),
        Provider::Pinterest => name.split(" - Profile | Pinterest").next().unwrap_or(name),
        Provider::LinkedIn => name.strip_suffix(" | LinkedIn").unwrap_or(name),
        Provider::TikTok => name.strip_suffix(" | TikTok").unwrap_or(name),
        Provider::Snapchat => name.strip_suffix(" | Snapchat").unwrap_or(name),
        _ => name,
    };
    let name = if matches!(
        provider,
        Provider::X
            | Provider::Threads
            | Provider::Instagram
            | Provider::Pinterest
            | Provider::TikTok
            | Provider::Snapchat
    ) {
        match name.rsplit_once(" (") {
            Some((before, after)) if after.ends_with(')') && !before.trim().is_empty() => before,
            _ => name,
        }
    } else {
        name
    };
    name.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_title_prefers_the_open_graph_name() {
        let html = r#"<meta content="Olive &amp; Co" property="og:title"><title>Other</title>"#;
        assert_eq!(og_title(html).as_deref(), Some("Olive & Co"));
        let html = r#"<meta property="og:title" content="Pinterest (@pinterest) - Profile"/>"#;
        assert_eq!(
            og_title(html).as_deref(),
            Some("Pinterest (@pinterest) - Profile")
        );
    }

    #[test]
    fn titles_lose_the_site_and_account_suffix() {
        assert_eq!(tidy(Provider::Twitch, "shroud - Twitch"), "shroud");
        assert_eq!(tidy(Provider::X, "X (@X) on X"), "X");
        assert_eq!(
            tidy(
                Provider::Instagram,
                "Instagram (@instagram) • Instagram photos and videos"
            ),
            "Instagram"
        );
        assert_eq!(
            tidy(
                Provider::Pinterest,
                "Pinterest (pinterest) - Profile | Pinterest"
            ),
            "Pinterest"
        );
        assert_eq!(tidy(Provider::YouTube, "MrBeast"), "MrBeast");
    }

    #[test]
    fn numeric_entities_decode() {
        assert_eq!(decode_entities("A &#064; B &#x2022; C"), "A @ B • C");
    }
}
