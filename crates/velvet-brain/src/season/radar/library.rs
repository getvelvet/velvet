//! SQLite/Turso index reads only. In particular, don't call the stream or
//! subtitle endpoints: even discovering a sidecar there mints a ticket.
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use anyhow::Result;
use regex::Regex;
use velvet_db::{adapters::AdapterLookup, local::LocalLookup, pins::MAX_FILE_BYTES};

use velvet_proto::MediaKind;

use crate::anime_numbering::WorkNumbering;

use super::{BrainState, Edition, File, Hint, Observation, Origin, Target, adapters, local, pins};

const PER_ORIGIN: usize = 4;

// The index matches work OR TMDb OR IMDb. One agreeing ID cannot override
// another ID that points at a different film or show.
fn agrees<T: PartialEq>(a: Option<T>, b: Option<T>) -> bool {
    !matches!((a, b), (Some(a), Some(b)) if a != b)
}

fn edition(scope: String, parent: String, name: &str, id: &str) -> Edition {
    // Keep the parent, release group, version and encoding labels. Two files
    // from the same server alone are not evidence of a consistent edition.
    static EPISODE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(^|[^a-z0-9])(?:s[0-9]{1,3}e|[0-9]{1,2}x|e| - )[0-9]{1,5}([^a-z0-9]|$)")
            .unwrap()
    });
    let signature = if EPISODE.is_match(name) {
        EPISODE.replace(name, "$1#$2").to_lowercase()
    } else {
        id.to_owned()
    };
    Edition::Library(scope, parent, signature)
}

fn eligible(name: &str, bytes: u64, coords: Option<(u16, u16)>, unit: u16, numbered: bool) -> bool {
    if !(1..=MAX_FILE_BYTES).contains(&bytes)
        || pins::normalize_path(name).is_none()
        || pins::is_noise(name)
    {
        return false;
    }
    let Some((season, episode)) = coords else {
        return matches!(
            pins::indexed_episode(name),
            pins::IndexedEpisode::Unnumbered
        );
    };
    numbered
        || local::OwnedLookup::matches_episode(
            name,
            Some(i64::from(season)),
            i64::from(episode),
            Some(u32::from(unit)),
        )
}

pub(super) async fn gather(
    state: &BrainState,
    obs: &mut Observation,
    target: Option<&Target>,
    profile: Option<&velvet_proto::profiles::Profile>,
) -> Result<()> {
    let local_roots: HashSet<_> = if state.has_local_libraries() {
        state
            .db
            .local_libraries()
            .await?
            .into_iter()
            .filter(|lib| {
                lib.status == "online"
                    && profile
                        .is_none_or(|p| crate::parental::local_library_allowed(p, &lib.library_id))
                    && state
                        .local_config(&lib.library_id)
                        .is_some_and(|cfg| cfg.path == std::path::Path::new(&lib.root_path))
            })
            .map(|lib| lib.library_id)
            .collect()
    } else {
        HashSet::new()
    };
    let active = state.adapters.available_inventory(&state.db).await?;
    if state.has_local_libraries() || !active.is_empty() {
        obs.can_verify_sources = true;
    }
    if local_roots.is_empty() && active.is_empty() {
        return Ok(());
    }
    let r = &obs.request;
    let tmdb = r
        .ids
        .tmdb
        .or_else(|| crate::parse_tmdb_id(&r.media))
        .or_else(|| target.and_then(|t| t.show))
        .and_then(|id| i64::try_from(id).ok());
    let imdb = r.ids.imdb.as_deref();
    let local_show = velvet_db::local::parse_local_show_id(&r.media);
    let direct_local = local::file_id(&r.media);
    let direct_adapter = adapters::parse_adapter_media_id(&r.media);
    // Files that don't use TMDb's numbers are found as playback finds them.
    let native = match target
        .and_then(|t| t.work)
        .filter(|_| r.kind != MediaKind::Movie)
    {
        Some(work) => match state.db.get_work(work).await? {
            Some(work) => Some(WorkNumbering::load(state, &work).await?).filter(|n| !n.is_plain()),
            None => None,
        },
        None => None,
    };
    let mut owned = Vec::new();
    for &unit in &obs.units {
        let coords = target.and_then(|t| super::coordinates(t, unit));
        if unit != 0 && coords.is_none() {
            obs.unknown = true;
            continue;
        }
        let season = coords.map(|(s, _)| i64::from(s));
        let episode = coords.map(|(_, e)| i64::from(e));
        let abs_episode = target
            .filter(|t| t.season.is_none() && t.spans.is_empty())
            .map(|_| i64::from(unit));
        let lookup = match &native {
            Some(numbering) if unit != 0 => {
                let Some(found) = local::OwnedLookup::for_unit(obs.work, numbering, unit.into())
                else {
                    continue;
                };
                Some(found)
            }
            _ => None,
        };
        if !local_roots.is_empty() && direct_adapter.is_none() {
            let mut files = if let Some(id) = direct_local {
                state.db.local_file(id).await?.into_iter().collect()
            } else if let Some(lookup) = &lookup {
                lookup.local_files(state, r.kind).await?
            } else {
                state
                    .db
                    .local_lookup(LocalLookup {
                        media_kind: r.kind.as_str(),
                        tmdb_id: tmdb,
                        imdb_id: imdb,
                        work_id: obs.work,
                        season,
                        episode,
                        abs_episode,
                        local_show_id: local_show,
                    })
                    .await?
            };
            files.retain(|f| {
                local_roots.contains(&f.library_id)
                    && (direct_local.is_some() || f.local_show_id.as_deref() == local_show)
            });
            obs.unknown |= files.len() > PER_ORIGIN;
            let ids: Vec<_> = files.iter().map(|f| f.file_id.as_str()).collect();
            let units = state.db.local_units_for_files(&ids).await?;
            for f in files.iter().take(PER_ORIGIN) {
                let numbered = lookup.is_some()
                    || units
                        .get(&f.file_id)
                        // An exact offer is one episode, never a file with several.
                        .is_some_and(|rows| {
                            rows.len() == 1 && local::nfo_numbered(rows, season, episode)
                        });
                let name = local::filename(f);
                let bytes = u64::try_from(f.revision.size_bytes).unwrap_or_default();
                if !local::valid_id(&f.file_id)
                    || local::local_uid(&f.uid).is_none()
                    || ((unit == 0) != (f.media_kind == "movie"))
                    || !agrees(obs.work, f.work_id)
                    || (lookup.is_none() && !agrees(tmdb, f.tmdb_id))
                    || !agrees(imdb, f.imdb_id.as_deref())
                    || !eligible(name, bytes, coords, unit, numbered)
                {
                    continue;
                }
                let id = format!("local:{}", f.file_id);
                let parent = f
                    .rel_path
                    .rsplit_once(['/', '\\'])
                    .map_or("", |(dir, _)| dir);
                let sidecars = state
                    .db
                    .local_sidecars(&f.file_id)
                    .await?
                    .into_iter()
                    .filter(|s| !s.forced)
                    .filter_map(|s| s.lang)
                    .take(32)
                    .collect();
                owned.push(File {
                    edition: edition(
                        format!("local:{}", f.library_id),
                        parent.to_owned(),
                        name,
                        &id,
                    ),
                    hint: Hint {
                        unit,
                        quality: None,
                        unique_length: false,
                        origin: Origin::Owned { id },
                        hash: f.uid.clone(),
                        path: name.into(),
                        bytes,
                    },
                    label: String::new(),
                    seeders: 0,
                    hints: None,
                    sidecars,
                });
            }
        }
        if !active.is_empty() && direct_local.is_none() {
            let mut rows = if let Some(id) = direct_adapter {
                state.db.adapter_candidates_for_item(id).await?
            } else if let Some(lookup) = &lookup {
                lookup.adapter_rows(state, r.kind).await?
            } else {
                state
                    .db
                    .adapter_lookup(AdapterLookup {
                        media_kind: r.kind.as_str(),
                        tmdb_id: tmdb,
                        imdb_id: imdb,
                        work_id: obs.work,
                        season,
                        episode,
                        abs_episode,
                    })
                    .await?
            };
            // Rows kept for recovery must not crowd out a different,
            // available server before the per-origin cap is applied.
            rows.retain(|row| {
                active.contains_key(&row.item.adapter_id)
                    && profile.is_none_or(|p| {
                        crate::parental::adapter_library_allowed(
                            p,
                            &row.item.adapter_id,
                            &row.item.library_keys,
                        )
                    })
            });
            obs.unknown |= rows.len() > PER_ORIGIN;
            for row in rows.iter().take(PER_ORIGIN) {
                let (item, v) = (&row.item, &row.variant);
                let name = v.filename.as_str();
                let bytes = u64::try_from(v.size_bytes).unwrap_or_default();
                if item.adapter_id != v.adapter_id
                    || adapters::adapter_id_from_uid(&v.variant_uid) != Some(&v.adapter_id)
                    || adapters::variant_facts_hash(&v.variant_uid, &v.revision) != v.facts_hash
                    || ((unit == 0) != (item.media_kind == "movie"))
                    || !agrees(obs.work, item.work_id)
                    || (lookup.is_none() && !agrees(tmdb, item.tmdb_id))
                    || !agrees(imdb, item.imdb_id.as_deref())
                    || !eligible(name, bytes, coords, unit, lookup.is_some())
                {
                    continue;
                }
                let id = format!("adapter:{}", v.variant_uid);
                let sidecars = state
                    .db
                    .adapter_sidecars(&v.variant_uid)
                    .await?
                    .into_iter()
                    .filter(|s| !s.forced)
                    .filter_map(|s| s.lang)
                    .take(32)
                    .collect();
                owned.push(File {
                    edition: edition(
                        format!("adapter:{}", v.adapter_id),
                        item.parent_upstream_id.clone().unwrap_or_default(),
                        name,
                        &id,
                    ),
                    hint: Hint {
                        unit,
                        quality: None,
                        unique_length: false,
                        origin: Origin::Owned { id },
                        hash: v.facts_hash.clone(),
                        path: name.into(),
                        bytes,
                    },
                    label: String::new(),
                    seeders: 0,
                    hints: None,
                    sidecars,
                });
            }
        }
    }
    // Combined files have no per-episode boundary. This also catches an
    // unnumbered local file indexed for two units when watching just one.
    let mut counts = HashMap::<_, usize>::new();
    for f in &owned {
        *counts.entry(f.hint.hash.clone()).or_default() += 1;
    }
    let local_ids: Vec<_> = owned
        .iter()
        .filter_map(|f| match &f.hint.origin {
            Origin::Owned { id } if f.hint.unit != 0 => local::file_id(id),
            _ => None,
        })
        .collect();
    let mappings = state.db.local_units_for_files(&local_ids).await?;
    for f in owned {
        if counts[&f.hint.hash] != 1 {
            continue;
        }
        if let Origin::Owned { id } = &f.hint.origin
            && f.hint.unit != 0
            && let Some(id) = local::file_id(id)
            && mappings.get(id).is_none_or(|rows| rows.len() != 1)
        {
            continue;
        }
        obs.files.push(f);
    }
    Ok(())
}
