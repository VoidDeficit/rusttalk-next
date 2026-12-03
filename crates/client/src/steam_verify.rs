//! Steam OpenID for the Connections card. The browser signs in at Steam, and Steam
//! sends the answer back to a loopback port on this device. Nothing is shared until
//! the person adds the verified account to their card, and no Steam password ever
//! reaches RustTalk.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};

const AUTH_URL: &str = "https://steamcommunity.com/openid/login";
const OPENID_NS: &str = "http://specs.openid.net/auth/2.0";
const IDENTIFIER_SELECT: &str = "http://specs.openid.net/auth/2.0/identifier_select";
const CLAIMED_ID: &str = "https://steamcommunity.com/openid/id/";
/// How long the browser may take before the sign-in gives up.
const WAIT: Duration = Duration::from_secs(300);
const SUCCESS_PAGE: &str = "<!doctype html><meta charset=utf-8><title>RustTalk Experimental</title>\
    <p style=\"font:16px system-ui;padding:2rem\">Fertig. Du kannst dieses Fenster schließen.\
    </p>";
const FAILURE_PAGE: &str = "<!doctype html><meta charset=utf-8><title>RustTalk Experimental</title>\
    <p style=\"font:16px system-ui;padding:2rem\">Steam hat die Anmeldung nicht bestätigt.\
    Du kannst dieses Fenster schließen und es in RustTalk noch einmal versuchen.</p>";

/// What the Steam sign-in is doing, for the settings page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum State {
    /// Not waiting.
    #[default]
    Idle,
    /// The browser is open, waiting for Steam.
    Waiting,
    /// Steam confirmed this account.
    Done(Account),
    /// The sign-in did not finish; the reason is for the person.
    Failed(String),
}

/// A Steam account as Steam confirmed it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub id: String,
    /// The public profile name, when Steam showed one.
    pub name: Option<String>,
}

/// The Steam listener of this device.
#[derive(Default)]
pub struct Verifier {
    state: Arc<Mutex<State>>,
    /// Bumped on every start and cancel, so an old thread cannot answer a new wait.
    generation: Arc<AtomicU64>,
    /// Dropping it ends the thread.
    stop: Option<std::sync::mpsc::Sender<()>>,
}

impl Verifier {
    /// Open the browser for Steam, and wait for its answer on this device.
    pub fn start(&mut self) -> Result<()> {
        self.stop = None;
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        *lock(&self.state) = State::Waiting;
        let state = self.state.clone();
        let generation_now = self.generation.clone();
        let (stop, stopped) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("steam-openid".into())
            .spawn(move || {
                let result = run(&stopped);
                let mut state = lock(&state);
                if generation_now.load(Ordering::SeqCst) != generation {
                    return;
                }
                *state = match result {
                    Ok(account) => State::Done(account),
                    Err(error) => State::Failed(format!("{error:#}")),
                };
            });
        match spawned {
            Ok(_) => {
                self.stop = Some(stop);
                Ok(())
            }
            Err(error) => {
                *lock(&self.state) = State::Failed(error.to_string());
                Err(error.into())
            }
        }
    }

    /// Stop waiting for Steam, if a sign-in is open.
    pub fn cancel(&mut self) {
        self.stop = None;
        self.generation.fetch_add(1, Ordering::SeqCst);
        *lock(&self.state) = State::Idle;
    }

    /// The waiting answer, once; `Idle` when there is none.
    pub fn take_state(&mut self) -> State {
        let state = std::mem::replace(&mut *lock(&self.state), State::Idle);
        if matches!(state, State::Done(_) | State::Failed(_)) {
            self.stop = None;
        }
        state
    }
}

fn run(stopped: &Receiver<()>) -> Result<Account> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).context("listen for the Steam sign-in")?;
    let port = listener.local_addr()?.port();
    let nonce = hex::encode(rusttalk_core::keys::random_key()?);
    let return_to = format!("http://127.0.0.1:{port}/steam/callback?nonce={nonce}");
    let realm = format!("http://127.0.0.1:{port}");
    let url = auth_url(&return_to, &realm);
    listener.set_nonblocking(true)?;
    open::that(&url).context("open the browser for the Steam sign-in")?;

    let deadline = Instant::now() + WAIT;
    loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let request = read_request(&mut stream);
                let Some(query) = callback_query(&request) else {
                    respond(&mut stream, "404 Not Found", "Not here.");
                    continue;
                };
                let params = parse_query(&query);
                if params.get("nonce").map(String::as_str) != Some(nonce.as_str()) {
                    respond(&mut stream, "400 Bad Request", FAILURE_PAGE);
                    bail!("the Steam answer was not for this sign-in");
                }
                let result = verify(params, &return_to);
                let page = if result.is_ok() {
                    SUCCESS_PAGE
                } else {
                    FAILURE_PAGE
                };
                respond(&mut stream, "200 OK", page);
                return result;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                let stopped =
                    matches!(stopped.try_recv(), Ok(()) | Err(TryRecvError::Disconnected));
                if stopped {
                    bail!("the Steam sign-in was cancelled");
                }
                if Instant::now() > deadline {
                    bail!("the Steam sign-in was not finished");
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(error) => return Err(error.into()),
        }
    }
}

/// The address that asks Steam to sign this device in.
fn auth_url(return_to: &str, realm: &str) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("openid.ns", OPENID_NS)
        .append_pair("openid.mode", "checkid_setup")
        .append_pair("openid.return_to", return_to)
        .append_pair("openid.realm", realm)
        .append_pair("openid.identity", IDENTIFIER_SELECT)
        .append_pair("openid.claimed_id", IDENTIFIER_SELECT)
        .finish();
    format!("{AUTH_URL}?{query}")
}

/// Check Steam's answer ourselves, then let Steam confirm that it signed it. The
/// profile name is a best effort: a private or unreachable profile still verifies,
/// and the card falls back to the account ID.
fn verify(params: BTreeMap<String, String>, return_to: &str) -> Result<Account> {
    let (id, form) = answer(&params, return_to)?;
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()?;
    let reply = client
        .post(AUTH_URL)
        .form(&form)
        .send()?
        .error_for_status()?
        .text()?;
    if !reply.lines().any(|line| line.trim() == "is_valid:true") {
        bail!("Steam did not confirm the sign-in");
    }
    let name = persona_name(&client, &id).ok().flatten();
    Ok(Account { id, name })
}

/// The current public profile name for a verified SteamID64, for a background
/// refresh. `None` when Steam shows none or cannot be reached.
pub fn fetch_name(id: &str) -> Option<String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .ok()?;
    persona_name(&client, id).ok().flatten()
}

/// The Steam profile name for `id`, from the public profile XML. `None` when Steam
/// does not show one (a private or renamed profile).
fn persona_name(client: &reqwest::blocking::Client, id: &str) -> Result<Option<String>> {
    let body = client
        .get(format!("https://steamcommunity.com/profiles/{id}?xml=1"))
        .timeout(Duration::from_secs(10))
        .send()?
        .error_for_status()?
        .text()?;
    Ok(parse_persona_name(&body))
}

/// The `<steamID>` line of Steam's public profile XML. CDATA is text, so the name
/// reaches this app exactly as Steam wrote it.
fn parse_persona_name(body: &str) -> Option<String> {
    let document = roxmltree::Document::parse(body.trim_start_matches('\u{feff}')).ok()?;
    (document.descendants())
        .find(|node| node.has_tag_name("steamID"))
        .and_then(|node| node.text())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

/// The parts of an OpenID answer that do not need Steam: the account, the return
/// address and the fields Steam says it signed. Returns the account and the form to
/// send back to `check_authentication`.
fn answer(
    params: &BTreeMap<String, String>,
    return_to: &str,
) -> Result<(String, Vec<(String, String)>)> {
    if params.get("openid.mode").map(String::as_str) != Some("id_res") {
        bail!("Steam did not return a sign-in answer");
    }
    if params.get("openid.op_endpoint").map(String::as_str) != Some(AUTH_URL) {
        bail!("the answer did not come from Steam");
    }
    if params.get("openid.return_to").map(String::as_str) != Some(return_to) {
        bail!("the answer was for another sign-in");
    }
    let claimed = params
        .get("openid.claimed_id")
        .context("Steam sent no account")?;
    let id = claimed
        .strip_prefix(CLAIMED_ID)
        .context("Steam sent an unexpected account address")?;
    if !rusttalk_core::connections::is_steam_id(id) {
        bail!("Steam sent an unexpected account ID");
    }
    if params.get("openid.identity").map(String::as_str) != Some(claimed.as_str()) {
        bail!("the answer names two accounts");
    }
    let signed = params
        .get("openid.signed")
        .context("Steam sent no signed fields")?;
    let signed: BTreeSet<&str> = signed.split(',').map(str::trim).collect();
    for field in [
        "op_endpoint",
        "claimed_id",
        "identity",
        "return_to",
        "response_nonce",
        "assoc_handle",
    ] {
        if !signed.contains(field) {
            bail!("Steam did not sign {field}");
        }
    }
    if params
        .get("openid.response_nonce")
        .is_none_or(|nonce| nonce.is_empty())
    {
        bail!("Steam sent no answer nonce");
    }
    let form = (params.iter())
        .filter(|(key, _)| key.starts_with("openid."))
        .map(|(key, value)| {
            if key == "openid.mode" {
                (key.clone(), "check_authentication".to_owned())
            } else {
                (key.clone(), value.clone())
            }
        })
        .collect();
    Ok((id.to_owned(), form))
}

fn parse_query(query: &str) -> BTreeMap<String, String> {
    url::form_urlencoded::parse(query.as_bytes())
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect()
}

/// The query of the one callback path, or `None` for a browser's other requests.
fn callback_query(request: &str) -> Option<String> {
    let target = request.lines().next()?.split_whitespace().nth(1)?;
    target.strip_prefix("/steam/callback?").map(str::to_owned)
}

fn read_request(stream: &mut TcpStream) -> String {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let mut request = Vec::new();
    let mut buffer = [0u8; 2048];
    while request.len() < 16 * 1024 {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                request.extend_from_slice(&buffer[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    String::from_utf8_lossy(&request).into_owned()
}

fn respond(stream: &mut TcpStream, status: &str, body: &str) {
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(reply.as_bytes());
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn callback(nonce: &str) -> BTreeMap<String, String> {
        let return_to = format!("http://127.0.0.1:1234/steam/callback?nonce={nonce}");
        let claimed = format!("{CLAIMED_ID}76561198936327279");
        [
            ("openid.ns", OPENID_NS.to_owned()),
            ("openid.mode", "id_res".to_owned()),
            ("openid.op_endpoint", AUTH_URL.to_owned()),
            ("openid.return_to", return_to),
            ("openid.claimed_id", claimed.clone()),
            ("openid.identity", claimed),
            (
                "openid.response_nonce",
                "2026-12-03T00:00:00Zabc".to_owned(),
            ),
            ("openid.assoc_handle", "123".to_owned()),
            (
                "openid.signed",
                "op_endpoint,claimed_id,identity,return_to,response_nonce,assoc_handle".to_owned(),
            ),
            ("openid.sig", "abc".to_owned()),
            ("nonce", nonce.to_owned()),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
    }

    #[test]
    fn an_answer_names_the_steam_account() {
        let return_to = "http://127.0.0.1:1234/steam/callback?nonce=abc123";
        let (id, form) = answer(&callback("abc123"), return_to).unwrap();
        assert_eq!(id, "76561198936327279");
        assert!(
            form.iter()
                .any(|(key, value)| { key == "openid.mode" && value == "check_authentication" })
        );
    }

    #[test]
    fn an_answer_for_another_sign_in_or_site_is_refused() {
        let return_to = "http://127.0.0.1:1234/steam/callback?nonce=abc123";
        let mut params = callback("abc123");
        params.insert(
            "openid.return_to".into(),
            "http://127.0.0.1:9999/steam/callback?nonce=abc123".into(),
        );
        assert!(answer(&params, return_to).is_err());

        params = callback("abc123");
        params.insert(
            "openid.claimed_id".into(),
            "https://evil.test/openid/id/76561198936327279".into(),
        );
        assert!(answer(&params, return_to).is_err());

        params = callback("abc123");
        params.insert("openid.signed".into(), "claimed_id,identity".into());
        assert!(answer(&params, return_to).is_err());
    }

    #[test]
    fn the_profile_name_comes_from_steam_xml() {
        let body = r#"<?xml version="1.0"?><profile><steamID64>76561198936327279</steamID64><steamID><![CDATA[Olive]]></steamID></profile>"#;
        assert_eq!(parse_persona_name(body), Some("Olive".into()));
        assert_eq!(
            parse_persona_name("<profile><steamID><![CDATA[ ]]></steamID></profile>"),
            None
        );
        assert_eq!(parse_persona_name("not xml"), None);
    }

    #[test]
    fn the_browser_goes_to_steam_for_this_sign_in() {
        let url = auth_url(
            "http://127.0.0.1:1234/steam/callback?nonce=abc",
            "http://127.0.0.1:1234",
        );
        assert!(url.starts_with(AUTH_URL));
        let parsed = url::Url::parse(&url).unwrap();
        let params: BTreeMap<_, _> = parsed.query_pairs().into_owned().collect();
        assert_eq!(params["openid.mode"], "checkid_setup");
        assert_eq!(
            params["openid.return_to"],
            "http://127.0.0.1:1234/steam/callback?nonce=abc"
        );
    }

    #[test]
    fn only_the_callback_path_carries_the_answer() {
        assert_eq!(
            callback_query("GET /steam/callback?nonce=x HTTP/1.1\r\n"),
            Some("nonce=x".into())
        );
        assert_eq!(callback_query("GET /favicon.ico HTTP/1.1\r\n"), None);
    }
}
