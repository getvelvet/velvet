//! What a scrape or an addon subtitle search asks for (Foundation 3B, B3):
//! the request's ids plus the anime ids and work-relative episode that
//! Foundation 1's identity graph knows for the title.
//!
//! Rules (design revisions 3 to 5):
//! - the work is resolved from the TMDb id (`movie` for movies, `tv`
//!   otherwise) with the request's episode as the hint. An ambiguous or
//!   unknown resolution gives no anime ids: never a guess;
//! - `relative_episode` is the resolver's `relative_unit`; else the request's
//!   episode when the deciding TMDb alias has no span and the season is
//!   unset or 1, or has a season-only span for the requested season;
//! - an episode request without a relative episode carries no anime ids;
//! - only *confirmed* aliases whose own numbering **is** the work-relative
//!   numbering are used: un-spanned, or an identity-offset span
//!   (`ep_start == work_ep_start`, both default 1, season unset or 1) that
//!   contains the relative episode. Shifted aliases are left out, a
//!   deliberate loss: the `tt` and `tmdb` coordinates still scrape. Two
//!   distinct usable ids in one namespace give none.

use velvet_db::{EpisodeHint, Resolution, VelvetDb};
use velvet_plugins::{AnimeIds, ScrapeTarget};
use velvet_proto::works::{AliasSpan, AliasState, EntityAlias};
use velvet_proto::{ExternalIds, MediaKind};

/// Anime ids, canonical work id, alternate titles, and the work-relative
/// episode of one request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct AnimeCoordinates {
    pub(crate) work_id: Option<i64>,
    pub(crate) anime: AnimeIds,
    pub(crate) relative_episode: Option<u32>,
    pub(crate) titles: Vec<String>,
}

/// Resolve native anime coordinates from an explicit Foundation 1 `work_id` or
/// `al:<anilist_id>` (zero TMDb/IMDb required). Falls back to `anime_coordinates`
/// via TMDb when neither native identifier is supplied.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn anime_coordinates_native(
    db: &VelvetDb,
    work_id: Option<i64>,
    anilist_id: Option<u64>,
    kind: MediaKind,
    tmdb: Option<u64>,
    season: Option<u16>,
    episode: Option<u16>,
    unit: Option<u32>,
) -> AnimeCoordinates {
    let resolved_work_id = if let Some(wid) = work_id.filter(|&id| id > 0) {
        Some(wid)
    } else if let Some(al) = anilist_id.filter(|&id| id > 0) {
        match db
            .scrape_resolve_work("anilist", "anime", &al.to_string(), None)
            .await
        {
            Ok(Some(Resolution::Resolved(r))) => Some(r.work_id),
            _ => None,
        }
    } else {
        None
    };

    if let Some(wid) = resolved_work_id {
        let rel_ep = unit
            .filter(|&u| u > 0)
            .or_else(|| episode.filter(|&e| e > 0).map(u32::from));
        let aliases = db
            .scrape_aliases_for_work(wid)
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
        let usable = |ns: &str| usable_id(&aliases, ns, rel_ep);
        let titles = db
            .work_titles(wid)
            .await
            .unwrap_or_default()
            .into_iter()
            .filter(|t| !matches!(t.title_kind, velvet_proto::works::TitleKind::Native))
            .map(|t| t.title)
            .take(6)
            .collect();
        return AnimeCoordinates {
            work_id: Some(wid),
            anime: AnimeIds {
                kitsu: usable("kitsu"),
                anilist: usable("anilist").or(anilist_id.filter(|&id| id > 0)),
                mal: usable("mal"),
                anidb: usable("anidb"),
                tvdb: usable("tvdb"),
            },
            relative_episode: rel_ep,
            titles,
        };
    }

    if let Some(al) = anilist_id.filter(|&id| id > 0) {
        let rel_ep = unit
            .filter(|&u| u > 0)
            .or_else(|| episode.filter(|&e| e > 0).map(u32::from));
        return AnimeCoordinates {
            work_id: None,
            anime: AnimeIds {
                anilist: Some(al),
                ..AnimeIds::default()
            },
            relative_episode: rel_ep,
            titles: Vec::new(),
        };
    }

    anime_coordinates(db, kind, tmdb, season, episode).await
}

/// Resolve `tmdb` (with the request's TMDb coordinates) through Foundation 1.
/// Database errors are logged and give no anime ids: a scrape never fails
/// because the identity graph could not be read.
pub(crate) async fn anime_coordinates(
    db: &VelvetDb,
    kind: MediaKind,
    tmdb: Option<u64>,
    season: Option<u16>,
    episode: Option<u16>,
) -> AnimeCoordinates {
    let Some(tmdb) = tmdb.filter(|id| *id > 0) else {
        return AnimeCoordinates::default();
    };
    let entity_kind = if kind == MediaKind::Movie {
        "movie"
    } else {
        "tv"
    };
    let hint = episode.map(|ep| EpisodeHint::new(season, Some(u32::from(ep))));
    // Bounded: a TMDb id carried by too many aliases resolves to nothing.
    let resolved = match db
        .scrape_resolve_work("tmdb", entity_kind, &tmdb.to_string(), hint)
        .await
    {
        Ok(Some(Resolution::Resolved(resolved))) => resolved,
        Ok(_) => return AnimeCoordinates::default(),
        Err(err) => {
            tracing::debug!(tmdb, error = %err, "work resolution for scrape ids failed");
            return AnimeCoordinates::default();
        }
    };
    let relative_episode = episode.and_then(|ep| {
        resolved
            .relative_unit
            .or_else(|| identity_episode(resolved.alias.span.as_ref(), season, ep))
    });
    if episode.is_some() && relative_episode.is_none() {
        return AnimeCoordinates::default();
    }
    // A capped index seek: a work holding more aliases than a scrape may
    // read gets no anime ids (they can't be told apart from noise).
    let aliases = match db.scrape_aliases_for_work(resolved.work_id).await {
        Ok(Some(aliases)) => aliases,
        Ok(None) => {
            tracing::debug!(
                work_id = resolved.work_id,
                "too many aliases to choose scrape ids from"
            );
            return AnimeCoordinates::default();
        }
        Err(err) => {
            tracing::debug!(tmdb, error = %err, "alias lookup for scrape ids failed");
            return AnimeCoordinates::default();
        }
    };
    let usable = |namespace: &str| usable_id(&aliases, namespace, relative_episode);
    let titles = db
        .work_titles(resolved.work_id)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|t| !matches!(t.title_kind, velvet_proto::works::TitleKind::Native))
        .map(|t| t.title)
        .take(6)
        .collect();
    AnimeCoordinates {
        work_id: Some(resolved.work_id),
        anime: AnimeIds {
            kitsu: usable("kitsu"),
            anilist: usable("anilist"),
            mal: usable("mal"),
            anidb: usable("anidb"),
            tvdb: usable("tvdb"),
        },
        relative_episode,
        titles,
    }
}

/// The request's own episode as the work-relative one, when the deciding
/// alias makes that an identity: no span and season unset or 1, or a
/// season-only span (no episode offsets) for the requested season.
fn identity_episode(span: Option<&AliasSpan>, season: Option<u16>, episode: u16) -> Option<u32> {
    let season = season.unwrap_or(1);
    match span.filter(|span| !span.is_empty()) {
        None => (season == 1).then_some(u32::from(episode)),
        Some(span) if span.ep_start.is_none() && span.work_ep_start.is_none() => {
            (span.season.unwrap_or(1) == season).then_some(u32::from(episode))
        }
        Some(_) => None,
    }
}

/// Whether an alias numbers episodes exactly like its work: un-spanned, or
/// an identity-offset span (season unset or 1) containing the episode.
fn numbering_is_work_relative(span: Option<&AliasSpan>, relative_episode: Option<u32>) -> bool {
    let Some(span) = span.filter(|span| !span.is_empty()) else {
        return true;
    };
    let start = span.ep_start.unwrap_or(1);
    if start != span.work_ep_start.unwrap_or(1) || span.season.is_some_and(|season| season != 1) {
        return false;
    }
    relative_episode.is_some_and(|ep| ep >= start && span.ep_end.is_none_or(|end| ep <= end))
}

/// The one usable confirmed id of `namespace` (digits only, non-zero).
fn usable_id(
    aliases: &[EntityAlias],
    namespace: &str,
    relative_episode: Option<u32>,
) -> Option<u64> {
    let mut found = None;
    for alias in aliases
        .iter()
        .filter(|a| a.namespace == namespace && a.state == AliasState::Confirmed)
    {
        let id = &alias.external_id;
        let Some(id) = (!id.is_empty() && id.len() <= 19 && id.bytes().all(|b| b.is_ascii_digit()))
            .then(|| id.parse::<u64>().ok())
            .flatten()
            .filter(|id| *id > 0)
        else {
            continue;
        };
        if !numbering_is_work_relative(alias.span.as_ref(), relative_episode) {
            continue;
        }
        match found {
            None => found = Some(id),
            Some(previous) if previous == id => {}
            Some(_) => return None,
        }
    }
    found
}

/// A scrape target for the request coordinates `season` / `episode` (which
/// may be remapped for IMDb, in which case `tmdb_episode` holds TMDb's own),
/// carrying `coordinates`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn target(
    ids: &ExternalIds,
    kind: MediaKind,
    title: &str,
    year: Option<u16>,
    season: Option<u16>,
    episode: Option<u16>,
    tmdb_episode: Option<(u16, u16)>,
    coordinates: &AnimeCoordinates,
) -> ScrapeTarget {
    let mut target = ScrapeTarget::new(ids, kind, title, year, season, episode);
    target.anime = coordinates.anime.clone();
    target.relative_episode = coordinates.relative_episode;
    target.tmdb_episode = tmdb_episode;
    for alt in &coordinates.titles {
        if !target.titles.iter().any(|t| t.eq_ignore_ascii_case(alt)) {
            target.titles.push(alt.clone());
        }
    }
    target
}

/// The play path's scrape targets: the primary one at the (possibly
/// IMDb-remapped) `scrape` coordinates, and, when they were remapped, the
/// retry at TMDb's own coordinates. The retry carries no IMDb id: an IMDb id
/// only ever travels with IMDb numbering.
#[allow(clippy::too_many_arguments)]
pub(crate) fn play_targets(
    ids: &ExternalIds,
    kind: MediaKind,
    title: &str,
    year: Option<u16>,
    scrape: (Option<u16>, Option<u16>),
    remapped_from: Option<(u16, u16)>,
    coordinates: &AnimeCoordinates,
) -> (ScrapeTarget, Option<ScrapeTarget>) {
    let primary = target(
        ids,
        kind,
        title,
        year,
        scrape.0,
        scrape.1,
        remapped_from,
        coordinates,
    );
    let retry = remapped_from.map(|(season, episode)| {
        let tmdb_numbered = ExternalIds {
            imdb: None,
            ..ids.clone()
        };
        target(
            &tmdb_numbered,
            kind,
            title,
            year,
            Some(season),
            Some(episode),
            None,
            coordinates,
        )
    });
    (primary, retry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_remap_retry_never_sends_an_imdb_id_with_tmdb_numbering() {
        let ids = ExternalIds {
            tmdb: Some(1429),
            imdb: Some("tt2560140".into()),
            trakt: None,
        };
        let coords = AnimeCoordinates::default();
        // TMDb S1E30 is IMDb S2E5.
        let (primary, retry) = play_targets(
            &ids,
            MediaKind::Anime,
            "Show",
            None,
            (Some(2), Some(5)),
            Some((1, 30)),
            &coords,
        );
        assert_eq!(
            (primary.ids.imdb.as_deref(), primary.season, primary.episode),
            (Some("tt2560140"), Some(2), Some(5))
        );
        assert_eq!(
            primary.tmdb_episode,
            Some((1, 30)),
            "tmdb ids keep TMDb's numbering"
        );
        let retry = retry.expect("a remapped scrape has a retry");
        assert_eq!(
            (retry.ids.imdb.as_deref(), retry.ids.tmdb),
            (None, Some(1429))
        );
        assert_eq!(
            (retry.season, retry.episode, retry.tmdb_episode),
            (Some(1), Some(30), None)
        );
        assert!(!retry.tmdb_numbering_differs());
        let (_, none) = play_targets(
            &ids,
            MediaKind::Anime,
            "Show",
            None,
            (Some(1), Some(30)),
            None,
            &coords,
        );
        assert!(none.is_none(), "no remap, no retry");
    }
    use velvet_proto::works::{EntityKind, WorkDomain, WorkRecord};

    fn span(
        season: Option<u16>,
        ep_start: Option<u32>,
        ep_end: Option<u32>,
        work_ep_start: Option<u32>,
    ) -> AliasSpan {
        AliasSpan {
            season,
            ep_start,
            ep_end,
            work_ep_start,
        }
    }

    #[test]
    fn identity_episode_needs_season_one_or_a_matching_season_only_span() {
        assert_eq!(identity_episode(None, None, 5), Some(5));
        assert_eq!(identity_episode(None, Some(1), 5), Some(5));
        assert_eq!(
            identity_episode(None, Some(2), 5),
            None,
            "season 2 of an un-spanned show is not work-relative"
        );
        assert_eq!(
            identity_episode(Some(&span(Some(2), None, None, None)), Some(2), 5),
            Some(5)
        );
        assert_eq!(
            identity_episode(Some(&span(Some(2), None, None, None)), Some(3), 5),
            None
        );
        assert_eq!(
            identity_episode(Some(&span(Some(2), None, None, Some(13))), Some(2), 1),
            None
        );
        assert_eq!(
            identity_episode(Some(&span(Some(1), Some(25), Some(47), None)), Some(1), 30),
            None
        );
    }

    #[test]
    fn only_identity_offset_aliases_that_contain_the_episode_are_work_relative() {
        assert!(numbering_is_work_relative(None, Some(7)));
        assert!(numbering_is_work_relative(None, None));
        assert!(numbering_is_work_relative(
            Some(&span(None, Some(1), Some(12), Some(1))),
            Some(7)
        ));
        assert!(
            !numbering_is_work_relative(Some(&span(None, Some(1), Some(12), Some(1))), Some(13)),
            "outside the span"
        );
        assert!(numbering_is_work_relative(
            Some(&span(Some(1), None, Some(12), None)),
            Some(12)
        ));
        assert!(
            !numbering_is_work_relative(Some(&span(None, Some(1), Some(12), Some(13))), Some(13)),
            "shifted"
        );
        assert!(
            !numbering_is_work_relative(Some(&span(None, Some(25), None, None)), Some(30)),
            "shifted"
        );
        assert!(
            !numbering_is_work_relative(Some(&span(Some(2), None, None, None)), Some(3)),
            "season 2"
        );
        assert!(
            !numbering_is_work_relative(Some(&span(None, Some(1), Some(12), Some(1))), None),
            "no episode to check"
        );
    }

    async fn db() -> (VelvetDb, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        (
            VelvetDb::open(dir.path().join("velvet.db")).await.unwrap(),
            dir,
        )
    }

    async fn alias(
        db: &VelvetDb,
        ns: &str,
        kind: &str,
        id: &str,
        work: i64,
        span: Option<AliasSpan>,
        state: AliasState,
    ) {
        let mut alias = EntityAlias::new(ns, kind, id, work);
        alias.span = span;
        alias.state = state;
        db.upsert_alias(&alias).await.unwrap();
    }

    #[tokio::test]
    async fn resolves_confirmed_work_relative_aliases_and_never_guesses() {
        let (db, _dir) = db().await;
        // TMDb show 1429 S1E25..47 is the second cour (work 2); its own
        // aliases mix usable, shifted, unconfirmed and conflicting ids.
        let cour = db
            .create_work(&WorkRecord::new(
                EntityKind::Cour,
                WorkDomain::Anime,
                "Cour 2",
            ))
            .await
            .unwrap();
        alias(
            &db,
            "tmdb",
            "tv",
            "1429",
            cour,
            Some(span(Some(1), Some(25), Some(47), None)),
            AliasState::Confirmed,
        )
        .await;
        alias(
            &db,
            "kitsu",
            "anime",
            "8671",
            cour,
            None,
            AliasState::Confirmed,
        )
        .await;
        alias(
            &db,
            "anilist",
            "anime",
            "20958",
            cour,
            Some(span(None, Some(1), Some(12), Some(1))),
            AliasState::Confirmed,
        )
        .await;
        alias(
            &db,
            "mal",
            "anime",
            "25777",
            cour,
            Some(span(None, Some(1), Some(12), Some(13))),
            AliasState::Confirmed,
        )
        .await;
        alias(
            &db,
            "anidb",
            "anime",
            "10944",
            cour,
            None,
            AliasState::Proposed,
        )
        .await;
        alias(
            &db,
            "tvdb",
            "tv",
            "267440",
            cour,
            None,
            AliasState::Confirmed,
        )
        .await;
        alias(
            &db,
            "tvdb",
            "tv",
            "999999",
            cour,
            None,
            AliasState::Confirmed,
        )
        .await;

        let got = anime_coordinates(&db, MediaKind::Anime, Some(1429), Some(1), Some(30)).await;
        assert_eq!(
            got.relative_episode,
            Some(6),
            "TMDb S1E30 is episode 6 of the cour"
        );
        assert_eq!(got.anime.kitsu, Some(8671));
        assert_eq!(
            got.anime.anilist,
            Some(20958),
            "identity-offset span containing episode 6"
        );
        assert_eq!(got.anime.mal, None, "shifted aliases are left out");
        assert_eq!(got.anime.anidb, None, "only confirmed aliases");
        assert_eq!(got.anime.tvdb, None, "two distinct ids: never guess");

        // Episode 13 of the cour (TMDb S1E37) falls outside anilist's span.
        let late = anime_coordinates(&db, MediaKind::Anime, Some(1429), Some(1), Some(37)).await;
        assert_eq!(
            (late.relative_episode, late.anime.kitsu, late.anime.anilist),
            (Some(13), Some(8671), None)
        );

        // Not covered by any span (S1E10): unknown, so no ids at all.
        assert_eq!(
            anime_coordinates(&db, MediaKind::Anime, Some(1429), Some(1), Some(10)).await,
            AnimeCoordinates::default()
        );
        // The wrong kind, an unknown id, or no TMDb id resolve nothing.
        assert_eq!(
            anime_coordinates(&db, MediaKind::Movie, Some(1429), None, None).await,
            AnimeCoordinates::default()
        );
        assert_eq!(
            anime_coordinates(&db, MediaKind::Anime, Some(1), Some(1), Some(1)).await,
            AnimeCoordinates::default()
        );
        assert_eq!(
            anime_coordinates(&db, MediaKind::Anime, None, Some(1), Some(30)).await,
            AnimeCoordinates::default()
        );
    }

    #[tokio::test]
    async fn un_spanned_shows_use_the_request_episode_only_in_season_one() {
        let (db, _dir) = db().await;
        let show = db
            .create_work(&WorkRecord::new(
                EntityKind::Series,
                WorkDomain::Anime,
                "Show",
            ))
            .await
            .unwrap();
        alias(&db, "tmdb", "tv", "777", show, None, AliasState::Confirmed).await;
        alias(
            &db,
            "kitsu",
            "anime",
            "42",
            show,
            None,
            AliasState::Confirmed,
        )
        .await;
        let s1 = anime_coordinates(&db, MediaKind::Series, Some(777), Some(1), Some(4)).await;
        assert_eq!((s1.relative_episode, s1.anime.kitsu), (Some(4), Some(42)));
        let bare = anime_coordinates(&db, MediaKind::Series, Some(777), None, Some(4)).await;
        assert_eq!(
            (bare.relative_episode, bare.anime.kitsu),
            (Some(4), Some(42))
        );
        // Season 2 of an un-spanned show has no work-relative episode, so
        // every anime id is withheld.
        assert_eq!(
            anime_coordinates(&db, MediaKind::Series, Some(777), Some(2), Some(4)).await,
            AnimeCoordinates::default()
        );

        // Movies resolve with the movie kind and carry un-spanned ids only.
        let film = db
            .create_work(&WorkRecord::new(
                EntityKind::Movie,
                WorkDomain::Anime,
                "Film",
            ))
            .await
            .unwrap();
        alias(
            &db,
            "tmdb",
            "movie",
            "777",
            film,
            None,
            AliasState::Confirmed,
        )
        .await;
        alias(
            &db,
            "mal",
            "anime",
            "28851",
            film,
            None,
            AliasState::Confirmed,
        )
        .await;
        alias(
            &db,
            "anilist",
            "anime",
            "21519",
            film,
            Some(span(None, Some(1), Some(1), Some(1))),
            AliasState::Confirmed,
        )
        .await;
        let movie = anime_coordinates(&db, MediaKind::Movie, Some(777), None, None).await;
        assert_eq!(
            (movie.relative_episode, movie.anime.mal, movie.anime.anilist),
            (None, Some(28851), None)
        );

        // Ambiguous: two equally supported works for one TMDb id.
        let other = db
            .create_work(&WorkRecord::new(
                EntityKind::Series,
                WorkDomain::Anime,
                "Other",
            ))
            .await
            .unwrap();
        alias(&db, "tmdb", "tv", "777", other, None, AliasState::Confirmed).await;
        assert_eq!(
            anime_coordinates(&db, MediaKind::Series, Some(777), Some(1), Some(4)).await,
            AnimeCoordinates::default()
        );
    }
}
