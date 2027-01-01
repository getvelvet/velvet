//! File positions are meaningful only alongside the progress that saved them.
//! Keep them independent of the lease, which changes on every play.
use super::{Connection, PlayheadKey, VelvetDb, viewer, works};
use anyhow::{Result, ensure};
use velvet_proto::{PartBookmark, ResumePart, WatchProgress};

// Native episodes can arrive without a season or with the TV's default season 1.
// Keep the actual season on disk so the join to watch_progress stays exact.
fn sibling_season(title: &str, season: i64) -> Option<i64> {
    match season {
        -1 if title.starts_with("work:") => Some(1),
        1 if title.starts_with("work:") => Some(-1),
        _ => None,
    }
}

impl VelvetDb {
    pub(crate) async fn part_title_keys(&self, media_id: &str) -> Result<Vec<String>> {
        if crate::is_native_media_id(media_id)
            && let Some(work) = self.resolve_legacy_media_id(media_id).await?
        {
            return Ok(vec![format!("work:{work}")]);
        }
        Ok(self.cache.title_keys(media_id))
    }

    /// Called only for accepted rows, inside their progress transaction.
    /// A native alias can be learned by this very write, before cache publication.
    pub(crate) async fn write_part_bookmark(
        &self,
        conn: &Connection,
        bridge: &works::LegacyBridge,
        row: &WatchProgress,
        part: Option<&PartBookmark>,
    ) -> Result<()> {
        if row.episode.is_none() {
            return Ok(());
        }
        let key = PlayheadKey::of_progress(&viewer::current(), row);
        let titles = if crate::is_native_media_id(&key.title_key)
            && let Some(work) = bridge.pending.lookup(&self.cache, &key.title_key)
        {
            vec![format!("work:{}", work.work_id)]
        } else {
            self.cache.title_keys(&key.title_key)
        };
        for (index, title) in titles.iter().enumerate() {
            let part = part.filter(|_| index == 0 && !row.watched);
            let sibling = sibling_season(title, key.season_num);
            if part.is_none() || sibling.is_some() {
                conn.prepare_cached(
                    "DELETE FROM part_bookmarks WHERE viewer_id=?1 AND title_key=?2
                     AND season_num IN (?3, ?4) AND unit_num=?5",
                )
                .await?
                .execute((
                    key.viewer_id.as_str(),
                    title.as_str(),
                    key.season_num,
                    sibling,
                    key.unit_num,
                ))
                .await?;
            }
            if let Some(part) = part {
                ensure!(
                    part.is_valid() && row.position_secs.is_finite() && row.position_secs >= 0.0,
                    "invalid part bookmark"
                );
                conn.prepare_cached(
                    "INSERT OR REPLACE INTO part_bookmarks
                     (viewer_id, title_key, season_num, unit_num, media_id, candidate_id, start_secs, bookmark_secs, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)"
                )
                .await?
                .execute((
                    key.viewer_id.as_str(),
                    title.as_str(),
                    key.season_num,
                    key.unit_num,
                    row.media_id.as_str(),
                    part.candidate_id.as_str(),
                    part.start_secs,
                    row.position_secs,
                    row.last_played.to_rfc3339(),
                ))
                .await?;
            }
        }
        Ok(())
    }

    /// Read the viewer's file and current unit together under the connection lock.
    pub async fn resume_part(
        &self,
        media_id: &str,
        season: Option<u16>,
        episode: u16,
    ) -> Result<Option<ResumePart>> {
        let viewer = viewer::current();
        if viewer == viewer::GUEST {
            return Ok(None);
        }
        self.know_title(media_id).await?;
        let titles = self.part_title_keys(media_id).await?;
        let conn = self.lock_conn().await?;
        let key = self.playhead_key(&viewer, media_id, season, Some(episode));
        for title in &titles {
            let sibling = sibling_season(title, key.season_num);
            let mut rows = conn
                .prepare_cached(
                    "SELECT b.candidate_id, b.start_secs, b.bookmark_secs FROM part_bookmarks b
                     JOIN watch_progress p ON p.viewer_id=b.viewer_id AND p.media_id=b.media_id
                          AND p.season=b.season_num AND p.episode=b.unit_num
                     WHERE b.viewer_id=?1 AND b.title_key=?2 AND b.season_num IN (?3, ?5) AND b.unit_num=?4
                       AND p.watched=0 AND abs(p.position_secs - b.bookmark_secs) <= 1.0
                     ORDER BY b.updated_at DESC LIMIT 1",
                )
                .await?
                .query((
                    viewer.as_str(),
                    title.as_str(),
                    key.season_num,
                    key.unit_num,
                    sibling,
                ))
                .await?;
            let Some(row) = rows.next().await? else {
                continue;
            };
            let saved = ResumePart {
                candidate_id: row.get(0)?,
                start_secs: row.get(1)?,
                bookmark_secs: row.get(2)?,
            };
            let matches =
                |pos: f64, watched: bool| !watched && (pos - saved.bookmark_secs).abs() <= 1.0;
            let current = if let Some(work) = title
                .strip_prefix("work:")
                .and_then(|s| s.parse::<i64>().ok())
            {
                // The receipt projection is the winner across work: and al: spellings.
                let mut receipts = conn
                    .prepare_cached(
                        "SELECT position_secs, watched, percent, last_played, timer_stopped FROM watch_receipts
                         WHERE viewer_id=?1 AND work_id=?2 AND unit_kind=?3 AND season_num IN (?4,-1)
                         AND unit_start <= ?5 AND unit_end >= ?5 ORDER BY last_played DESC LIMIT 1",
                    )
                    .await?
                    .query((
                        viewer.as_str(),
                        work,
                        if season == Some(0) {
                            "special"
                        } else {
                            "episode"
                        },
                        if sibling.is_some() { 1 } else { key.season_num },
                        key.unit_num,
                    ))
                    .await?;
                let Some(r) = receipts.next().await? else {
                    return Ok(None);
                };
                let watched =
                    r.get::<i64>(1)? != 0 || (r.get::<i64>(4)? == 0 && r.get::<f64>(2)? >= 88.0);
                if !matches(r.get(0)?, watched) {
                    return Ok(None);
                }
                // Anime detail also overlays newer TMDb progress through confirmed crosswalks.
                let played = crate::parse_timestamp(&r.get::<String>(3)?);
                drop(receipts);
                drop(rows);
                drop(conn);
                if sibling.is_some()
                    && let Some(mapped) = self
                        .legacy_overlay(&[work])
                        .await?
                        .get(&work)
                        .and_then(|units| units.get(&u32::from(episode)))
                    && mapped.last_played > played
                {
                    return Ok(None);
                }
                true
            } else {
                self.cache
                    .spellings(media_id)
                    .iter()
                    .filter_map(|id| self.cache.exact_progress(id, season, Some(episode)))
                    .reduce(|a, b| if works::beats(&b, &a) { b } else { a })
                    .is_some_and(|p| matches(p.position_secs, p.watched))
            };
            return Ok(current.then_some(saved));
        }
        Ok(None)
    }
}
