mod bot;
mod brain;
mod chat;
mod config;
mod names;
mod nbt;
mod net;
mod physics;
mod proto;
mod stats;
mod version;
mod world;

use anyhow::{Context, Result, bail};
use bot::Shared;
use brain::Style;
use clap::{Parser, Subcommand};
use config::Config;
use rand::rngs::SmallRng;
use rand::{Rng, SeedableRng};
use stats::Snapshot;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

/// Headless player swarm for stress testing Minecraft Java servers.
#[derive(Parser)]
#[command(version, about, args_conflicts_with_subcommands = true)]
struct Args {
    #[command(subcommand)]
    cmd: Option<Cmd>,
    /// Server address. Overrides the config.
    address: Option<String>,
    /// Config file. Defaults to lodestone.toml when it exists.
    #[arg(short, long)]
    config: Option<PathBuf>,
    /// Bots online at once. Overrides the config.
    #[arg(short = 'n', long)]
    bots: Option<usize>,
    /// How long to run, like 90s or 10m. Overrides the config.
    #[arg(short, long)]
    duration: Option<String>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Writes a config file with every setting explained.
    Init {
        #[arg(default_value = "lodestone.toml")]
        path: PathBuf,
    },
    /// Lists the supported game versions.
    Versions,
}

/// Picks a style for each slot so the swarm matches the weights.
fn style_for(slot: usize, mix: &[(Style, f64)]) -> Style {
    let total: f64 = mix.iter().map(|x| x.1).sum();
    let mut u = (slot as f64 * 0.618_033_988_75).fract() * total;
    for (st, w) in mix {
        if u < *w {
            return *st;
        }
        u -= w;
    }
    mix.iter().find(|x| x.1 > 0.0).map_or(Style::Idle, |x| x.0)
}

fn split_host(a: &str) -> (String, u16) {
    if let Some(rest) = a.strip_prefix('[') {
        if let Some((h, p)) = rest.split_once("]:") {
            return (h.to_string(), p.parse().unwrap_or(25565));
        }
        return (rest.trim_end_matches(']').to_string(), 25565);
    }
    match a.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => (h.to_string(), p.parse().unwrap_or(25565)),
        _ => (a.to_string(), 25565),
    }
}

/// Spaces out new connections to the join rate.
struct Gate {
    next: tokio::sync::Mutex<tokio::time::Instant>,
    every: Duration,
}

impl Gate {
    async fn wait(&self) {
        let at = {
            let mut n = self.next.lock().await;
            let at = (*n).max(tokio::time::Instant::now());
            *n = at + self.every;
            at
        };
        tokio::time::sleep_until(at).await;
    }
}

async fn pause(sh: &Shared, d: Duration) {
    let end = Instant::now() + d;
    while Instant::now() < end && !sh.stop.load(Relaxed) {
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Keeps one bot online for the whole run, rejoining after kicks.
async fn slot(sh: Arc<Shared>, gate: Arc<Gate>, style: Style) {
    let mut rng = SmallRng::from_entropy();
    let mut failures = 0u32;
    while !sh.stop.load(Relaxed) {
        gate.wait().await;
        if sh.stop.load(Relaxed) {
            break;
        }
        let name = sh.names.next(&mut rng);
        let res = bot::run(&sh, name.clone(), style, rng.r#gen()).await;
        sh.names.release(&name);
        if res.is_ok() {
            break;
        }
        failures += 1;
        let backoff = 2u64.pow(failures.min(5)).min(30);
        pause(
            &sh,
            Duration::from_millis(backoff * 1000 + rng.gen_range(0..1000)),
        )
        .await;
    }
}

fn fmt_dur(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}h{:02}m{:02}s", s / 3600, s / 60 % 60, s % 60)
    } else if s >= 60 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{s}s")
    }
}

fn fmt_p(p: &Option<Vec<f64>>) -> String {
    match p {
        Some(v) => {
            v.iter()
                .map(|x| format!("{x:.0}"))
                .collect::<Vec<_>>()
                .join("/")
                + " ms"
        }
        None => "-".into(),
    }
}

/// Prints one report line per interval and optionally a CSV row.
async fn reporter(
    sh: Arc<Shared>,
    every: Duration,
    total: usize,
    csv: Option<PathBuf>,
) -> Result<()> {
    let mut csv = match csv {
        Some(p) => {
            let mut f =
                std::fs::File::create(&p).with_context(|| format!("creating {}", p.display()))?;
            writeln!(
                f,
                "elapsed_s,online,connecting,joins,join_fails,kicks,mbit_in,mbit_out,pkt_in_s,pkt_out_s,chunks_s,tps,ping_p50_ms,ping_p99_ms,chat_p50_ms,chat_p99_ms,lag_p99_ms,cached_chunks"
            )?;
            Some(f)
        }
        None => None,
    };
    let mut last = Snapshot::default();
    let mut last_t = Instant::now();
    loop {
        tokio::time::sleep(every).await;
        let now = sh.stats.c.snapshot();
        let dt = last_t.elapsed().as_secs_f64().max(0.001);
        last_t = Instant::now();
        let d = |f: fn(&Snapshot) -> u64| (f(&now) - f(&last)) as f64 / dt;
        let mbit_in = d(|s| s.bytes_in) * 8.0 / 1e6;
        let mbit_out = d(|s| s.bytes_out) * 8.0 / 1e6;
        let chunks = d(|s| s.chunks);
        let samples = now.tps_samples - last.tps_samples;
        let tps = (samples > 0)
            .then(|| (now.tps_milli_sum - last.tps_milli_sum) as f64 / samples as f64 / 1000.0);
        let (ping, chat, lag) = (
            sh.stats.ping.take(),
            sh.stats.chat.take(),
            sh.stats.lag.take(),
        );
        let online = sh.stats.online.load(Relaxed);
        let connecting = sh.stats.connecting.load(Relaxed).max(0);
        println!(
            "[{}] online {online}/{total} | in {mbit_in:.1} Mbit/s | tps {} | ping {} | chat {} | bot lag {} | kicks {} fails {}",
            fmt_dur(sh.start.elapsed()),
            tps.map_or("-".into(), |t| format!("{t:.2}")),
            fmt_p(&ping),
            fmt_p(&chat),
            fmt_p(&lag),
            now.kicks,
            now.join_fails,
        );
        if let Some(f) = &mut csv {
            let g = |p: &Option<Vec<f64>>, i: usize| {
                p.as_ref().map_or(String::new(), |v| format!("{:.1}", v[i]))
            };
            writeln!(
                f,
                "{:.0},{online},{connecting},{},{},{},{mbit_in:.2},{mbit_out:.3},{:.0},{:.0},{chunks:.1},{},{},{},{},{},{},{}",
                sh.start.elapsed().as_secs_f64(),
                now.joins,
                now.join_fails,
                now.kicks,
                d(|s| s.packets_in),
                d(|s| s.packets_out),
                tps.map_or(String::new(), |t| format!("{t:.2}")),
                g(&ping, 0),
                g(&ping, 2),
                g(&chat, 0),
                g(&chat, 2),
                g(&lag, 2),
                world::cached_columns(),
            )?;
            f.flush()?;
        }
        last = now;
    }
}

fn summary(sh: &Shared) {
    let s = sh.stats.c.snapshot();
    let secs = sh.start.elapsed().as_secs_f64().max(1.0);
    let p = |h: &stats::Hist| match h.total() {
        Some(v) => format!(
            "p50 {:.0} ms, p95 {:.0} ms, p99 {:.0} ms, max {:.0} ms",
            v[0], v[1], v[2], v[3]
        ),
        None => "no samples".into(),
    };
    println!("\n== Summary after {}", fmt_dur(sh.start.elapsed()));
    println!(
        "joins {}  join failures {}  kicks {}  errors {}",
        s.joins, s.join_fails, s.kicks, s.errors
    );
    println!(
        "received {:.2} GB, avg {:.1} Mbit/s   sent {:.3} GB, avg {:.2} Mbit/s",
        s.bytes_in as f64 / 1e9,
        s.bytes_in as f64 * 8.0 / 1e6 / secs,
        s.bytes_out as f64 / 1e9,
        s.bytes_out as f64 * 8.0 / 1e6 / secs
    );
    println!(
        "packets in {}  out {}  chunks {}  parsed once and shared {}",
        s.packets_in, s.packets_out, s.chunks, s.chunks_shared
    );
    println!(
        "chat {}  commands {}  deaths {}  server corrections {}",
        s.chats, s.commands, s.deaths, s.teleports
    );
    if s.tps_samples > 0 {
        println!(
            "server tps avg {:.2}",
            s.tps_milli_sum as f64 / s.tps_samples as f64 / 1000.0
        );
    }
    println!("join time  {}", p(&sh.stats.join));
    println!("ping       {}", p(&sh.stats.ping));
    println!("chat echo  {}", p(&sh.stats.chat));
    println!("bot lag    {}", p(&sh.stats.lag));
    let reasons = sh.stats.reasons.lock();
    if !reasons.is_empty() {
        let mut v: Vec<_> = reasons.iter().collect();
        v.sort_by(|a, b| b.1.cmp(a.1));
        println!("drop reasons");
        for (r, n) in v.into_iter().take(10) {
            println!("  {n:>6}  {r}");
        }
    }
}

/// Windows timers tick every 15 ms by default, too coarse for 20 ticks a second.
/// Windows 11 also ignores the request for windowless processes unless they opt out.
#[cfg(windows)]
fn precise_timers() {
    use windows_sys::Win32::System::Threading::*;
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        StateMask: 0,
    };
    unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            &state as *const _ as *const _,
            std::mem::size_of_val(&state) as u32,
        );
        windows_sys::Win32::Media::timeBeginPeriod(1);
    }
}

#[cfg(not(windows))]
fn precise_timers() {}

fn main() -> Result<()> {
    precise_timers();
    let args = Args::parse();
    match &args.cmd {
        Some(Cmd::Init { path }) => {
            if path.exists() {
                bail!("{} already exists", path.display());
            }
            std::fs::write(path, config::DEFAULT)?;
            println!("wrote {}", path.display());
            return Ok(());
        }
        Some(Cmd::Versions) => {
            for v in version::all()? {
                println!("{:<8} protocol {}", v.id, v.protocol);
            }
            return Ok(());
        }
        None => {}
    }
    let path = args.config.clone().or_else(|| {
        Path::new("lodestone.toml")
            .exists()
            .then(|| "lodestone.toml".into())
    });
    let mut cfg = Config::load(path.as_deref())?;
    if let Some(p) = &path {
        println!("config {}", p.display());
    }
    if let Some(a) = args.address {
        cfg.address = a;
    }
    if let Some(n) = args.bots {
        cfg.bots = n;
    }
    if let Some(d) = args.duration {
        config::time(&d)?;
        cfg.duration = d;
    }
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run(cfg))
}

async fn run(cfg: Config) -> Result<()> {
    let (host, port) = split_host(&cfg.address);
    let addr = tokio::net::lookup_host((host.as_str(), port))
        .await
        .with_context(|| format!("resolving {host}"))?
        .next()
        .with_context(|| format!("no address for {host}"))?;

    let protocol = if cfg.version == "auto" {
        let (p, name, online, max) = bot::status(addr, &host)
            .await
            .context("server list ping failed, set version in the config to skip it")?;
        println!("server {addr} runs {name}, protocol {p}, {online}/{max} players");
        Some(p)
    } else {
        None
    };
    let v = version::pick(&cfg.version, protocol)?;
    println!("using {} with protocol {}", v.id, v.protocol);

    let st = &cfg.styles;
    let mix = [
        (Style::Idle, st.idle),
        (Style::Wander, st.wander),
        (Style::Explore, st.explore),
        (Style::Follow, st.follow),
    ];
    let chat = config::time(&cfg.chat)?.map(|d| d.as_secs_f64().max(1.0));
    let sh = Arc::new(Shared {
        v,
        addr,
        host,
        stats: stats::Stats::new(),
        names: Default::default(),
        players: Default::default(),
        stop: Default::default(),
        chat,
        view_distance: cfg.view_distance,
        terrain: cfg.terrain,
        start: Instant::now(),
    });
    println!(
        "starting {} bots at {}/s, terrain {}, chat {}",
        cfg.bots,
        cfg.join_rate,
        if cfg.terrain { "on" } else { "off" },
        if chat.is_some() { "on" } else { "off" }
    );

    let gate = Arc::new(Gate {
        next: tokio::sync::Mutex::new(tokio::time::Instant::now()),
        every: Duration::from_secs_f64(1.0 / cfg.join_rate),
    });
    let tasks: Vec<_> = (0..cfg.bots)
        .map(|i| tokio::spawn(slot(sh.clone(), gate.clone(), style_for(i, &mix))))
        .collect();
    let csv = (!cfg.csv.is_empty()).then(|| PathBuf::from(&cfg.csv));
    let rep = tokio::spawn(reporter(sh.clone(), Duration::from_secs(5), cfg.bots, csv));

    let duration = config::time(&cfg.duration)?;
    let stop_after = async {
        match duration {
            Some(d) => tokio::time::sleep(d).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => println!("
    stopping, press Ctrl+C again to quit at once"),
        _ = stop_after => println!("
    duration reached, stopping"),
        r = rep => {
            r??;
        }
    }
    sh.stop.store(true, Relaxed);
    let wait = async {
        for t in tasks {
            let _ = t.await;
        }
    };
    tokio::select! {
        _ = wait => {}
        _ = tokio::time::sleep(Duration::from_secs(10)) => println!("some bots did not stop in time"),
        _ = tokio::signal::ctrl_c() => {}
    }
    summary(&sh);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles_follow_weights() {
        let mix = [
            (Style::Idle, 10.0),
            (Style::Wander, 40.0),
            (Style::Explore, 50.0),
            (Style::Follow, 0.0),
        ];
        let mut n = [0; 4];
        for i in 0..1000 {
            n[style_for(i, &mix) as usize] += 1;
        }
        assert!(
            (90..=110).contains(&n[0]) && (390..=410).contains(&n[1]) && n[3] == 0,
            "{n:?}"
        );
    }

    #[test]
    fn hosts_split() {
        assert_eq!(
            split_host("play.example.net"),
            ("play.example.net".into(), 25565)
        );
        assert_eq!(split_host("127.0.0.1:25570"), ("127.0.0.1".into(), 25570));
        assert_eq!(split_host("[::1]:25566"), ("::1".into(), 25566));
    }
}
