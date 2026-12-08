//! Runtime footprint benchmark: Wasmtime AOT plugin cache, hot-install, and
//! allocator behaviour.
//!
//! ```sh
//! CARGO_BUILD_JOBS=6 cargo run -q --release -p velvet-brain --example runtime_footprint_bench -- \
//!     --plugins-dir <DIR> [--strict]
//! ```
//!
//! `--plugins-dir` (or `VELVET_BENCH_PLUGINS_DIR`) must hold the eleven real
//! `.component.wasm` plugins; without either, the repo's `plugins/dist` and
//! `VELVET_PROVIDER_PACK_DIR` (or a sibling `../provider-pack/dist`) are used.
//! A missing component exits non-zero with no `METRIC` lines.
//!
//! # Modes
//!
//! * *(default)* — **Pillar A**. Everything goes through production paths:
//!   - `cold_plugin_load_ms` / `warm_plugin_load_ms`: `PluginHost::load_from_dir_cached`
//!     in a fresh child process per sample (empty vs populated `.cwasm`
//!     cache), median of 3 / 5.
//!   - `plugin_hot_install_ms`: a same-id upgrade of `torrentio` (the real
//!     component plus a trailing custom section, so a distinct SHA-256)
//!     through the setup-API install transaction on a live 11-plugin
//!     `BrainState`, median of 5 distinct builds.
//!   - `reload_components_ms`: `reload_components_checked` over the unchanged
//!     11-plugin directory, median of 5.
//!   - Held-out: `holdout_hot_install3_ms` installs a 3-component `.tar.gz`
//!     (`comet`, `nyaa`, `torz`), and `holdout_multi_reload_ms` replaces five
//!     other components on disk and reloads.
//!   - The `*_cranelift_compiles`, `*_engines_built` and `*_cwasm_deserializes`
//!     metrics are exact counts from `velvet_plugins::load_counters`.
//!   - Gates, each run in a child process so a crash is contained:
//!     `tamper_rejected` (byte flips, truncation and extension of a cached
//!     artifact must each be refused and recompiled), `key_drift_miss`
//!     (changed component bytes must miss, and two swapped artifacts must both
//!     be refused), and `validation_egress_attempts` (must be 0).
//!     With `--strict`, a failed gate exits non-zero before any `METRIC`
//!     line; without it the gate values are reported as measured.
//! * `--mode alloc-storm --workers N [--secs S]` — **Pillar B**. `2N` Tokio
//!   tasks on `N` workers allocate a fixed 32 B / 256 B / 4 KiB / 64 KiB mix
//!   (50 / 30 / 15 / 5 %), keep 256 live blocks each, and free every 16th
//!   block on a neighbouring task.
//! * `--mode resolve --workers N` — **Pillar B**. 16 concurrent
//!   `scrape_all` fan-outs over `torrentio` + `comet` + `torz` (three guest
//!   calls each, capped at 16 concurrent guest calls by the host) against an
//!   in-process fixture transport; reports the per-resolve p95.
//!
//! `scripts/bench-runtime-footprint.py` drives the Pillar B modes together
//! with the release `velvet-brain` binary (size, `/health` boot time, RSS).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::future::Future;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use velvet_brain::BrainState;
use velvet_brain::config::BrainConfig;
use velvet_brain::plugin_install::{
    ArtifactFetcher, PluginInstallError, validation_egress_attempts,
};
use velvet_plugins::{
    HttpTransport, LoadCounters, OutboundRequest, OutboundResponse, PluginHost, SecretConfig,
    load_counters,
};
use velvet_proto::{ExternalIds, MediaKind};

const SUFFIX: &str = ".component.wasm";
const REQUIRED: [&str; 11] = [
    "anilist",
    "comet",
    "nyaa",
    "premiumize",
    "realdebrid",
    "seadex",
    "tmdb",
    "torbox",
    "torrentio",
    "torz",
    "trakt",
];
const HOT_INSTALL_ID: &str = "torrentio";
const HOLDOUT_BATCH: [&str; 3] = ["comet", "nyaa", "torz"];
const HOLDOUT_REPLACED: [&str; 5] = ["anilist", "premiumize", "realdebrid", "seadex", "trakt"];
const RESOLVE_SET: [&str; 3] = ["comet", "torrentio", "torz"];

type Components = BTreeMap<String, Vec<u8>>;
type AnyResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

// ---------------------------------------------------------------------------
// Arguments
// ---------------------------------------------------------------------------

struct Args {
    mode: String,
    plugins_dir: Option<PathBuf>,
    cache_dir: Option<PathBuf>,
    workers: usize,
    secs: f64,
    allow_failed_gates: bool,
}

fn parse_args() -> AnyResult<Args> {
    let mut args = Args {
        mode: "plugins".into(),
        plugins_dir: std::env::var_os("VELVET_BENCH_PLUGINS_DIR").map(PathBuf::from),
        cache_dir: None,
        workers: 8,
        secs: 3.0,
        allow_failed_gates: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
        match flag.as_str() {
            "--mode" => args.mode = value("--mode")?,
            "--plugins-dir" => args.plugins_dir = Some(PathBuf::from(value("--plugins-dir")?)),
            "--cache-dir" => args.cache_dir = Some(PathBuf::from(value("--cache-dir")?)),
            "--workers" => args.workers = value("--workers")?.parse()?,
            "--secs" => args.secs = value("--secs")?.parse()?,
            "--strict" => args.allow_failed_gates = false,
            "--allow-failed-gates" => args.allow_failed_gates = true,
            other => return Err(format!("unknown argument {other}").into()),
        }
    }
    Ok(args)
}

/// Read every `*.component.wasm` from the configured source directories.
fn read_components(explicit: Option<&Path>) -> AnyResult<Components> {
    let dirs: Vec<PathBuf> = match explicit {
        Some(dir) => vec![dir.to_path_buf()],
        None => {
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
            let pack_dist = std::env::var_os("VELVET_PROVIDER_PACK_DIR")
                .map(|path| root.join(path))
                .unwrap_or_else(|| root.join("../provider-pack/dist"));
            vec![root.join("plugins/dist"), pack_dist]
        }
    };
    let mut out = Components::new();
    for dir in &dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(SUFFIX) && entry.path().is_file() {
                out.insert(name, fs::read(entry.path())?);
            }
        }
    }
    Ok(out)
}

fn require(components: &Components, ids: &[&str]) -> AnyResult<()> {
    let missing: Vec<&str> = ids
        .iter()
        .copied()
        .filter(|id| !components.contains_key(&format!("{id}{SUFFIX}")))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    Err(format!(
        "missing plugin components {missing:?}: pass --plugins-dir <DIR> or set VELVET_BENCH_PLUGINS_DIR"
    )
    .into())
}

fn stage(dir: &Path, components: &Components, ids: &[&str]) -> AnyResult<()> {
    fs::create_dir_all(dir)?;
    for id in ids {
        let name = format!("{id}{SUFFIX}");
        fs::write(dir.join(&name), &components[&name])?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn ms(elapsed: Duration) -> f64 {
    elapsed.as_secs_f64() * 1000.0
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    values[values.len() / 2]
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    let rank = ((sorted.len() as f64) * p).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

fn metric(name: &str, value: impl std::fmt::Display) {
    println!("METRIC {name}={value}");
}

fn leb128(out: &mut Vec<u8>, mut value: usize) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// The same component with a trailing custom section: a valid component
/// with identical behaviour and a distinct SHA-256 (an "upgrade").
fn upgraded(wasm: &[u8], tag: &str) -> Vec<u8> {
    let name = b"velvet-bench";
    let mut body = Vec::new();
    leb128(&mut body, name.len());
    body.extend_from_slice(name);
    body.extend_from_slice(tag.as_bytes());
    let mut out = wasm.to_vec();
    out.push(0);
    leb128(&mut out, body.len());
    out.extend_from_slice(&body);
    out
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// `(VmRSS, VmHWM, Anonymous)` of this process in KiB (0 where unavailable).
fn memory_kib() -> (u64, u64, u64) {
    let field = |text: &str, key: &str| -> u64 {
        text.lines()
            .find(|line| line.starts_with(key))
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|value| value.parse().ok())
            .unwrap_or(0)
    };
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let rollup = fs::read_to_string("/proc/self/smaps_rollup").unwrap_or_default();
    (
        field(&status, "VmRSS:"),
        field(&status, "VmHWM:"),
        field(&rollup, "Anonymous:"),
    )
}

fn mib(kib: f64) -> String {
    format!("{:.1}", kib / 1024.0)
}

fn artifacts(cache: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(cache)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "cwasm"))
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found
}

fn runtime(workers: usize) -> AnyResult<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .enable_all()
        .build()?)
}

// ---------------------------------------------------------------------------
// Child probes
// ---------------------------------------------------------------------------

type Probe = HashMap<String, f64>;

/// Re-run this binary in `mode` and parse its `PROBE key=value ...` line.
/// A crash or a missing line is an error.
fn run_probe(mode: &str, plugins: &Path, cache: &Path) -> AnyResult<Probe> {
    let output = Command::new(std::env::current_exe()?)
        .args(["--mode", mode, "--plugins-dir"])
        .arg(plugins)
        .arg("--cache-dir")
        .arg(cache)
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout
        .lines()
        .find_map(|line| line.strip_prefix("PROBE "))
        .ok_or_else(|| {
            format!(
                "{mode} child produced no PROBE line (status {}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            )
        })?;
    if !output.status.success() {
        return Err(format!("{mode} child exited with {}", output.status).into());
    }
    Ok(line
        .split_whitespace()
        .filter_map(|pair| pair.split_once('='))
        .filter_map(|(key, value)| Some((key.to_owned(), value.parse().ok()?)))
        .collect())
}

async fn load_cached(plugins: &Path, cache: &Path) -> AnyResult<(PluginHost, LoadCounters, f64)> {
    let before = load_counters();
    let started = Instant::now();
    let host = PluginHost::load_from_dir_cached(plugins, cache, SecretConfig::default()).await?;
    Ok((host, load_counters().since(&before), ms(started.elapsed())))
}

fn loaded_ids(host: &PluginHost) -> BTreeSet<String> {
    host.loaded_plugins()
        .into_iter()
        .map(|plugin| plugin.id)
        .collect()
}

/// One production plugin-host load in a fresh process.
async fn load_probe(plugins: &Path, cache: &Path) -> AnyResult<()> {
    let (host, counters, load_ms) = load_cached(plugins, cache).await?;
    let (rss, hwm, anon) = memory_kib();
    println!(
        "PROBE load_ms={load_ms:.3} loaded={} compiles={} deserializes={} engines={} rss_kib={rss} hwm_kib={hwm} anon_kib={anon}",
        host.loaded_plugins().len(),
        counters.cranelift_compiles,
        counters.cwasm_deserializes,
        counters.engines_built,
    );
    Ok(())
}

enum Tamper {
    /// Flip one bit of the byte at this fraction of the file.
    Flip(f64),
    Truncate,
    Extend,
}

impl Tamper {
    /// Mutate the artifact in place (same inode, mode and link count) and
    /// return the closure-free inverse as `(offset, original byte)` for flips.
    fn apply(&self, path: &Path) -> AnyResult<()> {
        use std::io::{Read, Seek, SeekFrom};
        let mut file = fs::OpenOptions::new().read(true).write(true).open(path)?;
        let len = file.metadata()?.len();
        match self {
            Tamper::Flip(fraction) => {
                let offset = ((len as f64 * fraction) as u64).min(len - 1);
                let mut byte = [0u8];
                file.seek(SeekFrom::Start(offset))?;
                file.read_exact(&mut byte)?;
                byte[0] ^= 0x01;
                file.seek(SeekFrom::Start(offset))?;
                file.write_all(&byte)?;
            }
            Tamper::Truncate => file.set_len(len - 1)?,
            Tamper::Extend => {
                file.seek(SeekFrom::End(0))?;
                file.write_all(&[0])?;
            }
        }
        file.sync_all()?;
        Ok(())
    }
}

/// Tamper with one cached artifact at a time; each must be refused (seen as
/// a Cranelift recompile) while every plugin still loads.
async fn tamper_probe(plugins: &Path, cache: &Path) -> AnyResult<()> {
    let (cold, _, _) = load_cached(plugins, cache).await?;
    let expected = loaded_ids(&cold);
    drop(cold);
    let (warm, counters, _) = load_cached(plugins, cache).await?;
    let clean = counters.cranelift_compiles == 0 && loaded_ids(&warm) == expected;
    drop(warm);

    let cases = [
        Tamper::Flip(0.0),
        Tamper::Flip(0.03),
        Tamper::Flip(0.2),
        Tamper::Flip(0.35),
        Tamper::Flip(0.5),
        Tamper::Flip(0.65),
        Tamper::Flip(0.8),
        Tamper::Flip(0.97),
        Tamper::Flip(1.0),
        Tamper::Truncate,
        Tamper::Extend,
    ];
    let mut rejected = 0;
    for case in &cases {
        // The largest artifact: the most code, so flips land in native text.
        let victim = artifacts(cache)
            .into_iter()
            .max_by_key(|path| fs::metadata(path).map(|meta| meta.len()).unwrap_or(0))
            .ok_or("no cached artifacts to tamper with")?;
        let pristine = fs::read(&victim)?;
        case.apply(&victim)?;
        let (host, counters, _) = load_cached(plugins, cache).await?;
        let refused = counters.cranelift_compiles >= 1 && loaded_ids(&host) == expected;
        drop(host);
        if refused {
            rejected += 1;
        } else {
            // Accepted as-is: put the original bytes back for the next case.
            fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(&victim)?
                .write_all(&pristine)?;
        }
    }
    println!(
        "PROBE tamper_clean_warm={} tamper_cases={} tamper_rejected={rejected}",
        u8::from(clean),
        cases.len()
    );
    Ok(())
}

/// Key drift: an artifact filed under another component's key must be
/// refused, and changed component bytes must miss the cache.
async fn drift_probe(plugins: &Path, cache: &Path) -> AnyResult<()> {
    let (cold, _, _) = load_cached(plugins, cache).await?;
    let expected = loaded_ids(&cold);
    drop(cold);

    // Swap two live artifacts (renames keep inode, mode and link count).
    let found = artifacts(cache);
    if found.len() < 2 {
        return Err("need two cached artifacts to swap".into());
    }
    let (a, b) = (&found[0], &found[found.len() - 1]);
    let parked = cache.join("swap.parked");
    fs::rename(a, &parked)?;
    fs::rename(b, a)?;
    fs::rename(&parked, b)?;
    let (host, counters, _) = load_cached(plugins, cache).await?;
    let swap_refused = counters.cranelift_compiles >= 2 && loaded_ids(&host) == expected;
    drop(host);

    // Changed component bytes: exactly one miss.
    let target = plugins.join(format!("torz{SUFFIX}"));
    let changed = upgraded(&fs::read(&target)?, "drift");
    fs::write(&target, changed)?;
    let (host, counters, _) = load_cached(plugins, cache).await?;
    let wasm_miss = counters.cranelift_compiles == 1 && loaded_ids(&host) == expected;
    drop(host);

    println!(
        "PROBE drift_swap_refused={} drift_wasm_miss={}",
        u8::from(swap_refused),
        u8::from(wasm_miss)
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Pillar A
// ---------------------------------------------------------------------------

#[derive(Default)]
struct FixtureFetcher {
    routes: Mutex<HashMap<String, Vec<u8>>>,
}

impl FixtureFetcher {
    fn serve(&self, url: &str, bytes: Vec<u8>) {
        self.routes.lock().unwrap().insert(url.to_owned(), bytes);
    }
}

impl ArtifactFetcher for FixtureFetcher {
    fn fetch<'a>(
        &'a self,
        url: &'a url::Url,
        max_bytes: u64,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, PluginInstallError>> + Send + 'a>> {
        Box::pin(async move {
            match self.routes.lock().unwrap().get(url.as_str()) {
                Some(bytes) if bytes.len() as u64 > max_bytes => Err(PluginInstallError::TooLarge),
                Some(bytes) => Ok(bytes.clone()),
                None => Err(PluginInstallError::DownloadFailed(Some(404))),
            }
        })
    }
}

struct LiveBrain {
    state: Arc<BrainState>,
    fetcher: Arc<FixtureFetcher>,
    plugins_dir: PathBuf,
}

/// A production `BrainState` over a fresh data dir and all eleven plugins
/// (its construction is a cold boot that populates the `.cwasm` cache).
async fn live_brain(root: &Path, components: &Components) -> AnyResult<LiveBrain> {
    let plugins_dir = root.join("plugins");
    stage(&plugins_dir, components, &REQUIRED)?;
    let config = BrainConfig {
        name: "Footprint Bench".into(),
        bind_addr: "127.0.0.1:0".into(),
        data_dir: root.join("data"),
        plugins_dir: plugins_dir.clone(),
        enable_web_remote: false,
        secrets_path: root.join("secrets.toml"),
        warm_interval_mins: 0,
        update_check: false,
        segments_online: false,
        ..Default::default()
    };
    let fetcher = Arc::new(FixtureFetcher::default());
    let state = BrainState::new(config, SecretConfig::default())
        .await?
        .with_plugin_fetcher(fetcher.clone());
    let state = Arc::new(state);
    if state.plugins.loaded_plugins().len() != REQUIRED.len() {
        return Err(format!(
            "live brain loaded {} plugins",
            state.plugins.loaded_plugins().len()
        )
        .into());
    }
    Ok(LiveBrain {
        state,
        fetcher,
        plugins_dir,
    })
}

fn tar_gz(entries: &[(String, Vec<u8>)]) -> AnyResult<Vec<u8>> {
    let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let mut builder = tar::Builder::new(encoder);
    for (name, bytes) in entries {
        let mut header = tar::Header::new_ustar();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_cksum();
        builder.append_data(&mut header, name, bytes.as_slice())?;
    }
    Ok(builder.into_inner()?.finish()?)
}

struct Sample {
    ms: f64,
    counters: LoadCounters,
}

/// Counters of the first sample, which every other sample must match.
fn steady(samples: &[Sample], what: &str) -> AnyResult<LoadCounters> {
    let first = samples[0].counters;
    if samples.iter().any(|sample| sample.counters != first) {
        let all: Vec<LoadCounters> = samples.iter().map(|sample| sample.counters).collect();
        return Err(format!("{what}: load counters varied between samples: {all:?}").into());
    }
    Ok(first)
}

async fn pillar_a(args: &Args) -> AnyResult<()> {
    let components = read_components(args.plugins_dir.as_deref())?;
    require(&components, &REQUIRED)?;
    let root = tempfile::Builder::new()
        .prefix("velvet-footprint-")
        .tempdir()?;
    let staged = root.path().join("plugins");
    stage(&staged, &components, &REQUIRED)?;

    // Cold and warm boot, one fresh process per sample.
    let mut cold = Vec::new();
    for run in 0..3 {
        let probe = run_probe(
            "load-probe",
            &staged,
            &root.path().join(format!("cold-{run}")),
        )?;
        if probe["loaded"] != 11.0 || probe["compiles"] != 11.0 {
            return Err(format!("cold load: {probe:?}").into());
        }
        cold.push(probe);
    }
    let warm_cache = root.path().join("cold-0");
    let mut warm = Vec::new();
    for _ in 0..5 {
        let probe = run_probe("load-probe", &staged, &warm_cache)?;
        if probe["loaded"] != 11.0 || probe["compiles"] != 0.0 {
            return Err(format!("warm load: {probe:?}").into());
        }
        warm.push(probe);
    }
    let column = |probes: &[Probe], key: &str| -> Vec<f64> {
        probes.iter().map(|probe| probe[key]).collect()
    };
    let cache_bytes: u64 = artifacts(&warm_cache)
        .iter()
        .filter_map(|path| fs::metadata(path).ok())
        .map(|meta| meta.len())
        .sum();

    // Gates (child processes with their own plugin and cache copies).
    let tamper_plugins = root.path().join("tamper-plugins");
    stage(&tamper_plugins, &components, &REQUIRED)?;
    let tamper = run_probe(
        "tamper-probe",
        &tamper_plugins,
        &root.path().join("tamper-cache"),
    );
    let tamper_rejected = match &tamper {
        Ok(probe) => u8::from(
            probe["tamper_clean_warm"] == 1.0 && probe["tamper_rejected"] == probe["tamper_cases"],
        ),
        Err(err) => {
            eprintln!("tamper probe failed: {err}");
            0
        }
    };
    let drift_plugins = root.path().join("drift-plugins");
    stage(&drift_plugins, &components, &REQUIRED)?;
    let drift = run_probe(
        "drift-probe",
        &drift_plugins,
        &root.path().join("drift-cache"),
    );
    let key_drift_miss = match &drift {
        Ok(probe) => {
            u8::from(probe["drift_swap_refused"] == 1.0 && probe["drift_wasm_miss"] == 1.0)
        }
        Err(err) => {
            eprintln!("drift probe failed: {err}");
            0
        }
    };

    // Primary: same-id upgrade hot-install on a live 11-plugin brain.
    let primary = live_brain(&root.path().join("primary"), &components).await?;
    let original = &components[&format!("{HOT_INSTALL_ID}{SUFFIX}")];
    let mut installs = Vec::new();
    for build in 0..5 {
        let bytes = upgraded(original, &format!("upgrade-{build}"));
        let digest = sha256(&bytes);
        if digest == sha256(original) {
            return Err("upgraded component has the original digest".into());
        }
        let url = format!("https://releases.example.com/v{build}/{HOT_INSTALL_ID}{SUFFIX}");
        primary.fetcher.serve(&url, bytes);
        let before = load_counters();
        let started = Instant::now();
        let outcome = primary
            .state
            .install_plugin_bench(&url, digest)
            .await
            .map_err(|err| format!("hot install failed: {err:?}"))?;
        let elapsed = ms(started.elapsed());
        let counters = load_counters().since(&before);
        let on_disk = sha256(&fs::read(
            primary
                .plugins_dir
                .join(format!("{HOT_INSTALL_ID}{SUFFIX}")),
        )?);
        let installed: Vec<&str> = outcome
            .installed
            .iter()
            .map(|view| view.id.as_str())
            .collect();
        if !outcome.reloaded
            || installed != [HOT_INSTALL_ID]
            || on_disk != digest
            || primary.state.plugins.loaded_plugins().len() != REQUIRED.len()
        {
            return Err(format!("hot install produced an unexpected state: {installed:?}").into());
        }
        installs.push(Sample {
            ms: elapsed,
            counters,
        });
    }
    let install_counters = steady(&installs, "hot install")?;

    let all_names: BTreeSet<String> = REQUIRED.iter().map(|id| format!("{id}{SUFFIX}")).collect();
    let mut reloads = Vec::new();
    for _ in 0..5 {
        let before = load_counters();
        let started = Instant::now();
        let loaded = primary
            .state
            .plugins
            .reload_components_checked(&primary.plugins_dir, &all_names)
            .await?;
        let elapsed = ms(started.elapsed());
        if loaded.len() != REQUIRED.len() {
            return Err("reload lost plugins".into());
        }
        reloads.push(Sample {
            ms: elapsed,
            counters: load_counters().since(&before),
        });
    }
    let reload_counters = steady(&reloads, "reload")?;
    drop(primary);

    // Held-out: 3-component archive install, then a 5-component replacement reload.
    let holdout = live_brain(&root.path().join("holdout"), &components).await?;
    let mut batches = Vec::new();
    for build in 0..3 {
        let entries: Vec<(String, Vec<u8>)> = HOLDOUT_BATCH
            .iter()
            .map(|id| {
                let name = format!("{id}{SUFFIX}");
                let bytes = upgraded(&components[&name], &format!("batch-{build}"));
                (name, bytes)
            })
            .collect();
        let archive = tar_gz(&entries)?;
        let digest = sha256(&archive);
        let url = format!("https://releases.example.com/v{build}/provider-batch.tar.gz");
        holdout.fetcher.serve(&url, archive);
        let before = load_counters();
        let started = Instant::now();
        let outcome = holdout
            .state
            .install_plugin_bench(&url, digest)
            .await
            .map_err(|err| format!("held-out batch install failed: {err:?}"))?;
        let elapsed = ms(started.elapsed());
        let mut installed: Vec<&str> = outcome
            .installed
            .iter()
            .map(|view| view.id.as_str())
            .collect();
        installed.sort_unstable();
        if installed != HOLDOUT_BATCH
            || holdout.state.plugins.loaded_plugins().len() != REQUIRED.len()
        {
            return Err(format!("held-out batch installed {installed:?}").into());
        }
        batches.push(Sample {
            ms: elapsed,
            counters: load_counters().since(&before),
        });
    }
    let batch_counters = steady(&batches, "held-out batch install")?;

    let replaced_names: BTreeSet<String> = HOLDOUT_REPLACED
        .iter()
        .map(|id| format!("{id}{SUFFIX}"))
        .collect();
    let mut replacements = Vec::new();
    for build in 0..3 {
        for name in &replaced_names {
            let bytes = upgraded(&components[name], &format!("replace-{build}"));
            let parked = holdout.plugins_dir.join(format!(".{name}.next"));
            fs::write(&parked, bytes)?;
            fs::rename(&parked, holdout.plugins_dir.join(name))?;
        }
        let before = load_counters();
        let started = Instant::now();
        let loaded = holdout
            .state
            .plugins
            .reload_components_checked(&holdout.plugins_dir, &replaced_names)
            .await?;
        let elapsed = ms(started.elapsed());
        if loaded.len() != REQUIRED.len() {
            return Err("held-out reload lost plugins".into());
        }
        replacements.push(Sample {
            ms: elapsed,
            counters: load_counters().since(&before),
        });
    }
    let replacement_counters = steady(&replacements, "held-out replacement reload")?;
    drop(holdout);

    let egress = validation_egress_attempts();
    if !args.allow_failed_gates && (tamper_rejected != 1 || key_drift_miss != 1 || egress != 0) {
        return Err(format!(
            "gate failed: tamper_rejected={tamper_rejected} key_drift_miss={key_drift_miss} validation_egress_attempts={egress}"
        )
        .into());
    }
    if egress != 0 {
        return Err(format!("plugin validation attempted {egress} outbound requests").into());
    }

    let times =
        |samples: &[Sample]| -> Vec<f64> { samples.iter().map(|sample| sample.ms).collect() };
    metric(
        "plugin_hot_install_ms",
        format!("{:.2}", median(times(&installs))),
    );
    metric(
        "cold_plugin_load_ms",
        format!("{:.2}", median(column(&cold, "load_ms"))),
    );
    metric(
        "warm_plugin_load_ms",
        format!("{:.2}", median(column(&warm, "load_ms"))),
    );
    metric(
        "reload_components_ms",
        format!("{:.2}", median(times(&reloads))),
    );
    metric(
        "hot_install_cranelift_compiles",
        install_counters.cranelift_compiles,
    );
    metric("hot_install_engines_built", install_counters.engines_built);
    metric(
        "hot_install_cwasm_deserializes",
        install_counters.cwasm_deserializes,
    );
    metric(
        "reload_cwasm_deserializes",
        reload_counters.cwasm_deserializes,
    );
    metric(
        "reload_cranelift_compiles",
        reload_counters.cranelift_compiles,
    );
    metric(
        "holdout_hot_install3_ms",
        format!("{:.2}", median(times(&batches))),
    );
    metric(
        "holdout_hot_install3_cranelift_compiles",
        batch_counters.cranelift_compiles,
    );
    metric(
        "holdout_hot_install3_engines_built",
        batch_counters.engines_built,
    );
    metric(
        "holdout_multi_reload_ms",
        format!("{:.2}", median(times(&replacements))),
    );
    metric(
        "holdout_multi_reload_cranelift_compiles",
        replacement_counters.cranelift_compiles,
    );
    metric(
        "holdout_multi_reload_cwasm_deserializes",
        replacement_counters.cwasm_deserializes,
    );
    metric(
        "cold_plugin_peak_rss_mib",
        mib(median(column(&cold, "hwm_kib"))),
    );
    metric("warm_plugin_rss_mib", mib(median(column(&warm, "rss_kib"))));
    metric(
        "warm_plugin_anon_mib",
        mib(median(column(&warm, "anon_kib"))),
    );
    metric(
        "cwasm_cache_mib",
        format!("{:.2}", cache_bytes as f64 / (1024.0 * 1024.0)),
    );
    metric("tamper_rejected", tamper_rejected);
    metric("key_drift_miss", key_drift_miss);
    metric("validation_egress_attempts", egress);
    Ok(())
}

// ---------------------------------------------------------------------------
// Pillar B: allocation storm
// ---------------------------------------------------------------------------

const STORM_LIVE_BLOCKS: usize = 256;

fn storm_size(roll: u32) -> usize {
    match roll % 100 {
        0..50 => 32,
        50..80 => 256,
        80..95 => 4 * 1024,
        _ => 64 * 1024,
    }
}

async fn storm_task(
    seed: u64,
    deadline: Instant,
    mut inbox: tokio::sync::mpsc::Receiver<Vec<u8>>,
    neighbour: tokio::sync::mpsc::Sender<Vec<u8>>,
) -> u64 {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut live: Vec<Vec<u8>> = (0..STORM_LIVE_BLOCKS).map(|_| Vec::new()).collect();
    let mut ops = 0u64;
    loop {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let roll = (state >> 33) as u32;
        let size = storm_size(roll);
        let mut block: Vec<u8> = Vec::with_capacity(size);
        // Touch one byte per page with a volatile write so release LTO cannot
        // dead-store-eliminate the faulted backing pages.
        for chunk in block.spare_capacity_mut().chunks_mut(4096) {
            // SAFETY: `chunk` is non-empty (chunks_mut(4096) on size >= 32) and
            // lies inside `block`'s allocated spare capacity.
            unsafe {
                std::ptr::write_volatile(chunk.as_mut_ptr().cast::<u8>(), roll as u8);
            }
        }
        std::hint::black_box(block.as_ptr());
        let slot = (roll as usize >> 8) % STORM_LIVE_BLOCKS;
        let evicted = std::mem::replace(&mut live[slot], block);
        if ops.is_multiple_of(16) {
            // Freed on another task (usually another worker thread).
            let _ = neighbour.try_send(evicted);
        }
        while let Ok(foreign) = inbox.try_recv() {
            drop(foreign);
        }
        ops += 1;
        if ops.is_multiple_of(1024) {
            if Instant::now() >= deadline {
                return ops;
            }
            tokio::task::yield_now().await;
        }
    }
}

async fn alloc_storm(workers: usize, secs: f64) -> AnyResult<()> {
    let tasks = workers * 2;
    let (senders, receivers): (Vec<_>, Vec<_>) =
        (0..tasks).map(|_| tokio::sync::mpsc::channel(256)).unzip();
    let started = Instant::now();
    let deadline = started + Duration::from_secs_f64(secs);
    let mut handles = Vec::new();
    for (index, inbox) in receivers.into_iter().enumerate() {
        let neighbour = senders[(index + 1) % tasks].clone();
        handles.push(tokio::spawn(storm_task(
            index as u64 + 1,
            deadline,
            inbox,
            neighbour,
        )));
    }
    drop(senders);
    let mut ops = 0u64;
    for handle in handles {
        ops += handle.await?;
    }
    let elapsed = started.elapsed().as_secs_f64();
    let (rss, hwm, anon) = memory_kib();
    metric(
        "multi_thread_alloc_ops_per_sec",
        format!("{:.0}", ops as f64 / elapsed),
    );
    metric("alloc_storm_rss_mib", mib(rss as f64));
    metric("alloc_storm_peak_rss_mib", mib(hwm as f64));
    metric("alloc_storm_anon_mib", mib(anon as f64));
    Ok(())
}

// ---------------------------------------------------------------------------
// Pillar B: concurrent resolves
// ---------------------------------------------------------------------------

const RESOLVE_CONCURRENCY: usize = 16;
const RESOLVE_ROUNDS: usize = 60;

struct FixtureTransport {
    requests: AtomicU64,
}

impl HttpTransport for FixtureTransport {
    fn send(
        &self,
        req: OutboundRequest,
    ) -> Pin<Box<dyn Future<Output = Result<OutboundResponse, String>> + Send + 'static>> {
        self.requests.fetch_add(1, Ordering::Relaxed);
        let (status, body): (u16, &'static [u8]) = match req.url.host_str() {
            Some("torrentio.strem.fun") => (
                200,
                include_bytes!("../../velvet-plugins/tests/fixtures/torrentio_movie.json"),
            ),
            Some("stremthru.13377001.xyz") => (
                200,
                include_bytes!("../../velvet-plugins/tests/fixtures/torz_movie.json"),
            ),
            Some("comet.elfhosted.com") => (
                200,
                include_bytes!("../../velvet-plugins/tests/fixtures/comet_movie.json"),
            ),
            _ => (404, b"{}"),
        };
        Box::pin(async move {
            Ok(OutboundResponse {
                status,
                headers: vec![("content-type".into(), "application/json".into())],
                body: body.to_vec(),
            })
        })
    }
}

async fn resolve_storm(args: &Args) -> AnyResult<()> {
    let components = read_components(args.plugins_dir.as_deref())?;
    require(&components, &RESOLVE_SET)?;
    let root = tempfile::Builder::new()
        .prefix("velvet-footprint-resolve-")
        .tempdir()?;
    let plugins = root.path().join("plugins");
    stage(&plugins, &components, &RESOLVE_SET)?;
    let transport = Arc::new(FixtureTransport {
        requests: AtomicU64::new(0),
    });
    let host = PluginHost::load_with_options(
        &plugins,
        SecretConfig::default(),
        transport.clone(),
        Some(root.path().join("cache")),
    )
    .await?;
    if host.loaded_plugins().len() != RESOLVE_SET.len() {
        return Err("resolve set did not load".into());
    }
    let ids = ExternalIds {
        tmdb: Some(603),
        imdb: Some("tt0133093".into()),
        trakt: None,
    };
    let resolve = |host: PluginHost, ids: ExternalIds| async move {
        host.scrape_all(&ids, MediaKind::Movie, "The Matrix", Some(1999), None, None)
            .await
            .len()
    };
    let mut streams = 0;
    for _ in 0..32 {
        streams = resolve(host.clone(), ids.clone()).await;
    }
    if streams == 0 {
        return Err("fixture resolve returned no streams".into());
    }
    let warmed = transport.requests.load(Ordering::Relaxed);

    let started = Instant::now();
    let mut handles = Vec::new();
    for _ in 0..RESOLVE_CONCURRENCY {
        let (host, ids) = (host.clone(), ids.clone());
        handles.push(tokio::spawn(async move {
            let mut latencies = Vec::with_capacity(RESOLVE_ROUNDS);
            for _ in 0..RESOLVE_ROUNDS {
                let began = Instant::now();
                let found = resolve(host.clone(), ids.clone()).await;
                latencies.push((ms(began.elapsed()), found));
            }
            latencies
        }));
    }
    let mut latencies = Vec::new();
    for handle in handles {
        for (latency, found) in handle.await? {
            if found != streams {
                return Err(format!("resolve returned {found} streams, expected {streams}").into());
            }
            latencies.push(latency);
        }
    }
    let wall = started.elapsed().as_secs_f64();
    let fetched = transport.requests.load(Ordering::Relaxed) - warmed;
    if fetched < (latencies.len() * RESOLVE_SET.len()) as u64 {
        return Err(format!(
            "only {fetched} guest fetches for {} resolves",
            latencies.len()
        )
        .into());
    }
    latencies.sort_by(f64::total_cmp);
    let (rss, hwm, anon) = memory_kib();
    metric(
        "concurrent_resolve_p95_ms",
        format!("{:.3}", percentile(&latencies, 0.95)),
    );
    metric(
        "concurrent_resolve_p50_ms",
        format!("{:.3}", percentile(&latencies, 0.50)),
    );
    metric(
        "concurrent_resolve_p99_ms",
        format!("{:.3}", percentile(&latencies, 0.99)),
    );
    metric(
        "concurrent_resolves_per_sec",
        format!("{:.0}", latencies.len() as f64 / wall),
    );
    metric("resolve_rss_mib", mib(rss as f64));
    metric("resolve_peak_rss_mib", mib(hwm as f64));
    metric("resolve_anon_mib", mib(anon as f64));
    Ok(())
}

// ---------------------------------------------------------------------------

fn main() -> std::process::ExitCode {
    let result = parse_args().and_then(|args| {
        let probe_dirs = || -> AnyResult<(PathBuf, PathBuf)> {
            Ok((
                args.plugins_dir
                    .clone()
                    .ok_or("--plugins-dir is required")?,
                args.cache_dir.clone().ok_or("--cache-dir is required")?,
            ))
        };
        let runtime = runtime(args.workers)?;
        match args.mode.as_str() {
            "plugins" => runtime.block_on(pillar_a(&args)),
            "load-probe" => {
                let (plugins, cache) = probe_dirs()?;
                runtime.block_on(load_probe(&plugins, &cache))
            }
            "tamper-probe" => {
                let (plugins, cache) = probe_dirs()?;
                runtime.block_on(tamper_probe(&plugins, &cache))
            }
            "drift-probe" => {
                let (plugins, cache) = probe_dirs()?;
                runtime.block_on(drift_probe(&plugins, &cache))
            }
            "alloc-storm" => runtime.block_on(alloc_storm(args.workers, args.secs)),
            "resolve" => runtime.block_on(resolve_storm(&args)),
            other => Err(format!("unknown mode {other}").into()),
        }
    });
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("runtime_footprint_bench: {err}");
            std::process::ExitCode::FAILURE
        }
    }
}
