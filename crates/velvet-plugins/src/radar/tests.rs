use std::sync::atomic::{AtomicUsize, Ordering};

use futures::future::BoxFuture;
use velvet_proto::ExternalIds;

use super::*;
use crate::{
    CallContext, HostContext, HttpTransport, OutboundResponse, SecretConfig, plugin_store_limits,
};

const MOVIE: &str = "https://torrentio.strem.fun/qualityfilter=scr,cam/stream/movie/tt0133093.json";
const RSS_URL: &str = "https://nyaa.si/?page=rss&c=1_2&f=0&q=Example%2008";
const SECRET: &str = "fixture-secret-1234";

fn movie() -> ScrapeTarget {
    ScrapeTarget::new(
        &ExternalIds {
            imdb: Some("tt0133093".into()),
            ..Default::default()
        },
        MediaKind::Movie,
        "Example",
        None,
        None,
        None,
    )
}

fn anime() -> ScrapeTarget {
    let mut target = ScrapeTarget::new(
        &ExternalIds::default(),
        MediaKind::Anime,
        "Example",
        None,
        None,
        None,
    );
    target.relative_episode = Some(8);
    target
}

fn info(id: &str, host: &str, abi: &str) -> LoadedPluginInfo {
    LoadedPluginInfo {
        id: id.into(),
        name: id.into(),
        version: String::new(),
        path: format!("plugins/{id}.component.wasm").into(),
        roles: vec!["scraper".into()],
        abi: abi.into(),
        allowed_hosts: vec![host.into()],
    }
}

fn torrentio() -> LoadedPluginInfo {
    info("torrentio", "torrentio.strem.fun", "0.1")
}

#[test]
fn only_approved_applicable_scrapers_need_an_identity() {
    let mut film = movie();
    film.ids.tmdb = Some(603);
    film.ids.imdb = None;
    let unrelated = [
        info("torrentio", "other.example", "0.1"),
        info("nyaa", "nyaa.si", "0.2"),
        info("seadex", "seadex.moe", "0.2"),
    ];
    let (_, missing) = Plan::for_scrapers(&film, unrelated.iter());
    assert!(!missing);
    let (plan, missing) = Plan::for_scrapers(&anime(), unrelated.iter());
    assert!(missing && plan.is_none(), "no title-only searches");
    for scraper in [
        torrentio(),
        info("comet", "comet.elfhosted.com", "0.1"),
        info("torz", "stremthru.13377001.xyz", "0.1"),
    ] {
        let (plan, missing) = Plan::for_scrapers(&film, std::iter::once(&scraper));
        assert!(missing);
        assert!(plan.unwrap().permit(&scraper).is_none());
        let (plan, missing) = Plan::for_scrapers(&movie(), std::iter::once(&scraper));
        assert!(!missing);
        assert!(plan.unwrap().permit(&scraper).is_some());
    }
}

#[test]
fn a_claimed_scraper_id_is_insufficient() {
    let plan = Plan::new(&movie()).unwrap();
    let mut renamed = torrentio();
    renamed.path = "copy.component.wasm".into();
    let mut extra = torrentio();
    extra.allowed_hosts.push("other.example".into());
    let mut wrong_role = torrentio();
    wrong_role.roles = vec!["debrid".into()];
    for guest in [
        renamed,
        extra,
        wrong_role,
        info("torrentio", "*.strem.fun", "0.1"),
        info("torrentio", "torrentio.strem.fun", "0.2"),
        info("torrentio", "other.example", "0.1"),
        info("aiostreams", "torrentio.strem.fun", "0.1"),
        info("nyaa", "nyaa.si", "0.2"),
    ] {
        assert!(plan.permit(&guest).is_none(), "{guest:?}");
    }
}

#[test]
fn malformed_ids_and_ambiguous_episodes_never_start_a_scrape() {
    for id in [
        "",
        "tt",
        "tt1:2:3",
        "tt1/../play",
        "tt1%2f",
        "tt1?",
        " tt1",
        "tt1\n",
        "tt1234567890123",
        "tt１２３",
    ] {
        let mut target = movie();
        target.ids.imdb = Some(id.into());
        assert!(Plan::new(&target).is_none(), "{id:?}");
    }
    for (kind, season, episode) in [
        (MediaKind::Movie, Some(1), None),
        (MediaKind::Movie, None, Some(2)),
        (MediaKind::Series, Some(1), None),
        (MediaKind::Series, Some(1), Some(0)),
        (MediaKind::Anime, None, None),
    ] {
        let target = ScrapeTarget::new(&movie().ids, kind, "Show", None, season, episode);
        assert!(Plan::new(&target).is_none());
    }
    let mut target = anime();
    target.title = "https://aio.example/config".into();
    assert!(
        Plan::new(&target)
            .unwrap()
            .permit(&info("nyaa", "nyaa.si", "0.2"))
            .is_none()
    );
}

#[test]
fn anime_only_coordinates_do_not_invent_imdb_numbering_or_fall_back_to_other_titles() {
    let mut target = anime();
    target.ids = movie().ids;
    target.anime.anilist = Some(154587);
    target.titles = vec!["Alternate".into()];
    let plan = Plan::new(&target).unwrap();
    assert!(plan.permit(&torrentio()).is_none());
    let rss = plan.permit(&info("nyaa", "nyaa.si", "0.2")).unwrap();
    assert!(rss.matches(RSS_URL));
    assert!(!rss.matches(&RSS_URL.replace("Example", "Alternate")));
    let seadex = info("seadex", "seadex.moe", "0.2");
    assert!(plan.permit(&seadex).is_some());

    target.relative_episode = None;
    target.episode = Some(30);
    let plan = Plan::new(&target).unwrap();
    assert!(
        plan.permit(&seadex).is_none(),
        "no confirmed work-relative episode"
    );
    let stream = plan.permit(&torrentio()).unwrap();
    assert!(stream.matches(&MOVIE.replace("movie/tt0133093", "series/tt0133093:1:30")));
}

struct Mock {
    calls: AtomicUsize,
    reply: Option<OutboundResponse>,
}

impl HttpTransport for Mock {
    fn send(&self, _: OutboundRequest) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        panic!("radar used a redirect-following transport")
    }

    fn send_no_redirect(
        &self,
        r: OutboundRequest,
    ) -> BoxFuture<'static, Result<OutboundResponse, String>> {
        assert_eq!(self.calls.fetch_add(1, Ordering::SeqCst), 0);
        assert_eq!(r.method, "GET");
        assert!(r.body.is_none());
        assert_eq!(r.timeout, TIMEOUT);
        assert!([MOVIE, RSS_URL].contains(&r.url.as_str()));
        let reply = self.reply.clone();
        Box::pin(async move {
            match reply {
                Some(response) => Ok(response),
                None => std::future::pending().await,
            }
        })
    }
}

fn state(
    target: &ScrapeTarget,
    info: LoadedPluginInfo,
    status: u16,
    body: Vec<u8>,
) -> (PluginState, Arc<Mock>) {
    let transport = Arc::new(Mock {
        calls: AtomicUsize::new(0),
        reply: (status != 0).then_some(OutboundResponse {
            status,
            body,
            headers: vec![("location".into(), "https://torrentio.strem.fun/play".into())],
        }),
    });
    let secrets = SecretConfig {
        tmdb_api_key: Some(SECRET.into()),
        ..Default::default()
    };
    let redactions = policy::redaction_needles(&secrets);
    let secret_values = policy::secret_values(&secrets);
    let secret_matcher = Arc::new(policy::SecretMatcher::new(&redactions, &secret_values));
    let permit = Plan::new(target).unwrap().permit(&info).unwrap();
    let state = PluginState {
        plugin_id: info.id,
        roles: Arc::new(info.roles),
        allowed_hosts: Arc::new(info.allowed_hosts),
        ctx: Arc::new(HostContext {
            transport: transport.clone(),
            generation: 0,
            account_generation: 0,
            secrets,
            redactions,
            secret_values,
            secret_matcher,
        }),
        limits: plugin_store_limits(),
        fetches: 0,
        call: match info.abi.as_str() {
            "0.1" => CallContext::v1(),
            "0.2" => CallContext::v2(crate::CallMode::Standard, None),
            _ => unreachable!(),
        },
        radar: Some(permit),
    };
    (state, transport)
}

fn get_v1() -> h1::Request {
    h1::Request {
        method: "GET".into(),
        url: MOVIE.into(),
        headers: vec![],
        body: None,
        auth_slot: None,
        timeout_ms: u32::MAX,
    }
}

fn get_v2() -> h2::Request {
    h2::Request {
        method: h2::Method::Get,
        op: h2::OpTag::Search,
        conditional: None,
        url: RSS_URL.into(),
        headers: vec![],
        body: None,
        auth_slot: None,
        timeout_ms: u32::MAX,
    }
}

#[tokio::test]
async fn v1_allows_only_the_pinned_keyless_base_and_requested_title_once() {
    let (mut state, spy) = state(&movie(), torrentio(), 200, SECRET.as_bytes().to_vec());
    for req in [
        h1::Request {
            method: "POST".into(),
            ..get_v1()
        },
        h1::Request {
            auth_slot: Some("tmdb".into()),
            ..get_v1()
        },
        h1::Request {
            body: Some(vec![]),
            ..get_v1()
        },
        h1::Request {
            headers: vec![h1::Header {
                name: "cookie".into(),
                value: "a=b".into(),
            }],
            ..get_v1()
        },
    ] {
        assert!(h1::Host::fetch(&mut state, req).await.is_err());
    }
    for url in [
        MOVIE.replace("https:", "http:"),
        MOVIE.replace("strem.fun", "strem.fun:444"),
        MOVIE.replace("torrentio.", "user@torrentio."),
        MOVIE.replace("qualityfilter=scr,cam", "account"),
        MOVIE.replace("/stream/", "/mutate/../stream/"),
        MOVIE.replace("tt0133093", "tt9999999"),
        format!("{MOVIE}?key=value"),
        format!("{MOVIE}#fragment"),
    ] {
        assert!(
            h1::Host::fetch(&mut state, h1::Request { url, ..get_v1() })
                .await
                .is_err()
        );
    }
    assert_eq!(spy.calls.load(Ordering::SeqCst), 0);
    let reply = h1::Host::fetch(&mut state, get_v1()).await.unwrap();
    assert!(reply.headers.is_empty());
    assert!(!String::from_utf8(reply.body).unwrap().contains(SECRET));
    assert!(h1::Host::fetch(&mut state, get_v1()).await.is_err());
    assert_eq!(spy.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn v2_only_admits_the_primary_anime_search_and_never_sends_secrets() {
    let nyaa = info("nyaa", "nyaa.si", "0.2");
    let mut title = anime();
    title.title = SECRET.into();
    let (mut guarded, _) = state(&title, nyaa.clone(), 200, vec![]);
    let url = RSS_URL.replace("Example", SECRET);
    assert!(
        h2::Host::fetch(&mut guarded, h2::Request { url, ..get_v2() })
            .await
            .is_err()
    );

    let (mut state, spy) = state(&anime(), nyaa, 200, vec![]);
    for req in [
        h2::Request {
            method: h2::Method::Delete,
            ..get_v2()
        },
        h2::Request {
            op: h2::OpTag::Resolve,
            ..get_v2()
        },
        h2::Request {
            auth_slot: Some("realdebrid".into()),
            ..get_v2()
        },
        h2::Request {
            body: Some(vec![]),
            ..get_v2()
        },
        h2::Request {
            conditional: Some(h2::Conditional {
                if_none_match: Some("\"key\"".into()),
                if_modified_since: None,
            }),
            ..get_v2()
        },
        h2::Request {
            headers: vec![h2::Header {
                name: "authorization".into(),
                value: "token".into(),
            }],
            ..get_v2()
        },
        h2::Request {
            url: format!("{RSS_URL}&q=other"),
            ..get_v2()
        },
        h2::Request {
            url: RSS_URL.replace("08", "09"),
            ..get_v2()
        },
    ] {
        assert!(h2::Host::fetch(&mut state, req).await.is_err());
    }
    assert_eq!(spy.calls.load(Ordering::SeqCst), 0);
    assert!(h2::Host::fetch(&mut state, get_v2()).await.is_ok());
    assert!(h2::Host::fetch(&mut state, get_v2()).await.is_err());
    assert_eq!(spy.calls.load(Ordering::SeqCst), 1);
    let meter = state.call.meter.snapshot();
    assert_eq!(meter.op("search"), 1);
    assert_eq!(meter.refused, 9);
}

#[tokio::test(start_paused = true)]
async fn redirects_failures_oversize_and_timeouts_spend_the_only_request() {
    for (status, size) in [(302, 0), (429, 0), (200, MAX_BODY + 1), (0, 0)] {
        let (mut state, spy) = state(&movie(), torrentio(), status, vec![0; size]);
        for _ in 0..2 {
            assert!(h1::Host::fetch(&mut state, get_v1()).await.is_err());
        }
        assert_eq!(spy.calls.load(Ordering::SeqCst), 1);
        let meter = state.call.meter.snapshot();
        assert_eq!(meter.requests, 1);
        assert_eq!(meter.rate_limited, status == 429);
        assert!(!state.radar.unwrap().answered);
    }
}

#[tokio::test]
async fn only_a_successful_lookup_can_supply_bounded_unverified_hashes() {
    let (mut state, _) = state(&movie(), torrentio(), 200, vec![]);
    let streams = || {
        (0..100)
            .map(|i| {
                Scraped::torrent(crate::wit_types::RawStream {
                    provider: "torrentio".into(),
                    title: "Example".into(),
                    filename: None,
                    info_hash: Some(format!("{i:040x}")),
                    direct_url: Some("https://cdn.example.com/link".into()),
                    cached_hint: Some(true),
                    file_idx: None,
                    size_bytes: None,
                    seeders: None,
                    sources: Vec::new(),
                })
            })
            .collect()
    };
    assert!(
        state
            .radar
            .as_ref()
            .unwrap()
            .results(Ok(streams()))
            .is_err()
    );
    h1::Host::fetch(&mut state, get_v1()).await.unwrap();
    let permit = state.radar.as_ref().unwrap();
    let failed = permit.results(Err("private upstream body".into()));
    assert!(matches!(&failed, Err(e) if e == "radar lookup failed"));
    let merged = |answer| merge_scrape_outcomes(vec![("torrentio".into(), 0, answer)], &[]);
    assert!(merged(failed).incomplete);
    assert!(!merged(permit.results(Ok(Vec::new()))).incomplete);
    let results = permit.results(Ok(streams())).unwrap();
    assert_eq!(results.len(), 64);
    assert!(
        results
            .iter()
            .all(|s| s.raw.direct_url.is_none() && s.raw.cached_hint.is_none())
    );
}

#[tokio::test(start_paused = true)]
async fn scraper_backoff_honors_the_longest_wait_and_expires() {
    let limits = Cooldowns::default();
    let mut meter = crate::MeterSnapshot {
        rate_limited: true,
        ..Default::default()
    };
    limits.observe("comet", meter);
    assert!(limits.active("comet"));
    assert!(!limits.active("nyaa"));
    tokio::time::advance(Duration::from_secs(30)).await;
    assert!(!limits.active("comet"));

    meter.retry_after = Some(Duration::from_secs(120));
    limits.observe("comet", meter);
    meter.retry_after = Some(Duration::from_secs(5));
    limits.observe("comet", meter);
    tokio::time::advance(Duration::from_secs(119)).await;
    assert!(limits.active("comet"));
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(!limits.active("comet"));
}
