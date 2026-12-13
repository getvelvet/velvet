//! Automatic debrid plays are checked against the current shared defect
//! ledger. The provider flight may be shared, but its admission never is.
use super::{ApiError, BrainState, ResolvedPlayback, season_play::changed};
use crate::{
    pins,
    season::{ExactOffer, Intent, Selection},
};
use std::sync::Arc;
use velvet_proto::profiles::{GUEST, SourceMatching};

#[derive(Default)]
pub(crate) struct Admission {
    pub(super) exact: Option<Arc<ExactOffer>>,
    ledger: Option<(i64, String)>,
    file: Option<(String, u64)>,
}

impl Admission {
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
        let current = match request.media {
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
        let ledger = current.or(known).zip(pins::normalize_hash(hash));
        let inspected = intent.and_then(Intent::inspected);
        let file = inspected
            .map(|f| (f.file_path.clone(), f.byte_length))
            .or_else(|| {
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
        };
        // A queued Play Next may already be known bad. Do not mint a
        // provider link just to reject that same file.
        admission.check_file(state, inspected.is_none()).await?;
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

    /// Recheck after the provider returns and, on Watch Here, after the
    /// browser probe. No lock is held across upstream work.
    pub(crate) async fn check(&self, state: &BrainState) -> Result<(), ApiError> {
        self.check_file(state, false).await
    }

    async fn check_file(&self, state: &BrainState, hint: bool) -> Result<(), ApiError> {
        if let Some((work, hash)) = &self.ledger {
            let defects = state
                .db
                .print_defects(*work, hash, velvet_db::pins::MAX_PIN_FILES)
                .await
                .map_err(|_| changed())?;
            if !defects.is_empty()
                && self.file.as_ref().is_none_or(|(name, bytes)| {
                    defects.iter().any(|(path, size)| {
                        (path == name
                            || (hint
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
        radar::play::tests::rank,
        season::radar::tests::{brain, disk, request, torrent},
    };
    use velvet_plugins::{FileSelector, SelectedFile};
    use velvet_proto::profiles::Profile;

    #[tokio::test]
    async fn exact_memo_hits_require_the_served_file_and_a_current_offer() {
        const HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let (_dir, state) = brain().await;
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
        let req = request(0);
        let mut c = torrent(0, HASH);
        c.file_idx = Some(7);
        let mut row = disk(0).facts.unwrap();
        row.info_hash = HASH.into();
        row.file_idx = 7;
        state.db.upsert_release_facts(&row).await.unwrap();
        let (mut response, ctx) = rank(&state, &req, vec![c]).await;
        crate::radar::play::apply(
            &state,
            Some(&profile),
            &req,
            &mut response,
            ctx.as_deref(),
            &[],
            (false, false),
        )
        .await;
        let c = response.auto_play.as_ref().unwrap();
        let generation = state.plugins.provider_generation();
        state
            .seasons
            .remember_exact(&req, &response, &[], generation);
        let play = || {
            resolve_debrid_choice(
                &state,
                Selection {
                    device: req.device_id.as_deref(),
                    media: Some(&req.media_id),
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
                file_idx: Some(7),
                provider_file_id: None,
                file_path: None,
                byte_length: Some(c.size_bytes),
            },
            true,
            generation,
        );
        let served = SelectedFile {
            file_idx: Some(7),
            provider_file_id: None,
            file_path: Some(format!("Movies/{}", c.filename.as_deref().unwrap())),
            filename: c.filename.clone().unwrap(),
            byte_length: c.size_bytes,
        };
        let publish = |selected| {
            state.preflight.memo.publish(
                key.clone(),
                ResolvedPlayback {
                    direct_url: "https://fixture.invalid/movie".into(),
                    filename: c.filename.clone(),
                    size_bytes: Some(c.size_bytes),
                    headers: vec![],
                    selected,
                    expires_at_epoch: None,
                    account_scoped: false,
                },
            )
        };
        for selected in [
            None,
            Some(SelectedFile {
                file_idx: Some(8),
                ..served.clone()
            }),
            Some(SelectedFile {
                byte_length: c.size_bytes + 1,
                ..served.clone()
            }),
            Some(SelectedFile {
                file_path: Some("Movies/Other.mkv".into()),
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
        publish(Some(served));
        assert!(play().await.is_ok());
        crate::preflight::oracle::forget_sources(
            &state,
            generation,
            &[("torbox".into(), HASH.into())].into(),
        );
        assert!(
            play()
                .await
                .is_err_and(|e| e.status() == axum::http::StatusCode::CONFLICT)
        );
        state
            .seasons
            .remember_exact(&req, &response, &[], generation);
        state.seasons.forget_exact(&profile.id);
        assert!(
            play()
                .await
                .is_err_and(|e| e.status() == axum::http::StatusCode::CONFLICT)
        );
    }
}
