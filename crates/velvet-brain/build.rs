use std::fmt::Write;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use flate2::{Compression, write::GzEncoder};

fn main() -> std::io::Result<()> {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    println!("cargo:rerun-if-env-changed=VELVET_BUILD_VERSION");
    watch_git_metadata(&repo_root);
    let version = std::env::var("VELVET_BUILD_VERSION")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| git_derived_version(&repo_root))
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
    println!("cargo:rustc-env=VELVET_VERSION={version}");

    println!("cargo:rerun-if-changed=../../web-remote");
    let root = repo_root.join("web-remote");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let mut entries = Vec::new();
    collect(&root, &root, &mut entries)?;
    entries.sort_unstable();
    let mut code =
        String::from("pub fn asset(path: &str) -> Option<EmbeddedAsset> { match path {\n");
    for (index, (name, path)) in entries.into_iter().enumerate() {
        println!("cargo:rerun-if-changed={}", path.display());
        write!(
            code,
            "{name:?} => Some(EmbeddedAsset {{ raw: include_bytes!({path:?}), gzip: "
        )
        .unwrap();
        if matches!(
            path.extension().and_then(|s| s.to_str()),
            Some("html" | "js" | "css" | "svg" | "webmanifest" | "json" | "txt")
        ) {
            let raw = fs::read(&path)?;
            if raw.len() >= 32 {
                let file = out.join(format!("remote-{index}.gz"));
                let mut encoder = GzEncoder::new(fs::File::create(&file)?, Compression::best());
                encoder.write_all(&raw)?;
                encoder.finish()?;
                writeln!(code, "Some(include_bytes!({file:?})) }}),").unwrap();
                continue;
            }
        }
        code.push_str("None }),\n");
    }
    code.push_str("_ => None,\n} }\n");
    fs::write(out.join("remote_assets.rs"), code)
}

fn collect(root: &Path, dir: &Path, entries: &mut Vec<(String, PathBuf)>) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            collect(root, &path, entries)?;
        } else if kind.is_file() && !entry.file_name().to_string_lossy().contains(".test.") {
            let name = path
                .strip_prefix(root)
                .unwrap()
                .iter()
                .map(|part| part.to_str().expect("UTF-8 remote asset name"))
                .collect::<Vec<_>>()
                .join("/");
            entries.push((name, path));
        }
    }
    Ok(())
}

/// Tell Cargo to re-run `build.rs` when HEAD, its branch ref, or tags change.
/// Handles both standard `.git/` directories and linked worktrees where `.git` is a file.
fn watch_git_metadata(repo_root: &Path) {
    let dot_git = repo_root.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else if dot_git.is_file() {
        let Ok(raw) = fs::read_to_string(&dot_git) else {
            return;
        };
        let Some(rel) = raw
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("gitdir:"))
            .map(str::trim)
        else {
            return;
        };
        let path = PathBuf::from(rel);
        if path.is_absolute() {
            path
        } else {
            repo_root.join(path)
        }
    } else {
        return;
    };

    let head = git_dir.join("HEAD");
    if head.is_file() {
        println!("cargo:rerun-if-changed={}", head.display());
        if let Ok(contents) = fs::read_to_string(&head)
            && let Some(ref_rel) = contents.trim().strip_prefix("ref:").map(str::trim)
        {
            let common_dir = git_dir
                .join("commondir")
                .is_file()
                .then(|| fs::read_to_string(git_dir.join("commondir")).ok())
                .flatten()
                .map(|rel| git_dir.join(rel.trim()))
                .unwrap_or_else(|| git_dir.clone());
            let ref_path = common_dir.join(ref_rel);
            if ref_path.is_file() {
                println!("cargo:rerun-if-changed={}", ref_path.display());
            }
            let packed = common_dir.join("packed-refs");
            if packed.is_file() {
                println!("cargo:rerun-if-changed={}", packed.display());
            }
        }
    }
}

/// Derive a SemVer string from the nearest `v*` tag when `VELVET_BUILD_VERSION` is unset.
///
/// - Exact tag `v0.4.0` -> `"0.4.0"`
/// - Commits ahead of tag `v0.4.0-2-gb949ce0` -> `"0.4.0+dev.2.gb949ce0"`
///   (uses SemVer build metadata so precedence equals `0.4.0`: does not nag to downgrade
///   to `v0.4.0`, still surfaces a future `v0.5.0`, and stays within the TV's 32-char cap).
fn git_derived_version(repo_root: &Path) -> Option<String> {
    let output = Command::new("git")
        .args([
            "describe",
            "--tags",
            "--match",
            "v[0-9]*",
            "--long",
            "--abbrev=7",
        ])
        .current_dir(repo_root)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let desc = String::from_utf8(output.stdout).ok()?;
    let desc = desc.trim();
    let (rest, sha) = desc.rsplit_once('-')?;
    let (tag, distance) = rest.rsplit_once('-')?;
    let base = tag.strip_prefix('v')?;
    if base.is_empty()
        || !distance.bytes().all(|b| b.is_ascii_digit())
        || !sha.starts_with('g')
        || sha.len() < 2
    {
        return None;
    }
    if distance == "0" {
        Some(base.to_string())
    } else {
        Some(format!("{base}+dev.{distance}.{sha}"))
    }
}
