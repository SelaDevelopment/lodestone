// Developer tasks. Run cargo xtask help for usage.

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use serde_json::{Map, Value, json};
use sha1::{Digest, Sha1};
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const MANIFEST: &str = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json";
const OLDEST: &str = "1.21.11";

#[derive(Parser)]
#[command(about = "Lodestone developer tasks")]
struct Cli {
    #[command(subcommand)]
    task: Task,
}

#[derive(Subcommand)]
enum Task {
    /// Build version data from the official server jars
    Versions {
        /// Versions to build. Every release from 1.21.11 on when empty
        ids: Vec<String>,
    },
}

fn main() -> Result<()> {
    match Cli::parse().task {
        Task::Versions { ids } => versions(ids),
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn run(cmd: &mut Command) -> Result<()> {
    let status = cmd
        .status()
        .with_context(|| format!("starting {:?}", cmd.get_program()))?;
    if !status.success() {
        bail!("{:?} failed with {status}", cmd.get_program());
    }
    Ok(())
}

/// curl limited to HTTPS, redirects included.
fn curl() -> Command {
    let mut c = Command::new("curl");
    c.args(["-sSfL", "--proto", "=https", "--proto-redir", "=https"]);
    c
}

fn sha1_hex(bytes: &[u8]) -> String {
    Sha1::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Fails unless the bytes have the SHA-1 Mojang lists for them.
fn check_sha1(bytes: &[u8], want: &str, what: &str) -> Result<()> {
    let got = sha1_hex(bytes);
    if !got.eq_ignore_ascii_case(want) {
        bail!("{what} has SHA-1 {got}, expected {want}");
    }
    Ok(())
}

/// Downloads JSON, checked against a SHA-1 when Mojang lists one.
fn fetch(url: &str, sha1: Option<&str>) -> Result<Value> {
    let out = curl()
        .arg(url)
        .stderr(Stdio::inherit())
        .output()
        .context("curl is needed to download version data")?;
    if !out.status.success() {
        bail!("downloading {url} failed");
    }
    if let Some(want) = sha1 {
        check_sha1(&out.stdout, want, url)?;
    }
    Ok(serde_json::from_slice(&out.stdout)?)
}

/// Downloads a file unless a copy with the right SHA-1 is already there.
fn download(url: &str, path: &Path, sha1: &str) -> Result<()> {
    if let Ok(bytes) = fs::read(path) {
        if check_sha1(&bytes, sha1, &path.display().to_string()).is_ok() {
            return Ok(());
        }
        println!(
            "{}: cached copy is damaged, downloading again",
            path.display()
        );
        fs::remove_file(path)?;
    }
    fs::create_dir_all(path.parent().unwrap())?;
    let tmp = path.with_extension("part");
    run(curl().arg("-o").arg(&tmp).arg(url))?;
    let checked = fs::read(&tmp)
        .map_err(anyhow::Error::from)
        .and_then(|b| check_sha1(&b, sha1, url));
    if let Err(e) = checked {
        fs::remove_file(&tmp).ok();
        return Err(e);
    }
    fs::rename(tmp, path)?;
    Ok(())
}

/// Downloads each server jar, runs the vanilla data generator and keeps only
/// what the bots need in crates/lodestone/versions.
fn versions(ids: Vec<String>) -> Result<()> {
    let manifest = fetch(MANIFEST, None)?;
    let all = manifest["versions"]
        .as_array()
        .context("bad version manifest")?;
    let wanted = if ids.is_empty() {
        let mut releases: Vec<String> = all
            .iter()
            .filter(|v| v["type"] == "release")
            .filter_map(|v| v["id"].as_str().map(String::from))
            .collect();
        releases.reverse();
        let start = releases
            .iter()
            .position(|v| v == OLDEST)
            .context("oldest version missing")?;
        releases.split_off(start)
    } else {
        ids
    };
    let out_dir = root().join("crates/lodestone/versions");
    fs::create_dir_all(&out_dir)?;
    for id in wanted {
        let entry = all
            .iter()
            .find(|v| v["id"] == id.as_str())
            .with_context(|| format!("unknown version {id}"))?;
        println!("{id}: downloading");
        let meta = fetch(
            entry["url"].as_str().context("bad manifest entry")?,
            Some(
                entry["sha1"]
                    .as_str()
                    .context("no SHA-1 in manifest entry")?,
            ),
        )?;
        let work = root().join("generated/cache").join(&id);
        let jar = work.join("server.jar");
        let server = &meta["downloads"]["server"];
        let jar_url = server["url"].as_str().context("no server jar")?;
        let jar_sha1 = server["sha1"].as_str().context("no server jar SHA-1")?;
        // The jar is run below, so it must be the exact one Mojang lists.
        download(jar_url, &jar, jar_sha1)?;
        let reports = work.join("generated/reports");
        if !reports.join("blocks.json").exists() {
            println!("{id}: running data generator");
            run(Command::new("java")
                .args(["-DbundlerMainClass=net.minecraft.data.Main", "-jar"])
                .arg(&jar)
                .args(["--reports", "--output", "generated"])
                .current_dir(&work)
                .stdout(Stdio::null()))
            .context("Java 21 or newer is needed to run the data generator")?;
        }
        let data = build(&reports, &version_info(&jar)?)?;
        let path = out_dir.join(format!("{id}.json"));
        fs::write(&path, serde_json::to_string(&data)?)?;
        println!(
            "{id}: protocol {}, {} KiB",
            data["protocol"],
            fs::metadata(&path)?.len() / 1024
        );
    }
    Ok(())
}

/// Reads version.json from the bundler jar or the jar inside it.
fn version_info(jar: &Path) -> Result<Value> {
    let mut z = zip::ZipArchive::new(fs::File::open(jar)?)?;
    if let Ok(mut f) = z.by_name("version.json") {
        let mut s = String::new();
        f.read_to_string(&mut s)?;
        return Ok(serde_json::from_str(&s)?);
    }
    let inner = z
        .file_names()
        .filter_map(Result::ok)
        .find(|n| n.starts_with("META-INF/versions/") && n.ends_with(".jar"))
        .map(String::from)
        .context("no version.json in the jar")?;
    let mut bytes = Vec::new();
    z.by_name(&inner)?.read_to_end(&mut bytes)?;
    let mut s = String::new();
    zip::ZipArchive::new(Cursor::new(bytes))?
        .by_name("version.json")?
        .read_to_string(&mut s)?;
    Ok(serde_json::from_str(&s)?)
}

fn read(path: &Path) -> Result<Value> {
    let f = fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    Ok(serde_json::from_reader(std::io::BufReader::new(f))?)
}

fn strip(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn build(reports: &Path, info: &Value) -> Result<Value> {
    let blocks = read(&reports.join("blocks.json"))?;
    let regs = read(&reports.join("registries.json"))?;
    let packets = read(&reports.join("packets.json"))?;

    let mut classes: Vec<u8> = Vec::new();
    for (name, b) in blocks.as_object().context("bad blocks report")? {
        for s in b["states"].as_array().context("bad block states")? {
            let id = s["id"].as_u64().context("bad state id")? as usize;
            if classes.len() <= id {
                classes.resize(id + 1, FULL);
            }
            let props = s["properties"].as_object().cloned().unwrap_or_default();
            classes[id] = classify(strip(name), &props);
        }
    }
    let mut runs: Vec<[u32; 2]> = Vec::new();
    for c in classes {
        match runs.last_mut() {
            Some(r) if r[0] == c as u32 => r[1] += 1,
            _ => runs.push([c as u32, 1]),
        }
    }

    let mut pk = Map::new();
    for (state, dirs) in packets.as_object().context("bad packets report")? {
        let mut d = Map::new();
        for (dir, list) in dirs.as_object().context("bad packets report")? {
            let ids: Map<String, Value> = list
                .as_object()
                .context("bad packets report")?
                .iter()
                .map(|(k, v)| (strip(k).to_string(), v["protocol_id"].clone()))
                .collect();
            d.insert(dir.clone(), Value::Object(ids));
        }
        pk.insert(state.clone(), Value::Object(d));
    }

    Ok(json!({
        "id": info["id"],
        "protocol": info["protocol_version"],
        "packets": pk,
        "blocks": runs,
        "player_entity": regs["minecraft:entity_type"]["entries"]["minecraft:player"]["protocol_id"],
    }))
}

// Collision classes, same values as crates/lodestone/src/world.rs. Codes 1 to 8
// are heights in eighths of a block. Heights round up, because the server rolls
// back any move that ends inside a block, while standing a bit too high is harmless.
const AIR: u8 = 0;
const FULL: u8 = 8;
const TALL: u8 = 9;
const WATER: u8 = 10;
const LAVA: u8 = 11;
const DANGER: u8 = 12;
const CACTUS: u8 = 13;
const CLIMB: u8 = 14;

/// Blocks a player walks through.
const PASSABLE: &[&str] = &[
    "air",
    "cave_air",
    "void_air",
    "structure_void",
    "light",
    "nether_portal",
    "end_portal",
    "end_gateway",
    "short_grass",
    "tall_grass",
    "fern",
    "large_fern",
    "dead_bush",
    "sugar_cane",
    "redstone_wire",
    "tripwire",
    "tripwire_hook",
    "lever",
    "rail",
    "glow_lichen",
    "sculk_vein",
    "resin_clump",
    "hanging_roots",
    "spore_blossom",
    "nether_sprouts",
    "wheat",
    "carrots",
    "potatoes",
    "beetroots",
    "melon_stem",
    "pumpkin_stem",
    "attached_melon_stem",
    "attached_pumpkin_stem",
    "nether_wart",
    "frogspawn",
    "small_dripleaf",
    "big_dripleaf_stem",
    "bush",
    "firefly_bush",
    "short_dry_grass",
    "tall_dry_grass",
    "cactus_flower",
    "torchflower",
    "torchflower_crop",
    "pitcher_plant",
    "pitcher_crop",
    "open_eyeblossom",
    "closed_eyeblossom",
    "dandelion",
    "poppy",
    "blue_orchid",
    "allium",
    "azure_bluet",
    "oxeye_daisy",
    "cornflower",
    "lily_of_the_valley",
    "sunflower",
    "lilac",
    "rose_bush",
    "peony",
    "leaf_litter",
    "wildflowers",
    "pink_petals",
    "brown_mushroom",
    "red_mushroom",
    "crimson_fungus",
    "warped_fungus",
    "bamboo_sapling",
    "mangrove_propagule",
    "vine",
];
const PASSABLE_ENDS: &[&str] = &[
    "_sapling",
    "_button",
    "_pressure_plate",
    "_sign",
    "_banner",
    "_coral",
    "_coral_fan",
    "_tulip",
    "_orchid",
    "_roots",
    "_rail",
    "_mushroom",
    "_fungus",
    "_sprouts",
    "_petals",
    "_vines",
    "_vines_plant",
];
/// Low blocks with their height in sixteenths of a block.
const LOW: &[(&str, u8)] = &[
    ("lily_pad", 2),
    ("repeater", 2),
    ("comparator", 2),
    ("sea_pickle", 6),
    ("flower_pot", 6),
    ("daylight_detector", 6),
    ("candle", 6),
    ("turtle_egg", 7),
    ("campfire", 7),
    ("soul_campfire", 7),
    ("cake", 8),
    ("heavy_core", 8),
    ("sculk_sensor", 8),
    ("calibrated_sculk_sensor", 8),
    ("sculk_shrieker", 8),
    ("stonecutter", 9),
    ("enchanting_table", 12),
    ("chest", 14),
    ("trapped_chest", 14),
    ("ender_chest", 14),
    ("soul_sand", 14),
    ("mud", 14),
];
const LOW_ENDS: &[(&str, u8)] = &[
    ("_carpet", 1),
    ("_candle", 6),
    ("_candle_cake", 8),
    ("_bed", 9),
    ("_head", 8),
    ("_skull", 8),
];
const WATER_BLOCKS: &[&str] = &[
    "water",
    "bubble_column",
    "kelp",
    "kelp_plant",
    "seagrass",
    "tall_seagrass",
];
const DANGER_BLOCKS: &[&str] = &[
    "fire",
    "soul_fire",
    "cobweb",
    "sweet_berry_bush",
    "powder_snow",
    "wither_rose",
];

fn eighths(h16: u8) -> u8 {
    if h16 == 0 {
        AIR
    } else {
        h16.div_ceil(2).min(FULL)
    }
}

/// Collision class of one block state.
fn classify(n: &str, p: &Map<String, Value>) -> u8 {
    let prop = |k: &str| p.get(k).and_then(Value::as_str).unwrap_or("");
    let ends = |list: &[&str]| list.iter().any(|e| n.ends_with(e));
    if WATER_BLOCKS.contains(&n) {
        return WATER;
    }
    match n {
        "lava" => return LAVA,
        "cactus" => return CACTUS,
        "scaffolding" => return CLIMB,
        _ => {}
    }
    if DANGER_BLOCKS.contains(&n) {
        return DANGER;
    }
    if PASSABLE.contains(&n)
        || ends(PASSABLE_ENDS)
        || (n.contains("torch") && !n.contains("torchflower"))
    {
        return if prop("waterlogged") == "true" {
            WATER
        } else {
            AIR
        };
    }
    if n == "snow" {
        let layers: u8 = prop("layers").parse().unwrap_or(1);
        return eighths(2 * layers.saturating_sub(1));
    }
    if n.ends_with("_slab") {
        return if prop("type") == "bottom" {
            eighths(8)
        } else {
            FULL
        };
    }
    if n.ends_with("_trapdoor") {
        let closed_low = prop("open") == "false" && prop("half") == "bottom";
        return if closed_low { eighths(3) } else { FULL };
    }
    if ends(&["_fence", "_wall", "_fence_gate"]) {
        return if prop("open") == "true" { AIR } else { TALL };
    }
    if let Some((_, h)) = LOW.iter().find(|(k, _)| *k == n) {
        return eighths(*h);
    }
    if n.starts_with("potted_") {
        return eighths(6);
    }
    if !ends(&["_wall_head", "_wall_skull"])
        && let Some((_, h)) = LOW_ENDS.iter().find(|(e, _)| n.ends_with(e))
    {
        return eighths(*h);
    }
    FULL
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(n: &str, kv: &[(&str, &str)]) -> u8 {
        let p = kv
            .iter()
            .map(|(k, v)| (k.to_string(), Value::from(*v)))
            .collect();
        classify(n, &p)
    }

    #[test]
    fn sha1_check() {
        // SHA-1 of "abc" from FIPS 180.
        let want = "a9993e364706816aba3e25717850c26c9cd0d89d";
        assert_eq!(sha1_hex(b"abc"), want);
        assert!(check_sha1(b"abc", &want.to_uppercase(), "x").is_ok());
        assert!(check_sha1(b"abd", want, "x").is_err());
    }

    #[test]
    fn heights_round_up() {
        assert_eq!(c("stone", &[]), FULL);
        assert_eq!(c("short_grass", &[]), AIR);
        assert_eq!(c("wall_torch", &[]), AIR);
        assert_eq!(c("torchflower", &[]), AIR);
        assert_eq!(c("white_carpet", &[]), 1);
        assert_eq!(c("snow", &[("layers", "1")]), AIR);
        assert_eq!(c("snow", &[("layers", "2")]), 1);
        assert_eq!(c("oak_slab", &[("type", "bottom")]), 4);
        assert_eq!(c("oak_slab", &[("type", "top")]), FULL);
        assert_eq!(c("oak_fence", &[]), TALL);
        assert_eq!(c("oak_fence_gate", &[("open", "true")]), AIR);
        assert_eq!(
            c("oak_trapdoor", &[("open", "false"), ("half", "bottom")]),
            2
        );
        assert_eq!(c("chest", &[]), 7);
        assert_eq!(c("red_bed", &[]), 5);
        assert_eq!(c("player_wall_head", &[]), FULL);
        assert_eq!(c("oak_sapling", &[("waterlogged", "true")]), WATER);
        assert_eq!(c("water", &[]), WATER);
        assert_eq!(c("lava", &[]), LAVA);
        assert_eq!(c("cobweb", &[]), DANGER);
    }
}
