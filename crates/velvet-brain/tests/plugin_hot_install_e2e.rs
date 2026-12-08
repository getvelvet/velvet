//! What a plugin hot-install costs on a live brain, and what it leaves in the
//! precompiled-artifact cache (issues #110, #120, #121).
//!
//! The Cranelift / engine / artifact counters are process-wide, so this file
//! holds exactly one test: nothing else in the process can move them.

use std::collections::HashMap;
use std::fs;
use std::future::Future;
#[cfg(unix)]
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};
use velvet_brain::BrainState;
use velvet_brain::config::BrainConfig;
use velvet_brain::plugin_install::{
    ArtifactFetcher, PluginInstallError, validation_egress_attempts,
};
#[cfg(unix)]
use velvet_plugins::{LoadCounters, PluginHost};
use velvet_plugins::{SecretConfig, load_counters};

#[path = "../../../testdata/plugin_components.rs"]
mod plugin_components;

const SUFFIX: &str = ".component.wasm";

#[derive(Default)]
struct Releases(Mutex<HashMap<String, Vec<u8>>>);

impl ArtifactFetcher for Releases {
    fn fetch<'a>(
        &'a self,
        url: &'a url::Url,
        _max_bytes: u64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, PluginInstallError>> + Send + 'a>> {
        Box::pin(async move {
            self.0
                .lock()
                .unwrap()
                .get(url.as_str())
                .cloned()
                .ok_or(PluginInstallError::DownloadFailed(Some(404)))
        })
    }
}

/// The same component with one more custom section: a new release of it.
fn upgraded(wasm: &[u8], tag: &str) -> Vec<u8> {
    let name = b"velvet-test";
    let mut out = wasm.to_vec();
    out.push(0);
    out.push((1 + name.len() + tag.len()) as u8);
    out.push(name.len() as u8);
    out.extend_from_slice(name);
    out.extend_from_slice(tag.as_bytes());
    out
}

fn tar_gz(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut builder = tar::Builder::new(encoder);
    for (name, bytes) in entries {
        let mut header = tar::Header::new_ustar();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_cksum();
        builder
            .append_data(&mut header, name, bytes.as_slice())
            .unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap()
}

#[cfg(unix)]
fn artifacts(cache: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(cache)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "cwasm"))
        .collect();
    found.sort();
    found
}

/// A restarted brain's plugin load over the same plugins and cache.
#[cfg(unix)]
async fn restart(plugins_dir: &Path, cache: &Path) -> (usize, LoadCounters) {
    let before = load_counters();
    let host = PluginHost::load_from_dir_cached(plugins_dir, cache, SecretConfig::default())
        .await
        .unwrap();
    (host.loaded_plugins().len(), load_counters().since(&before))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hot_install_compiles_each_new_component_once_on_the_live_engine() {
    let wasm =
        |id: &str| plugin_components::component("pack", id).map(|path| fs::read(path).unwrap());
    let (Some(comet), Some(torrentio), Some(torz)) =
        (wasm("comet"), wasm("torrentio"), wasm("torz"))
    else {
        return;
    };

    let root = tempfile::tempdir().unwrap();
    let plugins_dir = root.path().join("plugins");
    fs::create_dir_all(&plugins_dir).unwrap();
    // E = 1 plugin is already installed when the brain boots.
    fs::write(plugins_dir.join(format!("comet{SUFFIX}")), &comet).unwrap();
    let config = BrainConfig {
        name: "Hot Install".into(),
        bind_addr: "127.0.0.1:0".into(),
        data_dir: root.path().join("data"),
        plugins_dir: plugins_dir.clone(),
        enable_web_remote: false,
        secrets_path: root.path().join("secrets.toml"),
        warm_interval_mins: 0,
        update_check: false,
        segments_online: false,
        ..Default::default()
    };
    #[cfg(unix)]
    let cache = config.data_dir.join("cache").join("plugins");
    let releases = Arc::new(Releases::default());
    let boot = load_counters();
    let state = Arc::new(
        BrainState::new(config, SecretConfig::default())
            .await
            .unwrap()
            .with_plugin_fetcher(releases.clone()),
    );
    let boot = load_counters().since(&boot);
    assert_eq!(
        (boot.engines_built, boot.cranelift_compiles),
        (1, 1),
        "cold boot: {boot:?}"
    );
    #[cfg(unix)]
    assert_eq!(artifacts(&cache).len(), 1);

    // An archive of N = 2 new plugins: N compiles, on the engine that is
    // already serving, and nothing that was installed is loaded again.
    let archive = tar_gz(&[
        (format!("torrentio{SUFFIX}"), torrentio.clone()),
        (format!("torz{SUFFIX}"), torz),
    ]);
    let url = "https://releases.example.com/v1/providers.tar.gz";
    releases
        .0
        .lock()
        .unwrap()
        .insert(url.to_owned(), archive.clone());
    let before = load_counters();
    let outcome = state
        .install_plugin_bench(url, Sha256::digest(&archive).into())
        .await
        .unwrap();
    let cost = load_counters().since(&before);
    assert!(outcome.reloaded);
    assert_eq!(outcome.installed.len(), 2);
    assert_eq!(state.plugins.loaded_plugins().len(), 3);
    assert_eq!(
        cost.cranelift_compiles, 2,
        "one compile per new component: {cost:?}"
    );
    assert_eq!(
        cost.engines_built, 0,
        "validation shares the live engine: {cost:?}"
    );
    assert_eq!(
        cost.cwasm_deserializes, 0,
        "installed plugins are not reloaded: {cost:?}"
    );
    #[cfg(unix)]
    assert_eq!(
        artifacts(&cache).len(),
        3,
        "the install's artifacts are cached"
    );

    // A new release of one installed plugin: one compile.
    let release = upgraded(&torrentio, "v2");
    let url = format!("https://releases.example.com/v2/torrentio{SUFFIX}");
    releases
        .0
        .lock()
        .unwrap()
        .insert(url.clone(), release.clone());
    let before = load_counters();
    let outcome = state
        .install_plugin_bench(&url, Sha256::digest(&release).into())
        .await
        .unwrap();
    let cost = load_counters().since(&before);
    assert!(outcome.reloaded);
    assert_eq!(state.plugins.loaded_plugins().len(), 3);
    assert_eq!(
        (
            cost.cranelift_compiles,
            cost.engines_built,
            cost.cwasm_deserializes
        ),
        (1, 0, 0),
        "same-id upgrade: {cost:?}"
    );
    assert_eq!(
        fs::read(plugins_dir.join(format!("torrentio{SUFFIX}"))).unwrap(),
        release
    );

    // Standalone reload of an unchanged directory: nothing compiled or read.
    let names = ["comet", "torrentio", "torz"]
        .map(|id| format!("{id}{SUFFIX}"))
        .into();
    let before = load_counters();
    state
        .plugins
        .reload_components_checked(&plugins_dir, &names)
        .await
        .unwrap();
    let cost = load_counters().since(&before);
    assert_eq!(
        (cost.cranelift_compiles, cost.cwasm_deserializes),
        (0, 0),
        "reload: {cost:?}"
    );

    // Validation never reached the network.
    assert_eq!(validation_egress_attempts(), 0);

    // On-disk .cwasm caching fails closed on non-Unix platforms lacking verified
    // owner-only ACL enforcement; gate the on-disk cache assertions to Unix.
    #[cfg(unix)]
    {
        // The superseded release stays cached for a rollback; everything is
        // owner-only.
        let cached = artifacts(&cache);
        assert_eq!(
            cached.len(),
            4,
            "three live artifacts and the superseded one: {cached:?}"
        );
        for path in fs::read_dir(&cache)
            .unwrap()
            .map(|entry| entry.unwrap().path())
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o7777;
            assert_eq!(mode, 0o600, "{}", path.display());
        }

        // A restart compiles nothing: the hot-installed artifacts authenticate.
        let (loaded, cost) = restart(&plugins_dir, &cache).await;
        assert_eq!(loaded, 3);
        assert_eq!(
            (cost.cranelift_compiles, cost.cwasm_deserializes),
            (0, 3),
            "warm restart: {cost:?}"
        );

        // Altered artifacts (one flipped bit each, permissions intact) are
        // refused and rebuilt, and the rebuilt ones load on the next restart.
        for path in &cached {
            let mut bytes = fs::read(path).unwrap();
            let middle = bytes.len() / 2;
            bytes[middle] ^= 0x01;
            fs::write(path, bytes).unwrap();
        }
        let (loaded, cost) = restart(&plugins_dir, &cache).await;
        assert_eq!(loaded, 3);
        assert_eq!(
            (cost.cranelift_compiles, cost.cwasm_deserializes),
            (3, 0),
            "tampered cache: {cost:?}"
        );
        let (loaded, cost) = restart(&plugins_dir, &cache).await;
        assert_eq!(loaded, 3);
        assert_eq!(
            (cost.cranelift_compiles, cost.cwasm_deserializes),
            (0, 3),
            "repaired cache: {cost:?}"
        );
    }
}
