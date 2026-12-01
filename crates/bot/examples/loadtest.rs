//! Stepped voice load test: bots join one voice channel through an invite, some send a tone,
//! all receive, and each leaves the server again at the end. A member who can hand out keys
//! must be online, and automatic lockdown must allow the joins.
//!
//! cargo run --release -p rusttalk-bot --example loadtest -- --steps 10,20,30 --join-every 10

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use clap::Parser;
use reqwest::Method;
use rusttalk_bot::voice::{send_tone, source};
use rusttalk_core::{
    auth::{InviteLink, decode},
    client::{KeyClient, Server, voice::RoomEvent},
    identity::DeviceIdentity,
    keys::{Kind, Metadata, Scope},
};
use tokio::{sync::watch, task::JoinSet, time::timeout};

#[derive(Parser)]
#[command(about = "Stepped voice load test against a RustTalk server")]
struct Args {
    /// File holding an invite with one use per bot, plus one for the scout.
    #[arg(long, default_value = ".dev/loadtest-invite.txt")]
    invite_file: PathBuf,
    /// Name of the voice channel to join.
    #[arg(long, default_value = "Load test")]
    channel_name: String,
    /// Bot counts to hold at, ascending.
    #[arg(long, value_delimiter = ',', default_value = "5,10,25,50")]
    steps: Vec<usize>,
    /// Seconds to hold at each step.
    #[arg(long, default_value_t = 90)]
    hold: u64,
    /// Seconds between two joins.
    #[arg(long, default_value_t = 2.0)]
    join_every: f64,
    /// Every n-th bot sends a tone; the others only listen.
    #[arg(long, default_value_t = 1)]
    speak_every: usize,
    #[arg(long, default_value = ".dev/loadtest-bots")]
    data_dir: PathBuf,
}

#[derive(Default)]
struct Stats {
    joined: AtomicU64,
    failed: AtomicU64,
    reconnects: AtomicU64,
    disconnects: AtomicU64,
    left: AtomicU64,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let invite = std::fs::read_to_string(&args.invite_file)?
        .trim()
        .to_owned();
    let channel = find_channel(&invite, &args).await?;
    println!("voice channel {:?} found", args.channel_name);

    let stats = Arc::new(Stats::default());
    let (stop_tx, stop_rx) = watch::channel(false);
    let mut bots = JoinSet::new();
    let started = Instant::now();
    let mut n = 0;
    let max = *args.steps.iter().max().context("no steps")?;
    let mut abort = false;
    'steps: for &step in &args.steps {
        while n < step {
            n += 1;
            let (invite, bot_stats, stop, dir) = (
                invite.clone(),
                stats.clone(),
                stop_rx.clone(),
                args.data_dir.clone(),
            );
            let speaks = (n - 1) % args.speak_every == 0;
            bots.spawn(async move {
                let result = bot(n, &invite, channel, speaks, &dir, &bot_stats, stop).await;
                if let Err(error) = &result {
                    bot_stats.failed.fetch_add(1, Relaxed);
                    eprintln!("bot {n}: {error:#}");
                }
            });
            tokio::time::sleep(Duration::from_secs_f64(args.join_every)).await;
            if stats.failed.load(Relaxed) > (max as u64 / 5).max(3) {
                eprintln!("too many failed bots, stopping");
                abort = true;
                break 'steps;
            }
        }
        let wait = Instant::now();
        while (stats.joined.load(Relaxed) + stats.failed.load(Relaxed)) < n as u64
            && wait.elapsed() < Duration::from_secs(60)
        {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        report(&format!("STEP {step} reached"), started, &stats);
        for _ in 0..args.hold / 15 {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(15)) => report("  hold", started, &stats),
                _ = tokio::signal::ctrl_c() => { abort = true; break 'steps; }
            }
        }
    }
    if abort {
        eprintln!("aborting early");
    }
    println!("leaving");
    stop_tx.send(true)?;
    while bots.join_next().await.is_some() {}
    report("DONE", started, &stats);
    Ok(())
}

fn report(label: &str, started: Instant, s: &Stats) {
    println!(
        "[{:>5}s] {label}: in_voice={} failed={} reconnects={} disconnects={} left={}",
        started.elapsed().as_secs(),
        s.joined.load(Relaxed) - s.left.load(Relaxed),
        s.failed.load(Relaxed),
        s.reconnects.load(Relaxed),
        s.disconnects.load(Relaxed),
        s.left.load(Relaxed),
    );
}

async fn connect(invite: &str, dir: &std::path::Path) -> Result<(Server, InviteLink)> {
    let link = InviteLink::parse(invite)?;
    let server = Server::connect(
        link.server.address.clone(),
        link.server.tls_fingerprint,
        Some(&link.server),
        dir,
    )
    .await?;
    Ok((server, link))
}

/// A scout bot joins, finds the channel by name and leaves the server again.
async fn find_channel(invite: &str, args: &Args) -> Result<[u8; 32]> {
    let (server, link) = connect(invite, &args.data_dir.join("scout")).await?;
    let (_, device) = DeviceIdentity::create("Loadtest scout")?;
    let session = server
        .sign_in(&device, Some(&link.code))
        .await?
        .error_for_status()?
        .json()
        .await?;
    let mut keys = KeyClient::connect(&server, &device, &session).await?;
    let found = async {
        let catalog: serde_json::Value = keys
            .request(Method::GET, "/v1/catalog")
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let channels = catalog["channels"].as_array().context("no channels")?;
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            for entry in channels.iter().filter(|c| c["kind"] == "voice") {
                let (Some(id), Some(ct)) = (entry["id"].as_str(), entry["name_ct"].as_str()) else {
                    continue;
                };
                let id: [u8; 32] = decode(id)?;
                if let Ok(name) = keys.decrypt_metadata(Metadata::ChannelName, &id, ct)
                    && name == args.channel_name.as_bytes()
                {
                    return Ok(id);
                }
            }
            if Instant::now() > deadline {
                bail!("no voice channel named {:?} readable", args.channel_name);
            }
            let _ = timeout(Duration::from_secs(2), keys.next_event()).await;
        }
    }
    .await;
    let _ = keys
        .request(Method::DELETE, "/v1/me/membership")
        .send()
        .await;
    found
}

async fn bot(
    n: usize,
    invite: &str,
    channel: [u8; 32],
    speaks: bool,
    dir: &std::path::Path,
    stats: &Stats,
    mut stop: watch::Receiver<bool>,
) -> Result<()> {
    let (server, link) = connect(invite, &dir.join(format!("bot{n}"))).await?;
    let (_, device) = DeviceIdentity::create(&format!("Loadtest {n}"))?;
    let session = server
        .sign_in(&device, Some(&link.code))
        .await?
        .error_for_status()?
        .json()
        .await?;
    let mut keys = KeyClient::connect(&server, &device, &session).await?;
    let result = async {
        let scope = Scope {
            kind: Kind::Channel,
            id: channel,
        };
        timeout(Duration::from_secs(30), async {
            while keys.current_key(scope).is_err() {
                keys.next_event().await?.context("event stream closed")?;
            }
            Ok::<_, anyhow::Error>(())
        })
        .await
        .context("waiting for channel key")??;
        let mut room = keys.join_voice(&channel).await?;
        stats.joined.fetch_add(1, Relaxed);
        let mic = source();
        if speaks {
            room.publish_audio(mic.clone()).await?;
        }
        let hz = 300 + (n as u32 % 30) * 40;
        let tone = async {
            if speaks {
                send_tone(mic, || hz).await
            } else {
                std::future::pending().await
            }
        };
        tokio::pin!(tone);
        let outcome = loop {
            tokio::select! {
                _ = stop.changed() => break Ok(()),
                result = &mut tone => break result,
                event = room.next_event() => match event {
                    Some(RoomEvent::Reconnecting) => { stats.reconnects.fetch_add(1, Relaxed); }
                    Some(RoomEvent::Disconnected { .. }) | None => {
                        stats.disconnects.fetch_add(1, Relaxed);
                        break Ok(());
                    }
                    _ => (),
                },
                event = keys.next_event() => match event {
                    Ok(Some(_)) => (),
                    Ok(None) => break Err(anyhow::anyhow!("event stream closed")),
                    Err(error) => break Err(error),
                },
            }
        };
        let _ = timeout(Duration::from_secs(10), room.leave()).await;
        stats.left.fetch_add(1, Relaxed);
        outcome
    }
    .await;
    let _ = timeout(
        Duration::from_secs(10),
        keys.request(Method::DELETE, "/v1/me/membership").send(),
    )
    .await;
    result
}
