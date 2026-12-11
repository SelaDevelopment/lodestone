use crate::proto::Rd;
use crate::version::Version;
use anyhow::{Result, bail};
use parking_lot::RwLock;
use rustc_hash::FxHashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock};

/// Collision classes. Values match xtask.
/// Codes 1 to 8 are heights in eighths of a block.
pub mod class {
    pub const AIR: u8 = 0;
    pub const FULL: u8 = 8;
    pub const TALL: u8 = 9;
    pub const WATER: u8 = 10;
    pub const LAVA: u8 = 11;
    pub const DANGER: u8 = 12;
    pub const CACTUS: u8 = 13;
    pub const CLIMB: u8 = 14;
    /// Not loaded yet. Treated as a wall.
    pub const UNKNOWN: u8 = 15;
}
use class::*;

/// Collision height of a class in blocks.
pub fn height(c: u8) -> f64 {
    match c {
        1..=8 => c as f64 / 8.0,
        TALL => 1.5,
        CACTUS | UNKNOWN => 1.0,
        _ => 0.0,
    }
}

pub fn solid(c: u8) -> bool {
    height(c) > 0.0
}

/// Things a player avoids walking into.
pub fn danger(c: u8) -> bool {
    matches!(c, LAVA | DANGER | CACTUS)
}

/// 16 by 16 by 16 blocks of collision classes, packed with a small palette.
enum Section {
    Uniform(u8),
    Packed {
        bits: u32,
        palette: Vec<u8>,
        data: Box<[u64]>,
    },
}

impl Section {
    fn get(&self, i: usize) -> u8 {
        match self {
            Section::Uniform(c) => *c,
            Section::Packed {
                bits,
                palette,
                data,
            } => {
                let per = 64 / bits;
                let v = data[i / per as usize] >> ((i % per as usize) as u32 * bits);
                palette[(v & ((1 << bits) - 1)) as usize]
            }
        }
    }

    fn set(&mut self, i: usize, c: u8) {
        if self.get(i) == c {
            return;
        }
        let pi = match self {
            Section::Packed { palette, bits, .. }
                if palette.contains(&c) || palette.len() < 1 << *bits =>
            {
                match palette.iter().position(|&p| p == c) {
                    Some(p) => p,
                    None => {
                        palette.push(c);
                        palette.len() - 1
                    }
                }
            }
            _ => {
                let mut all: Vec<u8> = (0..4096).map(|j| self.get(j)).collect();
                all[i] = c;
                *self = Section::pack(&all);
                return;
            }
        };
        if let Section::Packed { bits, data, .. } = self {
            let per = 64 / *bits as usize;
            let shift = (i % per) as u32 * *bits;
            let w = &mut data[i / per];
            *w = (*w & !(((1u64 << *bits) - 1) << shift)) | ((pi as u64) << shift);
        }
    }

    fn pack(all: &[u8]) -> Section {
        let mut palette: Vec<u8> = Vec::new();
        for &c in all {
            if !palette.contains(&c) {
                palette.push(c);
            }
        }
        if palette.len() == 1 {
            return Section::Uniform(palette[0]);
        }
        let bits = match palette.len() {
            2 => 1,
            3..=4 => 2,
            _ => 4,
        };
        let per = 64 / bits as usize;
        let mut data = vec![0u64; 4096 / per].into_boxed_slice();
        for (i, c) in all.iter().enumerate() {
            let p = palette.iter().position(|x| x == c).unwrap() as u64;
            data[i / per] |= p << ((i % per) as u32 * bits);
        }
        Section::Packed {
            bits,
            palette,
            data,
        }
    }
}

/// One chunk column, shared by every bot that has it loaded.
pub struct Column {
    min_y: i32,
    sections: RwLock<Vec<Section>>,
    refs: AtomicU32,
}

impl Column {
    /// Class at local x and z and world y.
    pub fn get(&self, x: i32, y: i32, z: i32) -> u8 {
        let s = (y - self.min_y) >> 4;
        let secs = self.sections.read();
        match secs.get(s as usize) {
            Some(sec) if s >= 0 => sec.get((((y & 15) << 8) | (z << 4) | x) as usize),
            _ => AIR,
        }
    }

    pub fn set(&self, x: i32, y: i32, z: i32, c: u8) {
        let s = (y - self.min_y) >> 4;
        let mut secs = self.sections.write();
        if s >= 0 && (s as usize) < secs.len() {
            secs[s as usize].set((((y & 15) << 8) | (z << 4) | x) as usize, c);
        }
    }
}

type Key = (u64, i32, i32);

/// Chunks shared across all bots, so a crowd at spawn parses each chunk once.
struct Cache {
    shards: Vec<RwLock<FxHashMap<Key, Arc<Column>>>>,
}

static CACHE: LazyLock<Cache> = LazyLock::new(|| Cache {
    shards: (0..64).map(|_| RwLock::new(FxHashMap::default())).collect(),
});

impl Cache {
    fn shard(&self, k: &Key) -> &RwLock<FxHashMap<Key, Arc<Column>>> {
        let h = (k.0
            ^ (k.1 as u64).wrapping_mul(0x9E37_79B9)
            ^ (k.2 as u64).wrapping_mul(0x85EB_CA6B)) as usize;
        &self.shards[h % self.shards.len()]
    }

    /// Takes a reference to a live cached column.
    fn acquire(&self, k: Key) -> Option<Arc<Column>> {
        let m = self.shard(&k).read();
        let c = m.get(&k)?;
        c.refs
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |r| {
                (r > 0).then_some(r + 1)
            })
            .ok()
            .map(|_| c.clone())
    }

    fn insert(&self, k: Key, col: Column) -> Arc<Column> {
        let mut m = self.shard(&k).write();
        if let Some(c) = m.get(&k)
            && c.refs.load(Ordering::Acquire) > 0
        {
            c.refs.fetch_add(1, Ordering::AcqRel);
            return c.clone();
        }
        col.refs.store(1, Ordering::Release);
        let c = Arc::new(col);
        m.insert(k, c.clone());
        c
    }

    fn release(&self, k: Key, col: &Arc<Column>) {
        let mut m = self.shard(&k).write();
        if col.refs.fetch_sub(1, Ordering::AcqRel) == 1
            && m.get(&k).is_some_and(|c| Arc::ptr_eq(c, col))
        {
            m.remove(&k);
        }
    }
}

/// Number of cached chunk columns, for stats.
pub fn cached_columns() -> usize {
    CACHE.shards.iter().map(|s| s.read().len()).sum()
}

/// What one bot can see of the world.
#[derive(Default)]
pub struct View {
    cols: FxHashMap<(i32, i32), Arc<Column>>,
    dim: u64,
    min_y: i32,
}

impl View {
    /// Switches dimension and drops every chunk.
    pub fn set_dimension(&mut self, name: &str) {
        self.clear();
        self.dim = name.bytes().fold(0xcbf29ce484222325u64, |h, b| {
            (h ^ b as u64).wrapping_mul(0x100000001b3)
        });
        self.min_y = match name {
            "minecraft:the_nether" | "minecraft:the_end" => 0,
            _ => -64,
        };
    }

    pub fn clear(&mut self) {
        for ((x, z), c) in self.cols.drain() {
            CACHE.release((self.dim, x, z), &c);
        }
    }

    /// Reuses a chunk another bot already parsed.
    pub fn reuse(&mut self, x: i32, z: i32) -> bool {
        if self.cols.contains_key(&(x, z)) {
            return true;
        }
        match CACHE.acquire((self.dim, x, z)) {
            Some(c) => {
                self.cols.insert((x, z), c);
                true
            }
            None => false,
        }
    }

    /// Parses a chunk packet body that starts after the chunk coordinates.
    pub fn load(&mut self, x: i32, z: i32, r: &mut Rd, v: &Version) -> Result<()> {
        if self.reuse(x, z) {
            return Ok(());
        }
        let col = parse_column(r, v, self.min_y)?;
        let c = CACHE.insert((self.dim, x, z), col);
        self.cols.insert((x, z), c);
        Ok(())
    }

    pub fn forget(&mut self, x: i32, z: i32) {
        if let Some(c) = self.cols.remove(&(x, z)) {
            CACHE.release((self.dim, x, z), &c);
        }
    }

    pub fn loaded(&self, x: i32, z: i32) -> bool {
        self.cols.contains_key(&(x >> 4, z >> 4))
    }

    pub fn get(&self, x: i32, y: i32, z: i32) -> u8 {
        match self.cols.get(&(x >> 4, z >> 4)) {
            Some(c) => c.get(x & 15, y, z & 15),
            None => UNKNOWN,
        }
    }

    pub fn set(&self, x: i32, y: i32, z: i32, c: u8) {
        if let Some(col) = self.cols.get(&(x >> 4, z >> 4)) {
            col.set(x & 15, y, z & 15, c);
        }
    }
}

impl Drop for View {
    fn drop(&mut self) {
        self.clear();
    }
}

fn parse_column(r: &mut Rd, v: &Version, min_y: i32) -> Result<Column> {
    let maps = r.len()?;
    for _ in 0..maps {
        r.varint()?;
        let n = r.len()?;
        r.take(n * 8)?;
    }
    let size = r.len()?;
    let mut d = Rd::new(r.take(size)?);
    let mut sections = Vec::with_capacity(24);
    let mut all = vec![0u8; 4096];
    // Biomes per section and the most bits that still use a palette.
    let (biomes, biome_palette_bits) = if v.fmt.block_biomes {
        (4096, 8)
    } else {
        (64, 3)
    };
    while d.left() > 0 {
        let non_empty = d.i16()?;
        if v.fmt.fluid_count {
            d.i16()?;
        }
        sections.push(read_states(&mut d, v, non_empty == 0, &mut all)?);
        skip_container(&mut d, biomes, biome_palette_bits)?;
    }
    Ok(Column {
        min_y,
        sections: RwLock::new(sections),
        refs: AtomicU32::new(0),
    })
}

/// Reads one block state container and maps it to classes.
fn read_states(d: &mut Rd, v: &Version, empty: bool, all: &mut [u8]) -> Result<Section> {
    let bits = d.u8()? as u32;
    if bits == 0 {
        let c = v.class(d.varint()?);
        return Ok(Section::Uniform(if empty { AIR } else { c }));
    }
    // Above 32 the math below would shift past 64 or divide by zero.
    if bits > 32 {
        bail!("bad palette bits {bits}");
    }
    let palette: Option<Vec<u8>> = if bits <= 8 {
        let n = d.len()?;
        let mut p = Vec::with_capacity(n);
        for _ in 0..n {
            p.push(v.class(d.varint()?));
        }
        Some(p)
    } else {
        None
    };
    let bits = if bits < 4 { 4 } else { bits };
    let per = 64 / bits as usize;
    let longs = 4096_usize.div_ceil(per);
    let raw = d.take(longs * 8)?;
    if empty {
        return Ok(Section::Uniform(AIR));
    }
    if let Some(p) = &palette
        && p.iter().all(|&c| c == p[0])
    {
        return Ok(Section::Uniform(p[0]));
    }
    let mask = (1u64 << bits) - 1;
    for (w, chunk) in raw.chunks_exact(8).enumerate() {
        let word = u64::from_be_bytes(chunk.try_into()?);
        for k in 0..per {
            let i = w * per + k;
            if i >= 4096 {
                break;
            }
            let e = ((word >> (k as u32 * bits)) & mask) as usize;
            all[i] = match &palette {
                Some(p) => *p.get(e).unwrap_or(&FULL),
                None => v.class(e as i32),
            };
        }
    }
    Ok(Section::pack(all))
}

fn skip_container(d: &mut Rd, entries: usize, max_indirect: u32) -> Result<()> {
    let bits = d.u8()? as u32;
    if bits == 0 {
        d.varint()?;
        return Ok(());
    }
    if bits <= max_indirect {
        let n = d.len()?;
        for _ in 0..n {
            d.varint()?;
        }
    }
    if bits > 32 {
        bail!("bad palette bits {bits}");
    }
    let per = 64 / bits as usize;
    d.take(entries.div_ceil(per) * 8)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn section_set_grows_palette() {
        let mut s = Section::Uniform(AIR);
        s.set(5, FULL);
        assert_eq!(s.get(5), FULL);
        assert_eq!(s.get(6), AIR);
        for (i, c) in [WATER, LAVA, 4, TALL, CLIMB].into_iter().enumerate() {
            s.set(100 + i, c);
        }
        assert_eq!(s.get(102), 4);
        assert_eq!(s.get(5), FULL);
        assert_eq!(s.get(4095), AIR);
    }

    #[test]
    fn oversized_palette_bits_are_an_error() {
        let v = crate::version::all().unwrap().pop().unwrap();
        let mut all = vec![0u8; 4096];
        for bits in [33u8, 64, 65, 255] {
            let data = [bits, 0, 0, 0, 0];
            assert!(read_states(&mut Rd::new(&data), &v, false, &mut all).is_err());
        }
    }
}
