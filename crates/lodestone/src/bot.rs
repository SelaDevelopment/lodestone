use crate::brain::{self, Brain, Style};
use crate::chat::{self, Chat};
use crate::names::Names;
use crate::nbt;
use crate::net::{self, Sink};
use crate::physics::{Body, Input};
use crate::proto::{Pk, Rd, offline_uuid};
use crate::stats::Stats;
use crate::version::{Cb, Version};
use crate::world::View;
use anyhow::{Result, anyhow, bail};
use bytes::BytesMut;
use parking_lot::RwLock;
use rand::rngs::SmallRng;
use rand::{Rng, SeedableRng};
use rustc_hash::FxHashMap;
use std::collections::VecDeque;
use std::io::ErrorKind::WouldBlock;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};
use tokio::net::{TcpSocket, TcpStream};
use tokio::time::{MissedTickBehavior, interval, timeout};

/// Ticks between latency pings.
const PING_TICKS: u64 = 100;

/// Settings every bot reads.
pub struct Shared {
    pub v: Version,
    pub addr: SocketAddr,
    pub host: String,
    pub stats: Stats,
    pub names: Names,
    pub players: RwLock<FxHashMap<u128, Arc<str>>>,
    pub stop: AtomicBool,
    /// Average seconds between messages of one bot, or None for no chat.
    pub chat: Option<f64>,
    pub view_distance: u8,
    pub terrain: bool,
    pub start: Instant,
}

impl Shared {
    fn random_player(&self, rng: &mut dyn rand::RngCore) -> Option<String> {
        let p = self.players.read();
        if p.is_empty() {
            return None;
        }
        let i = rng.gen_range(0..p.len());
        p.values().nth(i).map(|s| s.to_string())
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Phase {
    Login,
    Config,
    Play,
}

struct Entity {
    pos: [f64; 3],
    player: bool,
}

/// Counters kept per bot and flushed once a tick to keep atomics cold.
#[derive(Default)]
struct Local {
    bytes_in: u64,
    bytes_out: u64,
    packets_in: u64,
    packets_out: u64,
    chunks: u64,
    shared: u64,
}

struct Bot<'a> {
    sh: &'a Shared,
    v: &'a Version,
    name: String,
    uuid: u128,
    phase: Phase,
    threshold: Option<usize>,
    /// Threshold sent before compression starts, since 26.4.
    pending_threshold: Option<usize>,
    out: Vec<u8>,
    rng: SmallRng,
    local: Local,
    started: Instant,
    end: Option<Result<()>>,

    entity_id: i32,
    spawned: bool,
    spawn_tick: u64,
    loaded_sent: bool,
    tick: u64,
    body: Body,
    view: View,
    dimension: String,
    dead: bool,
    respawn_at: u64,
    entities: FxHashMap<i32, Entity>,

    sent_input: u8,
    sent_sprint: bool,
    sent_pos: [f64; 3],
    sent_rot: [f32; 2],
    sent_ground: bool,
    sent_hcol: bool,
    pos_reminder: u32,

    brain: Brain,
    chat: Chat,
    echo: VecDeque<(String, Instant)>,
    next_ping: u64,
    batch_start: Option<Instant>,
    chunk_ns: f64,
    chunk_weight: f64,
    last_time: Option<(i64, Instant)>,
    first_spawn: Option<(Vec<Pk>, u8)>,
}

async fn connect(addr: SocketAddr) -> Result<TcpStream> {
    let sock = if addr.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    sock.set_nodelay(true)?;
    Ok(timeout(Duration::from_secs(10), sock.connect(addr))
        .await
        .map_err(|_| anyhow!("connect timed out"))??)
}

/// Asks the server for its protocol version, name and player counts.
pub async fn status(addr: SocketAddr, host: &str) -> Result<(i32, String, i64, i64)> {
    let s = connect(addr).await?;
    let mut out = Vec::new();
    let mut hs = Pk::new(0);
    hs.varint(-1).str(host).u16(addr.port()).varint(1);
    net::frame(&mut out, &hs.0, None);
    net::frame(&mut out, &Pk::new(0).0, None);
    let mut s = s;
    tokio::io::AsyncWriteExt::write_all(&mut s, &out).await?;
    let mut buf = BytesMut::with_capacity(4096);
    let json = timeout(Duration::from_secs(10), async {
        loop {
            if tokio::io::AsyncReadExt::read_buf(&mut s, &mut buf).await? == 0 {
                bail!("server closed the status connection");
            }
            if let Some(f) = net::next_frame(&mut buf)? {
                let mut r = Rd::new(&f);
                r.varint()?;
                return Ok(r.str()?.to_string());
            }
        }
    })
    .await
    .map_err(|_| anyhow!("status ping timed out"))??;
    let v: serde_json::Value = serde_json::from_str(&json)?;
    Ok((
        v["version"]["protocol"].as_i64().unwrap_or(-1) as i32,
        crate::stats::printable(v["version"]["name"].as_str().unwrap_or("?")),
        v["players"]["online"].as_i64().unwrap_or(0),
        v["players"]["max"].as_i64().unwrap_or(0),
    ))
}

/// Runs one player session until it is kicked or the swarm stops.
pub async fn run(sh: &Shared, name: String, style: Style, seed: u64) -> Result<()> {
    sh.stats.connecting.fetch_add(1, Relaxed);
    let started = Instant::now();
    let stream = connect(sh.addr).await;
    let stream = match stream {
        Ok(s) => s,
        Err(e) => {
            sh.stats.connecting.fetch_sub(1, Relaxed);
            sh.stats.add(|c| &c.join_fails, 1);
            sh.stats.reason(&format!("{e:#}"));
            return Err(e);
        }
    };
    let mut rng = SmallRng::seed_from_u64(seed);
    let brain = Brain::new(style, &mut rng);
    let chat = Chat::new(sh.chat, &mut rng);
    let mut bot = Bot {
        sh,
        v: &sh.v,
        uuid: offline_uuid(&name),
        name,
        phase: Phase::Login,
        threshold: None,
        pending_threshold: None,
        out: Vec::with_capacity(4096),
        rng,
        local: Local::default(),
        started,
        end: None,
        entity_id: 0,
        spawned: false,
        spawn_tick: 0,
        loaded_sent: false,
        tick: 0,
        body: Body::default(),
        view: View::default(),
        dimension: String::new(),
        dead: false,
        respawn_at: u64::MAX,
        entities: FxHashMap::default(),
        sent_input: 0,
        sent_sprint: false,
        sent_pos: [0.0; 3],
        sent_rot: [0.0; 2],
        sent_ground: false,
        sent_hcol: false,
        pos_reminder: 0,
        brain,
        chat,
        echo: VecDeque::new(),
        next_ping: 100,
        batch_start: None,
        chunk_ns: 2_000_000.0,
        chunk_weight: 1.0,
        last_time: None,
        first_spawn: None,
    };
    let res = bot.drive(&stream).await;
    if bot.spawned {
        sh.stats.online.fetch_sub(1, Relaxed);
    } else {
        sh.stats.connecting.fetch_sub(1, Relaxed);
    }
    if let Err(e) = &res {
        let msg = format!("{e:#}");
        let c = &sh.stats.c;
        let counter = match (bot.spawned, msg.starts_with("kicked")) {
            (false, _) => &c.join_fails,
            (true, true) => &c.kicks,
            (true, false) => &c.errors,
        };
        counter.fetch_add(1, Relaxed);
        sh.stats.reason(&msg);
    }
    bot.flush_stats();
    res
}

impl Bot<'_> {
    async fn drive(&mut self, s: &TcpStream) -> Result<()> {
        let mut hs = Pk::new(0);
        hs.varint(self.v.protocol)
            .str(&self.sh.host)
            .u16(self.sh.addr.port())
            .varint(2);
        self.send(hs);
        let mut hello = Pk::new(self.v.sb.login_hello);
        hello.str(&self.name).u128(self.uuid);
        self.send(hello);

        let mut inbuf = BytesMut::with_capacity(16 * 1024);
        let mut ticker = interval(Duration::from_millis(50));
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            self.flush(s)?;
            tokio::select! {
                r = s.readable() => {
                    r?;
                    self.read(s, &mut inbuf)?;
                }
                r = s.writable(), if !self.out.is_empty() => r?,
                t = ticker.tick() => {
                    let lag = t.elapsed();
                    if self.spawned {
                        self.sh.stats.lag.add_us(lag.as_micros() as u64);
                    }
                    self.on_tick();
                }
            }
            if let Some(end) = self.end.take() {
                self.flush(s).ok();
                return end;
            }
        }
    }

    fn read(&mut self, s: &TcpStream, inbuf: &mut BytesMut) -> Result<()> {
        let mut closed = false;
        for _ in 0..16 {
            inbuf.reserve(32 * 1024);
            match s.try_read_buf(inbuf) {
                Ok(0) => {
                    closed = true;
                    break;
                }
                Ok(n) => self.local.bytes_in += n as u64,
                Err(e) if e.kind() == WouldBlock => break,
                Err(e) => return Err(e.into()),
            }
        }
        while let Some(frame) = net::next_frame(inbuf)? {
            self.local.packets_in += 1;
            net::dispatch(&frame, self.threshold.is_some(), self)?;
            if self.end.is_some() {
                break;
            }
        }
        if closed && self.end.is_none() {
            bail!("connection closed by server");
        }
        if inbuf.capacity() > 256 * 1024 && inbuf.len() < 4096 {
            let mut n = BytesMut::with_capacity(16 * 1024);
            n.extend_from_slice(inbuf);
            *inbuf = n;
        }
        Ok(())
    }

    fn flush(&mut self, s: &TcpStream) -> Result<()> {
        let mut sent = 0;
        while sent < self.out.len() {
            match s.try_write(&self.out[sent..]) {
                Ok(n) => sent += n,
                Err(e) if e.kind() == WouldBlock => break,
                Err(e) => return Err(e.into()),
            }
        }
        self.local.bytes_out += sent as u64;
        self.out.drain(..sent);
        if self.out.len() > 8 << 20 {
            bail!("server stopped reading, send buffer full");
        }
        Ok(())
    }

    /// Queues a packet. Packets this version lacks have id minus one and are dropped.
    fn send(&mut self, p: Pk) {
        if Rd::new(&p.0).varint().unwrap_or(-1) < 0 {
            return;
        }
        net::frame(&mut self.out, &p.0, self.threshold);
        self.local.packets_out += 1;
    }

    fn flush_stats(&mut self) {
        let l = std::mem::take(&mut self.local);
        let st = &self.sh.stats;
        st.add(|c| &c.bytes_in, l.bytes_in);
        st.add(|c| &c.bytes_out, l.bytes_out);
        st.add(|c| &c.packets_in, l.packets_in);
        st.add(|c| &c.packets_out, l.packets_out);
        st.add(|c| &c.chunks, l.chunks);
        st.add(|c| &c.chunks_shared, l.shared);
    }

    fn kick(&mut self, reason: String) {
        self.end = Some(Err(anyhow!("kicked: {reason}")));
    }

    // Login and configuration

    fn login(&mut self, cb: Cb, r: &mut Rd) -> Result<()> {
        let sb = &self.v.sb;
        match cb {
            Cb::Hello => {
                bail!("server is in online mode, set online-mode=false or use an offline proxy")
            }
            Cb::Compression => {
                let t = r.varint()?;
                let t = (t >= 0).then_some(t as usize);
                if self.v.fmt.late_compression {
                    self.pending_threshold = t;
                } else {
                    self.threshold = t;
                }
            }
            Cb::LoginFinished => {
                self.uuid = r.u128()?;
                let compress = self.v.fmt.late_compression && login_options(r)? & 2 != 0;
                // The acknowledgement goes out uncompressed, everything after it compressed.
                self.send(Pk::new(sb.login_acknowledged));
                if compress {
                    self.threshold = self.pending_threshold;
                }
                self.phase = Phase::Config;
                let mut brand = Pk::new(sb.config_custom_payload);
                brand.str("minecraft:brand").str("vanilla");
                self.send(brand);
                self.client_information(sb.config_client_information);
            }
            Cb::CustomQuery => {
                let id = r.varint()?;
                let mut p = Pk::new(sb.custom_query_answer);
                p.varint(id).bool(false);
                self.send(p);
            }
            Cb::CookieRequest => {
                let key = r.str()?.to_string();
                let mut p = Pk::new(sb.login_cookie_response);
                p.str(&key).bool(false);
                self.send(p);
            }
            Cb::LoginDisconnect => self.kick(nbt::json_text(r.str()?)),
            _ => {}
        }
        Ok(())
    }

    fn client_information(&mut self, id: i32) {
        let vd = self.sh.view_distance.clamp(2, 32);
        let mut p = Pk::new(id);
        p.str("en_us")
            .u8(vd)
            .varint(0)
            .bool(true)
            .u8(0x7f)
            .varint(1)
            .bool(false)
            .bool(true)
            .varint(0);
        self.send(p);
    }

    fn resource_pack(&mut self, id: i32, r: &mut Rd) -> Result<()> {
        let pack = r.u128()?;
        for action in [3, 4, 0] {
            let mut p = Pk::new(id);
            p.u128(pack).varint(action);
            self.send(p);
        }
        Ok(())
    }

    fn config(&mut self, cb: Cb, r: &mut Rd) -> Result<()> {
        let sb = &self.v.sb;
        match cb {
            Cb::KeepAlive => {
                let k = r.i64()?;
                let mut p = Pk::new(sb.config_keep_alive);
                p.i64(k);
                self.send(p);
            }
            Cb::Ping => {
                let k = r.i32()?;
                let mut p = Pk::new(sb.config_pong);
                p.i32(k);
                self.send(p);
            }
            Cb::SelectKnownPacks => {
                let n = r.len()?;
                let mut p = Pk::new(sb.config_known_packs);
                p.varint(n as i32);
                for _ in 0..n {
                    p.str(r.str()?).str(r.str()?).str(r.str()?);
                }
                self.send(p);
            }
            Cb::CodeOfConduct => self.send(Pk::new(sb.accept_code_of_conduct)),
            Cb::ResourcePackPush => self.resource_pack(sb.config_resource_pack, r)?,
            Cb::CookieRequest => {
                let key = r.str()?.to_string();
                let mut p = Pk::new(sb.config_cookie_response);
                p.str(&key).bool(false);
                self.send(p);
            }
            Cb::FinishConfiguration => {
                self.send(Pk::new(sb.config_finish));
                self.phase = Phase::Play;
            }
            Cb::Disconnect => {
                let t = nbt::component_text(r)?;
                self.kick(t);
            }
            Cb::Transfer => bail!("server sent a transfer, which bots do not follow"),
            _ => {}
        }
        Ok(())
    }
}

impl Sink for Bot<'_> {
    fn keep(&mut self, head: &[u8]) -> bool {
        if self.phase != Phase::Play {
            return true;
        }
        let mut r = Rd::new(head);
        let Ok(id) = r.varint() else { return true };
        match self.v.play_cb(id) {
            Cb::Other => false,
            Cb::LevelChunk => {
                self.local.chunks += 1;
                if !self.sh.terrain {
                    return false;
                }
                match (r.i32(), r.i32()) {
                    (Ok(x), Ok(z)) if self.view.reuse(x, z) => {
                        self.local.shared += 1;
                        false
                    }
                    _ => true,
                }
            }
            _ => true,
        }
    }

    fn packet(&mut self, body: &[u8]) -> Result<()> {
        let mut r = Rd::new(body);
        let id = r.varint()?;
        match self.phase {
            Phase::Login => self.login(self.v.login_cb(id), &mut r),
            Phase::Config => self.config(self.v.config_cb(id), &mut r),
            Phase::Play => {
                let cb = self.v.play_cb(id);
                if cb == Cb::LevelChunk && !self.sh.terrain {
                    return Ok(());
                }
                self.play(cb, &mut r)
            }
        }
    }
}

impl Bot<'_> {
    // Play packets

    fn play(&mut self, cb: Cb, r: &mut Rd) -> Result<()> {
        let sb = &self.v.sb;
        match cb {
            Cb::KeepAlive => {
                let k = r.i64()?;
                let mut p = Pk::new(sb.keep_alive);
                p.i64(k);
                self.send(p);
            }
            Cb::Ping => {
                let k = r.i32()?;
                let mut p = Pk::new(sb.pong);
                p.i32(k);
                self.send(p);
            }
            Cb::PongResponse => {
                let sent = r.i64()?;
                let now = self.sh.start.elapsed().as_micros() as i64;
                self.sh.stats.ping.add_us((now - sent).max(0) as u64);
            }
            Cb::Disconnect => {
                let t = nbt::component_text(r)?;
                self.kick(t);
            }
            Cb::Login => {
                self.entity_id = r.i32()?;
                r.bool()?;
                for _ in 0..r.len()? {
                    r.str()?;
                }
                r.varint()?;
                r.varint()?;
                r.varint()?;
                r.take(3)?;
                self.spawn_info(r)?;
                self.entities.clear();
            }
            Cb::Respawn => {
                self.spawn_info(r)?;
                self.entities.clear();
                self.dead = false;
                self.respawn_at = u64::MAX;
            }
            Cb::PlayerPosition => self.teleport(r)?,
            Cb::LevelChunk => {
                let (x, z) = (r.i32()?, r.i32()?);
                self.view.load(x, z, r, self.v)?;
            }
            Cb::ForgetLevelChunk => {
                let v = r.i64()?;
                self.view.forget(v as i32, (v >> 32) as i32);
            }
            Cb::ChunkBatchStart => self.batch_start = Some(Instant::now()),
            Cb::ChunkBatchFinished => self.batch_finished(r.varint()?),
            Cb::BlockUpdate => {
                let p = r.block_pos()?;
                let c = self.v.class(r.varint()?);
                self.view.set(p[0], p[1], p[2], c);
            }
            Cb::SectionBlocksUpdate => {
                let s = r.i64()?;
                let (sx, sy, sz) = (
                    (s >> 42) as i32,
                    ((s << 44) >> 44) as i32,
                    ((s << 22) >> 42) as i32,
                );
                for _ in 0..r.len()? {
                    let e = r.varlong()?;
                    let l = (e & 0xfff) as i32;
                    let c = self.v.class((e >> 12) as i32);
                    self.view.set(
                        sx * 16 + (l >> 8 & 15),
                        sy * 16 + (l & 15),
                        sz * 16 + (l >> 4 & 15),
                        c,
                    );
                }
            }
            Cb::AddEntity => {
                let id = r.varint()?;
                r.u128()?;
                let kind = r.varint()?;
                let pos = [r.f64()?, r.f64()?, r.f64()?];
                if id != self.entity_id {
                    self.entities.insert(
                        id,
                        Entity {
                            pos,
                            player: kind == self.v.player_entity,
                        },
                    );
                }
            }
            Cb::MoveEntityPos | Cb::MoveEntityPosRot => {
                let id = r.varint()?;
                if self.v.fmt.stepped_moves && r.varint()? >> 1 != 0 {
                    return Ok(());
                }
                let d = [r.i16()?, r.i16()?, r.i16()?];
                if let Some(e) = self.entities.get_mut(&id) {
                    for (p, d) in e.pos.iter_mut().zip(d) {
                        *p = ((*p * 4096.0).round() + d as f64) / 4096.0;
                    }
                }
            }
            Cb::EntityPositionSync => {
                let id = r.varint()?;
                if self.v.fmt.stepped_moves && r.varint()? != 0 {
                    return Ok(());
                }
                let pos = [r.f64()?, r.f64()?, r.f64()?];
                if let Some(e) = self.entities.get_mut(&id) {
                    e.pos = pos;
                }
            }
            Cb::TeleportEntity => {
                let id = r.varint()?;
                let pos = [r.f64()?, r.f64()?, r.f64()?];
                r.take(32)?;
                let rel = r.i32()?;
                if let Some(e) = self.entities.get_mut(&id) {
                    for (i, (p, v)) in e.pos.iter_mut().zip(pos).enumerate() {
                        *p = if rel & (1 << i) != 0 { *p + v } else { v };
                    }
                }
            }
            Cb::RemoveEntities => {
                for _ in 0..r.len()? {
                    let id = r.varint()?;
                    self.entities.remove(&id);
                }
            }
            Cb::SetEntityMotion if r.varint()? == self.entity_id => {
                self.body.vel = r.lp_vec3()?;
                self.body.sanitize();
            }
            Cb::SetHealth if r.f32()? <= 0.0 => {
                self.died();
            }
            Cb::PlayerCombatKill if r.varint()? == self.entity_id => {
                self.died();
            }
            Cb::PlayerChat => {
                r.varint()?;
                let sender = r.u128()?;
                r.varint()?;
                if r.bool()? {
                    r.take(256)?;
                }
                let text = r.str()?.to_string();
                let from = self
                    .sh
                    .players
                    .read()
                    .get(&sender)
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                self.heard(&from, &text, sender == self.uuid);
            }
            Cb::SystemChat => {
                let text = nbt::component_text(r)?;
                if !r.bool()? {
                    self.system_text(&text);
                }
            }
            Cb::DisguisedChat => {
                let text = nbt::component_text(r)?;
                self.heard("", &text, false);
            }
            Cb::PlayerInfoUpdate => self.player_info(r)?,
            Cb::PlayerInfoRemove => {
                let mut p = self.sh.players.write();
                for _ in 0..r.len()? {
                    p.remove(&r.u128()?);
                }
            }
            Cb::SetTime => {
                let g = r.i64()?;
                let now = Instant::now();
                match self.last_time {
                    Some((g0, t0)) if now - t0 >= Duration::from_millis(900) => {
                        let tps = ((g - g0) as f64 / (now - t0).as_secs_f64()).clamp(0.0, 1000.0);
                        self.sh
                            .stats
                            .add(|c| &c.tps_milli_sum, (tps * 1000.0) as u64);
                        self.sh.stats.add(|c| &c.tps_samples, 1);
                        self.last_time = Some((g, now));
                    }
                    Some(_) => {}
                    None => self.last_time = Some((g, now)),
                }
            }
            Cb::StartConfiguration => {
                self.send(Pk::new(sb.configuration_acknowledged));
                self.phase = Phase::Config;
                self.view.clear();
                self.entities.clear();
            }
            Cb::ResourcePackPush => self.resource_pack(sb.resource_pack, r)?,
            Cb::CookieRequest => {
                let key = r.str()?.to_string();
                let mut p = Pk::new(sb.cookie_response);
                p.str(&key).bool(false);
                self.send(p);
            }
            Cb::Transfer => bail!("server sent a transfer, which bots do not follow"),
            _ => {}
        }
        Ok(())
    }

    fn spawn_info(&mut self, r: &mut Rd) -> Result<()> {
        r.varint()?;
        let dim = r.str()?.to_string();
        if dim != self.dimension {
            self.view.set_dimension(&dim);
            self.dimension = dim;
        }
        Ok(())
    }

    fn died(&mut self) {
        if !self.dead {
            self.dead = true;
            self.respawn_at = self.tick + self.rng.gen_range(20..100);
            self.sh.stats.add(|c| &c.deaths, 1);
        }
    }

    fn teleport(&mut self, r: &mut Rd) -> Result<()> {
        let id = r.varint()?;
        let p = [r.f64()?, r.f64()?, r.f64()?];
        let d = [r.f64()?, r.f64()?, r.f64()?];
        let (yaw, pitch) = (r.f32()?, r.f32()?);
        let rel = r.i32()?;
        let before = self.body.pos;
        let b = &mut self.body;
        for i in 0..3 {
            b.pos[i] = if rel & (1 << i) != 0 {
                b.pos[i] + p[i]
            } else {
                p[i]
            };
            b.vel[i] = if rel & (32 << i) != 0 {
                b.vel[i] + d[i]
            } else {
                d[i]
            };
        }
        b.yaw = if rel & 8 != 0 { b.yaw + yaw } else { yaw };
        b.pitch = if rel & 16 != 0 {
            b.pitch + pitch
        } else {
            pitch
        };
        b.sanitize();
        let (pos, yaw, pitch) = (b.pos, b.yaw, b.pitch);
        let mut a = Pk::new(self.v.sb.accept_teleportation);
        a.varint(id);
        if self.v.fmt.teleport_echo {
            a.f64(pos[0]).f64(pos[1]).f64(pos[2]).f32(yaw).f32(pitch);
        }
        let mut reply = vec![a];
        if !self.v.fmt.teleport_echo {
            let mut m = Pk::new(self.v.sb.move_pos_rot);
            m.f64(pos[0])
                .f64(pos[1])
                .f64(pos[2])
                .f32(yaw)
                .f32(pitch)
                .u8(0);
            reply.push(m);
        }
        self.sent_pos = pos;
        self.sent_rot = [yaw, pitch];
        self.brain.reset(&self.body);
        if !self.spawned {
            // Real clients load the world first, so the first answer comes a little later.
            self.first_spawn = Some((reply, 2));
            return Ok(());
        }
        reply.into_iter().for_each(|p| self.send(p));
        let moved: f64 = (0..3).map(|i| (self.body.pos[i] - before[i]).powi(2)).sum();
        if moved > 1e-4 {
            self.sh.stats.add(|c| &c.teleports, 1);
        }
        Ok(())
    }

    fn spawn(&mut self, reply: Vec<Pk>) {
        reply.into_iter().for_each(|p| self.send(p));
        self.spawned = true;
        self.spawn_tick = self.tick;
        self.sh.stats.connecting.fetch_sub(1, Relaxed);
        self.sh.stats.online.fetch_add(1, Relaxed);
        self.sh.stats.add(|c| &c.joins, 1);
        self.sh
            .stats
            .join
            .add_us(self.started.elapsed().as_micros() as u64);
        let pos = self.body.pos;
        self.with_chat(pos, |chat, c| chat.on_spawn(c));
    }

    fn batch_finished(&mut self, size: i32) {
        let rate = match self.batch_start.take() {
            Some(t) if size > 0 => {
                let per = t.elapsed().as_nanos() as f64 / size as f64;
                let per = per.clamp(self.chunk_ns / 3.0, self.chunk_ns * 3.0);
                self.chunk_ns =
                    (self.chunk_ns * self.chunk_weight + per) / (self.chunk_weight + 1.0);
                self.chunk_weight = (self.chunk_weight + 1.0).min(49.0);
                (7_000_000.0 / self.chunk_ns) as f32
            }
            _ => (7_000_000.0 / self.chunk_ns) as f32,
        };
        let mut p = Pk::new(self.v.sb.chunk_batch_received);
        p.f32(rate.clamp(0.01, 64.0));
        self.send(p);
    }

    fn player_info(&mut self, r: &mut Rd) -> Result<()> {
        let actions = r.u8()?;
        let n = r.len()?;
        let mut joined = Vec::new();
        for _ in 0..n {
            let uuid = r.u128()?;
            if actions & 1 != 0 {
                let name = r.str()?.to_string();
                for _ in 0..r.len()? {
                    r.str()?;
                    r.str()?;
                    if r.bool()? {
                        r.str()?;
                    }
                }
                if !self.sh.players.read().contains_key(&uuid) {
                    self.sh.players.write().insert(uuid, name.as_str().into());
                }
                joined.push(name);
            }
            if actions & 2 != 0 && r.bool()? {
                r.u128()?;
                r.i64()?;
                let k = r.len()?;
                r.take(k)?;
                let s = r.len()?;
                r.take(s)?;
            }
            if actions & 4 != 0 {
                r.varint()?;
            }
            if actions & 8 != 0 {
                r.bool()?;
            }
            if actions & 16 != 0 {
                r.varint()?;
            }
            if actions & 32 != 0 && r.bool()? {
                nbt::component_text(r)?;
            }
            if actions & 64 != 0 {
                r.varint()?;
            }
            if actions & 128 != 0 {
                r.bool()?;
            }
        }
        if self.spawned && self.tick > self.spawn_tick + 200 {
            let online = self.sh.players.read().len();
            let pos = self.body.pos;
            for name in joined {
                self.with_chat(pos, |chat, c| chat.on_join(c, &name, online));
            }
        }
        Ok(())
    }

    fn system_text(&mut self, text: &str) {
        if let Some(rest) = text.strip_prefix('<')
            && let Some((from, msg)) = rest.split_once("> ")
        {
            let mine = from == self.name;
            let (from, msg) = (from.to_string(), msg.to_string());
            self.heard(&from, &msg, mine);
        }
    }

    fn heard(&mut self, from: &str, text: &str, mine: bool) {
        if mine || from.is_empty() && text.contains(&self.name) {
            if let Some(i) = self
                .echo
                .iter()
                .position(|(m, _)| text.ends_with(m.as_str()))
            {
                let (_, t) = self.echo.remove(i).unwrap();
                self.sh.stats.chat.add_us(t.elapsed().as_micros() as u64);
            }
            return;
        }
        if !from.is_empty() && self.spawned {
            let (from, text, pos) = (from.to_string(), text.to_string(), self.body.pos);
            self.with_chat(pos, |chat, c| chat.on_message(c, &from, &text));
        }
    }

    fn with_chat<T>(
        &mut self,
        pos: [f64; 3],
        f: impl FnOnce(&mut Chat, &mut chat::Ctx<SmallRng>) -> T,
    ) -> T {
        let sh = self.sh;
        let pick = |r: &mut dyn rand::RngCore| sh.random_player(r);
        let mut c = chat::Ctx {
            tick: self.tick,
            me: &self.name,
            pos,
            rng: &mut self.rng,
            random_player: &pick,
        };
        f(&mut self.chat, &mut c)
    }

    // Client tick

    fn on_tick(&mut self) {
        if self.tick.is_multiple_of(20) || !self.spawned {
            self.flush_stats();
        }
        if self.sh.stop.load(Relaxed) {
            self.end = Some(Ok(()));
            return;
        }
        if let Some((reply, wait)) = self.first_spawn.take() {
            if wait > 1 {
                self.first_spawn = Some((reply, wait - 1));
            } else {
                self.spawn(reply);
            }
        }
        if !self.spawned {
            if self.started.elapsed() > Duration::from_secs(60) {
                self.end = Some(Err(anyhow!("did not spawn within 60 seconds")));
            }
            return;
        }
        if self.phase != Phase::Play {
            return;
        }
        self.tick += 1;
        let sb = &self.v.sb;
        if self.dead {
            if self.tick >= self.respawn_at {
                self.respawn_at = u64::MAX;
                let mut p = Pk::new(sb.client_command);
                p.varint(0);
                self.send(p);
            }
            self.send(Pk::new(sb.client_tick_end));
            return;
        }
        let [bx, _, bz] = self.body.block();
        if !self.loaded_sent
            && (self.view.loaded(bx, bz) || !self.sh.terrain || self.tick > self.spawn_tick + 60)
        {
            self.loaded_sent = true;
            self.send(Pk::new(sb.player_loaded));
        }

        let pos = self.body.pos;
        if let Some(msg) = self.with_chat(pos, |chat, c| chat.tick(c)) {
            self.say(msg);
        }

        let players: Vec<[f64; 3]> = if self.brain.style == Style::Follow {
            self.entities
                .values()
                .filter(|e| e.player)
                .map(|e| e.pos)
                .collect()
        } else {
            Vec::new()
        };
        let ctx = brain::Ctx {
            tick: self.tick,
            body: &self.body,
            view: &self.view,
            players: &players,
            typing: self.chat.typing(self.tick),
        };
        let out = self.brain.tick(&ctx, &mut self.rng);
        self.body.yaw = turn(self.body.yaw, out.yaw, &mut self.rng);
        self.body.pitch = turn(self.body.pitch, out.pitch, &mut self.rng).clamp(-90.0, 90.0);
        let mut input = out.input;
        input.sprint &= input.forward > 0.0 && !input.sneak;
        if self.sh.terrain {
            self.body.tick(&self.view, &input);
        } else {
            self.body.tick_flat(&input);
        }
        self.send_input(&input);
        self.send_movement();
        if self.tick >= self.next_ping {
            self.next_ping = self.tick + PING_TICKS;
            let mut p = Pk::new(self.v.sb.ping_request);
            p.i64(self.sh.start.elapsed().as_micros() as i64);
            self.send(p);
        }
        self.send(Pk::new(self.v.sb.client_tick_end));
    }

    fn say(&mut self, msg: String) {
        if let Some(cmd) = msg.strip_prefix('/') {
            let mut p = Pk::new(self.v.sb.chat_command);
            p.str(cmd);
            self.send(p);
            self.sh.stats.add(|c| &c.commands, 1);
            return;
        }
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);
        let mut p = Pk::new(self.v.sb.chat);
        p.str(&msg)
            .i64(now_ms)
            .i64(self.rng.r#gen())
            .bool(false)
            .varint(0)
            .raw(&[0, 0, 0])
            .u8(0);
        self.send(p);
        self.sh.stats.add(|c| &c.chats, 1);
        if self.echo.len() >= 8 {
            self.echo.pop_front();
        }
        self.echo.push_back((msg, Instant::now()));
    }

    fn send_input(&mut self, i: &Input) {
        let mut f = 0u8;
        f |= (i.forward > 0.0) as u8;
        f |= ((i.forward < 0.0) as u8) << 1;
        f |= ((i.strafe > 0.0) as u8) << 2;
        f |= ((i.strafe < 0.0) as u8) << 3;
        f |= (i.jump as u8) << 4;
        f |= (i.sneak as u8) << 5;
        f |= (i.sprint as u8) << 6;
        if f != self.sent_input {
            self.sent_input = f;
            let mut p = Pk::new(self.v.sb.player_input);
            p.u8(f);
            self.send(p);
        }
        if i.sprint != self.sent_sprint {
            self.sent_sprint = i.sprint;
            let mut p = Pk::new(self.v.sb.player_command);
            p.varint(self.entity_id)
                .varint(if i.sprint { 1 } else { 2 })
                .varint(0);
            self.send(p);
        }
    }

    /// Same rules as the vanilla client for which move packet to send.
    fn send_movement(&mut self) {
        let b = &self.body;
        let d2: f64 = (0..3).map(|i| (b.pos[i] - self.sent_pos[i]).powi(2)).sum();
        self.pos_reminder += 1;
        let moved = d2 > 2e-4 * 2e-4 || self.pos_reminder >= 20;
        let rotated = b.yaw != self.sent_rot[0] || b.pitch != self.sent_rot[1];
        let flags = b.on_ground as u8 | (b.h_collision as u8) << 1;
        let sb = &self.v.sb;
        let mut p = match (moved, rotated) {
            (true, true) => Pk::new(sb.move_pos_rot),
            (true, false) => Pk::new(sb.move_pos),
            (false, true) => Pk::new(sb.move_rot),
            (false, false)
                if b.on_ground != self.sent_ground || b.h_collision != self.sent_hcol =>
            {
                Pk::new(sb.move_status)
            }
            _ => return,
        };
        if moved {
            p.f64(b.pos[0]).f64(b.pos[1]).f64(b.pos[2]);
            self.sent_pos = b.pos;
            self.pos_reminder = 0;
        }
        if rotated {
            p.f32(b.yaw).f32(b.pitch);
            self.sent_rot = [b.yaw, b.pitch];
        }
        p.u8(flags);
        self.sent_ground = b.on_ground;
        self.sent_hcol = b.h_collision;
        self.send(p);
    }
}

/// Reads the rest of a login_finished packet after the profile id and returns
/// its options byte, where 2 asks for compression. Since 26.4.
fn login_options(r: &mut Rd) -> Result<u8> {
    r.str()?;
    for _ in 0..r.len()? {
        r.str()?;
        r.str()?;
        if r.bool()? {
            r.str()?;
        }
    }
    r.u128()?;
    r.u8()
}

/// Eases the view toward a target like a hand on a mouse.
fn turn(cur: f32, target: f32, rng: &mut SmallRng) -> f32 {
    let mut d = (target - cur) % 360.0;
    if d > 180.0 {
        d -= 360.0;
    } else if d < -180.0 {
        d += 360.0;
    }
    if d.abs() < 0.4 {
        return cur + d;
    }
    cur + (d * rng.gen_range(0.25..0.55)).clamp(-40.0, 40.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_options_reads_the_trailing_byte() {
        // Name, one signed property, session id and options, after the profile id.
        let mut p = Pk(Vec::new());
        p.str("Steve")
            .varint(1)
            .str("textures")
            .str("abc")
            .bool(true)
            .str("sig")
            .u128(7)
            .u8(2);
        let mut r = Rd::new(&p.0);
        assert_eq!(login_options(&mut r).unwrap(), 2);
        assert_eq!(r.left(), 0);
    }
}
