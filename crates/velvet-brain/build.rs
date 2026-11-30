use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};

fn main() -> std::io::Result<()> {
    println!("cargo:rerun-if-changed=../../web-remote");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web-remote");
    let mut entries = Vec::new();
    collect(&root, &root, &mut entries)?;
    entries.sort_unstable();
    let mut code =
        String::from("pub fn asset(path: &str) -> Option<&'static [u8]> { match path {\n");
    for (name, path) in entries {
        println!("cargo:rerun-if-changed={}", path.display());
        writeln!(code, "{name:?} => Some(include_bytes!({path:?})),").unwrap();
    }
    code.push_str("_ => None,\n} }\n");
    fs::write(
        PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("remote_assets.rs"),
        code,
    )
}

fn collect(root: &Path, dir: &Path, entries: &mut Vec<(String, PathBuf)>) -> std::io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() {
            collect(root, &path, entries)?;
        } else if kind.is_file() {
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
