use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering::Relaxed};

const BUCKETS: usize = 16 + 40 * 8;

/// Lock free latency histogram in microseconds with about 12 percent precision.
pub struct Hist {
    now: Vec<AtomicU64>,
    total: Vec<AtomicU64>,
}

fn bucket(us: u64) -> usize {
    if us < 16 {
        return us as usize;
    }
    let e = 63 - us.leading_zeros() as usize;
    let m = ((us >> (e - 3)) & 7) as usize;
    (16 + (e - 4) * 8 + m).min(BUCKETS - 1)
}

fn value(b: usize) -> u64 {
    if b < 16 {
        return b as u64;
    }
    let e = (b - 16) / 8 + 4;
    let m = ((b - 16) % 8) as u64;
    ((8 + m) << (e - 3)) + (1 << (e - 3)) / 2
}

/// Percentiles in milliseconds from bucket counts.
fn percentiles(counts: &[u64], ps: &[f64]) -> Option<Vec<f64>> {
    let n: u64 = counts.iter().sum();
    if n == 0 {
        return None;
    }
    let mut out = Vec::new();
    for p in ps {
        let target = ((n as f64) * p).ceil().max(1.0) as u64;
        let mut acc = 0;
        let mut v = 0;
        for (b, c) in counts.iter().enumerate() {
            acc += c;
            if acc >= target {
                v = value(b);
                break;
            }
        }
        out.push(v as f64 / 1000.0);
    }
    Some(out)
}

impl Hist {
    fn new() -> Self {
        Self {
            now: (0..BUCKETS).map(|_| AtomicU64::new(0)).collect(),
            total: (0..BUCKETS).map(|_| AtomicU64::new(0)).collect(),
        }
    }

    pub fn add_us(&self, us: u64) {
        self.now[bucket(us)].fetch_add(1, Relaxed);
    }

    /// Returns p50, p95, p99 since the last call and folds them into the totals.
    pub fn take(&self) -> Option<Vec<f64>> {
        let counts: Vec<u64> = self
            .now
            .iter()
            .zip(&self.total)
            .map(|(a, t)| {
                let c = a.swap(0, Relaxed);
                t.fetch_add(c, Relaxed);
                c
            })
            .collect();
        percentiles(&counts, &[0.5, 0.95, 0.99])
    }

    pub fn total(&self) -> Option<Vec<f64>> {
        let counts: Vec<u64> = self
            .total
            .iter()
            .zip(&self.now)
            .map(|(t, n)| t.load(Relaxed) + n.load(Relaxed))
            .collect();
        percentiles(&counts, &[0.5, 0.95, 0.99, 1.0])
    }
}

macro_rules! counters {
    ($($name:ident),* $(,)?) => {
        /// Run wide counters.
        pub struct Counters { $(pub $name: AtomicU64,)* }
        impl Counters {
            fn new() -> Self { Self { $($name: AtomicU64::new(0),)* } }
            pub fn snapshot(&self) -> Snapshot { Snapshot { $($name: self.$name.load(Relaxed),)* } }
        }
        #[derive(Clone, Copy, Default)]
        pub struct Snapshot { $(pub $name: u64,)* }
    };
}

counters!(
    joins,
    join_fails,
    kicks,
    errors,
    bytes_in,
    bytes_out,
    packets_in,
    packets_out,
    chunks,
    chunks_shared,
    chats,
    commands,
    teleports,
    deaths,
    tps_milli_sum,
    tps_samples,
);

pub struct Stats {
    pub c: Counters,
    pub online: AtomicI64,
    pub connecting: AtomicI64,
    pub join: Hist,
    pub ping: Hist,
    pub chat: Hist,
    pub lag: Hist,
    pub reasons: Mutex<FxHashMap<String, u64>>,
}

impl Stats {
    pub fn new() -> Self {
        Self {
            c: Counters::new(),
            online: AtomicI64::new(0),
            connecting: AtomicI64::new(0),
            join: Hist::new(),
            ping: Hist::new(),
            chat: Hist::new(),
            lag: Hist::new(),
            reasons: Mutex::new(FxHashMap::default()),
        }
    }

    pub fn add(&self, f: impl Fn(&Counters) -> &AtomicU64, n: u64) {
        f(&self.c).fetch_add(n, Relaxed);
    }

    /// Remembers why a bot dropped, trimmed so similar reasons group together.
    pub fn reason(&self, r: &str) {
        let mut r = printable(&r.chars().take(80).collect::<String>());
        if r.is_empty() {
            r = "unknown".into();
        }
        *self.reasons.lock().entry(r).or_default() += 1;
    }
}

/// Server text made safe to print: control characters such as the escape that
/// starts terminal commands become spaces.
pub fn printable(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printable_drops_escapes() {
        assert_eq!(printable("a\x1b]0;x\x07b\nc"), "a ]0;x b c");
    }

    #[test]
    fn buckets_are_monotonic_and_close() {
        let mut last = 0;
        for us in [
            0u64, 5, 15, 16, 17, 100, 999, 1000, 4_096, 65_000, 1_000_000, 60_000_000,
        ] {
            let b = bucket(us);
            assert!(b >= last);
            last = b;
            let v = value(b) as f64;
            assert!((v - us as f64).abs() <= us as f64 * 0.13 + 1.0, "{us} {v}");
        }
    }
}
