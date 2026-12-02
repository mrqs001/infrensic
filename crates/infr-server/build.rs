//! Embeds every published schema file: each version under `schema/dashboard/` and
//! `schema/project/`, so a server checks a document by the version it names, whatever the newest.

use std::path::{Path, PathBuf};

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            files(&path, out);
        } else if path.extension().is_some_and(|e| e == "json") {
            out.push(path);
        }
    }
}

fn main() {
    // Where the crate is now, as cargo says when it runs this, not where this script was compiled:
    // one build directory can serve several checkouts of the repository.
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("cargo gives CARGO_MANIFEST_DIR");
    let schema = Path::new(&manifest).join("../../schema");
    println!("cargo:rerun-if-changed={}", schema.display());
    let mut found = Vec::new();
    for family in ["dashboard", "project"] {
        let before = found.len();
        files(&schema.join(family), &mut found);
        // A server with no schema of a family would refuse every such document: no build at all is better.
        assert!(found.len() > before, "no {family} schema under {}: the server is built with its published schemas", schema.display());
    }
    let mut code = String::from("/// Every published schema file, by its path under `schema/`.\npub static FILES: &[(&str, &str)] = &[\n");
    for path in &found {
        let full = path.canonicalize().expect("a schema file");
        let relative = path.strip_prefix(&schema).expect("under schema/").to_string_lossy().replace('\\', "/");
        code.push_str(&format!("    ({relative:?}, include_str!({:?})),\n", full.display().to_string()));
    }
    code.push_str("];\n");
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("schemas.rs");
    std::fs::write(out, code).expect("the embedded schema list is written");
}
