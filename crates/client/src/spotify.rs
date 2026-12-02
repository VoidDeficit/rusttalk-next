//! What this device is listening to on Spotify, when the person connected their own
//! Spotify app. Signing in uses PKCE: there is no client secret, the browser does the
//! sign-in, and the answer comes back to a loopback port. The refresh token lives in
//! the OS keychain, or only in memory without one. Nothing but the track the person
//! shares leaves the device, sealed like their bio; Spotify sees the requests, the
//! RustTalk server sees nothing of it.

use anyhow::{Context, Result, anyhow, bail};
use keyring::{Entry, Error};
use rusttalk_core::connections::Music;
use serde_json::Value;
use std::{
    net::TcpListener,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

use crate::audio::lock;

/// Where Spotify sends the person back; this exact address goes into their app.
pub const REDIRECT: &str = "http://127.0.0.1:8888/callback";
const PORT: u16 = 8888;
/// The keychain entry holding the refresh token, beside this profile's other secrets.
const ENTRY: &str = "spotify-refresh-v1";
const SCOPES: &str = "user-read-currently-playing";
/// How often to ask what is playing.
const POLL: Duration = Duration::from_secs(10);
/// How long the browser may take before the sign-in gives up.
const SIGN_IN_WAIT: Duration = Duration::from_secs(300);
const TOKEN_URL: &str = "https://accounts.spotify.com/api/token";

/// What the player is doing, for the settings page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum State {
    /// Not connected.
    #[default]
    Idle,
    /// The browser is open, waiting for the person.
    SigningIn,
    /// Connected; asking Spotify what plays.
    On,
    Failed(String),
}

/// The Spotify listener of this device.
#[derive(Default)]
pub struct Player {
    music: Arc<Mutex<Option<Music>>>,
    state: Arc<Mutex<State>>,
    /// Dropping it ends the thread.
    stop: Option<std::sync::mpsc::Sender<()>>,
}

impl Player {
    /// What is playing, as last asked.
    pub fn music(&self) -> Option<Music> {
        lock(&self.music).clone()
    }

    pub fn state(&self) -> State {
        lock(&self.state).clone()
    }

    pub fn connected(&self) -> bool {
        matches!(self.state(), State::On | State::SigningIn)
    }

    /// Start listening, signing in first when this profile has no token yet.
    pub fn start(&mut self, client_id: &str) -> Result<()> {
        let client_id = client_id.trim().to_owned();
        if client_id.is_empty() {
            bail!("a Spotify Client ID is needed");
        }
        self.shut();
        *lock(&self.state) = State::SigningIn;
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let music = self.music.clone();
        let state = self.state.clone();
        let spawned = std::thread::Builder::new()
            .name("spotify".into())
            .spawn(move || {
                if let Err(error) = run(&client_id, &music, &state, &stopped) {
                    let reason = format!("{error:#}");
                    tracing::warn!(error = %reason, "Spotify stopped");
                    *lock(&music) = None;
                    *lock(&state) = State::Failed(reason);
                }
            });
        spawned.context("start the Spotify thread")?;
        self.stop = Some(stop);
        Ok(())
    }

    /// Stop listening and forget the track on screen, keeping the sign-in.
    pub fn shut(&mut self) {
        self.stop = None;
        *lock(&self.music) = None;
        *lock(&self.state) = State::Idle;
    }

    /// Stop listening and forget the sign-in: the person has to allow it again.
    pub fn disconnect(&mut self) {
        self.shut();
        forget_token();
    }
}

/// The whole thread: sign in once, then ask every few seconds until stopped.
fn run(
    client_id: &str,
    music: &Mutex<Option<Music>>,
    state: &Mutex<State>,
    stopped: &std::sync::mpsc::Receiver<()>,
) -> Result<()> {
    let mut refresh = match token() {
        Some(token) => token,
        None => sign_in_and_save(client_id, stopped)?,
    };
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()?;
    // Spotify may refuse a token it gave before (revoked, or another app now): sign in
    // again rather than being stuck on a token that can never work.
    let (first, renewed) = match access_token(client_id, &refresh) {
        Ok(pair) => pair,
        Err(error) => {
            tracing::info!(error = %format_args!("{error:#}"), "the saved Spotify token was refused");
            forget_token();
            refresh = sign_in_and_save(client_id, stopped)?;
            access_token(client_id, &refresh)?
        }
    };
    let mut access = Zeroizing::new(first);
    if let Some(renewed) = renewed {
        // Spotify rotates the token: keep the newest one, or the next start cannot ask.
        save_token(&renewed);
        refresh = Zeroizing::new(renewed);
    }
    *lock(state) = State::On;
    let mut art = None;
    loop {
        match currently_playing(&client, &access, &mut art) {
            Ok(playing) => *lock(music) = playing,
            Err(Fetch::Expired) => {
                // Access tokens last an hour; Spotify may also hand back a new refresh
                // token, which replaces the one in the keychain.
                let (new_access, renewed) = access_token(client_id, &refresh)?;
                access = Zeroizing::new(new_access);
                if let Some(renewed) = renewed {
                    save_token(&renewed);
                    refresh = Zeroizing::new(renewed);
                }
                continue;
            }
            Err(Fetch::Failed(error)) => return Err(error),
        }
        match stopped.recv_timeout(POLL) {
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            _ => {
                *lock(music) = None;
                return Ok(());
            }
        }
    }
}

/// Ask the person to allow RustTalk, and keep the token Spotify gives.
fn sign_in_and_save(
    client_id: &str,
    stopped: &std::sync::mpsc::Receiver<()>,
) -> Result<Zeroizing<String>> {
    let token = Zeroizing::new(sign_in(client_id, stopped)?);
    save_token(&token);
    Ok(token)
}

/// Why a request for the current track failed.
enum Fetch {
    /// The access token aged out: get a new one and ask again.
    Expired,
    Failed(anyhow::Error),
}

fn currently_playing(
    client: &reqwest::blocking::Client,
    access: &str,
    art: &mut Option<(String, String)>,
) -> Result<Option<Music>, Fetch> {
    let response = client
        .get("https://api.spotify.com/v1/me/player/currently-playing")
        .bearer_auth(access)
        .header("Accept", "application/json")
        .send()
        .map_err(|error| Fetch::Failed(error.into()))?;
    match response.status().as_u16() {
        // Nothing playing, and a token that aged out between refreshes.
        204 => return Ok(None),
        401 => return Err(Fetch::Expired),
        403 => {
            return Err(Fetch::Failed(anyhow!(
                "Spotify refused the request; is the account still allowed?"
            )));
        }
        _ => {}
    }
    let reply: Value = response
        .error_for_status()
        .map_err(|error| Fetch::Failed(error.into()))?
        .json()
        .map_err(|error| Fetch::Failed(error.into()))?;
    if !reply["is_playing"].as_bool().unwrap_or(false) {
        return Ok(None);
    }
    let item = &reply["item"];
    let Some(title) = item["name"].as_str() else {
        return Ok(None);
    };
    let artist = (item["artists"][0]["name"].as_str())
        .or_else(|| item["show"]["name"].as_str())
        .unwrap_or_default();
    let music = Music {
        title: title.to_owned(),
        artist: artist.to_owned(),
        position_ms: reply["progress_ms"].as_u64().unwrap_or(0) as u32,
        duration_ms: item["duration_ms"].as_u64().unwrap_or(0) as u32,
        at: now_ms(),
        art: album_art(client, item, art),
    };
    Ok(music.cleaned())
}

/// The access token for `refresh`, and a new refresh token when Spotify sent one.
fn access_token(client_id: &str, refresh: &str) -> Result<(String, Option<String>)> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()?;
    let reply: Value = client
        .post(TOKEN_URL)
        .form(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh),
            ("client_id", client_id),
        ])
        .send()?
        .error_for_status()?
        .json()?;
    let access = (reply["access_token"].as_str())
        .map(str::to_owned)
        .context("Spotify sent no access token")?;
    Ok((access, reply["refresh_token"].as_str().map(str::to_owned)))
}

/// Opens the browser for the person to allow RustTalk, and waits for the answer.
fn sign_in(client_id: &str, stopped: &std::sync::mpsc::Receiver<()>) -> Result<String> {
    let verifier = verifier()?;
    let challenge = challenge(&verifier);
    let query = [
        ("client_id", client_id),
        ("response_type", "code"),
        ("redirect_uri", REDIRECT),
        ("scope", SCOPES),
        ("code_challenge_method", "S256"),
        ("code_challenge", &challenge),
    ]
    .iter()
    .map(|(key, value)| format!("{key}={}", encode(value)))
    .collect::<Vec<_>>()
    .join("&");
    let url = format!("https://accounts.spotify.com/authorize?{query}");
    let listener = TcpListener::bind(("127.0.0.1", PORT)).with_context(|| {
        format!("listen for the Spotify sign-in on port {PORT}; is something else using it?")
    })?;
    listener.set_nonblocking(true)?;
    open::that(&url).context("open the browser for the Spotify sign-in")?;

    let deadline = Instant::now() + SIGN_IN_WAIT;
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                let stopped = matches!(
                    stopped.try_recv(),
                    Ok(()) | Err(std::sync::mpsc::TryRecvError::Disconnected)
                );
                if stopped || Instant::now() > deadline {
                    bail!("the Spotify sign-in was not finished");
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(error) => return Err(error.into()),
        }
    };
    stream.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut buffer = [0u8; 8192];
    let read = std::io::Read::read(&mut stream, &mut buffer).unwrap_or(0);
    let request = String::from_utf8_lossy(&buffer[..read]).into_owned();
    let code = query_value(&request, "code").ok_or_else(|| {
        let refused = query_value(&request, "error").unwrap_or_else(|| "no answer".into());
        anyhow!("Spotify did not allow it: {refused}")
    })?;
    let page = "<!doctype html><meta charset=utf-8><title>RustTalk Experimental</title>\
                <p style=\"font:16px system-ui;padding:2rem\">Fertig. Du kannst dieses Fenster schließen.\
                </p>";
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
        page.len()
    );
    let _ = std::io::Write::write_all(&mut stream, reply.as_bytes());

    let reply: Value = reqwest::blocking::Client::new()
        .post(TOKEN_URL)
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("redirect_uri", REDIRECT),
            ("client_id", client_id),
            ("code_verifier", verifier.as_str()),
        ])
        .send()?
        .error_for_status()?
        .json()?;
    (reply["refresh_token"].as_str())
        .map(str::to_owned)
        .context("Spotify sent no refresh token")
}

/// The album picture of the track, as a small JPEG in base64: taken once per cover and
/// kept, so the ten-second poll does not fetch it again.
fn album_art(
    client: &reqwest::blocking::Client,
    item: &Value,
    cache: &mut Option<(String, String)>,
) -> Option<String> {
    let url = (item["album"]["images"].as_array()?)
        .iter()
        .filter_map(|image| Some((image["width"].as_u64().unwrap_or(0), image["url"].as_str()?)))
        .filter(|(width, _)| *width >= 96)
        .min_by_key(|(width, _)| *width)
        .map(|(_, url)| url.to_owned())?;
    if let Some((cached, art)) = cache.as_ref()
        && *cached == url
    {
        return Some(art.clone());
    }
    let bytes = client
        .get(&url)
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .bytes()
        .ok()?;
    if bytes.len() > 1024 * 1024 {
        return None;
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(1024);
    limits.max_image_height = Some(1024);
    limits.max_alloc = Some(64 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok()?.thumbnail(96, 96);
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 70)
        .encode_image(&image)
        .ok()?;
    use base64::Engine as _;
    let art = base64::engine::general_purpose::URL_SAFE.encode(&jpeg);
    *cache = Some((url, art.clone()));
    Some(art)
}

/// The value of `name` in the query of an HTTP request line.
fn query_value(request: &str, name: &str) -> Option<String> {
    let line = request.lines().next()?;
    let (_, rest) = line.split_once('?')?;
    let query = rest
        .split([' ', '&'])
        .find(|part| part.split_once('=').is_some_and(|(key, _)| key == name))?;
    let (_, value) = query.split_once('=')?;
    Some(decode(value))
}

fn encode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

fn decode(value: &str) -> String {
    (url::form_urlencoded::parse(format!("v={value}").as_bytes()))
        .next()
        .map_or_else(|| value.to_owned(), |(_, value)| value.into_owned())
}

/// A PKCE verifier: 32 random bytes, base64url, as the spec wants.
fn verifier() -> Result<String> {
    use base64::Engine as _;
    let key = rusttalk_core::keys::random_key().map_err(|error| anyhow!("{error:?}"))?;
    Ok(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(key.as_ref()))
}

fn challenge(verifier: &str) -> String {
    use base64::Engine as _;
    use sha2::Digest as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(sha2::Sha256::digest(verifier.as_bytes()))
}

fn now_ms() -> i64 {
    (std::time::SystemTime::now())
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

/// The keychain service of this profile, set once at start, like the SIP password.
static SERVICE: OnceLock<String> = OnceLock::new();
/// The token while no keychain can hold it.
static MEMORY: Mutex<Option<Zeroizing<String>>> = Mutex::new(None);

pub fn set_service(service: &str) {
    let _ = SERVICE.set(service.to_owned());
}

fn entry() -> Result<Entry> {
    let service = SERVICE
        .get()
        .map_or("RustTalk Experimental", String::as_str);
    Entry::new(service, ENTRY).context("open the Spotify keychain entry")
}

/// The saved refresh token, if this profile has one.
pub fn token() -> Option<Zeroizing<String>> {
    if let Some(token) = lock(&MEMORY).clone() {
        return Some(token);
    }
    match entry().and_then(|entry| Ok(entry.get_secret()?)) {
        Ok(secret) => String::from_utf8(secret).ok().map(Zeroizing::new),
        Err(error) => {
            if !matches!(error.downcast_ref(), Some(Error::NoEntry)) {
                tracing::warn!(error = %format_args!("{error:#}"), "reading the Spotify token failed");
            }
            None
        }
    }
}

fn save_token(token: &str) {
    match entry().and_then(|entry| Ok(entry.set_secret(token.as_bytes())?)) {
        Ok(()) => *lock(&MEMORY) = None,
        Err(error) => {
            tracing::warn!(error = %format_args!("{error:#}"), "saving the Spotify token failed");
            *lock(&MEMORY) = Some(Zeroizing::new(token.to_owned()));
        }
    }
}

fn forget_token() {
    *lock(&MEMORY) = None;
    match entry().and_then(|entry| Ok(entry.delete_credential()?)) {
        Ok(()) => {}
        Err(error) if matches!(error.downcast_ref(), Some(Error::NoEntry)) => {}
        Err(error) => {
            tracing::warn!(error = %format_args!("{error:#}"), "removing the Spotify token failed");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_callback_carries_the_code_or_why_it_failed() {
        let request = "GET /callback?code=AQD-123&state=x HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
        assert_eq!(query_value(request, "code").as_deref(), Some("AQD-123"));
        let refused = "GET /callback?error=access_denied&state=x HTTP/1.1\r\n\r\n";
        assert_eq!(query_value(refused, "code"), None);
        assert_eq!(
            query_value(refused, "error").as_deref(),
            Some("access_denied")
        );
        assert_eq!(query_value("GET / HTTP/1.1\r\n\r\n", "code"), None);
    }

    #[test]
    fn a_pkce_pair_is_challenge_and_verifier() {
        let verifier = verifier().unwrap();
        assert!((43..=128).contains(&verifier.len()));
        assert!(
            verifier
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-._~".contains(c))
        );
        let challenge = challenge(&verifier);
        assert_eq!(challenge.len(), 43);
        assert!(!challenge.contains('='));
    }
}
