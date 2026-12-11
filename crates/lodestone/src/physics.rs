use crate::world::{View, class::*, height};

/// Movement keys for one tick.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Input {
    pub forward: f32,
    pub strafe: f32,
    pub jump: bool,
    pub sneak: bool,
    pub sprint: bool,
}

/// Player body with simplified vanilla movement.
#[derive(Clone, Debug, Default)]
pub struct Body {
    pub pos: [f64; 3],
    pub vel: [f64; 3],
    pub yaw: f32,
    pub pitch: f32,
    pub on_ground: bool,
    pub h_collision: bool,
    pub in_water: bool,
    pub in_lava: bool,
    jump_delay: u8,
}

const HALF_WIDTH: f64 = 0.3;
const STEP: f64 = 0.6;
const EPS: f64 = 1e-7;
/// Fastest speed per axis in blocks per tick. Collision looks at every block
/// a move sweeps through, so a huge speed would stall the bot.
const MAX_SPEED: f64 = 16.0;
/// Farthest position per axis, the vanilla world limits.
const MAX_POS: [f64; 3] = [3.0e7, 2.0e7, 3.0e7];

#[derive(Clone, Copy)]
struct Aabb {
    min: [f64; 3],
    max: [f64; 3],
}

impl Aabb {
    fn moved(&self, d: [f64; 3]) -> Aabb {
        Aabb {
            min: [self.min[0] + d[0], self.min[1] + d[1], self.min[2] + d[2]],
            max: [self.max[0] + d[0], self.max[1] + d[1], self.max[2] + d[2]],
        }
    }

    /// Limits movement d along axis a so self does not enter b.
    fn clip(&self, b: &Aabb, a: usize, mut d: f64) -> f64 {
        for o in 0..3 {
            if o != a && (b.max[o] <= self.min[o] + EPS || b.min[o] >= self.max[o] - EPS) {
                return d;
            }
        }
        if d > 0.0 && b.min[a] >= self.max[a] - EPS {
            d = d.min(b.min[a] - self.max[a]);
        } else if d < 0.0 && b.max[a] <= self.min[a] + EPS {
            d = d.max(b.max[a] - self.min[a]);
        }
        d
    }
}

impl Body {
    pub fn height(sneak: bool) -> f64 {
        if sneak { 1.5 } else { 1.8 }
    }

    fn aabb(&self, sneak: bool) -> Aabb {
        let p = self.pos;
        Aabb {
            min: [p[0] - HALF_WIDTH, p[1], p[2] - HALF_WIDTH],
            max: [
                p[0] + HALF_WIDTH,
                p[1] + Self::height(sneak),
                p[2] + HALF_WIDTH,
            ],
        }
    }

    /// Brings a position and speed set by the server back into sane limits.
    pub fn sanitize(&mut self) {
        let fix = |v: f64, max: f64| {
            if v.is_finite() {
                v.clamp(-max, max)
            } else {
                0.0
            }
        };
        for (p, max) in self.pos.iter_mut().zip(MAX_POS) {
            *p = fix(*p, max);
        }
        for v in &mut self.vel {
            *v = fix(*v, MAX_SPEED);
        }
    }

    pub fn block(&self) -> [i32; 3] {
        [
            self.pos[0].floor() as i32,
            self.pos[1].floor() as i32,
            self.pos[2].floor() as i32,
        ]
    }

    /// Runs one tick. Does nothing until the chunk under the player is loaded.
    pub fn tick(&mut self, w: &View, inp: &Input) {
        let [bx, by, bz] = self.block();
        if !w.loaded(bx, bz) {
            return;
        }
        for v in &mut self.vel {
            if v.abs() < 0.003 {
                *v = 0.0;
            }
        }
        let feet = w.get(bx, (self.pos[1] + 0.2).floor() as i32, bz);
        let waist = w.get(bx, (self.pos[1] + 0.9).floor() as i32, bz);
        self.in_water = feet == WATER || waist == WATER;
        self.in_lava = feet == LAVA || waist == LAVA;
        let climbing = w.get(bx, by, bz) == CLIMB;

        if inp.jump {
            if self.in_water || self.in_lava {
                self.vel[1] += 0.04;
            } else if self.on_ground && self.jump_delay == 0 {
                self.vel[1] = 0.42;
                if inp.sprint {
                    let r = self.yaw.to_radians() as f64;
                    self.vel[0] -= r.sin() * 0.2;
                    self.vel[2] += r.cos() * 0.2;
                }
                self.jump_delay = 10;
            }
        } else {
            self.jump_delay = 0;
        }
        self.jump_delay = self.jump_delay.saturating_sub(1);

        let fluid = self.in_water || self.in_lava;
        let speed = if fluid {
            0.02
        } else if self.on_ground {
            if inp.sprint { 0.13 } else { 0.1 }
        } else if inp.sprint {
            0.026
        } else {
            0.02
        };
        let k = if inp.sneak { 0.3 } else { 1.0 };
        self.accelerate(
            inp.strafe as f64 * 0.98 * k,
            inp.forward as f64 * 0.98 * k,
            speed,
        );

        if climbing {
            self.vel[0] = self.vel[0].clamp(-0.15, 0.15);
            self.vel[2] = self.vel[2].clamp(-0.15, 0.15);
            self.vel[1] = self.vel[1].max(if inp.sneak { 0.0 } else { -0.15 });
        }

        self.step(w, inp.sneak);

        if climbing && self.h_collision {
            self.vel[1] = 0.2;
        }
        if self.in_water {
            self.vel = [
                self.vel[0] * 0.8,
                self.vel[1] * 0.8 - 0.005,
                self.vel[2] * 0.8,
            ];
        } else if self.in_lava {
            self.vel = [
                self.vel[0] * 0.5,
                self.vel[1] * 0.5 - 0.02,
                self.vel[2] * 0.5,
            ];
        } else {
            let f = if self.on_ground { 0.546 } else { 0.91 };
            self.vel = [
                self.vel[0] * f,
                (self.vel[1] - 0.08) * 0.98,
                self.vel[2] * f,
            ];
        }
    }

    /// Movement on an endless flat floor, used when terrain is off.
    pub fn tick_flat(&mut self, inp: &Input) {
        let speed = if inp.sprint { 0.13 } else { 0.1 };
        let k = if inp.sneak { 0.3 } else { 1.0 };
        self.accelerate(
            inp.strafe as f64 * 0.98 * k,
            inp.forward as f64 * 0.98 * k,
            speed,
        );
        self.pos[0] += self.vel[0];
        self.pos[2] += self.vel[2];
        self.vel = [self.vel[0] * 0.546, 0.0, self.vel[2] * 0.546];
        self.on_ground = true;
        self.h_collision = false;
    }

    fn accelerate(&mut self, strafe: f64, forward: f64, speed: f64) {
        let len2 = strafe * strafe + forward * forward;
        if len2 < 1e-7 {
            return;
        }
        let n = len2.sqrt().max(1.0);
        let (s, f) = (strafe / n * speed, forward / n * speed);
        let r = self.yaw.to_radians() as f64;
        let (sin, cos) = r.sin_cos();
        self.vel[0] += s * cos - f * sin;
        self.vel[2] += f * cos + s * sin;
    }

    fn step(&mut self, w: &View, sneak: bool) {
        let want = self.vel;
        let bb = self.aabb(sneak);
        let boxes = boxes(w, &bb, want);
        let mut d = collide(&bb, want, &boxes);
        let blocked = (d[0] - want[0]).abs() > EPS || (d[2] - want[2]).abs() > EPS;
        if blocked && (self.on_ground || (want[1] < 0.0 && d[1] > want[1])) {
            let up = collide(&bb, [0.0, STEP, 0.0], &boxes)[1];
            let raised = bb.moved([0.0, up, 0.0]);
            let h = collide(&raised, [want[0], 0.0, want[2]], &boxes);
            let moved = raised.moved([h[0], 0.0, h[2]]);
            let down = collide(&moved, [0.0, -up + want[1].min(0.0), 0.0], &boxes)[1];
            if h[0] * h[0] + h[2] * h[2] > d[0] * d[0] + d[2] * d[2] + EPS {
                d = [h[0], up + down, h[2]];
            }
        }
        self.pos = [self.pos[0] + d[0], self.pos[1] + d[1], self.pos[2] + d[2]];
        self.h_collision = (d[0] - want[0]).abs() > EPS || (d[2] - want[2]).abs() > EPS;
        let v_collision = (d[1] - want[1]).abs() > EPS;
        self.on_ground = v_collision && want[1] < 0.0;
        if (d[0] - want[0]).abs() > EPS {
            self.vel[0] = 0.0;
        }
        if (d[2] - want[2]).abs() > EPS {
            self.vel[2] = 0.0;
        }
        if v_collision {
            self.vel[1] = 0.0;
        }
    }
}

/// Block boxes near a moving box.
fn boxes(w: &View, bb: &Aabb, d: [f64; 3]) -> Vec<Aabb> {
    let lo = |a: usize| (bb.min[a] + d[a].min(0.0) - 1.0).floor() as i32;
    let hi = |a: usize| (bb.max[a] + d[a].max(0.0) + STEP + 1.0).floor() as i32;
    let mut out = Vec::with_capacity(32);
    for x in lo(0)..=hi(0) {
        for z in lo(2)..=hi(2) {
            for y in lo(1)..=hi(1) {
                let h = height(w.get(x, y, z));
                if h > 0.0 {
                    let (x, y, z) = (x as f64, y as f64, z as f64);
                    out.push(Aabb {
                        min: [x, y, z],
                        max: [x + 1.0, y + h, z + 1.0],
                    });
                }
            }
        }
    }
    out
}

/// Moves y first, then the larger horizontal axis, like vanilla.
fn collide(bb: &Aabb, mut d: [f64; 3], boxes: &[Aabb]) -> [f64; 3] {
    let order = if d[0].abs() >= d[2].abs() {
        [1, 0, 2]
    } else {
        [1, 2, 0]
    };
    let mut b = *bb;
    for a in order {
        if d[a] == 0.0 {
            continue;
        }
        for x in boxes {
            d[a] = b.clip(x, a, d[a]);
        }
        let mut m = [0.0; 3];
        m[a] = d[a];
        b = b.moved(m);
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clip_stops_at_floor() {
        let player = Aabb {
            min: [0.2, 65.0, 0.2],
            max: [0.8, 66.8, 0.8],
        };
        let floor = Aabb {
            min: [0.0, 64.0, 0.0],
            max: [1.0, 65.0, 1.0],
        };
        assert_eq!(player.clip(&floor, 1, -0.5), 0.0);
        assert_eq!(player.clip(&floor, 1, 0.5), 0.5);
        let wall = Aabb {
            min: [1.0, 65.0, 0.0],
            max: [2.0, 66.0, 1.0],
        };
        assert!((player.clip(&wall, 0, 0.5) - 0.2).abs() < 1e-9);
    }

    #[test]
    fn sanitize_bounds_server_values() {
        let mut b = Body {
            pos: [f64::NAN, -1e300, 5.5],
            vel: [1.7e10, f64::NEG_INFINITY, -0.25],
            ..Default::default()
        };
        b.sanitize();
        assert_eq!(b.pos, [0.0, -2.0e7, 5.5]);
        assert_eq!(b.vel, [MAX_SPEED, 0.0, -0.25]);
    }
}
