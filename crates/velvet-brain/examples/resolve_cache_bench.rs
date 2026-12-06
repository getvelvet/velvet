//! Frozen two-trace replay. Build MoonBit fixtures with `./plugins/build.sh` first.
//! Virtual milliseconds are charged by the scripted origins, rather than the host's
//! CPU, disk, or loopback scheduler. Cache, budget, DB, ranking and parsers are real.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use axum::Router;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio::time::{Instant, advance};
use velvet_brain::BrainState;
use velvet_brain::adapters::AdapterSource;
use velvet_brain::config::BrainConfig;
use velvet_brain::resolve_bench_support as bench;
use velvet_plugins::{
    AdapterSecret, HttpTransport, OutboundRequest, OutboundResponse, SecretConfig,
};
use velvet_proto::{
    AdapterKind, DeviceProfile, MediaKind, StreamResolveRequest, StreamResolveResponse,
};

const STEPS: u64 = 500;
const FIRST_FILM: u64 = 10_000;
const CROSSWALK: u64 = 777;
const ANILIST: u64 = 4321;

#[derive(Default)]
struct Counters {
    scrapes: AtomicU64,
    debrid: AtomicU64,
    limited: AtomicU64,
    range_bytes: AtomicU64,
    tmdb: AtomicU64,
    anilist: AtomicU64,
}

struct PluginOrigin(Arc<Counters>);

fn hash(id: u64, choice: u64) -> String {
    format!("{:040x}", id * 2 + choice)
}

fn film(id: u64) -> String {
    if id == CROSSWALK {
        "Garden of Lanterns".into()
    } else {
        format!("Household Film {id}")
    }
}

async fn spend(ms: u64) {
    advance(Duration::from_millis(ms)).await;
}

impl HttpTransport for PluginOrigin {
    fn send(&self, req: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        let counters = self.0.clone();
        Box::pin(async move {
            let host = req.url.host_str().unwrap_or_default();
            let value = match (host, req.url.path()) {
                ("streams.velvet.test", path) => {
                    counters.scrapes.fetch_add(1, Relaxed);
                    spend(48).await;
                    let id = path
                        .split("tt")
                        .nth(1)
                        .and_then(|s| s.split([':', '.']).next())
                        .and_then(|s| s.parse::<u64>().ok())
                        .ok_or_else(|| format!("unknown fixture title: {path}"))?;
                    let suffix = if path.contains("/series/") {
                        let mut coords = path.trim_end_matches(".json").rsplit(':');
                        let episode = coords.next().unwrap_or("1");
                        let season = coords.next().unwrap_or("1");
                        format!(".S{season:0>2}E{episode:0>2}")
                    } else {
                        String::new()
                    };
                    let streams = (0..2)
                        .map(|choice| {
                            let video = if choice == 0 {
                                "2160p.HEVC.HDR"
                            } else {
                                "1080p.H264"
                            };
                            let title = format!(
                                "{}.2020{suffix}.{video}.WEB-DL.AC3.5.1",
                                film(id).replace(' ', ".")
                            );
                            json!({
                                "name": "Fixture",
                                "title": format!("{title}\n👤 90 💾 8.0 GB"),
                                "infoHash": hash(id, choice),
                                "fileIdx": 0,
                                "behaviorHints": { "filename": format!("{title}.mkv") },
                            })
                        })
                        .collect::<Vec<_>>();
                    json!({ "streams": streams })
                }
                ("www.premiumize.me", "/api/cache/check") => {
                    counters.debrid.fetch_add(1, Relaxed);
                    spend(78).await;
                    let count = req
                        .url
                        .query_pairs()
                        .filter(|(key, _)| key == "items[]")
                        .count();
                    json!({ "status": "success", "response": vec![true; count] })
                }
                ("graphql.anilist.co", "/") => {
                    counters.anilist.fetch_add(1, Relaxed);
                    spend(33).await;
                    let work = json!({
                        "id": ANILIST, "type": "ANIME", "format": "MOVIE", "status": "FINISHED",
                        "title": {"english": film(CROSSWALK), "romaji": film(CROSSWALK)},
                        "episodes": 1, "duration": 96, "startDate": {"year": 2020},
                        "seasonYear": 2020, "isAdult": false, "genres": ["Drama"],
                        "relations": {"edges": []}
                    });
                    json!({ "data": { "Page": {"media": [work], "pageInfo": {"hasNextPage": false}}, "Media": work } })
                }
                _ => return Err("unexpected fixture outbound request".into()),
            };
            Ok(OutboundResponse {
                status: 200,
                headers: vec![("content-type".into(), "application/json".into())],
                body: serde_json::to_vec(&value).unwrap(),
            })
        })
    }
}

fn element(id: u32, body: &[u8]) -> Vec<u8> {
    let mut output = id
        .to_be_bytes()
        .into_iter()
        .skip_while(|&n| n == 0)
        .collect::<Vec<_>>();
    output.extend_from_slice(&(body.len() as u64 | (1 << 56)).to_be_bytes());
    output.extend_from_slice(body);
    output
}

fn uint(id: u32, value: u64) -> Vec<u8> {
    element(id, &value.to_be_bytes())
}

fn mkv(width: u64) -> Vec<u8> {
    const CUES: u32 = 0x1c53_bb6b;
    const TRACKS: u32 = 0x1654_ae6b;
    const INFO: u32 = 0x1549_a966;
    let tracks = element(
        TRACKS,
        &element(
            0xae,
            &[
                uint(0xd7, 1),
                uint(0x83, 1),
                element(0x86, b"V_MPEG4/ISO/AVC"),
                element(0xe0, &[uint(0xb0, width), uint(0xba, 1080)].concat()),
            ]
            .concat(),
        ),
    );
    let info = element(INFO, &uint(0x2a_d7b1, 1_000_000));
    let cluster = element(0x1f43_b675, &vec![0; 160 * 1024]);
    let seek = |id: u32, offset: usize| {
        element(
            0x4dbb,
            &[
                element(0x53ab, &id.to_be_bytes()),
                uint(0x53ac, offset as u64),
            ]
            .concat(),
        )
    };
    let seek_head = |info, tracks, cues| {
        element(
            0x114d_9b74,
            &[seek(INFO, info), seek(TRACKS, tracks), seek(CUES, cues)].concat(),
        )
    };
    let head_len = seek_head(0, 0, 0).len();
    let cue_offset = head_len + info.len() + tracks.len() + cluster.len();
    let points = [0, 2_000, 8_000]
        .into_iter()
        .map(|ms| {
            element(
                0xbb,
                &[
                    uint(0xb3, ms),
                    element(
                        0xb7,
                        &[
                            uint(0xf7, 1),
                            uint(0xf1, (head_len + info.len() + tracks.len()) as u64),
                        ]
                        .concat(),
                    ),
                ]
                .concat(),
            )
        })
        .collect::<Vec<_>>()
        .concat();
    let payload = [
        seek_head(head_len, head_len + info.len(), cue_offset),
        info,
        tracks,
        cluster,
        element(CUES, &points),
    ]
    .concat();
    [
        element(0x1a45_dfa3, &element(0x4282, b"matroska")),
        element(0x1853_8067, &payload),
    ]
    .concat()
}

struct ByteOrigin {
    counters: Arc<Counters>,
    width: AtomicU64,
    original: Vec<u8>,
    replacement: Vec<u8>,
}

async fn origin(State(state): State<Arc<ByteOrigin>>, request: Request) -> Response {
    let path = request.uri().path();
    if path.starts_with("/movie/") {
        state.counters.tmdb.fetch_add(1, Relaxed);
        spend(22).await;
        return axum::Json(json!({
            "title": film(CROSSWALK), "original_title": film(CROSSWALK),
            "original_language": "ja", "release_date": "2020-01-01",
            "genres": [{"id": 16, "name": "Animation"}],
        }))
        .into_response();
    }
    let Some((start, end)) = request
        .headers()
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("bytes="))
        .and_then(|value| value.split_once('-'))
        .and_then(|(start, end)| Some((start.parse::<usize>().ok()?, end.parse::<usize>().ok()?)))
    else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let data = if path != "/debrid.mkv" && state.width.load(Relaxed) == 1280 {
        &state.replacement
    } else {
        &state.original
    };
    let end = end.min(data.len() - 1);
    if start > end {
        return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
    }
    let bytes = &data[start..=end];
    if path != "/debrid.mkv" {
        state
            .counters
            .range_bytes
            .fetch_add(bytes.len() as u64, Relaxed);
    }
    spend(13 + (bytes.len() as u64).div_ceil(8192)).await;
    let mut response = (
        StatusCode::PARTIAL_CONTENT,
        [(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{}", data.len()),
        )],
        bytes.to_vec(),
    )
        .into_response();
    // Both adapters serve the same fixture, but the WebDAV origin has no version validator.
    if path.starts_with("/library/parts/") {
        response
            .headers_mut()
            .insert(header::ETAG, "\"stable\"".parse().unwrap());
    }
    response
}

async fn serve(app: Router) -> Result<(String, JoinHandle<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Ok((format!("http://{address}"), task))
}

struct Trace {
    state: Arc<BrainState>,
    client: reqwest::Client,
    url: String,
    tv: [DeviceProfile; 2],
}

impl Trace {
    async fn resolve(
        &self,
        request: &StreamResolveRequest,
        speculative: bool,
    ) -> Result<Option<StreamResolveResponse>> {
        let mut ask = self
            .client
            .post(format!("{}/api/v1/streams/resolve", self.url))
            .json(request);
        if speculative {
            ask = ask.header("x-velvet-prefetch", "1");
        }
        let resp = ask.send().await?.error_for_status()?;
        if resp.status() == StatusCode::NO_CONTENT {
            return Ok(None);
        }
        let resolved: StreamResolveResponse = resp.json().await?;
        ensure!(
            !resolved.candidates.is_empty(),
            "fixture resolve produced no candidates"
        );
        Ok(Some(resolved))
    }

    async fn decoder_error(&self, playback_id: &str) -> Result<()> {
        let resp: Value = self
            .client
            .post(format!("{}/api/v1/playback/outcome", self.url))
            .json(&json!({"playback_id": playback_id, "result": "decoder_error"}))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        ensure!(
            resp["recorded"] == true,
            "outcome fixture was not recorded: {resp}"
        );
        Ok(())
    }
}

fn request(id: u64, tv: &DeviceProfile, episode: Option<u16>) -> StreamResolveRequest {
    serde_json::from_value(json!({
        "media_id": format!("{}:{id}", if episode.is_some() { "series" } else { "movie" }),
        "ids": {"imdb": format!("tt{id:07}"), "tmdb": if episode.is_none() { Some(id) } else { None }},
        "title": film(id), "kind": if episode.is_some() { MediaKind::Series } else { MediaKind::Movie },
        "year": 2020, "episode": episode, "season": episode.map(|_| 1),
        "device_id": tv.device_id, "original_language": if id == CROSSWALK { "ja" } else { "en" },
    })).unwrap()
}

fn roll(rng: &mut u64) -> u64 {
    *rng ^= *rng << 13;
    *rng ^= *rng >> 7;
    *rng ^= *rng << 17;
    *rng
}

fn rank(response: &StreamResolveResponse) -> Vec<(String, i32, u32, u32)> {
    response
        .candidates
        .iter()
        .map(|c| (c.id.clone(), c.score, c.veto, c.why))
        .collect()
}

#[derive(Default)]
struct Metrics {
    play_ms: Vec<u64>,
    adapter_bytes: Vec<u64>,
    first: Vec<u64>,
    far: Vec<u64>,
    stale: u64,
    stale_adapter: u64,
}

async fn race(trace: &Trace, origin: &str, facts: bool) -> Result<u64> {
    let id = if facts { 991 } else { 990 };
    let req = request(id, &trace.tv[0], None);
    let response_before_write = trace.resolve(&req, false).await?.unwrap();
    bench::clear_resolves(&trace.state);
    let hash = hash(id, 0);
    let mut after_once = true;
    let raced = bench::resolve_after_rank(&trace.state, req.clone(), || {
        let first = std::mem::replace(&mut after_once, false);
        let hash = &hash;
        async move {
            if first {
                if facts {
                    let done = bench::start_facts_probe(
                        &trace.state,
                        format!("{origin}/debrid.mkv"),
                        hash.clone(),
                    );
                    done.notified().await;
                } else {
                    for _ in 0..2 {
                        let id = bench::attempt(&trace.state, hash, &trace.tv[0].model);
                        trace.decoder_error(&id).await.unwrap();
                    }
                }
            }
        }
    })
    .await?;
    let joined = trace.resolve(&req, false).await?.unwrap();
    bench::clear_resolves(&trace.state);
    let truth = trace.resolve(&req, false).await?.unwrap();
    ensure!(
        rank(&response_before_write) != rank(&truth),
        "race fixture did not change rank signals"
    );
    Ok(u64::from(rank(&raced) != rank(&truth)) + u64::from(rank(&joined) != rank(&truth)))
}

async fn adapter_play(
    trace: &Trace,
    bytes: &ByteOrigin,
    kind: AdapterKind,
    sequence: u64,
    rev: &str,
    metrics: &mut Metrics,
) -> Result<()> {
    let (adapter_id, locator_kind, locator) = match kind {
        AdapterKind::Plex => ("plex", "plex_part", "/library/parts/1/file.mkv"),
        _ => ("dav", "webdav_path", "file.mkv"),
    };
    let Some((_, generation)) = trace.state.adapters.active_runtime(adapter_id) else {
        anyhow::bail!("fixture adapter unavailable");
    };
    let facts_hash = hash(1_234_000, 0);
    let attempt = bench::attempt(&trace.state, &facts_hash, &trace.tv[0].model);
    bench::remember_adapter_source(
        &trace.state,
        AdapterSource {
            adapter_id: adapter_id.into(),
            kind,
            variant_uid: format!("{adapter_id}.fixture"),
            item_uid: "fixture-film".into(),
            upstream_id: "1".into(),
            locator_kind: locator_kind.into(),
            locator_value: locator.into(),
            filename: "fixture.mkv".into(),
            container: Some("mkv".into()),
            size_bytes: bytes.original.len() as u64,
            revision: rev.into(),
            facts_hash,
            generation,
        },
        attempt.clone(),
    );
    let start = Instant::now();
    let before = bytes.counters.range_bytes.load(Relaxed);
    let probe = bench::probe_adapter_play(&trace.state, &attempt)
        .await
        .context("adapter facts probe failed")?;
    ensure!(
        probe.keyframes_ms.as_deref() == Some(&[0, 2000, 8000]),
        "invalid MKV fixture cues"
    );
    if u64::from(probe.facts.width.unwrap_or_default()) != bytes.width.load(Relaxed) {
        metrics.stale_adapter += 1;
    }
    let elapsed = start.elapsed().as_millis() as u64;
    if sequence == 0 {
        metrics.first.push(elapsed);
    }
    if sequence == 1 {
        metrics.far.push(elapsed);
    }
    metrics
        .adapter_bytes
        .push(bytes.counters.range_bytes.load(Relaxed) - before);
    if sequence == 2 {
        trace.decoder_error(&attempt).await?;
    }
    Ok(())
}

fn stage_plugins(dir: &Path) -> Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
    for (folder, name) in [
        ("dist-test", "scraper-v1-fixture"),
        ("dist-test", "debrid-v1-fixture"),
        ("dist", "anilist"),
    ] {
        let file = format!("{name}.component.wasm");
        std::fs::copy(root.join(folder).join(&file), dir.join(&file))
            .with_context(|| format!("missing {file}; run ./plugins/build.sh"))?;
    }
    Ok(())
}

async fn run(heldout: bool, policy: Option<(usize, u64, bool)>) -> Result<()> {
    let root = tempfile::tempdir()?;
    let plugins_dir = root.path().join("plugins");
    std::fs::create_dir(&plugins_dir)?;
    stage_plugins(&plugins_dir)?;
    let counters = Arc::new(Counters::default());
    let bytes = Arc::new(ByteOrigin {
        counters: counters.clone(),
        width: AtomicU64::new(1920),
        original: mkv(1920),
        replacement: mkv(1280),
    });
    assert_eq!(bytes.original.len(), bytes.replacement.len());
    let (origin, origin_task) =
        serve(Router::new().fallback(origin).with_state(bytes.clone())).await?;
    let mut configs = BTreeMap::from([
        (
            "plex".into(),
            AdapterSecret {
                kind: AdapterKind::Plex,
                url: origin.clone(),
                token: Some("fixture-plex".into()),
                allow_private_network: true,
                ..Default::default()
            },
        ),
        (
            "dav".into(),
            AdapterSecret {
                kind: AdapterKind::Webdav,
                url: origin.clone(),
                allow_private_network: true,
                ..Default::default()
            },
        ),
    ]);
    let state = BrainState::new_with_plugin_transport(
        BrainConfig {
            data_dir: root.path().join("data"),
            plugins_dir,
            secrets_path: root.path().join("fixture-config.toml"),
            require_auth: false,
            enable_mdns: Some(false),
            enable_web_remote: false,
            update_check: false,
            tmdb_api_base: Some(origin.clone()),
            ..Default::default()
        },
        SecretConfig {
            tmdb_api_key: Some("fixture-tmdb".into()),
            premiumize_api_key: Some("fixture-premiumize".into()),
            adapters: configs.clone(),
            ..Default::default()
        },
        Arc::new(PluginOrigin(counters.clone())),
    )
    .await?
    .with_local_preflight();
    let state = Arc::new(match policy {
        Some((capacity, ttl, segmented)) => {
            bench::with_resolve_cache_limits(state, capacity, ttl, segmented)
        }
        None => state,
    });
    // The binge starts with episode numbering already loaded by Detail.
    // Seed fresh Cinemeta rows so the paused-clock replay stays on loopback.
    let episodes = serde_json::to_string(
        &(1..=5)
            .map(|episode| json!({"s": 1, "e": episode}))
            .collect::<Vec<_>>(),
    )?;
    for binge in 0..STEPS.div_ceil(23) {
        let imdb = FIRST_FILM + binge;
        state
            .db
            .kv_set(&format!("cinemeta:series:tt{imdb:07}"), &episodes)
            .await?;
    }
    let (url, server) = serve(velvet_brain::http::create_router(state.clone())).await?;
    let trace = Trace {
        state,
        client: reqwest::Client::builder().no_proxy().build()?,
        url,
        tv: [
            DeviceProfile::fire_tv_aftdct31("fixture-tv-one"),
            DeviceProfile::generic("fixture-tv-two"),
        ],
    };
    for tv in &trace.tv {
        trace.state.db.register_device(tv).await?;
    }
    let mut rng = if heldout {
        0x937e_c632_a37c_3909
    } else {
        0x4812_7328_23d1_0db5
    };
    let mut metrics = Metrics::default();
    let mut hits = 0;
    for i in 0..STEPS {
        spend(if heldout && i % 23 < 5 { 180 } else { 440 }).await;
        let unique = if heldout { 147 } else { 81 };
        let a = roll(&mut rng) % unique;
        let b = roll(&mut rng) % unique;
        let idx = if heldout { a } else { a.min(b) };
        let tv = usize::from(heldout && i % 3 == 0);
        let ep = if i % 23 < 5 {
            Some((i % 23 + 1) as u16)
        } else {
            None
        };
        let id = if ep.is_some() {
            FIRST_FILM + i / 23
        } else {
            FIRST_FILM + idx
        };
        let req = request(id, &trace.tv[tv], ep);
        match i % 5 {
            0 => {
                trace.resolve(&req, true).await?;
            }
            1 => {
                trace.resolve(&req, true).await?;
                trace.resolve(&req, false).await?;
            }
            _ => {}
        }
        let before = bench::resolve_stats(&trace.state).cache_hits;
        let started = Instant::now();
        let resolved = trace
            .resolve(&req, false)
            .await?
            .context("foreground resolve was shed")?;
        ensure!(
            resolved.candidates[0].info_hash.is_some(),
            "fixture produced no torrent"
        );
        metrics.play_ms.push(started.elapsed().as_millis() as u64);
        hits += bench::resolve_stats(&trace.state).cache_hits - before;
        if i % 61 == 0 {
            let attempt = bench::attempt(&trace.state, &hash(id, 0), &trace.tv[tv].model);
            trace.decoder_error(&attempt).await?;
        }
        if i % 125 == 0 {
            let req = request(CROSSWALK, &trace.tv[0], None);
            let second = request(CROSSWALK, &trace.tv[1], None);
            let (a, b) = tokio::join!(trace.resolve(&req, false), trace.resolve(&second, false));
            a?;
            b?;
        }
        if i % 100 == 0 {
            let kind = if heldout && i % 200 == 100 {
                AdapterKind::Webdav
            } else {
                AdapterKind::Plex
            };
            for sequence in 0..5 {
                if heldout && sequence == 2 {
                    bytes.width.store(1280, Relaxed);
                }
                adapter_play(
                    &trace,
                    &bytes,
                    kind,
                    sequence,
                    if sequence < 4 { "r1" } else { "r2" },
                    &mut metrics,
                )
                .await?;
            }
            if i == 400 {
                let plex = configs.remove("plex").unwrap();
                assert_eq!(trace.state.adapters.replace_configs(&configs), ["plex"]);
                configs.insert("plex".into(), plex);
                trace.state.adapters.replace_configs(&configs);
                adapter_play(&trace, &bytes, AdapterKind::Plex, 1, "r2", &mut metrics).await?;
            }
        }
    }
    metrics.stale += race(&trace, &origin, false).await?;
    metrics.stale += race(&trace, &origin, true).await?;
    #[cfg(test)]
    ensure!(
        metrics.stale == 0 && metrics.stale_adapter == 0,
        "replay returned stale release or adapter facts"
    );
    ensure!(
        counters.scrapes.load(Relaxed) > 64,
        "trace had insufficient cache-miss work"
    );
    ensure!(
        counters.debrid.load(Relaxed) > 0,
        "the debrid cache check did not run"
    );
    ensure!(
        counters.tmdb.load(Relaxed) > 0 && counters.anilist.load(Relaxed) > 0,
        "crosswalk did not run"
    );
    let prefix = if heldout { "holdout_" } else { "" };
    let mean = |v: &[u64]| v.iter().sum::<u64>() as f64 / v.len() as f64;
    metrics.play_ms.sort_unstable();
    let play_mean = mean(&metrics.play_ms);
    let kib = mean(&metrics.adapter_bytes) / 1024.0;
    let calls = counters.debrid.load(Relaxed);
    let composite = play_mean + 2.0 * calls as f64 + 50.0 * metrics.stale as f64 + 0.5 * kib;
    for (key, value) in [
        ("mean_play_resolve_ms", play_mean),
        (
            "play_resolve_p95_ms",
            metrics.play_ms[(metrics.play_ms.len() * 95).div_ceil(100) - 1] as f64,
        ),
        ("cache_hit_pct", 100.0 * hits as f64 / STEPS as f64),
        ("debrid_api_calls", calls as f64),
        ("stale_outcome_hits", metrics.stale as f64),
        ("adapter_probe_kib_per_play", kib),
        ("adapter_first_play_probe_ms", mean(&metrics.first)),
        ("adapter_far_seek_probe_ms", mean(&metrics.far)),
        ("debrid_429s", counters.limited.load(Relaxed) as f64),
        ("composite", composite),
        ("stale_adapter_hits", metrics.stale_adapter as f64),
        ("tmdb_movie_requests", counters.tmdb.load(Relaxed) as f64),
    ] {
        println!("METRIC {prefix}{key}={value:.6}");
    }
    server.abort();
    origin_task.abort();
    Ok(())
}

/// Override the production defaults without changing either trace.
fn cache_policy() -> Result<Option<(usize, u64, bool)>> {
    let mut args = std::env::args().skip(1);
    let Some(flag) = args.next() else {
        return Ok(None);
    };
    ensure!(
        flag == "--policy",
        "usage: resolve_cache_bench [--policy fifo|slru:CAPACITY:TTL]"
    );
    let spec = args.next().context("missing policy, capacity and TTL")?;
    let parts: Vec<_> = spec.split(':').collect();
    let [kind, capacity, ttl] = parts.as_slice() else {
        anyhow::bail!("expected fifo|slru:CAPACITY:TTL");
    };
    ensure!(args.next().is_none(), "unexpected benchmark arguments");
    let segmented = match *kind {
        "fifo" => false,
        "slru" => true,
        _ => anyhow::bail!("expected fifo or slru"),
    };
    let capacity = capacity.parse()?;
    let ttl = ttl.parse()?;
    ensure!(
        (64..=256).contains(&capacity) && (45..=120).contains(&ttl),
        "policy outside the tuning range"
    );
    Ok(Some((capacity, ttl, segmented)))
}

#[tokio::main(flavor = "current_thread", start_paused = true)]
async fn main() -> Result<()> {
    // Loopback I/O must not make Tokio jump to a request timeout. Only the
    // scripted origins and event schedule advance the clock.
    let keep_clock = tokio::spawn(async {
        loop {
            tokio::task::yield_now().await;
        }
    });
    let policy = cache_policy()?;
    run(false, policy).await?;
    run(true, policy).await?;
    keep_clock.abort();
    Ok(())
}

#[cfg(test)]
#[tokio::test(flavor = "current_thread", start_paused = true)]
async fn outcome_and_facts_writes_cannot_republish_stale_results() {
    // The primary and holdout race fixtures commit real playback outcomes
    // and probe facts after ranking. The holdout also replaces a Plex file
    // in place while retaining its revision, size, and ETag.
    let keep_clock = tokio::spawn(async {
        loop {
            tokio::task::yield_now().await;
        }
    });
    let primary = run(false, None).await;
    let heldout = run(true, None).await;
    keep_clock.abort();
    primary.unwrap();
    heldout.unwrap();
}
