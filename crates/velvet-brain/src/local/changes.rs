//! Collect both sides of a file change before publishing it. Only hand
//! these IDs to Radar once the corresponding inventory write has committed.

use std::collections::HashSet;

use velvet_db::{adapters::AdapterFileIdentity, local::LocalFile};

use crate::BrainState;

#[derive(Default)]
pub(crate) struct InventoryChanges {
    ids: HashSet<String>,
}

impl InventoryChanges {
    fn matched(
        kind: &str,
        work: Option<i64>,
        tmdb: Option<i64>,
        imdb: Option<&str>,
    ) -> impl Iterator<Item = String> {
        // Radar canonicalizes series:, anime: and tv: to one show key.
        let namespace = if kind == "movie" { "movie" } else { "series" };
        [
            work.map(|id| format!("work:{id}")),
            tmdb.map(|id| format!("{namespace}:{id}")),
            imdb.map(str::to_owned),
        ]
        .into_iter()
        .flatten()
    }

    pub(crate) fn local(&mut self, file: &LocalFile) {
        self.ids.insert(format!("local:{}", file.file_id));
        self.ids
            .extend(file.local_show_id.iter().map(|id| format!("series:{id}")));
        if file.match_state != 0 {
            self.ids.extend(Self::matched(
                &file.media_kind,
                file.work_id,
                file.tmdb_id,
                file.imdb_id.as_deref(),
            ));
        }
    }

    pub(crate) fn adapter_keys(item: &AdapterFileIdentity<'_>) -> impl Iterator<Item = String> {
        std::iter::once(format!("adapter:{}", item.item_uid)).chain(
            Self::matched(item.media_kind, item.work_id, item.tmdb_id, item.imdb_id)
                .filter(move |_| item.match_state != 0),
        )
    }

    pub(crate) fn extend(&mut self, keys: impl IntoIterator<Item = String>) {
        self.ids.extend(keys);
    }

    pub(super) fn include_edits(&mut self, edits: impl Iterator<Item = LocalFile>) {
        for file in edits {
            if self.ids.contains(&format!("local:{}", file.file_id)) {
                self.local(&file);
            }
        }
    }

    pub(crate) async fn refresh(self, state: &BrainState) {
        if !self.ids.is_empty() {
            state
                .refresh_radar_inventory(&self.ids.into_iter().collect::<Vec<_>>())
                .await;
        }
    }
}

pub(crate) fn same_match(before: &LocalFile, after: &LocalFile) -> bool {
    before.work_id == after.work_id
        && before.tmdb_id == after.tmdb_id
        && before.imdb_id == after.imdb_id
        && before.local_show_id == after.local_show_id
        && (before.match_state != 0) == (after.match_state != 0)
}

#[cfg(test)]
pub(crate) mod tests {
    use crate::BrainState;
    use velvet_proto::{
        MediaKind,
        radar::{Mode, Request},
    };

    pub(crate) async fn monitor(state: &BrainState, media_id: &str, work_id: Option<i64>) {
        let request = Request {
            media_id: media_id.into(),
            title: "Fixture".into(),
            kind: MediaKind::Movie,
            mode: Mode::Copy,
            season: None,
            episode: None,
            work_id,
        };
        let (key, _) = state
            .db
            .set_saved(media_id, request.kind, &request.title, work_id, true)
            .await
            .unwrap();
        assert!(state.db.monitor_title(&key, &request).await.unwrap());
    }

    pub(crate) async fn generations<const N: usize>(
        state: &BrainState,
        media: [&str; N],
    ) -> [i64; N] {
        let rows = state.db.radar_due(i64::MAX, 100).await.unwrap();
        media.map(|id| {
            rows.iter()
                .find(|r| r.request.media_id == id)
                .unwrap()
                .generation
        })
    }
}
