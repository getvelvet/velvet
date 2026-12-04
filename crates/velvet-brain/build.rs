use std::fmt::Write;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use flate2::{Compression, write::GzEncoder};

fn main() -> std::io::Result<()> {
    println!("cargo:rerun-if-env-changed=VELVET_BUILD_VERSION");
    let version = std::env::var("VELVET_BUILD_VERSION")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
    println!("cargo:rustc-env=VELVET_VERSION={version}");

    println!("cargo:rerun-if-changed=../../web-remote");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web-remote");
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
