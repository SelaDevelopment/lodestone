use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::path::Path;
use std::time::Duration;

/// The default config, also written by lodestone init.
pub const DEFAULT: &str = include_str!("default.toml");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub address: String,
    pub version: String,
    pub bots: usize,
    pub join_rate: f64,
    pub duration: String,
    pub view_distance: u8,
    pub terrain: bool,
    pub chat: String,
    pub csv: String,
    pub styles: Styles,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Styles {
    pub idle: f64,
    pub wander: f64,
    pub explore: f64,
    pub follow: f64,
}

impl Config {
    /// Loads the defaults with an optional user file on top.
    pub fn load(path: Option<&Path>) -> Result<Config> {
        let mut base: toml::Table = toml::from_str(DEFAULT).expect("default config is valid");
        if let Some(p) = path {
            let text =
                std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?;
            let user: toml::Table =
                toml::from_str(&text).with_context(|| format!("parsing {}", p.display()))?;
            for (k, v) in user {
                match (base.get_mut(&k), v) {
                    (Some(toml::Value::Table(b)), toml::Value::Table(o)) => b.extend(o),
                    (_, v) => {
                        base.insert(k, v);
                    }
                }
            }
        }
        let source = path.map_or("the config".into(), |p| p.display().to_string());
        let cfg: Config = toml::Value::Table(base).try_into().with_context(|| {
            format!("invalid settings in {source}, run lodestone init in another folder to see the current ones")
        })?;
        let s = &cfg.styles;
        if [s.idle, s.wander, s.explore, s.follow]
            .iter()
            .any(|w| *w < 0.0)
            || s.idle + s.wander + s.explore + s.follow <= 0.0
        {
            bail!("style weights must not be negative and at least one must be above 0");
        }
        if cfg.join_rate <= 0.0 {
            bail!("join_rate must be above 0");
        }
        time(&cfg.duration)?;
        time(&cfg.chat)?;
        Ok(cfg)
    }
}

/// Parses times like 90s, 10m, 1h30m or a plain number of seconds. Empty means none.
pub fn time(s: &str) -> Result<Option<Duration>> {
    let s = s.trim();
    if s.is_empty() {
        return Ok(None);
    }
    let (mut total, mut num) = (0.0, String::new());
    for c in s.chars() {
        if c.is_ascii_digit() || c == '.' {
            num.push(c);
            continue;
        }
        let n: f64 = num.parse().with_context(|| format!("bad time {s}"))?;
        num.clear();
        total += n * match c {
            's' => 1.0,
            'm' => 60.0,
            'h' => 3600.0,
            _ => bail!("bad time unit in {s}, use s, m or h"),
        };
    }
    if !num.is_empty() {
        total += num
            .parse::<f64>()
            .with_context(|| format!("bad time {s}"))?;
    }
    Ok(Some(Duration::from_secs_f64(total)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_loads() {
        let c = Config::load(None).unwrap();
        assert_eq!(c.bots, 50);
        assert!(c.terrain);
    }

    #[test]
    fn user_file_overrides_some_keys() {
        let dir = std::env::temp_dir().join(format!("lodestone-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.toml");
        std::fs::write(&p, "bots = 7\n[styles]\nexplore = 0\n").unwrap();
        let c = Config::load(Some(&p)).unwrap();
        assert_eq!(c.bots, 7);
        assert_eq!(c.styles.explore, 0.0);
        assert_eq!(c.styles.wander, 45.0);
        std::fs::write(&p, "botz = 7\n").unwrap();
        assert!(Config::load(Some(&p)).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn times_parse() {
        assert_eq!(time("90s").unwrap(), Some(Duration::from_secs(90)));
        assert_eq!(time("1h30m").unwrap(), Some(Duration::from_secs(5400)));
        assert_eq!(time("").unwrap(), None);
    }
}
