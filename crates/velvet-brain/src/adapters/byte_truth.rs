//! Revision-keyed Matroska byte evidence. Runs contain only parsed media data;
//! transport state and credentials are borrowed by the leader, never stored.
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use anyhow::{Result, bail};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio::time::Instant;

use super::AdaptersService;
use super::proxy::{AdapterRangeReply, AdapterSource, AdapterTickets, read_adapter_probe_range};
use crate::preflight::model::{
    AudioTrack, Container, ContainerFacts, CuesState, SparseBytes, Step, SubTrack,
};
use crate::preflight::{HEAD_WINDOW, MAX_NEED, PROBE_BUDGET, cues, mkv, mp4, sniff};

const HEAD_CHECK: usize = 4096;
const CACHE_ENTRIES: usize = 64;
const PROTECTED_ENTRIES: usize = CACHE_ENTRIES * 3 / 4;
const CACHE_BYTES: usize = 16 * 1024 * 1024;
const PROBE_BYTES: usize = 8 * 1024 * 1024;
const PROBE_RANGES: usize = 24;
const MAX_FLIGHTS: usize = 6;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    adapter: String,
    variant: String,
    revision: [u8; 16],
}

impl From<&AdapterSource> for Key {
    fn from(source: &AdapterSource) -> Self {
        Self {
            adapter: source.adapter_id.clone(),
            variant: source.variant_uid.clone(),
            revision: AdapterTickets::revision_digest(&source.revision),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Truth {
    pub facts: ContainerFacts,
    pub cues: Option<Arc<cues::CueIndex>>,
    seek_positions: [Option<u64>; 5],
    validator: Option<[u8; 32]>,
    head_digest: [u8; 32],
}

impl Truth {
    fn weight(&self) -> usize {
        let label_bytes = |lang: &Option<String>, title: &Option<String>| {
            lang.as_ref().map_or(0, String::capacity) + title.as_ref().map_or(0, String::capacity)
        };
        let tracks = &self.facts;
        let track_bytes = tracks.audio_tracks.capacity() * std::mem::size_of::<AudioTrack>()
            + tracks.sub_tracks.capacity() * std::mem::size_of::<SubTrack>()
            + tracks
                .audio_tracks
                .iter()
                .map(|t| label_bytes(&t.lang, &t.title))
                .sum::<usize>()
            + tracks
                .sub_tracks
                .iter()
                .map(|t| label_bytes(&t.lang, &t.title))
                .sum::<usize>();
        std::mem::size_of::<Self>()
            + track_bytes
            + self.cues.as_ref().map_or(0, |index| {
                std::mem::size_of::<cues::CueIndex>()
                    + index.keyframes_ms.capacity() * std::mem::size_of::<i64>()
                    + index.tracks.capacity() * std::mem::size_of::<cues::CueTrack>()
                    + index
                        .tracks
                        .iter()
                        .map(|track| {
                            label_bytes(&track.sub.lang, &track.sub.title)
                                + track.cues.capacity() * std::mem::size_of::<(i64, Option<i64>)>()
                                + track.events.capacity() * std::mem::size_of::<cues::CueEvent>()
                                + track.codec_private.as_ref().map_or(0, Vec::capacity)
                                + match &track.encoding {
                                    mkv::TrackEncoding::HeaderStrip(bytes) => bytes.capacity(),
                                    _ => 0,
                                }
                        })
                        .sum::<usize>()
            })
    }

    fn matches(&self, actual: &AdapterRangeReply) -> bool {
        self.facts.size_bytes == Some(actual.total)
            && self.validator == actual.validator
            && self
                .seek_positions
                .iter()
                .flatten()
                .all(|&at| at < actual.total)
            && self.head_digest == head_digest(&actual.bytes)
    }
}

struct Entry {
    truth: Arc<Truth>,
    weight: usize,
    used: u64,
    protected: bool,
}

type Sender = Arc<watch::Sender<FlightResult>>;

#[derive(Clone)]
enum FlightResult {
    Pending,
    Done(Option<Arc<Truth>>, u64),
}

#[derive(Default)]
struct State {
    entries: HashMap<Key, Entry>,
    flights: HashMap<Key, Sender>,
    used: u64,
    bytes: usize,
    invalidation: u64,
}

impl State {
    fn remove(&mut self, key: &Key) {
        if let Some(entry) = self.entries.remove(key) {
            self.bytes -= entry.weight;
        }
    }

    fn touch(&mut self, key: &Key) {
        self.used += 1;
        let Some(entry) = self.entries.get_mut(key) else {
            return;
        };
        let promoted = !entry.protected;
        entry.used = self.used;
        entry.protected = true;
        if promoted
            && self.entries.values().filter(|e| e.protected).count() > PROTECTED_ENTRIES
            && let Some(oldest) = self
                .entries
                .values_mut()
                .filter(|e| e.protected)
                .min_by_key(|e| e.used)
        {
            oldest.protected = false;
        }
    }

    fn insert(&mut self, key: Key, truth: Arc<Truth>) {
        let weight =
            truth.weight() + key.adapter.len() + key.variant.len() + std::mem::size_of::<Entry>();
        self.remove(&key);
        if weight > CACHE_BYTES {
            return;
        }
        while self.entries.len() >= CACHE_ENTRIES || self.bytes + weight > CACHE_BYTES {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, e)| (e.protected, e.used))
                .map(|(key, _)| key.clone())
                .expect("non-empty cache over capacity");
            self.remove(&oldest);
        }
        self.used += 1;
        self.bytes += weight;
        self.entries.insert(
            key,
            Entry {
                truth,
                weight,
                used: self.used,
                protected: false,
            },
        );
    }

    fn invalidate(&mut self, matches: impl Fn(&Key, Option<u64>) -> bool) {
        self.invalidation += 1;
        self.entries.retain(|key, entry| {
            let valid = !matches(key, entry.truth.facts.size_bytes);
            if !valid {
                self.bytes -= entry.weight;
            }
            valid
        });
        self.flights.retain(|key, _| !matches(key, None));
    }
}

#[derive(Default)]
pub(crate) struct ByteTruthCache {
    state: Mutex<State>,
}

impl ByteTruthCache {
    pub(crate) fn purge_adapter(&self, id: &str) {
        self.state
            .lock()
            .unwrap()
            .invalidate(|key, _| key.adapter == id);
    }

    pub(crate) fn invalidate_variant(&self, target: &Key) {
        self.state
            .lock()
            .unwrap()
            .invalidate(|key, _| key == target);
    }

    pub(crate) fn tracked_variants(&self, adapter: &str) -> HashSet<String> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .entries
            .keys()
            .chain(state.flights.keys())
            .filter(|key| key.adapter == adapter)
            .map(|key| key.variant.clone())
            .collect()
    }

    pub(crate) fn reconcile(&self, adapter: &str, live: &HashMap<&str, ([u8; 16], u64)>) {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .invalidate(|key, size| {
                key.adapter == adapter
                    && !live.get(key.variant.as_str()).is_some_and(|&(rev, bytes)| {
                        key.revision == rev
                            && size.is_none_or(|previous| bytes == 0 || previous == bytes)
                    })
            });
    }

    pub(crate) async fn probe(
        &self,
        adapters: &AdaptersService,
        source: &AdapterSource,
    ) -> Option<Arc<Truth>> {
        if !adapters.is_generation_live(&source.adapter_id, source.generation) {
            return None;
        }
        let key = Key::from(source);
        let deadline = Instant::now() + PROBE_BUDGET;
        let access = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(flight) = state.flights.get(&key) {
                Access::Wait(flight.subscribe())
            } else {
                if state.flights.len() >= MAX_FLIGHTS {
                    return None;
                }
                let cached = state.entries.get(&key).map(|entry| entry.truth.clone());
                let (sender, _) = watch::channel(FlightResult::Pending);
                let sender = Arc::new(sender);
                state.flights.insert(key.clone(), sender.clone());
                Access::Lead(
                    Leader {
                        state: &self.state,
                        key: key.clone(),
                        sender,
                    },
                    cached,
                )
            }
        };
        match access {
            Access::Wait(mut receiver) => {
                let result = tokio::time::timeout_at(
                    deadline,
                    receiver.wait_for(|v| matches!(v, FlightResult::Done(..))),
                )
                .await
                .ok()?
                .ok()?
                .clone();
                let FlightResult::Done(truth, revision) = result else {
                    return None;
                };
                let current = {
                    let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.invalidation == revision
                        || truth
                            .as_ref()
                            .zip(state.entries.get(&key))
                            .is_some_and(|(result, entry)| Arc::ptr_eq(result, &entry.truth))
                };
                if current && adapters.is_generation_live(&source.adapter_id, source.generation) {
                    return truth;
                }
                None
            }
            Access::Lead(leader, cached) => {
                let checked = probe_ranges(adapters, source, cached.as_deref(), deadline, || {
                    let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if state
                        .flights
                        .get(&leader.key)
                        .is_some_and(|flight| Arc::ptr_eq(flight, &leader.sender))
                        && state.entries.contains_key(&leader.key)
                    {
                        state.remove(&leader.key);
                        state.invalidation += 1;
                    }
                })
                .await;
                // Validate runtime outside the cache lock. A replacement also purges the flight.
                let live = adapters.is_generation_live(&source.adapter_id, source.generation);
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if !live
                    || !state
                        .flights
                        .get(&leader.key)
                        .is_some_and(|s| Arc::ptr_eq(s, &leader.sender))
                {
                    return None;
                }
                let result = match checked {
                    Ok(Probe::Hit) => {
                        let still_current = cached
                            .as_ref()
                            .zip(state.entries.get(&leader.key))
                            .is_some_and(|(truth, entry)| Arc::ptr_eq(truth, &entry.truth));
                        if still_current {
                            state.touch(&leader.key);
                            cached
                        } else {
                            None
                        }
                    }
                    Ok(Probe::Read(truth, complete)) => {
                        state.remove(&leader.key);
                        if complete {
                            state.insert(leader.key.clone(), truth.clone());
                        }
                        Some(truth)
                    }
                    Err(error) => {
                        if error.is::<Changed>() {
                            state.remove(&leader.key);
                        }
                        None
                    }
                };
                leader
                    .sender
                    .send_replace(FlightResult::Done(result.clone(), state.invalidation));
                result
            }
        }
    }
}

enum Access<'a> {
    Wait(watch::Receiver<FlightResult>),
    Lead(Leader<'a>, Option<Arc<Truth>>),
}

struct Leader<'a> {
    state: &'a Mutex<State>,
    key: Key,
    sender: Sender,
}

impl Drop for Leader<'_> {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state
            .flights
            .get(&self.key)
            .is_some_and(|s| Arc::ptr_eq(s, &self.sender))
        {
            state.flights.remove(&self.key);
        }
    }
}

enum Probe {
    Hit,
    Read(Arc<Truth>, bool),
}

fn head_digest(head: &[u8]) -> [u8; 32] {
    Sha256::digest(&head[..head.len().min(HEAD_CHECK)]).into()
}

async fn probe_ranges(
    adapters: &AdaptersService,
    source: &AdapterSource,
    cached: Option<&Truth>,
    deadline: Instant,
    invalidate: impl FnOnce(),
) -> Result<Probe> {
    let first = if cached.is_some() {
        HEAD_CHECK
    } else {
        HEAD_WINDOW as usize
    };
    let head = tokio::time::timeout_at(
        deadline,
        read_adapter_probe_range(adapters, source, 0, first),
    )
    .await??;
    if source.size_bytes > 0 && source.size_bytes != head.total {
        invalidate();
        bail!("adapter size changed");
    }
    if let Some(entry) = cached {
        if entry.matches(&head) {
            return Ok(Probe::Hit);
        }
        invalidate();
    }
    let size = head.total;
    let validator = head.validator;
    let digest = head_digest(&head.bytes);
    let mut read = Reader {
        adapters,
        source,
        validator,
        deadline,
        bytes_left: PROBE_BYTES - head.bytes.len(),
        ranges_left: PROBE_RANGES - 1,
        sparse: SparseBytes::new(Some(size)),
        size,
    };
    read.sparse.insert(0, head.bytes);
    if first == HEAD_CHECK {
        read.fetch(vec![(0, HEAD_WINDOW)]).await?;
    }
    let container = sniff(read.sparse.available_from(0));
    let mut complete = true;
    let mut facts = loop {
        let (step, settle): (Step, fn(&SparseBytes) -> Option<ContainerFacts>) = match container {
            Container::Mkv => (
                mkv::probe_step(&read.sparse, None).0,
                mkv::parse_mkv_partial,
            ),
            Container::Mp4 => (mp4::parse_mp4(&read.sparse), mp4::parse_mp4_partial),
            Container::Unknown => bail!("unsupported adapter container"),
            container => {
                break ContainerFacts {
                    container,
                    ..ContainerFacts::default()
                };
            }
        };
        let needs = match step {
            Step::Done(facts) => break facts,
            Step::Fail(_) => bail!("invalid adapter container"),
            Step::Need { offset, len } => vec![(offset, len)],
            Step::NeedMany(needs) => needs,
        };
        if !read.fetch(needs).await? {
            complete = false;
            break settle(&read.sparse)
                .ok_or_else(|| anyhow::anyhow!("adapter probe budget exhausted"))?;
        }
    };
    let cues = if container == Container::Mkv && facts.cues == CuesState::Present {
        loop {
            let needs = match cues::read_cues(&read.sparse) {
                cues::CueStep::Done(index) => break Some(Arc::new(index)),
                cues::CueStep::Fail(_) => break None,
                cues::CueStep::Need { offset, len } => vec![(offset, len)],
                cues::CueStep::NeedMany(needs) => needs,
            };
            match read.fetch(needs).await {
                Ok(true) => {}
                Err(error) if error.is::<Changed>() => return Err(error),
                _ => break None,
            }
        }
    } else {
        None
    };
    if container != Container::Mkv {
        facts.cues = CuesState::Absent;
    }
    facts.size_bytes = Some(size);
    let cacheable = complete
        && container == Container::Mkv
        && facts.tracks_complete
        && (facts.vcodec.is_some() || !facts.audio_tracks.is_empty())
        && (facts.cues == CuesState::Absent
            || cues
                .as_ref()
                .is_some_and(|index| !index.keyframes_ms.is_empty() || !index.tracks.is_empty()));
    let seek_positions = if cacheable {
        mkv::seek_positions(&read.sparse)
    } else {
        [None; 5]
    };
    Ok(Probe::Read(
        Arc::new(Truth {
            facts,
            cues,
            seek_positions,
            validator,
            head_digest: digest,
        }),
        cacheable,
    ))
}

struct Reader<'a> {
    adapters: &'a AdaptersService,
    source: &'a AdapterSource,
    sparse: SparseBytes,
    validator: Option<[u8; 32]>,
    size: u64,
    deadline: Instant,
    bytes_left: usize,
    ranges_left: usize,
}

impl Reader<'_> {
    async fn fetch(&mut self, needs: Vec<(u64, u64)>) -> Result<bool> {
        let needs = needs
            .into_iter()
            .map(|(at, len)| (at, len.min(self.size.saturating_sub(at)).min(MAX_NEED)))
            .collect();
        let mut batch = Vec::new();
        for (at, len) in crate::preflight::coalesce_windows(needs) {
            let covered = self.sparse.available_from(at).len().min(len as usize);
            let missing = len as usize - covered;
            if missing == 0 {
                continue;
            }
            if self.ranges_left == 0 || missing > self.bytes_left {
                break;
            }
            let start = at + covered as u64;
            self.bytes_left -= missing;
            self.ranges_left -= 1;
            batch.push((start, missing));
        }
        if batch.is_empty() {
            return Ok(false);
        }
        let replies =
            tokio::time::timeout_at(
                self.deadline,
                futures::future::join_all(batch.iter().map(|&(at, len)| {
                    read_adapter_probe_range(self.adapters, self.source, at, len)
                })),
            )
            .await?;
        for ((at, _), reply) in batch.into_iter().zip(replies) {
            let reply = reply?;
            if reply.total != self.size || reply.validator != self.validator {
                return Err(Changed.into());
            }
            self.sparse.insert(at, reply.bytes);
        }
        Ok(true)
    }
}

#[derive(Debug)]
struct Changed;

impl std::fmt::Display for Changed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("adapter changed between probe ranges")
    }
}

impl std::error::Error for Changed {}

#[cfg(test)]
mod tests {
    use super::*;
    use velvet_proto::AdapterKind;

    fn source(revision: &str) -> AdapterSource {
        AdapterSource {
            adapter_id: "plex".into(),
            kind: AdapterKind::Plex,
            variant_uid: "plex.variant".into(),
            item_uid: "item".into(),
            upstream_id: "upstream".into(),
            locator_kind: "plex_part".into(),
            locator_value: "https://fixture.invalid/private".into(),
            filename: "fixture.mkv".into(),
            container: Some("mkv".into()),
            size_bytes: 8192,
            revision: revision.into(),
            facts_hash: "fixture-facts".into(),
            generation: 1,
        }
    }

    fn truth() -> Arc<Truth> {
        Arc::new(Truth {
            facts: ContainerFacts {
                container: Container::Mkv,
                size_bytes: Some(8192),
                ..Default::default()
            },
            cues: None,
            seek_positions: [None; 5],
            validator: Some([1; 32]),
            head_digest: head_digest(&[0; HEAD_CHECK]),
        })
    }

    #[test]
    fn same_size_replacement_is_rejected_even_with_same_validator_across_adapters() {
        let truth = truth();
        let mut reply = AdapterRangeReply {
            bytes: vec![0; HEAD_CHECK],
            total: 8192,
            validator: Some([1; 32]),
        };
        assert!(truth.matches(&reply));
        // Byte change in first 4 KiB must invalidate even when validator & size are unchanged
        // (covers Plex, WebDAV weak/preserved mtime, and Jellyfin alike).
        reply.bytes[77] = 7;
        assert!(!truth.matches(&reply));
        // Validator change with restored head bytes must also invalidate.
        reply.bytes[77] = 0;
        reply.validator = Some([2; 32]);
        assert!(!truth.matches(&reply));
    }

    #[test]
    fn revision_missing_purge_and_decoder_invalidations_retire_byte_truth() {
        let cache = ByteTruthCache::default();
        let a = source("1");
        let b = source("2");
        let key = Key::from(&a);
        let new_key = Key::from(&b);
        let fill = || cache.state.lock().unwrap().insert(key.clone(), truth());
        let empty = || assert!(cache.state.lock().unwrap().entries.is_empty());

        fill();
        assert_ne!(key, new_key);
        cache.reconcile(
            "plex",
            &HashMap::from([(b.variant_uid.as_str(), (new_key.revision, b.size_bytes))]),
        );
        empty();
        fill();
        cache.reconcile("plex", &HashMap::new());
        empty();
        fill();
        cache.purge_adapter("plex");
        empty();
        fill();
        cache.invalidate_variant(&Key::from(&a));
        empty();
    }

    #[test]
    fn entries_store_digests_and_parsed_metadata_only() {
        let cache = ByteTruthCache::default();
        let source = source("test-revision");
        let key = Key::from(&source);
        cache.state.lock().unwrap().insert(key.clone(), truth());
        let state = cache.state.lock().unwrap();
        let entry = &state.entries[&key];
        let printed = format!("{key:?} {:?}", entry.truth);
        for excluded in [
            "https://",
            "locator",
            "ticket",
            "test-revision",
            "fixture-facts",
        ] {
            assert!(!printed.contains(excluded));
        }
        assert!(state.bytes <= CACHE_BYTES);
    }
}
