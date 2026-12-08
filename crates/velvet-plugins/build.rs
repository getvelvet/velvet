//! Hands the artifact cache the two facts about this build that decide what a
//! plugin compiles to and that the code cannot ask for at run time: the
//! locked Wasmtime version and the target triple (see `src/artifact_cache.rs`).

use std::path::Path;

fn main() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let lock = manifest_dir
        .ancestors()
        .map(|dir| dir.join("Cargo.lock"))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| manifest_dir.join("../../Cargo.lock"));
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={}", lock.display());

    let target = std::env::var("TARGET").expect("cargo sets TARGET for build scripts");
    println!("cargo:rustc-env=VELVET_TARGET_TRIPLE={target}");

    let lock_text = std::fs::read_to_string(&lock)
        .unwrap_or_else(|e| panic!("velvet-plugins keys its artifact cache on the locked Wasmtime version, but {} is unreadable: {e}", lock.display()));
    let versions = locked_versions(&lock_text, "wasmtime");
    assert!(
        !versions.is_empty(),
        "no `wasmtime` package in {}",
        lock.display()
    );
    println!(
        "cargo:rustc-env=VELVET_WASMTIME_VERSION={}",
        versions.join("+")
    );
}

/// Every locked version of the package called exactly `name`, independent of
/// field order inside each `[[package]]` table.
fn locked_versions(lock: &str, name: &str) -> Vec<String> {
    let mut versions = Vec::new();
    let mut current_name: Option<&str> = None;
    let mut current_version: Option<&str> = None;
    let flush = |n: &mut Option<&str>, v: &mut Option<&str>, out: &mut Vec<String>| {
        if *n == Some(name)
            && let Some(ver) = *v
        {
            out.push(ver.to_owned());
        }
        *n = None;
        *v = None;
    };
    for raw in lock.lines() {
        let line = raw.trim();
        if line == "[[package]]" {
            flush(&mut current_name, &mut current_version, &mut versions);
            continue;
        }
        if let Some(val) = line
            .strip_prefix("name = \"")
            .and_then(|s| s.strip_suffix('"'))
        {
            current_name = Some(val);
        } else if let Some(val) = line
            .strip_prefix("version = \"")
            .and_then(|s| s.strip_suffix('"'))
        {
            current_version = Some(val);
        }
    }
    flush(&mut current_name, &mut current_version, &mut versions);
    versions
}
