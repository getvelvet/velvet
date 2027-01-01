//! Shows, metadata and artwork that only local `.nfo` files know, from the scan
//! to every surface that lists or plays them.

use std::sync::atomic::{AtomicBool, Ordering};

use reqwest::Method;
use serde_json::{Value, json};
use std::fs;
use tempfile::TempDir;
use velvet_db::profiles::StoredProfile;
use velvet_db::viewer;
use velvet_plugins::SecretConfig;
use velvet_proto::profiles::{MaturityCeiling, Profile, SourcePolicy, UnratedPolicy};
use velvet_proto::{MediaItem, MediaKind, PlaybackPrefs, WatchProgress};

use super::tests::{config, serve, state};
use super::*;
use crate::config::BrainConfig;
use crate::preflight::mp4;

/// A valid PNG of one color, so every `shade` is different content.
pub(super) fn png(shade: u8) -> Vec<u8> {
    fn chunk(out: &mut Vec<u8>, name: &[u8; 4], data: &[u8]) {
        out.extend((data.len() as u32).to_be_bytes());
        let mut body = name.to_vec();
        body.extend(data);
        let crc = body.iter().fold(!0u32, |crc, byte| {
            (0..8).fold(crc ^ u32::from(*byte), |c, _| {
                (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg())
            })
        });
        out.extend(&body);
        out.extend((!crc).to_be_bytes());
    }
    let (width, height) = (60u32, 90u32);
    let mut row = vec![0u8];
    row.extend([shade, 40, 90].repeat(width as usize));
    let raw = row.repeat(height as usize);
    let (mut a, mut b) = (1u32, 0u32);
    for byte in &raw {
        a = (a + u32::from(*byte)) % 65521;
        b = (b + a) % 65521;
    }
    let mut zlib = vec![0x78, 0x01, 0x01];
    zlib.extend((raw.len() as u16).to_le_bytes());
    zlib.extend((!(raw.len() as u16)).to_le_bytes());
    zlib.extend(&raw);
    zlib.extend(((b << 16) | a).to_be_bytes());
    let mut header = width.to_be_bytes().to_vec();
    header.extend(height.to_be_bytes());
    header.extend([8, 2, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut out, b"IHDR", &header);
    chunk(&mut out, b"IDAT", &zlib);
    chunk(&mut out, b"IEND", b"");
    out
}

pub(super) struct Library {
    pub(super) dir: TempDir,
    pub(super) cfg: LocalLibraryConfig,
}

impl Library {
    pub(super) fn new(kind: LocalLibraryKind) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config(&dir);
        cfg.kind = kind;
        fs::create_dir(&cfg.path).unwrap();
        fs::write(cfg.path.join(".mounted"), "").unwrap();
        Self { dir, cfg }
    }

    pub(super) fn write(&self, path: &str, bytes: impl AsRef<[u8]>) {
        let path = self.cfg.path.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    pub(super) fn video(&self, path: &str) {
        self.write(path, mp4::local_fixture());
    }

    /// A video with its own `<episodedetails>`.
    pub(super) fn episode(&self, path: &str, details: &str) {
        self.video(path);
        let nfo = path.replace(".mp4", ".nfo");
        self.write(&nfo, format!("<episodedetails>{details}</episodedetails>"));
    }

    pub(super) async fn open(&self) -> Arc<BrainState> {
        state(&self.dir, self.cfg.clone(), false).await
    }

    /// Add a streaming source. With only a library, episodes nobody owns are
    /// left out of every list.
    pub(super) fn stream(brain: &BrainState) {
        brain
            .update_secret_slot("realdebrid", Some("fixture".into()), false)
            .unwrap();
        assert!(brain.has_external_streaming_source());
    }

    /// A Brain on the same database, configured with these libraries. It has
    /// not scanned anything yet.
    pub(super) async fn restart(
        &self,
        libraries: Vec<LocalLibraryConfig>,
        tmdb: Option<&str>,
    ) -> Arc<BrainState> {
        let config = BrainConfig {
            bind_addr: "127.0.0.1:0".into(),
            data_dir: self.dir.path().join("data"),
            plugins_dir: self.dir.path().join("plugins"),
            secrets_path: self.dir.path().join("secrets.toml"),
            builtin_scrapers: false,
            require_auth: false,
            tmdb_api_base: tmdb.map(str::to_owned),
            local_libraries: libraries,
            ..Default::default()
        };
        let brain = BrainState::new(config, SecretConfig::default())
            .await
            .unwrap();
        brain.initialize().await.unwrap();
        Arc::new(brain)
    }
}

/// 1930 and 1932, a short in `Shorts`, a special, and a clip without a number.
fn looney_tunes() -> Library {
    let lib = Library::new(LocalLibraryKind::Series);
    lib.write(
        "Looney Tunes/tvshow.nfo",
        "<tvshow><title>Looney Tunes &amp; Friends</title><sorttitle>Looney</sorttitle>\
         <plot>Shorts from the vault.</plot><premiered>1930-04-19</premiered>\
         <mpaa>TV-G</mpaa></tvshow>",
    );
    lib.write("Looney Tunes/poster.png", png(200));
    lib.write("Looney Tunes/fanart.png", png(100));
    for (path, details) in [
        (
            "Season 1930/Looney Tunes S1930E01.mp4",
            "<title>Sinkin' in the Bathtub</title><season>1930</season><episode>1</episode>\
             <aired>1930-04-19</aired><runtime>8</runtime><plot>Bosko sings.</plot>",
        ),
        (
            "Season 1930/Looney Tunes S1930E02.mp4",
            "<title>Congo Jazz</title><season>1930</season><episode>2</episode>",
        ),
        (
            "Season 1932/Looney Tunes S1932E01.mp4",
            "<title>Ride Him, Bosko!</title><season>1932</season><episode>1</episode>",
        ),
        (
            "Shorts/Bosko at the Beach.mp4",
            "<title>Bosko at the Beach</title><season>1932</season><episode>2</episode>",
        ),
        (
            "Specials/Making Of.mp4",
            "<title>Making Of</title><season>0</season><episode>1</episode>\
             <airsbefore_season>1932</airsbefore_season><airsbefore_episode>1</airsbefore_episode>",
        ),
    ] {
        lib.episode(&format!("Looney Tunes/{path}"), details);
    }
    lib.write(
        "Looney Tunes/Season 1930/Looney Tunes S1930E01-thumb.png",
        png(50),
    );
    lib.video("Looney Tunes/Lost Reel.mp4");
    lib
}

pub(super) struct Client {
    pub(super) base: String,
    pub(super) http: reqwest::Client,
    token: String,
    _server: tokio::task::JoinHandle<()>,
}

impl Client {
    pub(super) async fn new(brain: &Arc<BrainState>) -> Self {
        let (base, server) = serve(brain.clone()).await;
        Self {
            base,
            http: reqwest::Client::new(),
            token: brain.mint_setup_token().unwrap().token,
            _server: server,
        }
    }

    pub(super) async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let mut request = self
            .http
            .request(method, format!("{}/api/v1/{path}", self.base))
            .header("X-Velvet-Setup-Token", &self.token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        (status, response.json().await.unwrap_or_default())
    }

    pub(super) async fn get(&self, path: &str) -> Value {
        let (status, body) = self.call(Method::GET, path, None).await;
        assert_eq!(status, 200, "{path}: {body}");
        body
    }

    pub(super) async fn post(&self, path: &str, body: Value) -> Value {
        let (status, answer) = self.call(Method::POST, path, Some(body)).await;
        assert_eq!(status, 200, "{path}: {answer}");
        answer
    }

    pub(super) async fn cards(&self, path: &str) -> Vec<MediaItem> {
        let body = self.get(path).await;
        let items = match body {
            Value::Array(_) => body,
            mut body => body
                .get_mut("items")
                .or(None)
                .map(Value::take)
                .unwrap_or_default(),
        };
        serde_json::from_value(items).unwrap()
    }
}

pub(super) fn ids(cards: &[MediaItem]) -> Vec<&str> {
    cards.iter().map(|c| c.id.as_str()).collect()
}

async fn show_id(brain: &BrainState) -> String {
    let shows = brain.db.local_shows().await.unwrap();
    assert_eq!(shows.len(), 1, "{shows:?}");
    shows[0].show_id.clone()
}

pub(super) async fn file_at(brain: &BrainState, path: &str) -> LocalFile {
    brain
        .db
        .local_inventory()
        .await
        .unwrap()
        .into_iter()
        .find(|f| f.rel_path == path && f.missing_since.is_none())
        .unwrap_or_else(|| panic!("{path} is not indexed"))
}

fn art_file(brain: &BrainState, path: &str) -> PathBuf {
    let (variant, sha) = crate::parse_brain_artwork_path(path).unwrap();
    velvet_artwork::artwork_cache_path(&brain.config.data_dir, variant, sha)
}

#[tokio::test]
async fn an_archive_without_provider_ids_is_one_show_on_every_surface() {
    let lib = looney_tunes();
    let brain = lib.open().await;
    let id = show_id(&brain).await;
    assert!(velvet_db::local::valid_local_show_id(&id), "{id}");
    let media = format!("series:{id}");
    let tv = Client::new(&brain).await;

    // One card for the show. The clip without a number stays playable by itself.
    let clip = file_at(&brain, "Looney Tunes/Lost Reel.mp4").await;
    assert_eq!((clip.match_state, &clip.local_show_id), (0, &None));
    let clip = format!("local:{}", clip.file_id);
    let wall = tv.cards("feed/library:tv:az?page=1").await;
    assert_eq!(ids(&wall), [media.as_str(), clip.as_str()]);
    let card = &wall[0];
    assert_eq!(card.title, "Looney Tunes & Friends");
    assert_eq!(card.year, Some(1930));
    assert_eq!(card.overview, "Shorts from the vault.");
    assert_eq!(card.certification.as_deref(), Some("TV-G"));
    for path in [&card.poster_path, &card.backdrop_path] {
        assert!(art_file(&brain, path.as_deref().unwrap()).is_file());
    }
    assert_ne!(card.palette, Default::default());
    let unmatched = tv.get("local/unmatched").await;
    assert_eq!(unmatched["items"].as_array().unwrap().len(), 1);
    assert_eq!(unmatched["items"][0]["media_id"], clip);

    // Seasons by year, specials last, and episodes as their files describe them.
    let detail = tv.get(&format!("series/{id}")).await;
    let names: Vec<_> = detail["seasons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (s["season_number"].as_u64().unwrap(), s["name"].clone()))
        .collect();
    assert_eq!(
        names,
        [
            (1930, json!("1930")),
            (1932, json!("1932")),
            (0, json!("Specials"))
        ]
    );
    assert_eq!(detail["active_season"], 1930);
    let first = &detail["episodes"][0];
    assert_eq!(first["title"], "Sinkin' in the Bathtub");
    assert_eq!(first["air_date"], "1930-04-19");
    assert_eq!(first["runtime_mins"], 8);
    assert_eq!(first["overview"], "Bosko sings.");
    let still = first["still_path"].as_str().unwrap();
    assert!(still.starts_with("/api/v1/artwork/landscape/"));
    assert!(art_file(&brain, still).is_file());
    // The short lies outside a season folder but names its episode.
    let season = tv.get(&format!("series/{id}/season/1932")).await;
    assert_eq!(season["episodes"][1]["title"], "Bosko at the Beach");
    assert_eq!(season["media_id"], media);
    let unowned = tv.get(&format!("series/{id}/season/7")).await;
    assert_eq!(unowned["episodes"], json!([]));
    let special = file_at(&brain, "Looney Tunes/Specials/Making Of.mp4").await;
    let unit = &brain.db.local_units(&special.file_id).await.unwrap()[0];
    assert_eq!(
        (unit.airs_before_season, unit.airs_before_episode),
        (Some(1932), Some(1))
    );
    assert!(unit.from_nfo);

    for path in ["search?q=looney", "search?q=friends"] {
        assert_eq!(ids(&tv.cards(path).await), [media.as_str()], "{path}");
    }
    let opened = tv.get(&format!("media/{media}")).await;
    assert_eq!(opened["title"], "Looney Tunes & Friends");

    // Plays resolve to the file and nowhere else.
    let ask = |season: u16, episode: u16| {
        json!({"media_id": media, "kind": "series", "title": "Looney Tunes", "season": season,
               "episode": episode, "ids": {"tmdb": 4584}})
    };
    let play = tv.post("streams/resolve", ask(1932, 2)).await;
    let candidates = play["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1, "{play}");
    assert_eq!(candidates[0]["filename"], "Bosko at the Beach.mp4");
    assert_eq!(play["auto_play"]["id"], candidates[0]["id"]);
    assert!(
        tv.post("streams/resolve", ask(1931, 1)).await["candidates"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Watching the last short of 1930 leads to 1932, over the gap.
    let mark = |body: Value| {
        let mut request = json!({"media_id": media, "kind": "series", "title": "Looney Tunes",
                                 "watched": true});
        request
            .as_object_mut()
            .unwrap()
            .extend(body.as_object().unwrap().clone());
        request
    };
    let marked = tv
        .post("watched", mark(json!({"scope": "season", "season": 1930})))
        .await;
    assert_eq!(marked["updated"], 2, "an undated file on disk has aired");
    let continues = async || {
        let today = chrono::Utc::now().date_naive();
        brain
            .db
            .continue_watching_items_with(|show| brain.resolve_up_next(show, today, None))
            .await
            .unwrap()
    };
    let shelf = continues().await;
    assert_eq!(ids(&shelf), [media.as_str()]);
    let next = shelf[0].up_next.as_ref().unwrap();
    assert_eq!(
        (next.season, next.episode, next.display_season),
        (0, 1, Some(1932))
    );
    assert_eq!(shelf[0].title, "Looney Tunes & Friends");
    let detail = tv.get(&format!("series/{id}")).await;
    assert_eq!(detail["next_up"]["season"], 1932);
    assert_eq!(detail["next_up"]["title"], "Ride Him, Bosko!");
    assert_ne!(detail["item"]["watched"], true);

    let inline = tv.get(&format!("series/{id}?inline_specials=1")).await;
    assert_eq!(inline["next_up"]["display_season"], 1932);
    assert_eq!(inline["next_up"]["season"], 0);
    tv.post(
        "watched",
        mark(json!({"scope":"episode","season":0,"episode":1})),
    )
    .await;
    let inline = tv.get(&format!("series/{id}?inline_specials=true")).await;
    assert_eq!(inline["active_season"], 1932);
    assert_eq!(inline["episodes"][0]["progress"]["watched"], true);
    assert_eq!(inline["next_up"]["season"], 1932);
    assert_eq!(inline["next_up"]["episode"], 1);
    assert_eq!(continues().await[0].up_next.as_ref().unwrap().season, 1932);

    // The first watch leaves a receipt work behind. It never claims other files.
    let work = brain
        .db
        .resolve_legacy_media_id(&media)
        .await
        .unwrap()
        .expect("receipt work");
    for title in ["Looney Tunes", "Looney Tunes & Friends"] {
        assert!(
            brain
                .db
                .local_title_works(title, "tv", None)
                .await
                .unwrap()
                .is_empty(),
            "{title} matched work {work}"
        );
    }

    tv.post("watched", mark(json!({"scope": "season", "season": 1932})))
        .await;
    assert!(continues().await.is_empty(), "specials don't come next");
    let wall = tv.cards("feed/library:tv:az?page=1").await;
    assert!(wall[0].watched);

    tv.post(
        "saved",
        json!({"media_id": media, "kind": "series", "title": "Looney Tunes", "saved": true}),
    )
    .await;
    for path in ["feed/saved_tv?page=1", "feed/history_tv?page=1", "saved"] {
        let cards = tv.cards(path).await;
        assert_eq!(ids(&cards), [media.as_str()], "{path}");
        assert_eq!(cards[0].poster_path, card.poster_path, "{path}");
    }

    // Unplugged, the show can't be opened or found, but nothing is forgotten.
    fs::remove_file(lib.cfg.path.join(".mounted")).unwrap();
    brain.scan_local_libraries().await.unwrap();
    assert!(tv.cards("search?q=looney").await.is_empty());
    let (status, body) = tv.call(Method::GET, &format!("series/{id}"), None).await;
    assert_eq!((status, &body["code"]), (404, &json!("NO_EPISODE_LIST")));
    fs::write(lib.cfg.path.join(".mounted"), "").unwrap();
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(show_id(&brain).await, id);
}

#[tokio::test]
async fn inline_specials_are_opt_in_ordered_and_share_only_canonical_progress() {
    let lib = Library::new(LocalLibraryKind::Series);
    lib.write("Show/tvshow.nfo", "<tvshow><title>Show</title></tvshow>");
    for e in [1, 3] {
        lib.episode(
            &format!("Show/Show S01E{e:02}.mp4"),
            &format!("<season>1</season><episode>{e}</episode>"),
        );
    }
    for (e, placement) in [
        (1, "<airsbefore_season>1</airsbefore_season>"),
        (
            2,
            "<airsbefore_season>1</airsbefore_season><airsbefore_episode>2</airsbefore_episode>",
        ),
        (
            3,
            "<displayseason>1</displayseason><displayepisode>2</displayepisode>",
        ),
        (4, "<airsafter_season>1</airsafter_season>"),
        (
            5,
            "<displayseason>1</displayseason><displayepisode>999999</displayepisode>",
        ),
        (
            6,
            "<displayseason>-1</displayseason><displayepisode>-1</displayepisode>",
        ),
        (7, "<airsbefore_season>7</airsbefore_season>"),
        (
            8,
            "<airsbefore_season>1</airsbefore_season><airsbefore_episode>99</airsbefore_episode>",
        ),
    ] {
        lib.episode(
            &format!("Show/Specials/Show S00E{e:02}.mp4"),
            &format!("<season>0</season><episode>{e}</episode>{placement}"),
        );
    }
    let brain = lib.open().await;
    let tv = Client::new(&brain).await;
    let id = show_id(&brain).await;
    for suffix in [
        "",
        "?inline_specials=false",
        "/season/1",
        "/season/1?inline_specials=0",
    ] {
        let res = tv.get(&format!("series/{id}{suffix}")).await;
        assert_eq!(res["episodes"].as_array().unwrap().len(), 2);
        assert!(res["episodes"][0].get("display_season").is_none());
    }
    let path = format!("series/{id}/season/1?inline_specials=1");
    let res = tv.get(&path).await;
    let coords: Vec<_> = res["episodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            assert_eq!(e.get("display_season").is_some(), e["season"] == 0);
            (
                e["season"].as_u64().unwrap(),
                e["episode"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        coords,
        [
            (0, 1),
            (1, 1),
            (0, 2),
            (0, 3),
            (1, 3),
            (0, 8),
            (0, 4),
            (0, 5)
        ]
    );
    let mark = |scope: &str, season, episode: Option<u16>| {
        json!({
            "media_id":format!("series:{id}"),"kind":"series","title":"Show","watched":true,"scope":scope,"season":season,"episode":episode
        })
    };
    let mut batch = mark("season", 1, None);
    batch["season"] = Value::Null;
    batch["episodes"] = json!([{"season":1,"episode":1},{"season":0,"episode":1}]);
    assert_eq!(
        tv.call(Method::POST, "watched", Some(batch.clone()))
            .await
            .0,
        400
    );
    batch["episodes"][1] = json!({"season":1,"episode":3});
    assert_eq!(tv.post("watched", batch).await["updated"], 2);
    assert_eq!(
        tv.post("watched", mark("season", 1, None)).await["updated"],
        2
    );
    assert!(tv.get(&path).await["episodes"][0]["progress"].is_null());
    tv.post("watched", mark("episode", 0, Some(1))).await;
    let canonical = tv
        .get(&format!("series/{id}/season/0?inline_specials=true"))
        .await;
    assert_eq!(canonical["episodes"].as_array().unwrap().len(), 8);
    let ep = &canonical["episodes"][0];
    assert!(ep.get("display_season").is_none());
    assert_eq!(ep["progress"]["watched"], true);
    assert_eq!(
        ep["progress"],
        tv.get(&path).await["episodes"][0]["progress"]
    );
}

/// A TMDb that knows every title it is asked for, until it is `down`.
#[derive(Clone, Default)]
struct Tmdb {
    asked: Arc<Mutex<Vec<String>>>,
    down: Arc<AtomicBool>,
    base: String,
}

impl Tmdb {
    async fn start() -> Self {
        let mut tmdb = Self::default();
        let (asked, down) = (tmdb.asked.clone(), tmdb.down.clone());
        let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
            asked.lock().unwrap().push(uri.path().to_owned());
            let down = down.load(Ordering::SeqCst);
            async move {
                if down {
                    return Err(axum::http::StatusCode::INTERNAL_SERVER_ERROR);
                }
                let title = uri
                    .query()
                    .unwrap_or_default()
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("query="))
                    .unwrap_or("Provider Title")
                    .replace("%20", " ")
                    .replace('+', " ");
                let hit = json!({"id": 4584, "name": title, "title": title, "overview": "",
                                 "first_air_date": "1930-01-01", "release_date": "1930-01-01"});
                let mut body = hit.clone();
                body["results"] = json!([hit]);
                Ok(axum::Json(body))
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        tmdb.base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        tmdb
    }

    fn hits(&self) -> usize {
        self.asked.lock().unwrap().len()
    }

    /// A Brain on this library's database, as after a (re)start.
    async fn open(&self, lib: &Library) -> Arc<BrainState> {
        let brain = lib.restart(vec![lib.cfg.clone()], Some(&self.base)).await;
        brain
            .update_secret_slot("tmdb", Some("test-tmdb-v3-key".into()), false)
            .unwrap();
        brain
    }
}

/// The first open of a show learns its IMDb id. That finds files which carry
/// no other, and rules out ones that name a different show.
#[tokio::test]
async fn a_cold_show_counts_files_by_the_imdb_id_it_just_learned() {
    for (ids, owned) in [
        ("<imdbid>tt0000091</imdbid>", true),
        ("<tmdbid>91</tmdbid><imdbid>tt0000092</imdbid>", false),
    ] {
        cold_show(ids, owned).await;
    }
}

async fn cold_show(ids: &str, owned: bool) {
    use axum::extract::Path;
    use axum::routing::get;
    let lib = Library::new(LocalLibraryKind::Series);
    lib.write(
        "Story/tvshow.nfo",
        format!("<tvshow><title>Story</title>{ids}</tvshow>"),
    );
    lib.episode(
        "Story/Story S02E03.mp4",
        "<season>2</season><episode>3</episode>",
    );
    drop(lib.open().await);

    let card = |imdb: Value| -> MediaItem {
        let mut card = provider_card("series:91", "Story");
        card.ids =
            serde_json::from_value(json!({"tmdb": 91, "imdb": imdb, "trakt": null})).unwrap();
        card
    };
    let brain = Arc::new(std::sync::OnceLock::<Arc<BrainState>>::new());
    let hydrated = brain.clone();
    let learned = card(json!("tt0000091"));
    let app = axum::Router::new()
        .route(
            "/tv/91",
            get(move || {
                let (brain, card) = (hydrated.get().unwrap().clone(), learned.clone());
                async move {
                    // Hydration stores the id while the page is being built.
                    brain.db.upsert_catalog_item(&card).await.unwrap();
                    axum::Json(json!({"id": 91, "status": "Ended", "seasons": [
                        {"season_number": 1, "episode_count": 3}, {"season_number": 2, "episode_count": 3}
                    ]}))
                }
            }),
        )
        .route(
            "/tv/91/season/{season}",
            get(|Path(season): Path<u16>| async move {
                let episodes: Vec<_> = (1..=3)
                    .map(|e| json!({"season_number": season, "episode_number": e, "name": "Part"}))
                    .collect();
                axum::Json(json!({ "episodes": episodes }))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let state = lib.restart(vec![lib.cfg.clone()], Some(&base)).await;
    state
        .update_secret_slot("tmdb", Some("test-tmdb-v3-key".into()), false)
        .unwrap();
    state
        .db
        .upsert_catalog_item(&card(Value::Null))
        .await
        .unwrap();
    assert!(brain.set(state.clone()).is_ok());

    let detail = Client::new(&state).await.get("series/91").await;
    assert_eq!(detail["item"]["owned"], owned, "{detail}");
    let count = |key: &str| detail[key].as_array().unwrap().len();
    assert_eq!(count("seasons"), usize::from(owned));
    assert_eq!(count("episodes"), usize::from(owned));
    if owned {
        assert_eq!(detail["active_season"], 2);
        assert_eq!(detail["episodes"][0]["episode"], 3);
        assert_eq!(detail["next_up"]["episode"], 3);
    }
}

#[tokio::test]
async fn a_local_only_show_answers_an_unowned_season_with_an_empty_list() {
    let lib = looney_tunes();
    let brain = lib.open().await;
    let tv = Client::new(&brain).await;
    let path = format!("series/{}/season/1931", show_id(&brain).await);
    assert_eq!(tv.get(&path).await["episodes"], json!([]));
    // The full catalog has no such season either, and says so.
    Library::stream(&brain);
    assert_eq!(tv.call(Method::GET, &path, None).await.0, 404);
}

#[tokio::test]
async fn only_a_folder_without_any_provider_id_is_kept_from_tmdb() {
    let lib = Library::new(LocalLibraryKind::Series);
    for (folder, ids) in [
        ("Curated", ""),
        ("Sonarr", "<tvdbid>72227</tvdbid>"),
        ("Kodi", "<uniqueid type=\"tvdb\">72228</uniqueid>"),
        ("Anime", "<uniqueid type=\"anidb\">1</uniqueid>"),
    ] {
        lib.write(
            &format!("{folder}/tvshow.nfo"),
            format!("<tvshow><title>{folder}</title>{ids}</tvshow>"),
        );
        lib.video(&format!("{folder}/Season 01/{folder} S01E01.mp4"));
    }
    lib.write(
        "Tagged {tmdb-77}/tvshow.nfo",
        "<tvshow><title>Tagged</title></tvshow>",
    );
    lib.video("Tagged {tmdb-77}/Season 01/Tagged S01E01.mp4");
    let tmdb = Tmdb::start().await;
    let brain = tmdb.open(&lib).await;
    // The catalog already knows Sonarr's show by its TVDb id.
    let work: velvet_proto::works::WorkRecord = serde_json::from_value(json!({
        "entity_kind": "series", "domain": "tv", "canonical_title": "Another Name"
    }))
    .unwrap();
    let work = brain.db.create_work(&work).await.unwrap();
    for (ns, id) in [("tvdb", "72227"), ("tmdb", "1418")] {
        brain
            .db
            .upsert_alias(&velvet_proto::works::EntityAlias::new(ns, "tv", id, work))
            .await
            .unwrap();
    }
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(tmdb.hits(), 2, "Kodi and Anime by title");
    let at = async |name: &str| {
        let file = file_at(&brain, name).await;
        (file.tmdb_id, file.local_show_id.is_some(), file.match_state)
    };
    assert_eq!(
        at("Curated/Season 01/Curated S01E01.mp4").await,
        (None, true, 1)
    );
    assert_eq!(
        at("Sonarr/Season 01/Sonarr S01E01.mp4").await,
        (Some(1418), false, 1)
    );
    assert_eq!(
        at("Kodi/Season 01/Kodi S01E01.mp4").await,
        (Some(4584), false, 1)
    );
    assert_eq!(
        at("Anime/Season 01/Anime S01E01.mp4").await,
        (Some(4584), false, 1)
    );
    assert_eq!(
        at("Tagged {tmdb-77}/Season 01/Tagged S01E01.mp4").await,
        (Some(77), false, 1)
    );
}

#[tokio::test]
async fn a_show_ends_where_its_folder_or_another_nfo_does() {
    let lib = Library::new(LocalLibraryKind::Mixed);
    let show = |title: &str| format!("<tvshow><title>{title}</title></tvshow>");
    // At the root of a library, next to unrelated titles.
    lib.write("tvshow.nfo", show("Root"));
    lib.video("Film (2020).mp4");
    lib.video("Drama/Drama S01E01.mp4");
    lib.video("Season 01/Root S01E01.mp4");
    lib.write("Archive/tvshow.nfo", show("Archive"));
    lib.video("Archive/Reels/Archive S01E01.mp4");
    lib.video("Archive/Reels/Interview.mp4");
    // Neither a broken `tvshow.nfo` nor two that disagree let the outer one through.
    lib.write("Archive/Broken/tvshow.nfo", "not a show");
    lib.video("Archive/Broken/Broken S01E02.mp4");
    lib.write("Archive/Twins/tvshow.nfo", show("One"));
    // On a case-insensitive volume the second write replaces the first.
    let distinct = !lib.cfg.path.join("Archive/Twins/TVShow.nfo").exists();
    lib.write("Archive/Twins/TVShow.nfo", show("Two"));
    lib.video("Archive/Twins/Twins S01E03.mp4");
    lib.write("Archive/Nested/tvshow.nfo", show("Nested"));
    lib.video("Archive/Nested/Nested S01E04.mp4");
    // `Shorts` holds extras, unless it is a show itself or part of a local one.
    lib.write(
        "Matched/tvshow.nfo",
        "<tvshow><title>Matched</title><tmdbid>5</tmdbid></tvshow>",
    );
    lib.video("Matched/Season 01/Matched S01E01.mp4");
    lib.video("Matched/Shorts/Matched S01E02.mp4");
    lib.video("Matched/Reels/Matched S01E03.mp4");
    lib.write("Matched/More/Shorts/tvshow.nfo", show("Shorts"));
    lib.video("Matched/More/Shorts/Shorts S01E01.mp4");
    lib.video("Archive/Shorts/Archive S01E05.mp4");
    // An episode by its `.nfo` in a library that also holds films.
    lib.episode(
        "Loose/Pilot.mp4",
        "<title>Pilot</title><season>1</season><episode>1</episode>",
    );
    let brain = lib.open().await;
    let shows: HashMap<String, String> = brain
        .db
        .local_shows()
        .await
        .unwrap()
        .into_iter()
        .map(|s| (s.show_id, s.title))
        .collect();
    let mut found: Vec<_> = brain
        .db
        .local_inventory()
        .await
        .unwrap()
        .into_iter()
        .map(|f| {
            let show = f.local_show_id.map(|id| shows[&id].clone());
            (f.rel_path, f.media_kind, show.unwrap_or_default())
        })
        .collect();
    found.sort();
    let found: Vec<_> = found
        .iter()
        .map(|(path, kind, show)| (path.as_str(), kind.as_str(), show.as_str()))
        .collect();
    assert_eq!(
        found,
        [
            ("Archive/Broken/Broken S01E02.mp4", "series", ""),
            ("Archive/Nested/Nested S01E04.mp4", "series", "Nested"),
            ("Archive/Reels/Archive S01E01.mp4", "series", "Archive"),
            ("Archive/Reels/Interview.mp4", "movie", ""),
            ("Archive/Shorts/Archive S01E05.mp4", "series", "Archive"),
            (
                "Archive/Twins/Twins S01E03.mp4",
                "series",
                if distinct { "" } else { "Two" }
            ),
            ("Drama/Drama S01E01.mp4", "series", ""),
            ("Film (2020).mp4", "movie", ""),
            ("Loose/Pilot.mp4", "series", ""),
            ("Matched/More/Shorts/Shorts S01E01.mp4", "series", "Shorts"),
            ("Matched/Reels/Matched S01E03.mp4", "series", ""),
            ("Matched/Season 01/Matched S01E01.mp4", "series", ""),
            ("Season 01/Root S01E01.mp4", "series", "Root"),
        ]
    );
    let by_path = file_at(&brain, "Matched/Reels/Matched S01E03.mp4").await;
    assert_eq!(by_path.tmdb_id, None);
    let root = brain.db.local_shows().await.unwrap();
    assert!(root.iter().any(|s| s.title == "Root" && s.rel_dir == "."));
}

#[tokio::test]
async fn an_upgrade_never_takes_a_tmdb_match_away_unless_the_nfo_is_deliberate() {
    let lib = Library::new(LocalLibraryKind::Series);
    let nfo = "<tvshow><title>Reels</title></tvshow>";
    let (one, two, three) = (
        "Reels/Season 01/Reels S01E01.mp4",
        "Reels/Season 01/Reels S01E02.mp4",
        "Reels/Season 01/Reels S01E03.mp4",
    );
    // Before the `.nfo` counted, TMDb was asked for the title.
    lib.video(one);
    lib.video(two);
    let tmdb = Tmdb::start().await;
    let brain = tmdb.open(&lib).await;
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(file_at(&brain, one).await.tmdb_id, Some(4584));
    lib.write("Reels/tvshow.nfo", nfo);
    // A new episode goes where the ones next to it are, without asking again.
    lib.video(three);
    let before = tmdb.hits();
    for _ in 0..2 {
        brain.request_local_rescan().await.unwrap();
        for path in [one, two, three] {
            let file = file_at(&brain, path).await;
            assert_eq!(
                (file.tmdb_id, &file.local_show_id),
                (Some(4584), &None),
                "{path}"
            );
        }
    }
    assert_eq!(tmdb.hits(), before);

    lib.write(
        "Reels/tvshow.nfo",
        nfo.replace("<title>", "<lockdata>true</lockdata><title>"),
    );
    brain.scan_local_libraries().await.unwrap();
    let id = show_id(&brain).await;
    for path in [one, two, three] {
        let file = file_at(&brain, path).await;
        assert_eq!(
            (file.tmdb_id, file.local_show_id.as_ref()),
            (None, Some(&id)),
            "{path}"
        );
    }

    // A match somebody makes by hand leaves the show, and clearing it returns.
    let file = file_at(&brain, two).await.file_id;
    let tv = Client::new(&brain).await;
    let path = format!("setup/local-libraries/files/{file}/match");
    tv.post(&path, json!({"tmdb_id": 99})).await;
    for _ in 0..2 {
        let matched = file_at(&brain, two).await;
        assert_eq!((matched.tmdb_id, matched.match_state), (Some(99), 2));
        assert_eq!(matched.local_show_id, None);
        brain.request_local_rescan().await.unwrap();
    }
    tv.post(&path, json!({"clear": true})).await;
    assert_eq!(file_at(&brain, two).await.match_state, 0);
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(file_at(&brain, two).await.local_show_id, Some(id));
}

#[tokio::test]
async fn a_show_keeps_its_id_when_its_folder_moves() {
    let lib = Library::new(LocalLibraryKind::Series);
    for name in ["Alpha", "Beta"] {
        lib.write(
            &format!("{name}/tvshow.nfo"),
            format!("<tvshow><title>{name}</title></tvshow>"),
        );
        for n in 1..=2 {
            lib.video(&format!("{name}/Season 01/S01E0{n}.mp4"));
        }
    }
    let brain = lib.open().await;
    let shows = async || {
        let mut shows: Vec<_> = brain
            .db
            .local_shows()
            .await
            .unwrap()
            .into_iter()
            .map(|s| (s.title, s.show_id, s.rel_dir))
            .collect();
        shows.sort();
        shows
    };
    let before = shows().await;
    let root = &lib.cfg.path;
    let rename = |from: &str, to: &str| fs::rename(root.join(from), root.join(to)).unwrap();
    // Swap the two folders, then put a new show where one of them was.
    rename("Alpha", "swap");
    rename("Beta", "Alpha");
    rename("swap", "Beta");
    brain.scan_local_libraries().await.unwrap();
    let swapped = shows().await;
    for (old, new) in before.iter().zip(&swapped) {
        assert_eq!((&old.0, &old.1), (&new.0, &new.1));
        assert_ne!(old.2, new.2);
    }
    rename("Alpha", "Gamma");
    lib.write("Alpha/tvshow.nfo", "<tvshow><title>Delta</title></tvshow>");
    lib.video("Alpha/Season 01/S01E01.mp4");
    brain.scan_local_libraries().await.unwrap();
    let moved = shows().await;
    assert_eq!(moved.len(), 3);
    assert_eq!(moved[1].1, swapped[1].1, "Beta kept its id");
    assert!(before.iter().all(|old| old.1 != moved[2].1), "Delta is new");

    // Gone from disk: the show and its card go in the same commit.
    fs::remove_dir_all(root.join("Gamma")).unwrap();
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(shows().await.len(), 2);
    let gone = format!("series:{}", moved[1].1);
    assert!(brain.db.get_catalog_item(&gone).await.unwrap().is_none());
}

#[tokio::test]
async fn an_unreadable_nfo_leaves_the_show_as_it_was() {
    use std::os::unix::fs::PermissionsExt;
    let lib = looney_tunes();
    lib.video("Looney Tunes/Reels/Looney Tunes S1932E09.mp4");
    let brain = lib.open().await;
    let before = brain.db.local_shows().await.unwrap();
    let nfo = lib.cfg.path.join("Looney Tunes/tvshow.nfo");
    let mode = |bits| fs::set_permissions(&nfo, fs::Permissions::from_mode(bits)).unwrap();
    mode(0);
    if fs::read(&nfo).is_ok() {
        return; // Running as root: nothing is unreadable.
    }
    lib.video("Looney Tunes/Season 1930/Looney Tunes S1930E03.mp4");
    brain.request_local_rescan().await.unwrap();
    assert_eq!(brain.db.local_shows().await.unwrap(), before);
    let new = "Looney Tunes/Season 1930/Looney Tunes S1930E03.mp4";
    let show = brain.db.local_show_view(&before[0].show_id).unwrap();
    assert_eq!(show.episodes.len(), 6);
    assert_eq!(file_at(&brain, new).await.match_state, 0);
    mode(0o644);
    brain.scan_local_libraries().await.unwrap();
    let show = brain.db.local_show_view(&before[0].show_id).unwrap();
    assert_eq!(show.episodes.len(), 7);
}

#[tokio::test]
async fn sidecar_artwork_survives_a_cleared_cache_and_goes_with_its_last_use() {
    let lib = looney_tunes();
    lib.write("Looney Tunes/clearlogo.png", b"not an image");
    let mut broken = png(9);
    broken.truncate(broken.len() / 2);
    // The header is fine, so only decoding finds out.
    lib.write(
        "Looney Tunes/Season 1930/Looney Tunes S1930E02.png",
        &broken,
    );
    lib.write(
        "Looney Tunes/Season 1932/Looney Tunes S1932E01-thumb.jpg",
        vec![0u8; velvet_artwork::MAX_ARTWORK_BYTES + 1],
    );
    let brain = lib.open().await;
    let show = brain.db.local_shows().await.unwrap().remove(0);
    assert_eq!(show.clearlogo_path, None);
    let poster = show.poster_path.clone().unwrap();
    assert!(show.palette_json.is_some());
    assert!(
        brain
            .db
            .active_artwork_paths()
            .await
            .unwrap()
            .contains(&poster)
    );
    for path in [
        "Looney Tunes/Season 1930/Looney Tunes S1930E02.mp4",
        "Looney Tunes/Season 1932/Looney Tunes S1932E01.mp4",
    ] {
        assert_eq!(file_at(&brain, path).await.art.still, None, "{path}");
    }
    // Nothing a request could turn into a file path or a fetch.
    let sources = brain
        .db
        .kv_keys_with_prefix(crate::ARTWORK_SOURCE_KV_PREFIX)
        .await
        .unwrap();
    assert!(sources.is_empty(), "{sources:?}");

    // The cache was cleared: an ordinary rescan brings the same files back.
    let cache = brain.config.data_dir.join("artwork");
    fs::remove_dir_all(&cache).unwrap();
    velvet_artwork::forget_cached(&art_file(&brain, &poster));
    brain.scan_local_libraries().await.unwrap();
    assert!(art_file(&brain, &poster).is_file());
    assert_eq!(brain.db.local_shows().await.unwrap(), [show]);

    // Another poster: another URL, and the old file is gone.
    lib.write("Looney Tunes/poster.png", png(201));
    brain.scan_local_libraries().await.unwrap();
    let next = brain.db.local_shows().await.unwrap().remove(0);
    let new = next.poster_path.unwrap();
    assert_ne!(new, poster);
    assert!(art_file(&brain, &new).is_file());
    assert!(!art_file(&brain, &poster).exists());
    assert!(next.palette_json.is_some());

    let still = file_at(&brain, "Looney Tunes/Season 1930/Looney Tunes S1930E01.mp4")
        .await
        .art
        .still
        .unwrap();
    fs::remove_dir_all(lib.cfg.path.join("Looney Tunes")).unwrap();
    lib.video("Drama/Drama S01E01.mp4");
    brain.scan_local_libraries().await.unwrap();
    for path in [&new, &still] {
        assert!(!art_file(&brain, path).exists(), "{path}");
    }
}

#[tokio::test]
async fn a_remount_with_the_same_files_changes_nothing() {
    let lib = looney_tunes();
    let brain = lib.open().await;
    let snapshot = async || {
        let mut files: Vec<_> = brain
            .db
            .local_inventory()
            .await
            .unwrap()
            .into_iter()
            .filter(|f| f.missing_since.is_none())
            .map(|f| (f.rel_path, f.file_id, f.local_show_id, f.nfo, f.art))
            .collect();
        files.sort_by(|a, b| a.0.cmp(&b.0));
        (files, brain.db.local_shows().await.unwrap())
    };
    let before = snapshot().await;
    // New inodes for everything, as another device would have.
    let copy = lib.dir.path().join("copy");
    fn copy_dir(from: &Path, to: &Path) {
        fs::create_dir(to).unwrap();
        for entry in fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_dir(&entry.path(), &target);
            } else {
                fs::write(target, fs::read(entry.path()).unwrap()).unwrap();
            }
        }
    }
    copy_dir(&lib.cfg.path, &copy);
    fs::remove_dir_all(&lib.cfg.path).unwrap();
    fs::rename(&copy, &lib.cfg.path).unwrap();
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(snapshot().await, before);
}

pub(super) fn kid(
    libraries: Option<Vec<String>>,
    ceiling: Option<MaturityCeiling>,
) -> StoredProfile {
    StoredProfile {
        profile: Profile {
            id: "profile:kid".into(),
            name: "Kid".into(),
            max_maturity: ceiling,
            unrated_policy: UnratedPolicy::Block,
            source_policy: SourcePolicy {
                allow_external_sources: true,
                allow_catalog_search: true,
                allowed_local_libraries: libraries,
                allowed_adapter_libraries: None,
            },
            ..Profile::everyone()
        },
        playback: PlaybackPrefs::default(),
    }
}

#[tokio::test]
async fn a_local_show_needs_a_permitted_live_copy_and_an_acceptable_rating() {
    let lib = looney_tunes();
    lib.episode(
        "Looney Tunes/Season 1943/Looney Tunes S1943E01.mp4",
        "<title>Wartime Short</title><season>1943</season><episode>1</episode><mpaa>TV-MA</mpaa>",
    );
    let brain = lib.open().await;
    let id = show_id(&brain).await;
    let allowed = async |profile: StoredProfile, media: &str| {
        brain.db.store_profile(&profile).await.unwrap();
        viewer::scope("profile:kid".into(), brain.check_media(media))
            .await
            .is_ok()
    };
    let here = || Some(vec![lib.cfg.id.clone()]);
    let elsewhere = || Some(vec!["another".to_owned()]);
    let pg = Some(MaturityCeiling::Pg);
    let short = format!("series:{id}:1930:1");
    assert!(allowed(kid(here(), pg), &short).await);
    assert!(allowed(kid(None, pg), &format!("anime:{id}:1932:2")).await);
    assert!(!allowed(kid(elsewhere(), pg), &short).await);
    assert!(!allowed(kid(Some(vec![]), None), &format!("series:{id}")).await);
    // One mature episode is blocked alone, and with it the show as a whole.
    assert!(!allowed(kid(here(), pg), &format!("series:{id}:1943:1")).await);
    assert!(!allowed(kid(here(), pg), &format!("series:{id}")).await);
    assert!(
        allowed(
            kid(here(), Some(MaturityCeiling::R)),
            &format!("series:{id}")
        )
        .await
    );
    // No file, no access: neither for a missing episode nor for a made-up show.
    assert!(!allowed(kid(here(), pg), &format!("series:{id}:1931:1")).await);
    assert!(!allowed(kid(here(), None), "series:lshow_0000000000000000").await);

    // Opening it as anybody never writes the folder's rating into the catalog.
    let media = format!("series:{id}");
    let progress = WatchProgress {
        media_id: media.clone(),
        kind: MediaKind::Series,
        title: "Looney Tunes".into(),
        season: Some(1930),
        episode: Some(1),
        position_secs: 60.0,
        duration_secs: Some(480.0),
        percent: 12.5,
        watched: false,
        last_played: chrono::Utc::now(),
    };
    brain.db.upsert_watch_progress(&progress).await.unwrap();
    let work = brain
        .db
        .resolve_legacy_media_id(&media)
        .await
        .unwrap()
        .unwrap();
    let tv = Client::new(&brain).await;
    tv.get(&format!("series/{id}")).await;
    tv.get(&format!("media/{media}")).await;
    assert_eq!(brain.db.work_certification(work).await.unwrap(), None);
}

#[tokio::test]
async fn a_queued_play_is_refused_once_the_nfo_gives_the_file_another_number() {
    let lib = Library::new(LocalLibraryKind::Series);
    lib.write("Reels/tvshow.nfo", "<tvshow><title>Reels</title></tvshow>");
    let numbered =
        |n: u8| format!("<title>Reel {n}</title><season>1</season><episode>{n}</episode>");
    // The filename says otherwise, and in a local-only show the `.nfo` wins.
    lib.episode("Reels/Reels S01E07.mp4", &numbered(3));
    let brain = lib.open().await;
    let id = show_id(&brain).await;
    let tv = Client::new(&brain).await;
    let ask = |episode: u8| {
        json!({"media_id": format!("series:{id}"), "kind": "series", "title": "Reels",
                                   "season": 1, "episode": episode, "ids": {}})
    };
    let found = tv.post("streams/resolve", ask(3)).await;
    let queued = found["auto_play"].clone();
    assert_eq!(queued["filename"], "Reels S01E07.mp4", "{found}");
    let play = async |episode: u8| {
        let mut body = ask(episode);
        let fields = body.as_object_mut().unwrap();
        fields.insert("stream_id".into(), queued["id"].clone());
        fields.insert("info_hash".into(), queued["info_hash"].clone());
        fields.insert("candidate".into(), queued.clone());
        tv.call(Method::POST, "streams/play", Some(body)).await.0
    };
    assert_eq!(play(3).await, 200);
    assert_eq!(play(7).await, 409, "the number in its name isn't its own");
    // Only the `.nfo` changes. The video's revision does not.
    lib.write(
        "Reels/Reels S01E07.nfo",
        format!("<episodedetails>{} </episodedetails>", numbered(4)),
    );
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(play(3).await, 409);
    assert_eq!(play(4).await, 200);
}

#[tokio::test]
async fn tmdb_wins_unless_the_nfo_is_locked_or_preferred() {
    let lib = Library::new(LocalLibraryKind::Mixed);
    let movie = |id: u32, extra: &str| {
        format!(
            "<movie><tmdbid>{id}</tmdbid><title>Local {id}</title><plot>From disk.</plot>{extra}</movie>"
        )
    };
    for (name, id, extra) in [
        ("Known", 1, ""),
        ("Locked", 2, "<lockdata>true</lockdata>"),
        ("Unknown", 3, "<set><name>Vault</name></set>"),
    ] {
        lib.video(&format!("{name} (2000)/{name} (2000).mp4"));
        lib.write(&format!("{name} (2000)/movie.nfo"), movie(id, extra));
        lib.write(&format!("{name} (2000)/poster.png"), png(id as u8));
    }
    lib.write(
        "Series/tvshow.nfo",
        "<tvshow><title>Local 9</title><tmdbid>9</tmdbid><plot>From disk.</plot></tvshow>",
    );
    lib.video("Series/Season 01/Series S01E01.mp4");
    let brain = lib.open().await;
    for (kind, n) in [("movie", 1), ("movie", 2), ("series", 9)] {
        let mut card: MediaItem = serde_json::from_value(json!({
            "id": format!("{kind}:{n}"), "kind": kind, "title": format!("TMDb {n}"),
            "overview": "", "genres": [], "palette": velvet_proto::AdaptivePalette::default(), "ids": {"tmdb": n}
        }))
        .unwrap();
        card.poster_path = Some(format!("/api/v1/artwork/poster/{}.webp", "a".repeat(64)));
        brain.db.upsert_catalog_item(&card).await.unwrap();
    }
    let tv = Client::new(&brain).await;
    let wall = async || {
        let mut cards: Vec<_> = tv
            .cards("feed/library:all?page=1")
            .await
            .into_iter()
            .map(|c| {
                let local = c
                    .poster_path
                    .as_deref()
                    .is_some_and(|p| !p.contains("aaaa"));
                (c.id, c.title, c.overview, local)
            })
            .collect();
        cards.sort();
        cards
    };
    let row = |id: &str, title: &str, local: bool| {
        (
            id.to_owned(),
            title.to_owned(),
            "From disk.".to_owned(),
            local,
        )
    };
    // A blank plot is a gap; a title and a poster are not.
    assert_eq!(
        wall().await,
        [
            row("movie:1", "TMDb 1", false),
            row("movie:2", "Local 2", true),
            row("movie:3", "Local 3", true),
            row("series:9", "TMDb 9", false),
        ]
    );
    let vault = file_at(&brain, "Unknown (2000)/Unknown (2000).mp4").await;
    assert_eq!(vault.nfo.set_name.as_deref(), Some("Vault"));

    // Turning the setting on is read at once, and nothing stops playing.
    let lease = brain.local_config_with_lease(&lib.cfg.id).unwrap().1;
    let mut preferred = lib.cfg.clone();
    preferred.nfo_precedence = NfoPrecedence::PreferNfo;
    let (scanned, _) = brain
        .commit_live_library_transition(vec![preferred], None)
        .await
        .unwrap();
    assert!(scanned.contains(&lib.cfg.id));
    assert!(!lease.is_revoked());
    let library = brain.db.local_libraries().await.unwrap().remove(0);
    assert_eq!(library.status, "online");
    assert_eq!(
        wall().await,
        [
            row("movie:1", "Local 1", true),
            row("movie:2", "Local 2", true),
            row("movie:3", "Local 3", true),
            row("series:9", "Local 9", false),
        ]
    );
    // The provider's own card stays as TMDb wrote it.
    let cached = brain.db.get_catalog_item("movie:1").await.unwrap().unwrap();
    assert_eq!(
        (cached.title.as_str(), cached.overview.as_str()),
        ("TMDb 1", "")
    );

    // A viewer without that library sees none of it.
    brain
        .db
        .store_profile(&kid(Some(vec![]), Some(MaturityCeiling::R)))
        .await
        .unwrap();
    let mut card = cached.clone();
    viewer::scope(
        "profile:kid".into(),
        brain.overlay_local_nfo_for_viewer(std::slice::from_mut(&mut card)),
    )
    .await;
    assert_eq!(card.title, "TMDb 1");
}

#[tokio::test]
async fn inline_specials_bridge_tmdb_seasons_with_and_without_a_provider() {
    use crate::library::EpisodeScope;
    use crate::series::{ShowId, fetch_show_season, show_detail_scoped};
    let lib = Library::new(LocalLibraryKind::Series);
    lib.write(
        "Bridge/tvshow.nfo",
        "<tvshow><title>Bridge</title><tmdbid>9</tmdbid></tvshow>",
    );
    for (s, e, tags) in [
        (1, 13, ""),
        (2, 1, ""),
        (
            0,
            1,
            "<displayseason>2</displayseason><displayepisode>1</displayepisode>",
        ),
    ] {
        lib.episode(
            &format!("Bridge/Bridge S{s:02}E{e:02}.mp4"),
            &format!("<season>{s}</season><episode>{e}</episode>{tags}"),
        );
    }
    let brain = lib.open().await;
    let id = ShowId::Tmdb(9);
    let now = chrono::Utc::now();
    let record = async |season, episode, watched, seconds_ago| {
        brain
            .db
            .upsert_watch_progress(&WatchProgress {
                media_id: "series:9".into(),
                kind: MediaKind::Series,
                title: "Bridge".into(),
                season: Some(season),
                episode: Some(episode),
                watched,
                position_secs: if watched { 1000. } else { 300. },
                duration_secs: Some(1000.),
                percent: if watched { 100. } else { 30. },
                last_played: now - chrono::Duration::seconds(seconds_ago),
            })
            .await
            .unwrap();
    };
    let shelf = async || {
        brain
            .db
            .continue_watching_items_with(|show| {
                brain.resolve_up_next(show, now.date_naive(), None)
            })
            .await
            .unwrap()
            .remove(0)
            .up_next
            .unwrap()
    };
    record(1, 13, true, 30).await;
    let check_bridge = async || {
        let detail = show_detail_scoped(&brain, &id, &id, true, EpisodeScope::Catalog)
            .await
            .unwrap();
        let next = detail.next_up.unwrap();
        assert_eq!(
            (next.season, next.episode, next.display_season),
            (0, 1, Some(2))
        );
        let next = shelf().await;
        assert_eq!(
            (next.season, next.episode, next.display_season),
            (0, 1, Some(2))
        );
    };
    check_bridge().await;

    brain
        .update_secret_slot("tmdb", Some("test-tmdb-v3-key".into()), false)
        .unwrap();
    brain
        .db
        .kv_set(
            "tmdb:tv:9",
            &json!({"id":9,"status":"Ended","seasons":[
                {"season_number":1,"name":"Season 1","episode_count":13},
                {"season_number":2,"name":"Season 2","episode_count":1}
            ]})
            .to_string(),
        )
        .await
        .unwrap();
    for (s, e) in [(1, 13), (2, 1)] {
        brain
            .db
            .kv_set(
                &format!("tmdb:tv:9:s:{s}"),
                &json!({"name":format!("Season {s}"),"episodes": (1..=e).map(|n| json!({
                    "season_number":s,"episode_number":n,"name":"Episode","air_date":"2001-01-01"
                })).collect::<Vec<_>>()})
                .to_string(),
            )
            .await
            .unwrap();
    }
    let mut card: MediaItem = serde_json::from_value(json!({
        "id":"series:9", "kind":"series","title":"Bridge","overview":"x","genres":[],
        "palette":velvet_proto::AdaptivePalette::default(),"ids":{"tmdb":9,"imdb":"tt0000009"}
    }))
    .unwrap();
    card.poster_path = Some(format!("/api/v1/artwork/poster/{}.webp", "a".repeat(64)));
    brain.db.upsert_catalog_item(&card).await.unwrap();
    brain
        .db
        .kv_set("hydrated:series:9", "v2:imdb")
        .await
        .unwrap();
    check_bridge().await;
    assert!(brain.air_ledger_covers(9, 1));
    record(0, 1, false, 20).await;
    let detail = show_detail_scoped(&brain, &id, &id, true, EpisodeScope::Catalog)
        .await
        .unwrap();
    assert_eq!(detail.active_season, 2);
    let next = detail.next_up.unwrap();
    assert!(next.is_resume);
    assert_eq!(
        (next.season, next.episode, next.display_season),
        (0, 1, Some(2))
    );
    record(0, 1, true, 10).await;
    assert_eq!(brain.db.air_ledger_anchors().await.unwrap(), [(9, 2)]);
    let detail = show_detail_scoped(&brain, &id, &id, true, EpisodeScope::Catalog)
        .await
        .unwrap();
    assert_eq!(detail.active_season, 2);
    assert!(!detail.item.watched);
    let next = detail.next_up.unwrap();
    assert_eq!(
        (next.season, next.episode, next.display_season),
        (2, 1, None)
    );
    let next = shelf().await;
    assert_eq!(
        (next.season, next.episode, next.display_season),
        (2, 1, None)
    );

    brain
        .db
        .store_profile(&kid(Some(vec![]), Some(MaturityCeiling::R)))
        .await
        .unwrap();
    let restricted = viewer::scope(
        "profile:kid".into(),
        fetch_show_season(&brain, &id, 2, true),
    )
    .await
    .unwrap();
    assert_eq!(restricted.episodes.len(), 1);
    assert_eq!(restricted.episodes[0].season, 2);
}

#[tokio::test]
async fn work_pages_overlay_local_sessions_and_page_through_canonical_specials() {
    use velvet_proto::{EntityAlias, EntityKind, WorkDomain, WorkRecord};
    let lib = Library::new(LocalLibraryKind::Anime);
    lib.write(
        "Bebop/tvshow.nfo",
        "<tvshow><title>Cowboy Bebop</title><tmdbid>30991</tmdbid></tvshow>",
    );
    for (s, e, title, extra) in [
        (1, 22, "Session 22", "<lockdata>true</lockdata>"),
        (1, 23, "Session 23", ""),
        (
            0,
            1,
            "The Movie",
            "<airsbefore_season>1</airsbefore_season><airsbefore_episode>23</airsbefore_episode>",
        ),
        (0, 18, "DVD Extra", ""),
    ] {
        lib.episode(
            &format!("Bebop/Season {s:02}/Bebop S{s:02}E{e:02}.mp4"),
            &format!("<season>{s}</season><episode>{e}</episode><title>{title}</title>{extra}"),
        );
    }
    lib.episode(
        "Bebop/Bebop - 05.mp4",
        "<title>Five</title><season>1</season><episode>5</episode><lockdata>true</lockdata>",
    );
    lib.episode(
        "Bebop/Bebop - 06.mp4",
        "<title>Six</title><lockdata>true</lockdata>",
    );
    let tmdb = Tmdb::start().await;
    let brain = tmdb.open(&lib).await;
    brain.scan_local_libraries().await.unwrap();
    Library::stream(&brain);
    let mut work = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Cowboy Bebop");
    work.episode_count = Some(26);
    let id = brain.db.create_work(&work).await.unwrap();
    brain
        .db
        .upsert_alias(&EntityAlias::new("tmdb", "tv", "30991", id))
        .await
        .unwrap();
    let season = json!({"episodes":[
        {"season_number":1,"episode_number":22,"name":"Provider Twenty Two"},
        {"season_number":1,"episode_number":23,"name":"Provider Twenty Three"}
    ]});
    brain
        .db
        .kv_set("tmdb:tv:30991:s:1", &season.to_string())
        .await
        .unwrap();
    let tv = Client::new(&brain).await;
    let path = format!("works/{id}");
    let detail = tv.get(&path).await;
    assert_eq!(detail["total_units"], 26);
    assert_eq!(detail["spine"][0]["episode_count"], 26);
    assert_eq!(detail["units"][4]["title"], "Five");
    assert_eq!(detail["units"][5]["title"], "Six");
    assert_eq!(detail["units"][21]["title"], "Session 22");
    assert_eq!(detail["units"][22]["title"], "Provider Twenty Three");
    for query in ["", "&inline_specials=false", "&inline_specials=0"] {
        let page = tv.get(&format!("{path}/units?limit=100{query}")).await;
        assert_eq!(page["total"], 26);
        assert_eq!(page["units"], detail["units"]);
        assert!(
            page["units"]
                .as_array()
                .unwrap()
                .iter()
                .all(|ep| ep["unit_kind"] == "episode")
        );
    }
    // A single confirmed 1:1 span is as unambiguous as a whole-show link.
    let mut link = EntityAlias::new("tmdb", "tv", "30991", id);
    link.span = Some(velvet_proto::AliasSpan {
        season: Some(1),
        ep_start: Some(1),
        ep_end: Some(26),
        work_ep_start: Some(1),
    });
    brain.db.upsert_alias(&link).await.unwrap();
    let spanned = tv.get(&format!("{path}/units?from=6&limit=1")).await;
    assert_eq!(spanned["units"][0]["title"], "Six");
    let mut preferred = lib.cfg.clone();
    preferred.nfo_precedence = NfoPrecedence::PreferNfo;
    brain
        .commit_live_library_transition(vec![preferred], None)
        .await
        .unwrap();
    let detail = tv.get(&format!("{path}?inline_specials=1")).await;
    assert_eq!(detail["total_units"], 28);
    assert_eq!(detail["spine"][0]["episode_count"], 26);
    assert_eq!(detail["units"][22]["unit_kind"], "special");
    assert_eq!(detail["units"][22]["unit"], 1);
    assert_eq!(detail["units"][27]["title"], "DVD Extra");
    assert_eq!(detail["units"][22]["title"], "The Movie");
    assert_eq!(detail["units"][23]["title"], "Session 23");
    assert_eq!(detail["units"][23]["unit"], 23);
    for offset in [1, 22, 23, 24, 26, 27, 28, 29] {
        let page = tv
            .get(&format!(
                "{path}/units?from={offset}&limit=2&inline_specials=true"
            ))
            .await;
        assert_eq!(page["total"], 28);
        assert_eq!(
            page["units"].as_array().unwrap(),
            &detail["units"].as_array().unwrap()[offset - 1..(offset + 1).min(28)]
        );
    }
    brain
        .db
        .store_profile(&kid(Some(vec![]), None))
        .await
        .unwrap();
    let hidden = viewer::scope(
        "profile:kid".into(),
        crate::anime::work_units_with_specials(&brain, id, 22, 2, true),
    )
    .await
    .unwrap();
    assert_eq!(hidden.total, 26);
    assert_eq!(hidden.units[0].title, "Provider Twenty Two");
    assert_eq!(hidden.units[1].title, "Provider Twenty Three");
}

#[tokio::test]
async fn native_special_progress_is_independent_of_regular_episode_one() {
    use velvet_proto::{EntityAlias, EntityKind, WorkDomain, WorkRecord, WorkStatus};
    let lib = Library::new(LocalLibraryKind::Anime);
    lib.write(
        "Bebop/tvshow.nfo",
        "<tvshow><title>Bebop</title><tmdbid>30991</tmdbid></tvshow>",
    );
    lib.episode(
        "Bebop/Bebop S00E01.mp4",
        "<title>Movie</title><season>0</season><episode>1</episode>",
    );
    let brain = lib.open().await;
    Library::stream(&brain);
    let mut record = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Bebop");
    record.episode_count = Some(2);
    record.status = Some(WorkStatus::Finished);
    let work = brain.db.create_work(&record).await.unwrap();
    brain
        .db
        .upsert_alias(&EntityAlias::new("tmdb", "tv", "30991", work))
        .await
        .unwrap();
    let tv = Client::new(&brain).await;
    let now = chrono::Utc::now();
    for (percent, watched) in [(40, false), (97, true)] {
        brain
            .db
            .upsert_watch_progress(&WatchProgress {
                media_id: format!("work:{work}"),
                kind: MediaKind::Anime,
                title: "Bebop".into(),
                season: Some(0),
                episode: Some(1),
                position_secs: f64::from(percent) * 10.,
                duration_secs: Some(1000.),
                percent: percent as f32,
                watched: false,
                last_played: now + chrono::Duration::seconds(i64::from(percent)),
            })
            .await
            .unwrap();
        let detail = tv.get(&format!("works/{work}?inline_specials=1")).await;
        assert_eq!(detail["spine"][0]["watched_count"], 0);
        assert!(detail["spine"][0]["in_progress_unit"].is_null());
        assert_eq!(detail["next_up"]["unit"], 1, "{detail}");
        assert_eq!(detail["next_up"]["is_resume"], false);
        assert!(detail["units"][0]["progress"].is_null());
        let special = &detail["units"][2];
        assert_eq!(special["unit_kind"], "special");
        assert_eq!(special["progress"]["season"], 0, "{detail}");
        assert_eq!(special["progress"]["percent"], f64::from(percent));
        assert_eq!(special["progress"]["watched"], watched);
        let page = tv
            .get(&format!("works/{work}/units?inline_specials=true"))
            .await;
        assert_eq!(page["units"], detail["units"]);
    }
}

#[tokio::test]
async fn native_special_resolves_and_plays_only_the_canonical_season_zero_file() {
    use velvet_proto::{EntityAlias, EntityKind, WorkDomain, WorkRecord, WorkStatus};
    let lib = Library::new(LocalLibraryKind::Anime);
    lib.write(
        "Bebop/tvshow.nfo",
        "<tvshow><title>Bebop</title><tmdbid>30991</tmdbid></tvshow>",
    );
    lib.video("Bebop/Bebop S01E01.mp4");
    lib.episode(
        "Bebop/Bebop S00E01.mp4",
        "<title>Movie</title><season>0</season><episode>1</episode>",
    );
    let brain = lib.open().await;
    let mut record = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Bebop");
    record.episode_count = Some(1);
    record.status = Some(WorkStatus::Finished);
    let work = brain.db.create_work(&record).await.unwrap();
    let media = format!("work:{work}");
    let tv = Client::new(&brain).await;
    let mut request = json!({"media_id":media,"kind":"anime","title":"Bebop","season":0,"episode":1,"unit":1,"ids":{}});
    assert!(
        OwnedLookup::for_play(&brain, &media, Some(work), Some(0), Some(1), Some(1))
            .await
            .is_err()
    );
    brain
        .db
        .upsert_alias(&EntityAlias::new("tmdb", "tv", "30991", work))
        .await
        .unwrap();
    let found = tv.post("streams/resolve", request.clone()).await;
    let queued = &found["auto_play"];
    assert_eq!(queued["filename"], "Bebop S00E01.mp4", "{found}");
    request["stream_id"] = queued["id"].clone();
    request["info_hash"] = queued["info_hash"].clone();
    request["candidate"] = queued.clone();
    assert_eq!(
        tv.call(Method::POST, "streams/play", Some(request.clone()))
            .await
            .0,
        200
    );
    request["season"] = json!(1);
    assert_eq!(
        tv.call(Method::POST, "streams/play", Some(request)).await.0,
        409
    );
}

#[tokio::test]
async fn later_cour_uses_mapped_nfo_numbers_and_does_not_repeat_unplaced_extras() {
    let lib = Library::new(LocalLibraryKind::Anime);
    lib.write(
        "Story/tvshow.nfo",
        "<tvshow><title>Story</title><tmdbid>4321</tmdbid></tvshow>",
    );
    for (s, e, title, placement) in [
        (1, 1, "Wrong cour", ""),
        (1, 13, "Second cour", ""),
        (0, 1, "Unplaced", ""),
        (
            0,
            2,
            "Bridge",
            "<airsbefore_season>1</airsbefore_season><airsbefore_episode>14</airsbefore_episode>",
        ),
    ] {
        lib.episode(
            &format!("Story/Season {s:02}/Story S{s:02}E{e:02}.mp4"),
            &format!("<season>{s}</season><episode>{e}</episode><title>{title}</title>{placement}"),
        );
    }
    lib.episode(
        "Story/Story - 14.mp4",
        "<title>Fourteen</title><season>1</season><episode>14</episode><lockdata>true</lockdata>",
    );
    lib.episode(
        "Story/Story - 15.mp4",
        "<title>Not a TMDb coordinate</title><lockdata>true</lockdata>",
    );
    lib.episode("Story/Story S00E03.mp4","<title>Closing</title><season>0</season><episode>3</episode><airsbefore_season>1</airsbefore_season><airsbefore_episode>99</airsbefore_episode>");
    lib.episode("Story/Story S00E04.mp4","<title>Unhosted</title><season>0</season><episode>4</episode><airsbefore_season>9</airsbefore_season>");
    let brain = lib.open().await;
    let (work, _) = crate::anime_crosswalk::test_cour::setup(&brain).await;
    let first = brain
        .db
        .create_work(&velvet_proto::WorkRecord::new(
            velvet_proto::EntityKind::Cour,
            velvet_proto::WorkDomain::Anime,
            "Opening",
        ))
        .await
        .unwrap();
    let mut link = velvet_proto::EntityAlias::new("tmdb", "tv", "4321", first);
    link.span = Some(velvet_proto::AliasSpan {
        season: Some(1),
        ep_start: Some(1),
        ep_end: Some(12),
        work_ep_start: Some(1),
    });
    brain.db.upsert_alias(&link).await.unwrap();
    let opening = crate::anime::work_units_with_specials(&brain, first, 1, 100, true)
        .await
        .unwrap();
    assert_eq!(opening.total, 15);
    assert_eq!(opening.units[12].title, "Unplaced");
    assert_eq!(opening.units[13].title, "Unhosted");
    // A bare number can't be placed in a show with several parts. It is listed
    // once, as what it is.
    assert_eq!(opening.units[14].title, "E15 \u{b7} Not a TMDb coordinate");
    let file = file_at(&brain, "Story/Story - 14.mp4").await;
    let units = brain.db.local_units(&file.file_id).await.unwrap();
    assert!(units[0].from_nfo);
    assert_eq!(units[0].abs_episode, None);
    let page = crate::anime::work_units_with_specials(&brain, work, 1, 10, true)
        .await
        .unwrap();
    assert_eq!(page.total, 5);
    assert_eq!(page.units[0].title, "Second cour");
    assert_eq!(page.units[2].title, "Fourteen");
    assert_eq!(page.units[3].title, "Episode 3");
    assert_eq!(page.units[4].title, "Closing");
    assert_eq!(page.units[1].title, "Bridge");
    assert_eq!(page.units[2].unit, 2);
}

#[tokio::test]
async fn tmdb_seasons_and_the_household_s_own_are_listed_together() {
    let lib = Library::new(LocalLibraryKind::Series);
    lib.write(
        "Series/tvshow.nfo",
        "<tvshow><title>Series</title><tmdbid>9</tmdbid></tvshow>",
    );
    let details = |s: u8, e: u8, title: &str| {
        format!("<title>{title}</title><season>{s}</season><episode>{e}</episode>")
    };
    for (s, e, title) in [(1, 1, "TBA"), (1, 3, "Unaired Pilot"), (4, 1, "Reunion")] {
        lib.episode(
            &format!("Series/Season 0{s}/Series S0{s}E0{e}.mp4"),
            &details(s, e, title),
        );
    }
    // Three provider specials, one overlapping copy and eighteen DVD extras.
    for e in 3..=21 {
        lib.episode(
            &format!("Series/Season 00/Series S00E{e:02}.mp4"),
            &details(0, e, "Extra"),
        );
    }
    lib.episode(
        "Series/Season 00/Copy S00E10.mp4",
        &details(0, 10, "Duplicate"),
    );
    lib.video("Series/Season 00/Series S00E40.mp4");
    lib.episode("Series/Season 02/Series S02E09.mp4", &details(2, 9, "Nine"));
    // Without an `.nfo` a stray number adds nothing to a season TMDb lists.
    lib.video("Series/Season 01/Series S01E40.mp4");
    let brain = lib.open().await;
    brain
        .update_secret_slot("tmdb", Some("test-tmdb-v3-key".into()), false)
        .unwrap();
    let show = json!({"id": 9, "status": "Ended", "seasons": [
        {"season_number": 0, "name": "Specials", "episode_count": 3},
        {"season_number": 1, "name": "Season 1", "episode_count": 2},
        {"season_number": 2, "name": "Season 2", "episode_count": 1},
    ]});
    let season = json!({"name": "Season 1", "episodes": [
        {"season_number": 1, "episode_number": 1, "name": "Pilot", "air_date": "2001-01-01"},
        {"season_number": 1, "episode_number": 2, "name": "Episode 2", "air_date": "2001-01-08"},
    ]});
    brain
        .db
        .kv_set("tmdb:tv:9", &show.to_string())
        .await
        .unwrap();
    brain
        .db
        .kv_set("tmdb:tv:9:s:1", &season.to_string())
        .await
        .unwrap();
    let mut card: MediaItem = serde_json::from_value(json!({
        "id": "series:9", "kind": "series", "title": "Series", "overview": "x", "genres": [], "palette": velvet_proto::AdaptivePalette::default(),
        "ids": {"tmdb": 9, "imdb": "tt0000009"}
    }))
    .unwrap();
    card.poster_path = Some(format!("/api/v1/artwork/poster/{}.webp", "a".repeat(64)));
    brain.db.upsert_catalog_item(&card).await.unwrap();
    brain
        .db
        .kv_set("hydrated:series:9", "v2:imdb")
        .await
        .unwrap();
    let detail = crate::series::fetch_series_detail(&brain, 9).await.unwrap();
    let seasons: Vec<_> = detail.seasons.iter().map(|s| s.season_number).collect();
    assert_eq!(seasons, [1, 2, 4, 0]);
    assert_eq!(detail.seasons[3].episode_count, 21);
    assert_eq!(detail.seasons[1].episode_count, 2);
    // A sparse season actually contains only E09, not E01.
    brain
        .db
        .kv_set(
            "tmdb:tv:9:s:2",
            r#"{"episodes":[{"season_number":2,"episode_number":9}]}"#,
        )
        .await
        .unwrap();
    let cached = crate::series::fetch_series_detail(&brain, 9).await.unwrap();
    assert_eq!(cached.seasons[1].episode_count, 1);
    let titles: Vec<_> = detail.episodes.iter().map(|e| e.title.as_str()).collect();
    assert_eq!(titles, ["Pilot", "Episode 2", "Unaired Pilot"]);
    assert_eq!(detail.seasons[0].episode_count, 3);
    let reunion = crate::series::fetch_season_episodes(&brain, 9, 4)
        .await
        .unwrap();
    assert_eq!(reunion.episodes[0].title, "Reunion");
}

#[tokio::test]
async fn a_kodi_file_with_several_episodes_fills_each_of_them() {
    let lib = Library::new(LocalLibraryKind::Series);
    lib.write("Reels/tvshow.nfo", "<tvshow><title>Reels</title></tvshow>");
    lib.video("Reels/Season 01/Reels S01E01E02.mp4");
    lib.write(
        "Reels/Season 01/Reels S01E01E02.nfo",
        "<episodedetails><title>One</title><season>1</season><episode>1</episode></episodedetails>\n\
         <episodedetails><title>Two</title><season>1</season><episode>2</episode></episodedetails>",
    );
    // An `.nfo` that lists one of two episodes doesn't drop the other.
    lib.episode(
        "Reels/Season 01/Reels S01E03E04.mp4",
        "<title>Three</title><season>1</season><episode>3</episode>",
    );
    let brain = lib.open().await;
    let id = show_id(&brain).await;
    let tv = Client::new(&brain).await;
    let season = tv.get(&format!("series/{id}/season/1")).await;
    let titles: Vec<_> = season["episodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["title"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(titles, ["One", "Two", "Three", "Episode 4"]);
}

#[test]
fn the_default_precedence_is_never_written_to_velvet_toml() {
    use config_edit::{LibraryPatch, TomlOp, commit_toml_edit};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("velvet.toml");
    let cfg = config(&dir);
    drop(commit_toml_edit(&path, &[], TomlOp::Add(cfg.clone())).unwrap());
    let text = || fs::read_to_string(&path).unwrap();
    assert!(!text().contains("nfo_precedence"));
    assert!(!toml::to_string(&cfg).unwrap().contains("nfo_precedence"));
    let set = |precedence| {
        let patch = LibraryPatch {
            name: None,
            path: None,
            kind: None,
            enabled: None,
            removable: None,
            sentinel: None,
            nfo_precedence: Some(precedence),
            own_tab: None,
        };
        let op = TomlOp::Patch {
            id: cfg.id.clone(),
            patch,
        };
        commit_toml_edit(&path, &[], op)
            .unwrap()
            .1
            .affected
            .unwrap()
    };
    assert_eq!(
        set(NfoPrecedence::PreferNfo).nfo_precedence,
        NfoPrecedence::PreferNfo
    );
    assert!(text().contains("nfo_precedence = \"prefer_nfo\""));
    set(NfoPrecedence::Fallback);
    assert!(!text().contains("nfo_precedence"));
}

/// A card as TMDb describes it.
fn provider_card(id: &str, title: &str) -> MediaItem {
    let (kind, tmdb) = id.split_once(':').unwrap();
    let mut card: MediaItem = serde_json::from_value(json!({
        "id": id, "kind": kind, "title": title, "overview": "", "genres": [],
        "palette": velvet_proto::AdaptivePalette::default(),
        "ids": {"tmdb": tmdb.parse::<u64>().unwrap()}
    }))
    .unwrap();
    card.poster_path = Some(format!("/api/v1/artwork/poster/{}.webp", "a".repeat(64)));
    card
}

async fn deny(path: &Path, denied: bool) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let mode = if denied { 0 } else { 0o644 };
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    fs::read(path).is_err() == denied
}

#[tokio::test]
async fn details_and_artwork_never_cost_a_file_its_match() {
    let lib = Library::new(LocalLibraryKind::Mixed);
    let film = "Heat (1930)/Heat (1930).mp4";
    let episode = "Reels/Season 01/Reels S01E01.mp4";
    lib.video(film);
    lib.episode(
        episode,
        "<title>One</title><season>1</season><episode>1</episode>\
         <airsbefore_season>2</airsbefore_season>",
    );
    let tmdb = Tmdb::start().await;
    let brain = tmdb.open(&lib).await;
    brain.scan_local_libraries().await.unwrap();
    let matched = async |brain: &BrainState| {
        for path in [film, episode] {
            let file = file_at(brain, path).await;
            assert_eq!((file.tmdb_id, file.match_state), (Some(4584), 1), "{path}");
        }
    };
    matched(&brain).await;
    drop(brain);

    // After a restart, without TMDb and without anything it said before.
    tmdb.down.store(true, Ordering::SeqCst);
    let brain = tmdb.open(&lib).await;
    let before = tmdb.hits();
    lib.write("Heat (1930)/poster.png", png(7));
    lib.write("Heat (1930)/Heat (1930).en.srt", "text");
    lib.write(
        "Heat (1930)/movie.nfo",
        "<movie><title>Heat</title><plot>Two men.</plot><lockdata>true</lockdata>\
         <mpaa>R</mpaa></movie>",
    );
    let details = |extra: &str| {
        let body = format!(
            "<episodedetails><title>One</title><season>1</season><episode>1</episode>{extra}\
             </episodedetails>"
        );
        lib.write("Reels/Season 01/Reels S01E01.nfo", body);
    };
    details("<lockdata>true</lockdata><airsafter_season>1</airsafter_season>");
    brain.scan_local_libraries().await.unwrap();
    matched(&brain).await;
    let heat = file_at(&brain, film).await;
    assert!(heat.art.poster.is_some());
    assert_eq!(heat.certification.as_deref(), Some("R"));
    assert!(heat.nfo.locked);
    let unit = async || {
        let id = file_at(&brain, episode).await.file_id;
        let unit = brain.db.local_units(&id).await.unwrap().remove(0);
        (unit.locked, unit.airs_before_season, unit.airs_after_season)
    };
    assert_eq!(unit().await, (true, None, Some(1)));
    // Only the special's place changes, then only what says so is left.
    details("<lockdata>true</lockdata><airsafter_season>2</airsafter_season>");
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(unit().await, (true, None, Some(2)));
    details("");
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(unit().await, (false, None, None));
    lib.write(
        "Reels/Season 01/Reels S01E01.nfo",
        "<episodedetails><season>1</season><episode>1</episode>\
         <airsafter_season>3</airsafter_season></episodedetails>",
    );
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(unit().await, (false, None, Some(3)));
    // The last trace of the `.nfo` goes with the file.
    fs::remove_file(lib.cfg.path.join("Reels/Season 01/Reels S01E01.nfo")).unwrap();
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(unit().await, (false, None, None));
    matched(&brain).await;
    assert_eq!(tmdb.hits(), before, "nothing had to be looked up");

    // A TVDb id nobody can resolve, and a full rescan, do ask. No answer is no
    // reason to forget the title.
    lib.write(
        "Reels/tvshow.nfo",
        "<tvshow><title>Reels</title><tvdbid>5</tvdbid></tvshow>",
    );
    brain.scan_local_libraries().await.unwrap();
    matched(&brain).await;
    brain.request_local_rescan().await.unwrap();
    matched(&brain).await;
    assert!(tmdb.hits() > before);
}

#[tokio::test]
async fn unreadable_artwork_holds_nothing_else_back() {
    let lib = Library::new(LocalLibraryKind::Series);
    let nfo = |cert: &str| {
        let nfo = format!("<tvshow><title>Reels</title><mpaa>{cert}</mpaa></tvshow>");
        lib.write("Reels/tvshow.nfo", nfo);
    };
    nfo("TV-G");
    lib.write("Reels/poster.png", png(1));
    lib.video("Reels/Season 01/Reels S01E01.mp4");
    lib.write("Reels/Season 01/Reels S01E01-thumb.png", png(2));
    let brain = lib.open().await;
    let before = brain.db.local_shows().await.unwrap().remove(0);
    let still = file_at(&brain, "Reels/Season 01/Reels S01E01.mp4")
        .await
        .art;
    assert!(before.poster_path.is_some() && still.still.is_some());

    let poster = lib.cfg.path.join("Reels/poster.png");
    let thumb = lib.cfg.path.join("Reels/Season 01/Reels S01E01-thumb.png");
    lib.write("Reels/poster.png", png(3));
    lib.write("Reels/Season 01/Reels S01E01-thumb.png", png(4));
    if !deny(&poster, true).await || !deny(&thumb, true).await {
        return; // Running as root: nothing is unreadable.
    }
    nfo("TV-MA");
    lib.video("Reels/Season 01/Reels S01E02.mp4");
    brain.scan_local_libraries().await.unwrap();
    let show = brain.db.local_shows().await.unwrap().remove(0);
    assert_eq!(show.certification.as_deref(), Some("TV-MA"));
    assert_eq!(show.poster_path, before.poster_path);
    for (name, art) in [("S01E01", still), ("S01E02", Default::default())] {
        let file = file_at(&brain, &format!("Reels/Season 01/Reels {name}.mp4")).await;
        assert_eq!(file.local_show_id.as_ref(), Some(&show.show_id), "{name}");
        assert_eq!(file.art, art, "{name}");
    }
    deny(&poster, false).await;
    brain.scan_local_libraries().await.unwrap();
    let show = brain.db.local_shows().await.unwrap().remove(0);
    assert_ne!(show.poster_path, before.poster_path);

    // An id in the folder's name needs no `.nfo` to be right.
    lib.write("Tagged {tmdb-77}/tvshow.nfo", "<tvshow></tvshow>");
    deny(&lib.cfg.path.join("Tagged {tmdb-77}/tvshow.nfo"), true).await;
    lib.video("Tagged {tmdb-77}/Season 01/Tagged S01E01.mp4");
    brain.scan_local_libraries().await.unwrap();
    let tagged = file_at(&brain, "Tagged {tmdb-77}/Season 01/Tagged S01E01.mp4").await;
    assert_eq!((tagged.tmdb_id, tagged.match_state), (Some(77), 1));
}

#[tokio::test]
async fn a_folder_rating_guards_its_files_under_their_own_ids_too() {
    let lib = Library::new(LocalLibraryKind::Series);
    lib.write(
        "Reels/tvshow.nfo",
        "<tvshow><title>Reels</title><mpaa>TV-MA</mpaa></tvshow>",
    );
    lib.episode(
        "Reels/Reels S01E01.mp4",
        "<title>Mild</title><season>1</season><episode>1</episode><mpaa>TV-G</mpaa>",
    );
    let brain = lib.open().await;
    let file = file_at(&brain, "Reels/Reels S01E01.mp4").await;
    let ids = [
        format!("series:{}:1:1", show_id(&brain).await),
        format!("local:{}", file.file_id),
        format!("local:{}", file.uid),
    ];
    for (ceiling, open) in [(MaturityCeiling::Pg, false), (MaturityCeiling::R, true)] {
        let here = Some(vec![lib.cfg.id.clone()]);
        brain
            .db
            .store_profile(&kid(here, Some(ceiling)))
            .await
            .unwrap();
        for id in &ids {
            let check = viewer::scope("profile:kid".into(), brain.check_media(id)).await;
            assert_eq!(check.is_ok(), open, "{id}");
        }
    }
}

#[tokio::test]
async fn a_local_poster_does_not_stand_in_for_asking_tmdb() {
    let lib = Library::new(LocalLibraryKind::Movies);
    lib.video("Film (2000) {tmdb-1}/Film (2000).mp4");
    lib.write("Film (2000) {tmdb-1}/poster.png", png(5));
    let brain = lib.open().await;
    // TMDb's card came without a poster. Asking for its details again also
    // drops artwork whose cached file is gone, which shows that it happened.
    let mut card = provider_card("movie:1", "Film");
    card.poster_path = None;
    card.landscape_path = Some(format!("/api/v1/artwork/landscape/{}.webp", "c".repeat(64)));
    brain.db.upsert_catalog_item(&card).await.unwrap();
    let tv = Client::new(&brain).await;
    let shown = tv.cards("feed/library:all?page=1").await.remove(0);
    assert!(shown.poster_path.is_some(), "the local one");
    assert_eq!(shown.landscape_path, None);
}

#[tokio::test]
async fn home_describes_every_card_as_the_library_says_now() {
    let lib = Library::new(LocalLibraryKind::Series);
    lib.write(
        "Series/tvshow.nfo",
        "<tvshow><title>Local Name</title><tmdbid>9</tmdbid></tvshow>",
    );
    lib.video("Series/Season 01/Series S01E01.mp4");
    let brain = lib.open().await;
    for id in ["series:9", "anime:9"] {
        let card = provider_card(id, "TMDb Name");
        brain.db.upsert_catalog_item(&card).await.unwrap();
    }
    let progress = WatchProgress {
        media_id: "series:9".into(),
        kind: MediaKind::Series,
        title: "Series".into(),
        season: Some(1),
        episode: Some(1),
        position_secs: 60.0,
        duration_secs: Some(480.0),
        percent: 12.5,
        watched: false,
        last_played: chrono::Utc::now(),
    };
    brain.db.upsert_watch_progress(&progress).await.unwrap();
    let tv = Client::new(&brain).await;
    let continuing = async || {
        let home = tv.get("home").await;
        let rails = home["rails"].as_array().unwrap().clone();
        let cards: Vec<_> = rails
            .iter()
            .flat_map(|rail| rail["items"].as_array().unwrap())
            .filter(|card| card["ids"]["tmdb"] == 9)
            .map(|card| card["title"].clone())
            .collect();
        assert!(!cards.is_empty(), "{home}");
        cards
    };
    assert!(continuing().await.iter().all(|title| title == "TMDb Name"));
    // Only the configuration changes, nothing in the database. The cached page
    // goes with it all the same.
    assert!(brain.home_payload.lock().unwrap().is_some());
    {
        let mut live = brain.local.libraries.write().unwrap();
        live.configs[0].nfo_precedence = NfoPrecedence::PreferNfo;
        live.generation += 1;
    }
    assert!(continuing().await.iter().all(|title| title == "Local Name"));

    let mut cards = ["series:9", "anime:9", "series:9"].map(|id| provider_card(id, "TMDb Name"));
    brain.overlay_local_nfo_for_viewer(&mut cards).await;
    assert!(cards.iter().all(|card| card.title == "Local Name"));
}

#[tokio::test]
async fn a_disabled_library_takes_its_shows_out_of_search_and_recall() {
    let lib = looney_tunes();
    let brain = lib.open().await;
    let media = format!("series:{}", show_id(&brain).await);
    let tv = Client::new(&brain).await;
    let recalled = async || {
        let body = tv.get("recall?q=looney").await;
        let works: Vec<MediaItem> = serde_json::from_value(body["works"].clone()).unwrap();
        works
            .into_iter()
            .map(|c| (c.id, c.watched))
            .collect::<Vec<_>>()
    };
    // The same single card before and after its history gets a work of its own.
    assert_eq!(recalled().await, [(media.clone(), false)]);
    let mark = json!({"media_id": media, "kind": "series", "title": "Looney Tunes",
                      "watched": true, "scope": "season", "season": 1930});
    tv.post("watched", mark).await;
    let receipt = brain.db.resolve_legacy_media_id(&media).await.unwrap();
    assert!(receipt.is_some());
    assert_eq!(recalled().await, [(media.clone(), false)]);
    assert_eq!(ids(&tv.cards("search?q=looney").await), [media.as_str()]);

    let mut disabled = lib.cfg.clone();
    disabled.enabled = false;
    brain
        .commit_live_library_transition(vec![disabled], None)
        .await
        .unwrap();
    assert!(!brain.has_local_libraries());
    assert!(recalled().await.is_empty());
    assert!(tv.cards("search?q=looney").await.is_empty());
    let (status, body) = tv
        .call(Method::GET, &format!("series/{}", &media[7..]), None)
        .await;
    assert_eq!(status, 404);
    assert!(!body["hint"].as_str().unwrap().contains("TMDb"), "{body}");
}

#[tokio::test]
async fn a_queued_play_is_refused_once_the_file_is_another_show() {
    let lib = Library::new(LocalLibraryKind::Series);
    let nfo = |tmdb: u8| format!("<tvshow><title>Reels</title><tmdbid>{tmdb}</tmdbid></tvshow>");
    lib.write("Reels/tvshow.nfo", nfo(9));
    lib.video("Reels/Reels S01E01.mp4");
    let brain = lib.open().await;
    let tv = Client::new(&brain).await;
    let ask = |media: &str| {
        json!({"media_id": media, "kind": "series", "title": "Reels",
                                   "season": 1, "episode": 1, "ids": {}})
    };
    let found = tv.post("streams/resolve", ask("series:9")).await;
    let queued = found["auto_play"].clone();
    assert!(queued.is_object(), "{found}");
    let play = async |media: &str| {
        let mut body = ask(media);
        body["stream_id"] = queued["id"].clone();
        body["info_hash"] = queued["info_hash"].clone();
        body["candidate"] = queued.clone();
        tv.call(Method::POST, "streams/play", Some(body)).await.0
    };
    assert_eq!(play("series:9").await, 200);
    lib.write("Reels/tvshow.nfo", nfo(10));
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(play("series:9").await, 409);
    assert_eq!(play("series:10").await, 200);

    // Matched by the other catalog's id now. Nothing says it is the same show...
    let imdb = "<tvshow><title>Reels</title><imdbid>tt0000077</imdbid></tvshow>";
    lib.write("Reels/tvshow.nfo", imdb);
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(play("series:10").await, 409);
    lib.write("Reels/tvshow.nfo", nfo(10));
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(play("series:tt0000077").await, 409);
    // ...until something does.
    let show = velvet_db::imdb::ImdbKind::Show;
    let known = brain.db.remember_imdb_title(show, "tt0000077", 10);
    known.await.unwrap();
    assert_eq!(play("series:tt0000077").await, 200);
    lib.write("Reels/tvshow.nfo", imdb);
    brain.scan_local_libraries().await.unwrap();
    assert_eq!(play("series:10").await, 200);
}

#[tokio::test]
async fn every_episode_an_nfo_lists_plays_whatever_the_file_is_called() {
    let lib = Library::new(LocalLibraryKind::Series);
    lib.write("Reels/tvshow.nfo", "<tvshow><title>Reels</title></tvshow>");
    lib.video("Reels/Reels S01E01.mp4");
    let block = |n: u8, mins: u8| {
        format!(
            "<episodedetails><title>Part {n}</title><season>1</season><episode>{n}</episode>\
             <runtime>{mins}</runtime></episodedetails>"
        )
    };
    lib.write("Reels/Reels S01E01.nfo", block(1, 7) + &block(2, 22));
    let brain = lib.open().await;
    let id = show_id(&brain).await;
    let tv = Client::new(&brain).await;
    let season = tv.get(&format!("series/{id}/season/1")).await;
    let runtimes: Vec<_> = season["episodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|ep| ep["runtime_mins"].as_u64().unwrap())
        .collect();
    assert_eq!(runtimes, [7, 22]);
    for (episode, found) in [(1, 1), (2, 1), (3, 0)] {
        let ask = json!({"media_id": format!("series:{id}"), "kind": "series", "title": "Reels",
                         "season": 1, "episode": episode, "ids": {}});
        let play = tv.post("streams/resolve", ask).await;
        let candidates = play["candidates"].as_array().unwrap();
        assert_eq!(candidates.len(), found, "episode {episode}");
    }
}

#[tokio::test]
async fn a_season_is_marked_as_it_is_listed() {
    let lib = Library::new(LocalLibraryKind::Series);
    lib.write(
        "Series/tvshow.nfo",
        "<tvshow><title>Series</title><tmdbid>9</tmdbid></tvshow>",
    );
    for (s, e, aired) in [
        (1, 3, ""),
        (1, 4, "<aired>2999-01-01</aired>"),
        (4, 1, ""),
        (4, 2, "<aired>2999-01-01</aired>"),
    ] {
        lib.episode(
            &format!("Series/Season 0{s}/Series S0{s}E0{e}.mp4"),
            &format!("<title>Own</title><season>{s}</season><episode>{e}</episode>{aired}"),
        );
    }
    let brain = lib.open().await;
    let page = json!({"name": "Season 1", "episodes": [
        {"season_number": 1, "episode_number": 1, "name": "Pilot", "air_date": "2001-01-01"},
        {"season_number": 1, "episode_number": 2, "name": "Later", "air_date": "2999-01-08"},
        {"season_number": 1, "episode_number": 5, "name": "Undated"},
    ]});
    brain
        .db
        .kv_set("tmdb:tv:9:s:1", &page.to_string())
        .await
        .unwrap();
    let tv = Client::new(&brain).await;
    let mark = async |season: u8| {
        let mark = json!({"media_id": "series:9", "kind": "series", "title": "Series",
                          "watched": true, "scope": "season", "season": season});
        tv.post("watched", mark).await;
        let mut marked: Vec<_> = brain
            .db
            .series_watch_progress(9)
            .await
            .unwrap()
            .into_iter()
            .filter(|p| p.season == Some(season.into()) && p.watched)
            .filter_map(|p| p.episode)
            .collect();
        marked.sort_unstable();
        marked
    };
    // Without a key only the household's own copies are listed.
    assert_eq!(mark(4).await, [1]);
    brain
        .update_secret_slot("tmdb", Some("test-tmdb-v3-key".into()), false)
        .unwrap();
    assert_eq!(mark(1).await, [1, 3]);
}

#[tokio::test]
async fn only_artwork_somebody_shows_is_kept_and_a_full_disk_is_not_a_bad_image() {
    let lib = Library::new(LocalLibraryKind::Mixed);
    lib.video("Film (2000)/Film (2000).mp4");
    let mut broken = png(1);
    broken.truncate(broken.len() / 2);
    lib.write("Film (2000)/Film (2000)-thumb.png", broken);
    // The cache can't be written: a file is where its directory belongs.
    let cache = lib.dir.path().join("data/artwork");
    fs::create_dir_all(cache.parent().unwrap()).unwrap();
    let brain = lib.open().await;
    let blobs = async || {
        let prefix = "artwork:local:";
        brain.db.kv_keys_with_prefix(prefix).await.unwrap()
    };
    // A film shows no still, so nobody even looks whether it decodes.
    assert!(blobs().await.is_empty());
    assert!(brain.local.unusable_art.lock().unwrap().is_empty());

    let _ = fs::remove_dir_all(&cache);
    fs::write(&cache, "").unwrap();
    lib.write("Film (2000)/poster.png", png(2));
    brain.scan_local_libraries().await.unwrap();
    let poster = file_at(&brain, "Film (2000)/Film (2000).mp4")
        .await
        .art
        .poster;
    let poster = poster.expect("the image is fine");
    assert!(!art_file(&brain, &poster).exists());
    fs::remove_file(&cache).unwrap();
    brain.scan_local_libraries().await.unwrap();
    assert!(art_file(&brain, &poster).is_file());
    assert_eq!(blobs().await.len(), 1);
    let index = format!("local-art-index:{}", lib.cfg.id);
    assert!(brain.db.kv_get(&index).await.unwrap().is_some());

    // Removing the library is enough. No later scan has to clean up.
    brain
        .commit_live_library_transition(vec![], None)
        .await
        .unwrap();
    assert!(!art_file(&brain, &poster).exists());
    assert!(blobs().await.is_empty());
    assert_eq!(brain.db.kv_get(&index).await.unwrap(), None);
}

#[tokio::test]
async fn a_show_tmdb_has_not_described_yet_is_called_what_its_folder_says() {
    let lib = Library::new(LocalLibraryKind::Series);
    let nfo = "<tvshow><title>The Real Name</title><year>1987</year></tvshow>";
    lib.write("rls-x264 {tmdb-9}/tvshow.nfo", nfo);
    lib.video("rls-x264 {tmdb-9}/Season 01/rls S01E01.mp4");
    let brain = lib.open().await;
    let tv = Client::new(&brain).await;
    for path in ["feed/library:tv?page=1", "search?q=real%20name"] {
        let cards = tv.cards(path).await;
        assert_eq!(ids(&cards), ["series:9"], "{path}");
        assert_eq!(
            (cards[0].title.as_str(), cards[0].year),
            ("The Real Name", Some(1987)),
            "{path}"
        );
    }
    let name = async || {
        file_at(&brain, "rls-x264 {tmdb-9}/Season 01/rls S01E01.mp4")
            .await
            .title
    };
    assert_eq!(name().await, "The Real Name");
    fs::remove_file(lib.cfg.path.join("rls-x264 {tmdb-9}/tvshow.nfo")).unwrap();
    brain.scan_local_libraries().await.unwrap();
    assert_ne!(name().await, "The Real Name");
}

#[tokio::test]
async fn a_film_s_own_year_beats_the_one_in_its_name() {
    let lib = Library::new(LocalLibraryKind::Movies);
    lib.video("Film (2000)/Film (2000).mp4");
    lib.write(
        "Film (2000)/movie.nfo",
        "<movie><tmdbid>1</tmdbid><year>1999</year><lockdata>true</lockdata></movie>",
    );
    let brain = lib.open().await;
    let mut card = provider_card("movie:1", "Film");
    card.year = Some(2001);
    brain
        .overlay_local_nfo_for_viewer(std::slice::from_mut(&mut card))
        .await;
    assert_eq!(card.year, Some(1999));
}

#[tokio::test]
async fn anime_shows_answer_under_their_own_id_and_have_no_release_to_follow() {
    let lib = Library::new(LocalLibraryKind::Anime);
    lib.write("Reels/tvshow.nfo", "<tvshow><title>Reels</title></tvshow>");
    lib.video("Reels/Season 01/Reels S01E01.mp4");
    let brain = lib.open().await;
    let id = show_id(&brain).await;
    let media = format!("anime:{id}");
    let tv = Client::new(&brain).await;
    assert_eq!(tv.get(&format!("series/{id}")).await["item"]["id"], media);
    let season = tv.get(&format!("series/{id}/season/1")).await;
    assert_eq!(season["media_id"], media);
    let follow = json!({"mode": "copy", "kind": "anime", "media_id": media, "title": "Reels"});
    let (status, body) = tv.call(Method::POST, "radar", Some(follow)).await;
    assert_eq!(status, 400, "{body}");
    assert!(!brain.db.is_saved(&media, None));
}

#[tokio::test]
async fn an_outage_marks_no_more_than_the_season_shows() {
    use velvet_db::adapters::{AdapterItem, AdapterItemUpdate, AdapterScope, AdapterUnit};
    let lib = Library::new(LocalLibraryKind::Series);
    lib.video("Series {tmdb-9}/Season 04/Series S04E01.mp4");
    // Nobody answers at this address.
    let brain = lib
        .restart(vec![lib.cfg.clone()], Some("http://127.0.0.1:9"))
        .await;
    brain.scan_local_libraries().await.unwrap();
    brain
        .update_secret_slot("tmdb", Some("test-tmdb-v3-key".into()), false)
        .unwrap();
    // A media server has another episode of it.
    let secret = velvet_plugins::AdapterSecret {
        url: "https://fixture.invalid".into(),
        enabled: true,
        ..Default::default()
    };
    let scope = AdapterScope {
        adapter_id: "den".into(),
        kind: secret.kind.as_str().into(),
        server_id: None,
        server_name: None,
        server_version: None,
        status: "ok".into(),
        last_sync_at: None,
        sync_ms: None,
        item_count: 0,
        matched_count: 0,
        unmatched_count: 0,
        libraries: vec![],
        library_entries: vec![],
        last_error: None,
        scope_key: String::new(),
    };
    let update = AdapterItemUpdate {
        item: AdapterItem {
            videos: Vec::new(),
            item_uid: "adp:den:1".into(),
            adapter_id: "den".into(),
            upstream_id: "1".into(),
            parent_upstream_id: None,
            media_kind: "series".into(),
            title: "Series".into(),
            norm_title: "series".into(),
            year: None,
            overview: String::new(),
            genres: vec![],
            runtime_mins: None,
            tmdb_id: Some(9),
            imdb_id: None,
            tvdb_id: None,
            work_id: None,
            match_state: 1,
            poster_path: None,
            backdrop_path: None,
            landscape_path: None,
            clearlogo_path: None,
            poster_has_title: true,
            art_tag: None,
            date_added: None,
            missing_since: None,
            certification: None,
            library_keys: vec![],
        },
        units: vec![AdapterUnit {
            season: 4,
            episode: 7,
            abs_episode: None,
        }],
        variants: vec![],
    };
    let configs = [("den".to_owned(), secret)].into();
    brain.adapters.replace_configs(&configs);
    let seen = ["adp:den:1".to_owned()].into();
    brain
        .db
        .publish_adapter_sync(&scope, &[update], &seen, &Default::default(), true)
        .await
        .unwrap();
    let today = chrono::Utc::now().date_naive();
    let listed = async || {
        let shown = crate::series::fetch_season_episodes(&brain, 9, 4).await;
        let shown: Vec<_> = shown.unwrap().episodes.iter().map(|e| e.episode).collect();
        let marked = crate::series::aired_season_episodes(&brain, 9, 4, today).await;
        (shown, marked.unwrap())
    };
    assert_eq!(listed().await, (vec![1], vec![1]));
    // Without a key the media server's episodes are on the list, and marked.
    brain.update_secret_slot("tmdb", None, false).unwrap();
    brain.adapters.replace_configs(&configs);
    assert_eq!(listed().await, (vec![1, 7], vec![1, 7]));
}

#[tokio::test]
async fn a_renumbered_episode_moves_to_the_cour_it_is_in_now() {
    use velvet_proto::works::{AliasSpan, EntityAlias, EntityKind, WorkDomain, WorkRecord};
    let lib = Library::new(LocalLibraryKind::Anime);
    let path = "Story {tmdb-4321}/Season 01/Story S01E02.mp4";
    lib.video(path);
    let brain = lib.open().await;
    let mut cours = Vec::new();
    for start in [1, 13] {
        let cour = WorkRecord::new(EntityKind::Cour, WorkDomain::Anime, "Story");
        let work = brain.db.create_work(&cour).await.unwrap();
        let mut alias = EntityAlias::new("tmdb", "tv", "4321", work);
        alias.span = Some(AliasSpan {
            season: Some(1),
            ep_start: Some(start),
            ep_end: Some(start + 11),
            work_ep_start: Some(1),
        });
        brain.db.upsert_alias(&alias).await.unwrap();
        cours.push(work);
    }
    brain.request_local_rescan().await.unwrap();
    assert_eq!(file_at(&brain, path).await.work_id, Some(cours[0]));
    lib.write(
        &path.replace(".mp4", ".nfo"),
        "<episodedetails><title>Late</title><season>1</season><episode>14</episode>\
         <lockdata>true</lockdata></episodedetails>",
    );
    brain.scan_local_libraries().await.unwrap();
    let file = file_at(&brain, path).await;
    assert_eq!((file.tmdb_id, file.work_id), (Some(4321), Some(cours[1])));
}

#[tokio::test]
async fn a_library_deleted_from_velvet_toml_leaves_nothing_behind() {
    let lib = Library::new(LocalLibraryKind::Anime);
    lib.write("Reels/tvshow.nfo", "<tvshow><title>Reels</title></tvshow>");
    lib.write("Reels/poster.png", png(3));
    lib.video("Reels/Season 01/Reels S01E01.mp4");
    let brain = lib.open().await;
    let show = brain.db.local_shows().await.unwrap().remove(0);
    let poster = art_file(&brain, show.poster_path.as_deref().unwrap());
    assert!(poster.is_file());
    let mark = json!({"media_id": show.media_id(), "kind": "anime", "title": "Reels",
                      "watched": true, "scope": "season", "season": 1});
    Client::new(&brain).await.post("watched", mark).await;
    let media = show.media_id();
    let receipt = brain.db.resolve_legacy_media_id(&media).await.unwrap();
    assert!(receipt.is_some());

    // What a start does once the library is gone from the file.
    let index = format!("local-art-index:{}", lib.cfg.id);
    assert!(brain.db.kv_get(&index).await.unwrap().is_some());
    reconcile_local_libraries_on_startup(&brain.db, &[])
        .await
        .unwrap();
    brain.initialize().await.unwrap();
    assert!(!poster.exists());
    assert_eq!(brain.db.kv_get(&index).await.unwrap(), None);
    // Its history stays, but no card can open it any more.
    let recalled = crate::connections::recall(&brain, "reels", None).await;
    assert!(recalled.works.is_empty(), "{:?}", ids(&recalled.works));
}

#[tokio::test]
async fn inline_specials_merge_local_seasons_and_resume_past_an_early_special() {
    use crate::series::{ensure_air_ledger_from_cache, stamp_title_watched};
    let lib = Library::new(LocalLibraryKind::Series);
    lib.write(
        "Show/tvshow.nfo",
        "<tvshow><title>Show</title><tmdbid>9</tmdbid><imdbid>tt0000009</imdbid></tvshow>",
    );
    for (s, e, tag) in [
        (0, 1, "<airsafter_season>1</airsafter_season>"),
        (0, 2, "<airsbefore_season>4</airsbefore_season>"),
        (3, 1, ""),
        (3, 2, "<title>Bonus</title>"),
        (4, 1, ""),
    ] {
        lib.episode(
            &format!("Show/Show S{s:02}E{e:02}.mp4"),
            &format!("<season>{s}</season><episode>{e}</episode>{tag}"),
        );
    }
    lib.video("Show/Show S03E40.mp4");
    let brain = lib.open().await;
    assert_eq!(
        brain.db.local_imdb_episodes("tt0000009").unwrap().len(),
        brain.db.local_tmdb_episodes(9).unwrap().len()
    );
    let now = chrono::Utc::now();
    let progress = |season, episode, seconds| WatchProgress {
        media_id: "series:9".into(),
        kind: MediaKind::Series,
        title: "Show".into(),
        season: Some(season),
        episode: Some(episode),
        watched: true,
        percent: 100.,
        position_secs: 900.,
        duration_secs: Some(900.),
        last_played: now - chrono::Duration::seconds(seconds),
    };
    let mut card: MediaItem = serde_json::from_value(
        json!({"id":"series:9","kind":"series","title":"Show","overview":"","genres":[],
        "palette":velvet_proto::AdaptivePalette::default(),"ids":{"tmdb":9}}),
    )
    .unwrap();
    let record = async |s, e, t| {
        brain
            .db
            .upsert_watch_progress(&progress(s, e, t))
            .await
            .unwrap()
    };
    let next = async || {
        brain
            .db
            .continue_watching_items_with(|show| {
                brain.resolve_up_next(show, now.date_naive(), None)
            })
            .await
            .unwrap()
            .into_iter()
            .next()
            .and_then(|item| item.up_next)
            .map(|n| (n.season, n.episode, n.display_season))
    };
    // Local files alone cannot certify that an entire TMDb show is finished.
    viewer::scope("viewer:cold".into(), async {
        record(4, 1, 1).await;
        card.progress = Some(progress(4, 1, 1));
        stamp_title_watched(&brain, std::slice::from_mut(&mut card));
        assert!(!card.watched);
    })
    .await;
    let seasons: Vec<_> = (1..=3)
        .map(|s| json!({"season_number":s,"episode_count":1}))
        .collect();
    brain
        .db
        .kv_set(
            "tmdb:tv:9",
            &json!({"id":9,"status":"Ended","seasons":seasons}).to_string(),
        )
        .await
        .unwrap();
    for s in 1..=3 {
        brain
            .db
            .kv_set(
                &format!("tmdb:tv:9:s:{s}"),
                &json!({"episodes":[
            {"season_number":s,"episode_number":1,"name":"E1","air_date":"2000-01-01"}]})
                .to_string(),
            )
            .await
            .unwrap();
    }
    assert!(ensure_air_ledger_from_cache(&brain, 9, 1).await);
    record(2, 1, 30).await;
    // Locally owned episodes still wait for the provider page.
    assert_eq!(next().await, None);
    viewer::scope("viewer:unloaded".into(), async {
        record(3, 1, 1).await;
        assert_eq!(next().await, None);
    })
    .await;
    record(0, 1, 20).await;
    assert_eq!(
        brain
            .db
            .watched_series_candidates()
            .await
            .unwrap()
            .iter()
            .map(|c| c.1)
            .collect::<Vec<_>>(),
        [1, 2]
    );
    card.progress = Some(progress(0, 1, 20));
    stamp_title_watched(&brain, std::slice::from_mut(&mut card));
    assert!(!card.watched);
    assert!(ensure_air_ledger_from_cache(&brain, 9, 2).await);
    assert_eq!(next().await, Some((3, 1, None)));
    let rows = [progress(2, 1, 30)];
    let pick = crate::series::continuation(
        &brain,
        velvet_db::ShowRef::Tmdb(9),
        &rows,
        now.date_naive(),
        None,
    )
    .next
    .unwrap();
    assert_eq!(
        pick.air_timestamp.unwrap().to_rfc3339(),
        "2000-01-01T00:00:00+00:00"
    );
    record(3, 1, 15).await;
    assert_eq!(next().await, Some((3, 2, None)));
    record(3, 2, 10).await;
    assert_eq!(next().await, Some((0, 2, Some(4))));
    record(0, 2, 10).await;
    assert_eq!(next().await, Some((4, 1, None)));
    // The tied special is displayed after S03E02, so warm its host.
    assert_eq!(brain.db.watched_series_candidates().await.unwrap()[0].1, 4);
}

#[tokio::test]
async fn inline_specials_imdb_inventory_supports_canonical_edits_and_continuation() {
    let lib = Library::new(LocalLibraryKind::Series);
    lib.write(
        "Show/tvshow.nfo",
        "<tvshow><title>Show</title><imdbid>tt0000009</imdbid></tvshow>",
    );
    for (s, tag) in [
        (0, "<airsbefore_season>2</airsbefore_season>"),
        (1, ""),
        (2, ""),
    ] {
        lib.episode(
            &format!("Show/Show S{s:02}E01.mp4"),
            &format!("<season>{s}</season><episode>1</episode>{tag}"),
        );
    }
    let brain = lib.open().await;
    brain
        .db
        .kv_set("cinemeta:series:tt0000009", "[]")
        .await
        .unwrap();
    let show = crate::series::ShowId::Imdb("tt0000009".into());
    let eps = crate::series::fetch_show_season(&brain, &show, 0, false)
        .await
        .unwrap();
    assert_eq!(eps.episodes[0].season, 0);
    let tv = Client::new(&brain).await;
    for (s, expected) in [(1, (0, Some(2))), (0, (2, None))] {
        let result=tv.post("watched",json!({"media_id":"series:tt0000009","kind":"series","title":"Show","watched":true,"scope":"season","season":s})).await;
        assert_eq!(result["updated"], 1);
        let shelf = brain
            .db
            .continue_watching_items_with(|show| {
                brain.resolve_up_next(show, chrono::Utc::now().date_naive(), None)
            })
            .await
            .unwrap();
        let n = shelf[0].up_next.as_ref().unwrap();
        assert_eq!((n.season, n.display_season), expected);
    }
}

#[tokio::test]
async fn inline_specials_use_the_anime_threshold_on_both_endpoints() {
    let lib = Library::new(LocalLibraryKind::Anime);
    lib.write("Show/tvshow.nfo", "<tvshow><title>Show</title></tvshow>");
    lib.video("Show/Show S01E01.mp4");
    lib.episode(
        "Show/Show S00E01.mp4",
        "<season>0</season><episode>1</episode><airsbefore_season>1</airsbefore_season>",
    );
    let brain = lib.open().await;
    let id = show_id(&brain).await;
    brain
        .db
        .upsert_watch_progress(&WatchProgress {
            media_id: format!("series:{id}"),
            kind: MediaKind::Series,
            title: "Show".into(),
            season: Some(0),
            episode: Some(1),
            percent: 89.,
            watched: false,
            position_secs: 890.,
            duration_secs: Some(1000.),
            last_played: chrono::Utc::now(),
        })
        .await
        .unwrap();
    let tv = Client::new(&brain).await;
    for path in ["", "/season/1"] {
        let result = tv
            .get(&format!("series/{id}{path}?inline_specials=1"))
            .await;
        assert_eq!(result["episodes"][0]["progress"]["watched"], true);
    }
}

#[tokio::test]
async fn inline_specials_undated_provider_episode_uses_future_local_air_date() {
    let lib = Library::new(LocalLibraryKind::Series);
    lib.write(
        "Show/tvshow.nfo",
        "<tvshow><title>Show</title><tmdbid>9</tmdbid></tvshow>",
    );
    lib.episode(
        "Show/Show S01E02.mp4",
        "<season>1</season><episode>2</episode><aired>2030-02-01</aired>",
    );
    let brain = lib.open().await;
    brain
        .db
        .kv_set(
            "tmdb:tv:9",
            &json!({"id":9,"seasons":[{"season_number":1,"episode_count":2}]}).to_string(),
        )
        .await
        .unwrap();
    brain
        .db
        .kv_set(
            "tmdb:tv:9:s:1",
            &json!({"episodes":[{"episode_number":1},{"episode_number":2}]}).to_string(),
        )
        .await
        .unwrap();
    assert!(crate::series::ensure_air_ledger_from_cache(&brain, 9, 1).await);
    let rows = [WatchProgress {
        media_id: "series:9".into(),
        kind: MediaKind::Series,
        title: "Show".into(),
        season: Some(1),
        episode: Some(1),
        watched: true,
        percent: 100.,
        position_secs: 900.,
        duration_secs: Some(900.),
        last_played: chrono::Utc::now(),
    }];
    let pick = |day: &str| {
        crate::series::continuation(
            &brain,
            velvet_db::ShowRef::Tmdb(9),
            &rows,
            day.parse().unwrap(),
            None,
        )
        .next
    };
    assert!(pick("2030-01-31").is_none());
    assert_eq!(pick("2030-02-01").unwrap().episode, 2);
}

/// `<tag>`s are the user's alone. Genres give way to the catalog's only where
/// its library says so, and then they join them.
#[tokio::test]
async fn nfo_labels_survive_the_catalog_and_follow_the_file() {
    let lib = Library::new(LocalLibraryKind::Mixed);
    lib.video("Film (2001)/Film (2001).mp4");
    let film = |extra: &str| {
        format!(
            "<movie><title>Film</title><tmdbid>5</tmdbid><lockdata>false</lockdata>\
             <genre>Cozy</genre><country>France</country>{extra}</movie>"
        )
    };
    lib.write("Film (2001)/movie.nfo", film("<tag>Date Night</tag>"));
    // No title: nothing but its labels to say, and no row of its own.
    lib.video("Show/Season 1/Show S01E01.mp4");
    lib.write(
        "Show/tvshow.nfo",
        "<tvshow><tmdbid>9</tmdbid><lockdata>true</lockdata>\
         <tag>Background</tag><genre>Slapstick</genre></tvshow>",
    );
    let brain = lib.open().await;
    for (id, kind, tmdb) in [("movie:5", "movie", 5), ("series:9", "series", 9)] {
        let card: MediaItem = serde_json::from_value(json!({
            "id": id, "kind": kind, "title": "From TMDb", "ids": {"tmdb": tmdb},
            "overview": "Provider.", "genres": ["Drama"],
            "palette": velvet_proto::AdaptivePalette::default(),
            "poster_path": format!("/api/v1/artwork/poster/{}.webp", "a".repeat(64)),
        }))
        .unwrap();
        brain.db.upsert_catalog_item(&card).await.unwrap();
    }
    let tv = Client::new(&brain).await;
    let found = async |query: &str| -> Vec<String> {
        let mut found: Vec<_> = tv
            .cards(&format!("feed/library:all?{query}"))
            .await
            .into_iter()
            .map(|card| card.id)
            .collect();
        found.sort();
        found
    };
    for round in 0..2 {
        assert_eq!(found("tag=date%20night").await, ["movie:5"], "{round}");
        assert_eq!(found("tag=Background").await, ["series:9"]);
        assert_eq!(found("genre=cozy").await, ["movie:5"]);
        // The locked show is Slapstick, whatever TMDb calls it.
        assert_eq!(found("genre=Slapstick").await, ["series:9"]);
        assert_eq!(found("genre=Drama").await, ["movie:5"]);
        let facets = tv.get("library/facets").await;
        assert_eq!(facets["tags"], json!(["Background", "Date Night"]));
        assert_eq!(facets["genres"], json!(["Cozy", "Drama", "Slapstick"]));
        // The card itself stays the catalog's.
        let cards = tv.cards("feed/library:movies").await;
        assert_eq!(cards[0].genres, ["Drama"]);
        // An unchanged scan keeps everything as it was.
        brain.scan_local_libraries().await.unwrap();
    }
    let file = file_at(&brain, "Film (2001)/Film (2001).mp4").await;
    assert_eq!(file.nfo.countries, ["France"]);

    // Editing a label touches nothing else about the match.
    lib.write("Film (2001)/movie.nfo", film("<tag>Rainy Day</tag>"));
    brain.scan_local_libraries().await.unwrap();
    let edited = file_at(&brain, "Film (2001)/Film (2001).mp4").await;
    assert_eq!(edited.nfo.tags, ["Rainy Day"]);
    assert_eq!((edited.uid, edited.tmdb_id), (file.uid, file.tmdb_id));
    assert!(found("tag=Date%20Night").await.is_empty());
    fs::remove_file(lib.cfg.path.join("Show/tvshow.nfo")).unwrap();
    brain.scan_local_libraries().await.unwrap();
    let facets = tv.get("library/facets?section=all").await;
    assert_eq!(facets["tags"], json!(["Rainy Day"]));
}
