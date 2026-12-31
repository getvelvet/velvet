//! Resolve an episode against this viewer's bookmarks. Enrollment freezes the
//! first unwatched episode for a copy. A whole season stays navigable from
//! the first unwatched episode in that run, independent of the latest play.
use crate::BrainState;
use chrono::{DateTime, Utc};
use std::collections::BTreeMap;
use velvet_proto::{
    AliasState, MediaItem, MediaKind, UnitKind, UpNextRef, WatchProgress,
    radar::{Entry, Mode, Request},
};

#[derive(Clone, Copy)]
struct Bookmark {
    at: DateTime<Utc>,
    watched: bool,
    position_secs: f64,
    duration_secs: Option<f64>,
    percent: f32,
}

impl From<WatchProgress> for Bookmark {
    fn from(row: WatchProgress) -> Self {
        Self {
            at: row.last_played,
            watched: row.watched,
            position_secs: row.position_secs,
            duration_secs: row.duration_secs,
            percent: row.percent,
        }
    }
}

type Progress = BTreeMap<(u16, u16), Bookmark>;

pub(super) struct Bookmarks(Progress);

fn record(rows: &mut Progress, season: u16, ep: u16, bookmark: Bookmark) {
    if rows
        .get(&(season, ep))
        .is_none_or(|row| row.at <= bookmark.at)
    {
        rows.insert((season, ep), bookmark);
    }
}

pub(super) async fn bookmarks(
    state: &BrainState,
    request: &Request,
    progress: Vec<WatchProgress>,
) -> Bookmarks {
    // The same unit may have history under more than one spelling. A newer
    // partial play must not be skipped because of an older completed row.
    let mut rows = Progress::new();
    for mut row in progress {
        if let Some(ep) = row.episode {
            state.db.normalize_watched(&mut row, Some(request.kind));
            record(&mut rows, row.season.unwrap_or(1), ep, row.into());
        }
    }
    if velvet_db::is_native_media_id(&request.media_id) {
        add_native_progress(state, request, &mut rows).await;
    }
    Bookmarks(rows)
}

impl Bookmarks {
    pub(super) fn first_unwatched(&self, season: u16, last: u16) -> Option<u16> {
        (1..=last).find(|ep| !self.0.get(&(season, *ep)).is_some_and(|row| row.watched))
    }
}

/// Saved provides artwork. The monitor owns the playback coordinates, even
/// if Continue Watching is on another episode or a different anime part.
pub(super) async fn arrival_card(
    state: &BrainState,
    entry: &Entry,
    mut item: MediaItem,
) -> Option<MediaItem> {
    let req = &entry.request;
    if req.kind == MediaKind::Movie {
        return Some(item);
    }
    let season = req.season?;
    let rows = bookmarks(state, req, state.db.title_watch_progress(&req.media_id)).await;
    let episode = match req.mode {
        Mode::Copy => req.episode?,
        // Stay inside this finished run even on a rewatch.
        Mode::Season => rows
            .first_unwatched(season, entry.assessment.total)
            .unwrap_or(1),
    };
    if velvet_db::is_native_media_id(&req.media_id) && item.id != req.media_id {
        if let Ok(Some(exact)) = state.db.get_catalog_item(&req.media_id).await {
            item = exact;
        } else {
            // The parent's external IDs describe the full series. The work
            // lookup supplies the correct provider coordinates for this part.
            item.ids = Default::default();
            if !req.title.trim().is_empty() {
                item.title.clone_from(&req.title);
            }
        }
    }
    item.id.clone_from(&req.media_id);
    item.kind = req.kind;
    item.work_id = req.work_id;
    item.saved = true;
    item.up_next = Some(UpNextRef {
        display_season: None,
        season,
        episode,
        air_date: None,
    });
    item.progress = rows
        .0
        .get(&(season, episode))
        .map(|p| WatchProgress {
            media_id: item.id.clone(),
            kind: item.kind,
            title: item.title.clone(),
            season: Some(season),
            episode: Some(episode),
            position_secs: p.position_secs,
            duration_secs: p.duration_secs,
            percent: p.percent,
            watched: p.watched,
            last_played: p.at,
        })
        .filter(velvet_db::has_resume_point);
    Some(item)
}

/// Match work detail's receipt and crosswalk overlay, without looking up
/// other cours or fetching metadata on the enrollment path.
async fn add_native_progress(state: &BrainState, request: &Request, progress: &mut Progress) {
    let work = if let Some(id) = crate::parse_work_id(&request.media_id) {
        id
    } else if let Some(al) = crate::parse_anilist_id(&request.media_id)
        && let Ok(velvet_db::Resolution::Resolved(r)) = state
            .db
            .resolve_work("anilist", "anime", &al.to_string(), None)
            .await
        && r.alias.state == AliasState::Confirmed
    {
        r.work_id
    } else {
        return;
    };
    if request.work_id.is_some_and(|id| id != work) {
        return;
    }
    if let Ok(mut overlay) = state.db.legacy_overlay(&[work]).await
        && let Some(rows) = overlay.remove(&work)
    {
        for row in rows.into_values() {
            if let Some(ep) = row.episode {
                record(progress, 1, ep, row.into());
            }
        }
    }
    let Ok(receipts) = state
        .db
        .watch_receipts_for_work(&velvet_db::viewer::current(), work)
        .await
    else {
        return;
    };
    for row in receipts {
        if row.unit_kind != UnitKind::Episode || row.season.is_some_and(|sn| sn != 1) {
            continue;
        }
        let (Some(first), Some(last)) = (row.unit_start, row.unit_end) else {
            continue;
        };
        for unit in first..=last.min(u32::from(u16::MAX)) {
            record(
                progress,
                1,
                unit as u16,
                Bookmark {
                    at: row.last_played,
                    watched: row.watched,
                    position_secs: row.position_secs,
                    duration_secs: row.duration_secs,
                    percent: row.percent,
                },
            );
        }
    }
}
