use crate::physics::{Body, Input};
use crate::world::{View, class::*, danger, height, solid};
use rand::Rng;
use rand::rngs::SmallRng;
use std::f64::consts::TAU;

/// Movement styles mixed across the swarm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    /// Stands still and looks around, sometimes AFK.
    Idle,
    /// Walks around spawn with short pauses.
    Wander,
    /// Travels far, which makes the server load new chunks.
    Explore,
    /// Follows nearby players.
    Follow,
}

/// How far wanderers stray from spawn, in blocks.
const WANDER_RADIUS: f64 = 48.0;
/// How far explorers travel before turning back, in blocks.
const EXPLORE_RADIUS: f64 = 1500.0;

/// What the brain sees each tick.
pub struct Ctx<'a> {
    pub tick: u64,
    pub body: &'a Body,
    pub view: &'a View,
    pub players: &'a [[f64; 3]],
    pub typing: bool,
}

/// Keys and view target for one tick.
#[derive(Default)]
pub struct Out {
    pub input: Input,
    pub yaw: f32,
    pub pitch: f32,
}

pub struct Brain {
    pub style: Style,
    home: Option<[f64; 3]>,
    target: Option<[f64; 3]>,
    heading: f32,
    yaw: f32,
    pitch: f32,
    pause_until: u64,
    next_look: u64,
    sneak_until: u64,
    strafe: (f32, u64),
    afk: bool,
    follow: Option<(usize, u64)>,
    blocked: u32,
    check: ([f64; 3], u64),
}

const EYE: f64 = 1.62;

fn wrap(d: f32) -> f32 {
    (d + 540.0).rem_euclid(360.0) - 180.0
}

fn hdist(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// Yaw and pitch from an eye position to a point, in vanilla angles.
pub fn look_at(eye: [f64; 3], p: [f64; 3]) -> (f32, f32) {
    let (dx, dy, dz) = (p[0] - eye[0], p[1] - eye[1], p[2] - eye[2]);
    let yaw = (-dx).atan2(dz).to_degrees() as f32;
    let pitch = (-dy).atan2((dx * dx + dz * dz).sqrt()).to_degrees() as f32;
    (yaw, pitch)
}

enum Probe {
    Clear,
    Step,
    Blocked,
}

/// Looks one step ahead to decide between walking, jumping and turning.
fn probe(w: &View, b: &Body, yaw: f32) -> Probe {
    let r = (yaw as f64).to_radians();
    let ax = (b.pos[0] - r.sin() * 0.8).floor() as i32;
    let az = (b.pos[2] + r.cos() * 0.8).floor() as i32;
    let fy = (b.pos[1] + 0.01).floor() as i32;
    let (c0, c1, c2) = (
        w.get(ax, fy, az),
        w.get(ax, fy + 1, az),
        w.get(ax, fy + 2, az),
    );
    if danger(c0) || danger(c1) || c0 == UNKNOWN {
        return Probe::Blocked;
    }
    if solid(c0) {
        let top = fy as f64 + height(c0) - b.pos[1];
        if top <= 0.6 && !solid(c1) {
            return Probe::Clear;
        }
        let jumpable = c0 != TALL && top <= 1.25 && !solid(c1) && !solid(c2);
        return if jumpable {
            Probe::Step
        } else {
            Probe::Blocked
        };
    }
    if solid(c1) {
        return Probe::Blocked;
    }
    for d in 1..=4 {
        let c = w.get(ax, fy - d, az);
        if c == WATER || solid(c) {
            return Probe::Clear;
        }
        if danger(c) {
            return Probe::Blocked;
        }
    }
    Probe::Blocked
}

impl Brain {
    pub fn new(style: Style, rng: &mut SmallRng) -> Self {
        Self {
            style,
            home: None,
            target: None,
            heading: rng.gen_range(-180.0..180.0),
            yaw: 0.0,
            pitch: 0.0,
            pause_until: 0,
            next_look: 0,
            sneak_until: 0,
            strafe: (0.0, 0),
            afk: style == Style::Idle && rng.gen_bool(0.3),
            follow: None,
            blocked: 0,
            check: ([0.0; 3], 0),
        }
    }

    /// Called after a spawn or teleport.
    pub fn reset(&mut self, body: &Body) {
        self.home.get_or_insert(body.pos);
        self.yaw = body.yaw;
        self.pitch = body.pitch;
        self.target = None;
    }

    pub fn tick(&mut self, c: &Ctx, rng: &mut SmallRng) -> Out {
        let mut out = Out {
            yaw: self.yaw,
            pitch: self.pitch,
            ..Default::default()
        };
        if !c.typing {
            match self.style {
                Style::Idle => self.idle(c, rng, &mut out),
                Style::Wander => self.wander(c, rng, &mut out),
                Style::Explore => self.explore(c, rng, &mut out),
                Style::Follow => self.follow(c, rng, &mut out),
            }
        }
        if c.tick < self.sneak_until {
            out.input.sneak = (c.tick / 3).is_multiple_of(2);
        }
        if c.body.in_water || c.body.in_lava {
            out.input.jump = true;
        }
        self.yaw = out.yaw;
        self.pitch = out.pitch.clamp(-90.0, 90.0);
        out.pitch = self.pitch;
        out
    }

    fn look_around(
        &mut self,
        c: &Ctx,
        rng: &mut SmallRng,
        out: &mut Out,
        every: std::ops::Range<u64>,
    ) {
        if c.tick >= self.next_look {
            self.next_look = c.tick + rng.gen_range(every);
            out.yaw = self.yaw + rng.gen_range(-120.0..120.0);
            out.pitch = rng.gen_range(-25.0..35.0);
        }
    }

    /// Walks toward a yaw, jumping up steps and turning away from walls, drops and lava.
    /// Returns false when the way is blocked.
    fn steer(
        &mut self,
        c: &Ctx,
        rng: &mut SmallRng,
        out: &mut Out,
        yaw: f32,
        sprint: bool,
    ) -> bool {
        out.yaw = yaw + rng.gen_range(-1.5..1.5);
        if c.tick.is_multiple_of(40) {
            out.pitch = rng.gen_range(-5.0..25.0);
        }
        let err = wrap(yaw - c.body.yaw).abs();
        let mut ok = true;
        if err < 60.0 {
            out.input.forward = 1.0;
            out.input.sprint = sprint && err < 25.0;
            match probe(c.view, c.body, c.body.yaw) {
                Probe::Clear => self.blocked = 0,
                Probe::Step => out.input.jump = true,
                Probe::Blocked => {
                    out.input.forward = 0.0;
                    out.input.sprint = false;
                    self.blocked += 1;
                    ok = self.blocked < 3;
                }
            }
        }
        if out.input.sprint && c.body.on_ground && rng.gen_ratio(1, 5) {
            out.input.jump = true;
        }
        if c.tick >= self.strafe.1 {
            let dir = if rng.gen_bool(0.15) {
                [-1.0, 1.0][rng.gen_range(0..2)]
            } else {
                0.0
            };
            self.strafe = (dir, c.tick + rng.gen_range(10..60));
        }
        if out.input.forward > 0.0 {
            out.input.strafe = self.strafe.0;
        }
        ok && !self.stuck(c)
    }

    /// True when walking made no progress for two seconds.
    fn stuck(&mut self, c: &Ctx) -> bool {
        if c.tick < self.check.1 + 40 {
            return false;
        }
        let s = hdist(self.check.0, c.body.pos) < 0.5;
        self.check = (c.body.pos, c.tick);
        s
    }

    fn walk_to(
        &mut self,
        c: &Ctx,
        rng: &mut SmallRng,
        out: &mut Out,
        to: [f64; 3],
        sprint: bool,
    ) -> bool {
        let p = c.body.pos;
        let (yaw, _) = look_at([p[0], p[1] + EYE, p[2]], to);
        self.steer(c, rng, out, yaw, sprint)
    }

    fn idle(&mut self, c: &Ctx, rng: &mut SmallRng, out: &mut Out) {
        if self.afk {
            self.afk = !rng.gen_ratio(1, 12000);
            return;
        }
        if let Some(t) = self.target {
            if hdist(t, c.body.pos) < 1.0 || !self.walk_to(c, rng, out, t, false) {
                self.target = None;
            }
            return;
        }
        self.look_around(c, rng, out, 40..240);
        out.input.jump = rng.gen_ratio(1, 600);
        if rng.gen_ratio(1, 900) {
            self.sneak_until = c.tick + rng.gen_range(10..24);
        }
        if rng.gen_ratio(1, 800) {
            let (a, d) = (rng.gen_range(0.0..TAU), rng.gen_range(1.5..4.0));
            let p = c.body.pos;
            self.target = Some([p[0] + a.cos() * d, p[1], p[2] + a.sin() * d]);
        }
        self.afk = rng.gen_ratio(1, 10000);
    }

    fn wander(&mut self, c: &Ctx, rng: &mut SmallRng, out: &mut Out) {
        if c.tick < self.pause_until {
            self.look_around(c, rng, out, 30..120);
            return;
        }
        let p = c.body.pos;
        let home = self.home.unwrap_or(p);
        let t = *self.target.get_or_insert_with(|| {
            let a = if hdist(p, home) > WANDER_RADIUS {
                (home[2] - p[2]).atan2(home[0] - p[0]) + rng.gen_range(-0.6..0.6)
            } else {
                rng.gen_range(0.0..TAU)
            };
            let d = rng.gen_range(4.0..16.0);
            [p[0] + a.cos() * d, p[1], p[2] + a.sin() * d]
        });
        let sprint = hdist(t, p) > 10.0 && c.tick % 400 < 120;
        if hdist(t, p) < 1.0 || !self.walk_to(c, rng, out, t, sprint) {
            self.target = None;
            self.pause_until = c.tick + rng.gen_range(20..200);
            self.check = (p, c.tick);
        }
    }

    fn explore(&mut self, c: &Ctx, rng: &mut SmallRng, out: &mut Out) {
        if c.tick < self.pause_until {
            self.look_around(c, rng, out, 20..80);
            return;
        }
        if c.tick.is_multiple_of(100) {
            self.heading += rng.gen_range(-20.0..20.0);
            let (p, home) = (c.body.pos, self.home.unwrap_or(c.body.pos));
            if hdist(p, home) > EXPLORE_RADIUS {
                self.heading = look_at(p, [home[0], p[1], home[2]]).0 + rng.gen_range(-40.0..40.0);
            }
            if rng.gen_ratio(1, 40) {
                self.pause_until = c.tick + rng.gen_range(40..140);
            }
        }
        let sprint = c.tick % 600 < 450;
        if !self.steer(c, rng, out, self.heading, sprint) {
            let turn: f32 = rng.gen_range(70.0..160.0);
            self.heading += if rng.gen_bool(0.5) { turn } else { -turn };
            self.blocked = 0;
        }
    }

    fn follow(&mut self, c: &Ctx, rng: &mut SmallRng, out: &mut Out) {
        let me = c.body.pos;
        if self.follow.is_none_or(|(_, until)| c.tick >= until) {
            let mut near: Vec<usize> = (0..c.players.len())
                .filter(|&i| hdist(c.players[i], me) < 32.0)
                .collect();
            near.sort_by(|&a, &b| hdist(c.players[a], me).total_cmp(&hdist(c.players[b], me)));
            near.truncate(3);
            let pick = (!near.is_empty()).then(|| near[rng.gen_range(0..near.len())]);
            self.follow = Some((
                pick.unwrap_or(usize::MAX),
                c.tick + rng.gen_range(400..1600),
            ));
        }
        let Some(p) = self.follow.and_then(|(i, _)| c.players.get(i)).copied() else {
            self.wander(c, rng, out);
            return;
        };
        let d = hdist(p, me);
        if d > 3.5 {
            if !self.walk_to(c, rng, out, p, d > 10.0) {
                self.follow = None;
            }
            return;
        }
        let (yaw, pitch) = look_at([me[0], me[1] + EYE, me[2]], [p[0], p[1] + EYE, p[2]]);
        out.yaw = yaw;
        out.pitch = pitch;
        if rng.gen_ratio(1, 300) {
            self.sneak_until = c.tick + rng.gen_range(10..24);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn look_at_matches_vanilla_axes() {
        let (yaw, pitch) = look_at([0.0, 0.0, 0.0], [0.0, 0.0, 5.0]);
        assert!(yaw.abs() < 1e-3 && pitch.abs() < 1e-3);
        let (yaw, _) = look_at([0.0, 0.0, 0.0], [-5.0, 0.0, 0.0]);
        assert!((yaw - 90.0).abs() < 1e-3);
        let (_, pitch) = look_at([0.0, 2.0, 0.0], [0.0, 0.0, 2.0]);
        assert!(pitch > 0.0);
    }

    #[test]
    fn wrap_stays_in_range() {
        for d in [-720.0f32, -190.0, -180.0, 0.0, 179.0, 181.0, 540.0] {
            let w = wrap(d);
            assert!((-180.0..180.0).contains(&w), "{d} {w}");
        }
    }
}
