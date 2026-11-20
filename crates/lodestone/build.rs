// Embeds every versions json file so new versions need no code change.
use std::path::{Path, PathBuf};
use std::{env, fs};

fn main() {
    let dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("versions");
    println!("cargo:rerun-if-changed=versions");
    let mut files: Vec<_> = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    if files.is_empty() {
        panic!(
            "

no version data in {}
Run `cargo xtask versions` first.

",
            dir.display()
        );
    }
    files.sort();
    let mut out = String::from(
        "pub static EMBEDDED: &[&str] = &[
",
    );
    for f in files {
        out += &format!(
            "    include_str!({:?}),
",
            f.display().to_string()
        );
    }
    out += "];
";
    fs::write(
        Path::new(&env::var("OUT_DIR").unwrap()).join("versions.rs"),
        out,
    )
    .unwrap();
}
