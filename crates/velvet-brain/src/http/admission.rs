//! Automatic plays are checked against the current mapping and shared defect ledger.
//! The provider flight may be shared, but its admission never is.
use super::{ApiError, BrainState, ResolvedPlayback, season_play::changed};
use crate::{
    adapters, local, pins,
    season::{ExactOffer, Intent, Selection},
};
use std::sync::Arc;
use velvet_proto::{
    MediaKind,
    profiles::{GUEST, SourceMatching},
};

pub(super) enum OwnedFile {
    Local(Arc<local::stream::LocalSource>),
    Adapter(Arc<adapters::AdapterSource>),
}

struct NativePlay {
    source: OwnedFile,
    media: String,
    work: Option<i64>,
    season: Option<u16>,
    episode: Option<u16>,
    unit: Option<u32>,
}

impl NativePlay {
    async fn current(&self, state: &BrainState) -> anyhow::Result<bool> {
        let Some(lookup) = local::OwnedLookup::for_play(
            state,
            &self.media,
            self.work,
            self.season,
            self.episode,
            self.unit,
        )
        .await?
        else {
            return Ok(true);
        };
        Ok(match &self.source {
            OwnedFile::Local(source) => {
                let opened = &source.file;
                let files = lookup.local_files(state, MediaKind::Anime).await?;
                !source.lease.is_revoked()
                    && files.iter().any(|file| {
                        file.file_id == opened.file_id
                            && file.uid == opened.uid
                            && file.library_id == opened.library_id
                            && file.rel_path == opened.rel_path
                            && file.revision == opened.revision
                    })
            }
            OwnedFile::Adapter(source) => {
                let rows = lookup.adapter_rows(state, MediaKind::Anime).await?;
                let active = state.adapters.available_inventory(&state.db).await?;
                active.contains_key(&source.adapter_id)
                    && state
                        .adapters
                        .is_generation_live(&source.adapter_id, source.generation)
                    && rows.iter().any(|row| {
                        let variant = &row.variant;
                        row.item.adapter_id == source.adapter_id
                            && row.item.item_uid == source.item_uid
                            && row.item.upstream_id == source.upstream_id
                            && variant.adapter_id == source.adapter_id
                            && variant.variant_uid == source.variant_uid
                            && variant.locator_kind == source.locator_kind
                            && variant.locator_value == source.locator_value
                            && variant.revision == source.revision
                            && variant.facts_hash == source.facts_hash
                            && variant.filename == source.filename
                            && variant.size_bytes.max(0) as u64 == source.size_bytes
                    })
            }
        })
    }
}

/// The episode a queued local file was picked for. An edited `.nfo` can give
/// the same, unchanged file another show or number while it waits in the queue.
struct LocalEpisode {
    file_id: String,
    media: String,
    season: i64,
    episode: i64,
}

impl LocalEpisode {
    fn of(request: &Selection<'_>, file: &velvet_db::local::LocalFile) -> Option<Self> {
        let media = request.media?;
        if file.media_kind == "movie"
            || velvet_db::is_native_media_id(media)
            || local::file_id(media).is_some()
        {
            return None;
        }
        Some(Self {
            file_id: file.file_id.clone(),
            media: media.to_owned(),
            season: request.season?.into(),
            episode: request.episode?.into(),
        })
    }

    async fn current(&self, state: &BrainState) -> anyhow::Result<bool> {
        let Some(file) = state
            .db
            .local_episode_file(&self.file_id, self.season, self.episode)
            .await?
        else {
            return Ok(false);
        };
        let local = velvet_db::local::parse_local_show_id(&self.media);
        if local.is_some() || file.local_show_id.is_some() {
            return Ok(file.local_show_id.as_deref() == local);
        }
        if file.match_state == 0 {
            return Ok(false);
        }
        // Something has to say that the file is this very show. That nothing
        // contradicts it is not enough: both may have been matched anew.
        let known = async |imdb: &str| -> anyhow::Result<Option<i64>> {
            let kind = velvet_db::imdb::ImdbKind::Show;
            let found = state.db.tmdb_ids_for_imdb(&[(kind, imdb)]).await?;
            Ok(found
                .first()
                .copied()
                .flatten()
                .and_then(|id| i64::try_from(id).ok()))
        };
        let asked_imdb = crate::imdb::parse_media_id(&self.media)
            .map(|(_, imdb)| imdb)
            .or_else(|| velvet_db::imdb::valid_imdb_id(&self.media).then_some(self.media.as_str()));
        if let Some(asked) = crate::parse_tmdb_id(&self.media) {
            let tmdb = match (file.tmdb_id, file.imdb_id.as_deref()) {
                (None, Some(imdb)) => known(imdb).await?,
                (tmdb, _) => tmdb,
            };
            if let Some(tmdb) = tmdb {
                return Ok(i64::try_from(asked) == Ok(tmdb));
            }
        } else if let Some(asked) = asked_imdb {
            if let Some(imdb) = file.imdb_id.as_deref() {
                return Ok(imdb == asked);
            }
            if let (Some(tmdb), Some(asked)) = (file.tmdb_id, known(asked).await?) {
                return Ok(tmdb == asked);
            }
        }
        let work = state.db.resolve_legacy_media_id(&self.media).await?;
        Ok(work.is_some() && work == file.work_id)
    }
}

#[derive(Default)]
pub(crate) struct Admission {
    pub(super) exact: Option<Arc<ExactOffer>>,
    ledger: Option<(i64, String)>,
    file: Option<(String, u64)>,
    native: Option<Box<NativePlay>>,
    episode: Option<Box<LocalEpisode>>,
}

impl Admission {
    async fn ledger(
        state: &BrainState,
        media: Option<&str>,
        known: Option<i64>,
        hash: &str,
    ) -> Result<Option<(i64, String)>, ApiError> {
        let current = match media {
            Some(media) => state
                .db
                .resolve_legacy_media_id(media)
                .await
                .map_err(|_| changed())?,
            None => None,
        };
        if matches!((known, current), (Some(a), Some(b)) if a != b) {
            return Err(changed());
        }
        Ok(current.or(known).zip(pins::normalize_hash(hash)))
    }

    /// The library can keep a UID across a rename or an in-place rewrite.
    /// Use the file we opened, even when the queued row only carried an ID.
    pub(super) async fn owned(
        state: &BrainState,
        request: &Selection<'_>,
        source: OwnedFile,
        work: Option<i64>,
    ) -> Result<Self, ApiError> {
        let profile = state.content_profile().await?;
        if profile.is_restricted() {
            let id = match &source {
                OwnedFile::Local(local) => format!("local:{}", local.file.file_id),
                OwnedFile::Adapter(adapter) => format!("adapter:{}", adapter.variant_uid),
            };
            if !state
                .source_allowed(
                    &profile,
                    &id,
                    &crate::parental::playback_id(
                        request.media.unwrap_or(&id),
                        request.season,
                        request.episode,
                    ),
                )
                .await
                .unwrap_or(false)
            {
                return Err(crate::profiles::blocked());
            }
        }
        if request.manual {
            return Ok(Self::default());
        }
        let mut admission = Self::default();
        let (id, hash, name, bytes) = match &source {
            OwnedFile::Local(local) => {
                let file = &local.file;
                if matches!((file.work_id, work), (Some(a), Some(b)) if a != b) {
                    return Err(changed());
                }
                admission.ledger =
                    Self::ledger(state, request.media, file.work_id.or(work), &file.uid).await?;
                admission.episode = LocalEpisode::of(request, file).map(Box::new);
                admission.file = pins::normalize_path(local::filename(file))
                    .map(|name| (name, file.revision.size_bytes as u64));
                (
                    format!("local:{}", file.file_id),
                    &file.uid,
                    local::filename(file),
                    file.revision.size_bytes as u64,
                )
            }
            OwnedFile::Adapter(adapter) => (
                format!("adapter:{}", adapter.variant_uid),
                &adapter.facts_hash,
                adapter.filename.as_str(),
                adapter.size_bytes,
            ),
        };
        if let Some(media) = request.media.filter(|id| velvet_db::is_native_media_id(id)) {
            if request.stream.is_some_and(|stream| stream != id)
                || request.hash.is_some_and(|h| h != hash)
                || request.index.is_some_and(|i| i != 0)
                || request.candidate.is_some_and(|c| {
                    c.id != id
                        || c.info_hash.as_ref().is_some_and(|h| h != hash)
                        || c.file_idx.is_some_and(|i| i != 0)
                        || c.filename.as_deref().is_some_and(|label| label != name)
                        || (c.size_bytes != 0 && c.size_bytes != bytes)
                })
            {
                return Err(changed());
            }
            admission.native = Some(Box::new(NativePlay {
                source,
                media: media.to_owned(),
                work: admission.ledger.as_ref().map(|l| l.0).or(work),
                season: request.season,
                episode: request.episode,
                unit: request.unit,
            }));
        }
        admission.check(state).await?;
        Ok(admission)
    }

    pub(super) async fn prepare(
        state: &BrainState,
        request: &Selection<'_>,
        intent: Option<&Intent>,
        hash: &str,
        work: Option<i64>,
        default_cut: bool,
    ) -> Result<Self, ApiError> {
        if request.manual {
            return Ok(Self::default());
        }
        let viewer = velvet_db::viewer::current();
        let exact = if default_cut
            && viewer != GUEST
            && !viewer.starts_with("viewer:")
            && crate::radar::preferences(state, &viewer)
                .await
                .map_err(|_| changed())?
                .source_matching
                == SourceMatching::Exact
        {
            Some(
                state
                    .seasons
                    .exact_offer(request, state.plugins.provider_generation())
                    .ok_or_else(changed)?,
            )
        } else {
            None
        };
        let known = intent
            .and_then(Intent::work)
            .or_else(|| exact.as_ref()?.work)
            .or(work);
        let ledger = Self::ledger(state, request.media, known, hash).await?;
        let inspected = intent
            .and_then(Intent::inspected)
            .map(|f| (f.file_path.clone(), f.byte_length))
            .or_else(|| match &exact.as_ref()?.selector {
                velvet_plugins::FileSelector::Exact {
                    file_path: Some(path),
                    byte_length: Some(bytes),
                    ..
                } => Some((path.clone(), *bytes)),
                _ => None,
            });
        let hint = inspected.is_none();
        let file = inspected.or_else(|| {
            let c = request.candidate?;
            Some((
                pins::normalize_path(c.filename.as_deref()?)?,
                if c.file_idx.is_some() {
                    c.size_bytes
                } else {
                    0
                },
            ))
        });
        let admission = Self {
            exact,
            ledger,
            file,
            native: None,
            episode: None,
        };
        // A queued Play Next may already be known bad. Do not mint a
        // provider link just to reject that same file.
        admission.check_file(state, hint).await?;
        Ok(admission)
    }

    pub(super) async fn served(
        &mut self,
        state: &BrainState,
        request: &Selection<'_>,
        playback: &ResolvedPlayback,
    ) -> Result<(), ApiError> {
        if self.exact.is_none() && self.ledger.is_none() {
            return Ok(());
        }
        if let Some(offer) = &self.exact {
            let selected = playback.selected.as_ref().ok_or_else(changed)?;
            if !offer.selector.verify(selected) {
                return Err(changed());
            }
            // The selector may have an index and length but only a scraper
            // basename. Check that name too, including on a memo hit.
            if let velvet_plugins::FileSelector::Exact {
                file_path: None, ..
            } = &offer.selector
                && let Some(name) = request.candidate.and_then(|c| c.filename.as_deref())
            {
                let expected = pins::normalize_path(name).ok_or_else(changed)?;
                let actual = pins::normalize_path(
                    selected.file_path.as_deref().unwrap_or(&selected.filename),
                )
                .ok_or_else(changed)?;
                if expected != actual
                    && (expected.contains('/')
                        || actual.rsplit('/').next() != Some(expected.as_str()))
                {
                    return Err(changed());
                }
            }
        }
        self.file = playback.selected.as_ref().and_then(|f| {
            Some((
                pins::normalize_path(f.file_path.as_deref()?)?,
                f.byte_length,
            ))
        });
        self.check(state).await
    }

    /// Recheck the opened file or provider result and, on Watch Here,
    /// the winner after the browser probe. No lock spans upstream work.
    pub(crate) async fn check(&self, state: &BrainState) -> Result<(), ApiError> {
        // Keep the index match and final defect check on one side of a
        // span swap. Never hold this lock while opening or probing a file.
        let _mapping = if let Some(native) = &self.native {
            let guard = state.crosswalk_write.lock().await;
            if !Box::pin(native.current(state))
                .await
                .map_err(|_| changed())?
            {
                return Err(changed());
            }
            Some(guard)
        } else {
            None
        };
        if let Some(episode) = &self.episode
            && !episode.current(state).await.map_err(|_| changed())?
        {
            return Err(changed());
        }
        self.check_file(state, false).await
    }

    async fn check_file(&self, state: &BrainState, hint: bool) -> Result<(), ApiError> {
        if let Some((work, hash)) = &self.ledger {
            let basename = hint || crate::local::local_uid(hash).is_some();
            let defects = state
                .db
                .print_defects(*work, hash, velvet_db::pins::MAX_PIN_FILES)
                .await
                .map_err(|_| changed())?;
            if !defects.is_empty()
                && self.file.as_ref().is_none_or(|(name, bytes)| {
                    defects.iter().any(|(path, size)| {
                        (path == name
                            || (basename
                                && !name.contains('/')
                                && path.rsplit('/').next() == Some(name.as_str())))
                            && (*bytes == 0 || bytes == size)
                    })
                })
            {
                return Err(changed());
            }
        }
        if self
            .exact
            .as_ref()
            .is_some_and(|offer| !offer.current(state))
        {
            return Err(changed());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        debrid_play::RouteOrigin,
        http::resolve_debrid_choice,
        radar::play::tests::{publish_episode, rank},
        season::radar::tests::{brain, disk, request, torrent},
    };
    use velvet_plugins::{FileSelector, SelectedFile};
    use velvet_proto::{StreamResolveRequest, profiles::Profile};

    const HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[tokio::test]
    async fn queued_local_play_and_watch_probe_recheck_the_current_cour_unit() {
        use crate::anime_crosswalk::test_cour;
        use crate::http::{WatchChoice, play_stream, resolve_candidate_for_watch};
        use axum::{Json, extract::State, http::StatusCode};
        use serde_json::json;
        use std::fs;

        let (_dir, state) = brain().await;
        state.plugins.set_builtin_scrapers(false);
        let root = state.config.local_libraries[0]
            .path
            .join("Story (2024) {tmdb-4321}/Season 01");
        fs::create_dir_all(&root).unwrap();
        for n in [14, 15] {
            fs::write(
                root.join(format!("Story S01E{n}.mp4")),
                crate::preflight::mp4::local_fixture(),
            )
            .unwrap();
        }
        state.scan_local_libraries().await.unwrap();
        let (work, req) = test_cour::setup(&state).await;
        let current = async || state.local_candidates(&req).await.unwrap().pop().unwrap();
        let queued = current().await;
        assert_eq!(queued.filename.as_deref(), Some("Story S01E14.mp4"));
        let tv = |body| {
            Box::pin(play_stream(
                State(state.clone()),
                None,
                None,
                Default::default(),
                Json(serde_json::from_value(body).unwrap()),
            ))
        };
        let watch = |choice| {
            resolve_candidate_for_watch(
                &state,
                Some(&queued),
                None,
                &req.media_id,
                Some(1),
                Some(2),
                choice,
            )
        };
        let auto = WatchChoice::Automatic(Some(work));
        let probing = watch(auto).await.map_err(|e| e.error.status()).unwrap();
        assert!(probing.admission.check(&state).await.is_ok());
        let mut play = json!({
            "media_id": format!("work:{work}"), "season": 1, "episode": 2, "unit": 2,
            "stream_id": queued.id, "info_hash": queued.info_hash, "candidate": queued,
        });
        assert!(tv(play.clone()).await.is_ok());
        test_cour::remap(&state, work, 14).await;
        assert!(
            tv(play.clone())
                .await
                .is_err_and(|e| e.status() == StatusCode::CONFLICT)
        );
        assert!(
            tv(json!({"media_id": "anilist:70001", "unit": 2, "stream_id": queued.id}))
                .await
                .is_err_and(|e| e.status() == StatusCode::CONFLICT)
        );
        assert!(
            probing
                .admission
                .check(&state)
                .await
                .is_err_and(|e| e.status() == StatusCode::CONFLICT)
        );
        assert!(
            watch(auto)
                .await
                .is_err_and(|e| e.error.status() == StatusCode::CONFLICT)
        );
        play["manual_choice"] = json!(true);
        assert!(tv(play).await.is_ok());
        assert!(watch(WatchChoice::Manual).await.is_ok());
        let next = current().await;
        assert_eq!(next.filename.as_deref(), Some("Story S01E15.mp4"));
        assert!(
            tv(json!({"media_id": "al:70001", "unit": 2, "stream_id": next.id}))
                .await
                .is_ok()
        );
        let legacy = json!({
            "media_id": "series:4321", "season": 1, "episode": 14, "stream_id": queued.id,
        });
        assert!(tv(legacy).await.is_ok());
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[tokio::test]
    async fn queued_local_plays_check_the_opened_revision_again_after_a_report() {
        use crate::http::{WatchChoice, play_stream, resolve_candidate_for_watch};
        use axum::{Json, extract::State, http::StatusCode};
        use serde_json::json;
        use std::fs;
        use velvet_db::{pins::PinFileReport, viewer};
        use velvet_proto::{
            EntityAlias, EntityKind, UnitKind, WatchCut, WorkDomain, WorkRecord,
            pins::{FileDefect, PinFile, PinFileState, PinSpec, UnitSpan},
        };

        let (_dir, state) = brain().await;
        let work = state
            .db
            .create_work(&WorkRecord::new(
                EntityKind::Movie,
                WorkDomain::Movie,
                "Story",
            ))
            .await
            .unwrap();
        state
            .db
            .upsert_alias(&EntityAlias::new("tmdb", "movie", "4321", work))
            .await
            .unwrap();
        let root = &state.config.local_libraries[0].path;
        fs::create_dir_all(root).unwrap();
        let name = "Story (2024) {tmdb-4321}.mp4";
        let video = root.join(name);
        let mut bytes = crate::preflight::mp4::local_fixture();
        fs::write(&video, &bytes).unwrap();
        state.scan_local_libraries().await.unwrap();
        let mut queued = state
            .local_candidates(&request(0))
            .await
            .unwrap()
            .pop()
            .unwrap();
        let uid = queued.info_hash.clone().unwrap();
        // Neither a bare TV stream ID nor stale browser metadata can replace
        // the library's work, name or size in the shared ledger.
        queued.filename = Some("old.mp4".into());
        queued.size_bytes += 1;
        let watch = |choice| {
            resolve_candidate_for_watch(&state, Some(&queued), None, &queued.id, None, None, choice)
        };
        let tv = |id: &str, manual: bool| {
            let request = serde_json::from_value(json!({
                "stream_id": id, "manual_choice": manual,
            }))
            .unwrap();
            Box::pin(play_stream(
                State(state.clone()),
                None,
                None,
                Default::default(),
                Json(request),
            ))
        };
        let auto = WatchChoice::Automatic(None);
        let probing = watch(auto).await.map_err(|e| e.error.status()).unwrap();
        assert!(probing.admission.check(&state).await.is_ok());
        viewer::scope("profile:reporter".into(), async {
            let saved = state
                .db
                .install_print_pin(
                    work,
                    None,
                    PinSpec {
                        cut: WatchCut::Default,
                        scope: Default::default(),
                        info_hash: uid,
                        provider_id: "local".into(),
                        release_group: None,
                        curation_tier: Default::default(),
                        numbering_scheme: Default::default(),
                    },
                    vec![PinFile {
                        file_idx: 0,
                        path_only: false,
                        file_path: name.into(),
                        byte_length: bytes.len() as u64,
                        provider_file_id: None,
                        span: Some(UnitSpan {
                            unit_kind: UnitKind::Film,
                            season_num: None,
                            unit_start: 1,
                            unit_end: 1,
                        }),
                        confidence: 1.,
                        state: PinFileState::Verified,
                    }],
                )
                .await
                .unwrap();
            state
                .db
                .quarantine_print_file(
                    work,
                    PinFileReport::Active {
                        cut: WatchCut::Default,
                        expected: saved.pin.revision,
                        file_idx: 0,
                    },
                    FileDefect::WrongContent,
                )
                .await
                .unwrap();
        })
        .await;
        assert!(
            probing
                .admission
                .check(&state)
                .await
                .is_err_and(|e| e.status() == StatusCode::CONFLICT)
        );
        assert!(
            watch(auto)
                .await
                .is_err_and(|e| e.error.status() == StatusCode::CONFLICT)
        );
        assert!(
            tv(&queued.id, false)
                .await
                .is_err_and(|e| e.status() == StatusCode::CONFLICT)
        );
        assert!(tv(&queued.id, true).await.is_ok());
        let manual = watch(WatchChoice::Manual)
            .await
            .map_err(|e| e.error.status())
            .unwrap();
        assert!(manual.admission.check(&state).await.is_ok());

        // A rename can keep both the UID and length.
        let renamed = root.join("Renamed (2024) {tmdb-4321}.mp4");
        fs::rename(&video, &renamed).unwrap();
        state.request_local_rescan().await.unwrap();
        assert!(watch(auto).await.is_ok());

        // A second copy with the same name and size, and a new length on
        // the original UID, must both remain available for automatic play.
        fs::rename(&renamed, &video).unwrap();
        let second = root.join("Second copy");
        fs::create_dir(&second).unwrap();
        fs::copy(&video, second.join(name)).unwrap();
        bytes.extend_from_slice(b"\0\0\0\x08free");
        fs::write(&video, &bytes).unwrap();
        state.request_local_rescan().await.unwrap();
        let other = state
            .local_candidates(&request(0))
            .await
            .unwrap()
            .into_iter()
            .find(|c| c.id != queued.id)
            .unwrap();
        assert!(tv(&other.id, false).await.is_ok());
        assert!(tv(&queued.id, false).await.is_ok());
        assert!(watch(auto).await.is_ok());
    }

    async fn exact_profile(state: &BrainState) -> Profile {
        let profile = Profile {
            source_matching: SourceMatching::Exact,
            ..Profile::everyone()
        };
        state
            .db
            .store_profile(&velvet_db::profiles::StoredProfile {
                profile: profile.clone(),
                playback: Default::default(),
            })
            .await
            .unwrap();
        profile
    }

    #[tokio::test]
    async fn exact_watch_here_uses_the_matched_radar_episode_when_the_scraper_size_is_unknown() {
        let (_dir, state) = brain().await;
        let profile = exact_profile(&state).await;
        let mut req = request(2);
        req.device_id = None;
        req.screen = Some(Default::default());
        let mut indexed = torrent(2, HASH);
        indexed.file_idx = Some(7);
        let path = format!("Season 1/{}", indexed.filename.as_deref().unwrap());
        let mut inspected = indexed.clone();
        inspected.filename = Some(path.clone());
        publish_episode(&state, "fire", &profile, &req, &inspected).await;

        indexed.size_bytes = 0;
        let (ranked, ctx) = rank(&state, &req, vec![indexed]).await;
        assert!(ranked.season_plan.is_none());
        crate::profiles::with_room(&state, Some("fire"), None, async {
            let mut response = ranked.clone();
            let hint = crate::radar::play::apply(
                &state,
                Some(&profile),
                &req,
                &mut response,
                ctx.as_deref(),
                &[],
                (false, false),
            )
            .await;
            let selected = response.auto_play.as_ref().expect("confirmed episode");
            assert_eq!(selected.size_bytes, 0);
            assert_eq!(response.auto_fallback_indices, Some(Vec::new()));
            check_exact_memo(
                &state,
                &req,
                &response,
                hint.as_ref(),
                Some(&path),
                inspected.size_bytes,
            )
            .await;

            let name = selected.filename.as_deref().unwrap();
            for (index, filename) in [(8, name.to_owned()), (7, format!("Other/{name}"))] {
                let mut changed = selected.clone();
                changed.file_idx = Some(index);
                changed.filename = Some(filename);
                let (mut conflict, ctx) = rank(&state, &req, vec![changed]).await;
                assert!(conflict.auto_play.is_some());
                let hint = crate::radar::play::apply(
                    &state,
                    Some(&profile),
                    &req,
                    &mut conflict,
                    ctx.as_deref(),
                    &[],
                    (false, false),
                )
                .await;
                assert!(hint.is_none());
                assert!(conflict.auto_play.is_none());
                assert_eq!(conflict.auto_fallback_indices, Some(Vec::new()));
            }
            Ok(())
        })
        .await
        .map_err(|e| e.status())
        .unwrap();
    }

    #[tokio::test]
    async fn exact_memo_hits_require_the_served_file_and_a_current_offer() {
        let (_dir, state) = brain().await;
        let profile = exact_profile(&state).await;
        let req = request(0);
        let mut c = torrent(0, HASH);
        c.file_idx = Some(7);
        let mut row = disk(0).facts.unwrap();
        row.info_hash = HASH.into();
        row.file_idx = 7;
        state.db.upsert_release_facts(&row).await.unwrap();
        let (mut response, ctx) = rank(&state, &req, vec![c]).await;
        let selected_hint = crate::radar::play::apply(
            &state,
            Some(&profile),
            &req,
            &mut response,
            ctx.as_deref(),
            &[],
            (false, false),
        )
        .await;
        let bytes = response.auto_play.as_ref().unwrap().size_bytes;
        check_exact_memo(&state, &req, &response, selected_hint.as_ref(), None, bytes).await;
    }

    async fn check_exact_memo(
        state: &Arc<BrainState>,
        req: &StreamResolveRequest,
        response: &velvet_proto::StreamResolveResponse,
        hint: Option<&crate::season::radar::Hint>,
        path: Option<&str>,
        bytes: u64,
    ) {
        let generation = state.plugins.provider_generation();
        let c = response.auto_play.as_ref().unwrap();
        let begin = || state.seasons.begin_exact(req, response, generation);
        let remember = |check| {
            state
                .seasons
                .remember_exact(req, response, &[], hint, generation, check)
        };
        let pending = begin();
        // A loss for another provider must leave this selection usable.
        state.seasons.lost(generation, &[("other", HASH)].into());
        remember(&pending);
        let play = || {
            resolve_debrid_choice(
                state,
                Selection {
                    device: req.device_id.as_deref(),
                    media: Some(&req.media_id),
                    season: req.season,
                    episode: req.episode,
                    candidate: Some(c),
                    ..Default::default()
                },
                None,
                HASH,
                RouteOrigin::Lan,
                None,
                true,
            )
        };
        let key = (
            c.debrid_provider.clone(),
            HASH.into(),
            FileSelector::Exact {
                file_idx: c.file_idx,
                provider_file_id: None,
                file_path: path.map(str::to_owned),
                byte_length: Some(bytes),
            },
            true,
            generation,
        );
        let served = SelectedFile {
            file_idx: c.file_idx,
            provider_file_id: None,
            file_path: Some(
                path.map(str::to_owned)
                    .unwrap_or_else(|| format!("Movies/{}", c.filename.as_deref().unwrap())),
            ),
            filename: c.filename.clone().unwrap(),
            byte_length: bytes,
        };
        let publish = |selected| {
            state.preflight.memo.publish(
                key.clone(),
                ResolvedPlayback::direct(
                    "https://fixture.invalid/movie".into(),
                    vec![],
                    c.filename.clone(),
                    Some(bytes),
                    selected,
                    None,
                    false,
                ),
            )
        };
        for selected in [
            None,
            Some(SelectedFile {
                file_idx: Some(c.file_idx.unwrap() + 1),
                ..served.clone()
            }),
            Some(SelectedFile {
                byte_length: bytes + 1,
                ..served.clone()
            }),
            Some(SelectedFile {
                file_path: Some(if path.is_some() {
                    format!("Other/{}", served.filename)
                } else {
                    "Movies/Other.mkv".into()
                }),
                ..served.clone()
            }),
        ] {
            publish(selected);
            assert!(
                play()
                    .await
                    .is_err_and(|e| e.status() == axum::http::StatusCode::CONFLICT)
            );
        }
        publish(Some(served.clone()));
        assert!(play().await.is_ok());
        crate::preflight::oracle::forget_sources(
            state,
            generation,
            &[("torbox".into(), HASH.into())].into(),
        );
        assert!(
            play()
                .await
                .is_err_and(|e| e.status() == axum::http::StatusCode::CONFLICT)
        );
        // A delayed policy lookup still has the captured hint. Even with
        // a fresh memo hit it cannot resurrect a withdrawn Exact offer.
        remember(&pending);
        publish(Some(served));
        assert!(
            play()
                .await
                .is_err_and(|e| e.status() == axum::http::StatusCode::CONFLICT)
        );
        let fresh = begin();
        remember(&fresh);
        assert!(play().await.is_ok());
        if path.is_some() {
            let unrelated = state
                .db
                .radar_inventory_changes(&["series:789".into()])
                .await
                .unwrap();
            state.seasons.forget_numbering(Some(&unrelated));
            assert!(play().await.is_ok());
            let changed = state
                .db
                .radar_inventory_changes(std::slice::from_ref(&req.media_id))
                .await
                .unwrap();
            state.seasons.forget_numbering(Some(&changed));
            remember(&fresh);
            assert!(
                play()
                    .await
                    .is_err_and(|e| e.status() == axum::http::StatusCode::CONFLICT)
            );
            let corrected = begin();
            remember(&corrected);
            assert!(play().await.is_ok());
        }
        state.seasons.forget_exact(&velvet_db::viewer::current());
        assert!(
            play()
                .await
                .is_err_and(|e| e.status() == axum::http::StatusCode::CONFLICT)
        );
    }
}
