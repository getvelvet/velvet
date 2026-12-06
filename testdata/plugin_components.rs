// Shared by the Brain and plugin-host integration suites.

use std::path::{Path, PathBuf};

pub fn component(group: &str, name: &str) -> Option<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let filename = format!("{name}.component.wasm");
    if matches!(group, "pack" | "pack-v1") {
        let Some(dist) = std::env::var_os("VELVET_PROVIDER_PACK_DIR").map(|path| root.join(path))
        else {
            if std::env::var_os("VELVET_REQUIRE_PROVIDER_PACK").is_none() {
                eprintln!("SKIP (companion pack absent; set VELVET_PROVIDER_PACK_DIR): {filename}");
                return None;
            }
            panic!(
                "{filename} missing — build https://github.com/getvelvet/provider-pack and set VELVET_PROVIDER_PACK_DIR=/path/to/provider-pack/dist"
            );
        };
        let path = if group == "pack-v1" {
            dist.join("v1").join(filename)
        } else {
            dist.join(filename)
        };
        if path.is_file() {
            return Some(path);
        }
        panic!(
            "{} missing — run ./build.sh in getvelvet/provider-pack and point VELVET_PROVIDER_PACK_DIR at its dist/ directory",
            path.display()
        );
    }

    assert!(matches!(group, "dist" | "dist-test"));
    let path = root.join("plugins").join(group).join(filename);
    if path.is_file() {
        return Some(path);
    }
    let skip = std::env::var("VELVET_SKIP_PLUGINS")
        .is_ok_and(|value| value == "1" || value.eq_ignore_ascii_case("true"));
    if skip && std::env::var_os("VELVET_REQUIRE_PLUGINS").is_none() {
        eprintln!("SKIP (VELVET_SKIP_PLUGINS=1): {} missing", path.display());
        return None;
    }
    panic!(
        "{} missing — run ./plugins/build.sh (or set VELVET_SKIP_PLUGINS=1)",
        path.display()
    );
}
