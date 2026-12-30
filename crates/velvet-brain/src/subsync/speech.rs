//! Capability-bound asynchronous subtitle preparation. Only polling the
//! selected track can start a job. A bare file URL always remains original.
use super::{
    Fifo, LEASE_IO_WINDOW, LEASE_TTL, LeasedSubtitle, Peer, SOURCE_AUDIO_VAD, SOURCE_MKV_CUES,
    SubFormat,
    align::Model,
    canonical, correlate, lease_id,
    sample::{self, Verdict},
    timing,
    vad::Window,
    without,
};
use crate::{
    BrainState,
    preflight::{
        cues::CueIndex,
        model::{Container, SubCodec},
    },
    watch::{
        ProbedSource, SessionSubEntry, SessionSubKind, SourceOrigin, SourceRecord,
        sample_proxy::Reader,
    },
};
use std::{
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Notify, OnceCell, Semaphore, watch},
    time::{Instant, timeout, timeout_at},
};
use velvet_db::{PlayheadKey, speech::SpeechVerdict};
use velvet_proto::{ExternalSubtitle, WatchSubtitle};

#[derive(Clone, PartialEq, Eq)]
struct Candidate {
    id: String,
    file: String,
}
enum Subject {
    Embedded(Arc<CueIndex>, usize),
    Online(LeasedSubtitle, Vec<Candidate>),
}
struct Job {
    source: SourceRecord,
    origin: String,
    session: Option<String>,
    peer: Peer,
    audio: Option<usize>,
    /// The soundtrack this job timed itself against, once it has looked.
    against: OnceLock<usize>,
    track: String,
    subject: Subject,
    excluded: Vec<u32>,
    issued: Instant,
    /// Raised each time a client asks for this soundtrack again. The highest one a play has
    /// says which soundtrack it is on.
    order: AtomicU64,
    flight: Mutex<Flight>,
    /// Only the soundtrack can settle this, so there is no point in asking before it may be read.
    listens: AtomicBool,
    /// This attempt spent its time queueing, so running out of it says nothing about the file.
    waited: AtomicBool,
    #[cfg(test)]
    ready: Notify,
}
#[derive(Default)]
struct Flight {
    running: bool,
    attempts: u32,
    retry_at: Option<Instant>,
    /// `Some(None)` is a decision (nothing trustworthy to apply), never a busy decoder.
    result: Option<Option<Arc<Outcome>>>,
}
struct Outcome {
    model: Model,
    source: &'static str,
    winner: Option<String>,
    digest: Option<String>,
}
/// Why an attempt produced nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fail {
    /// The decoder, the play or the network was busy. Ask again.
    Busy,
    /// The picture has only just started, and comes first. Ask again then.
    Held(Instant),
    /// This file or subtitle cannot be timed with confidence.
    Declined,
}
/// Whether a play may still be read for its soundtrack. Its source stays registered for hours
/// after it ends (late reports, resumes), so registration alone never authorizes sampling.
#[derive(Clone, PartialEq, Eq)]
enum Authority {
    Active,
    /// Replaced by this play. It comes back if that switch is abandoned.
    Superseded(String),
    Stopped,
}
struct Standing {
    authority: Authority,
    /// When it last started from nothing, with an empty buffer.
    since: Instant,
    /// The TV it plays on. Plays in a browser have none.
    screen: Option<String>,
}
/// The newest play a screen started, and the title whose lease it took (a Guest takes none).
struct Showing {
    play: String,
    unit: Option<PlayheadKey>,
    /// Dropped before it started, with nothing known to have come back. It stays on record, so
    /// that only the play it replaced can return, and nothing older.
    dropped: bool,
}
impl Standing {
    fn new(authority: Authority, screen: Option<&str>) -> Self {
        Self {
            authority,
            since: Instant::now(),
            screen: screen.map(str::to_owned),
        }
    }
}
#[derive(Default)]
struct Plays {
    known: Fifo<String, Standing>,
    screens: Fifo<String, Showing>,
}
/// One play on one screen: its source and, for Watch Here, its session.
type Play = (String, Option<String>);
/// What is known of one soundtrack: its speech, or how far reading it has got.
struct Timeline {
    since: Instant,
    speech: OnceCell<(Instant, Arc<Vec<Window>>)>,
    reading: sample::Reading,
}
impl Timeline {
    fn new(speech: OnceCell<(Instant, Arc<Vec<Window>>)>, reading: sample::Reading) -> Arc<Self> {
        Arc::new(Self {
            since: Instant::now(),
            speech,
            reading,
        })
    }
    /// Unfinished, and recent enough that what it has spent still counts.
    fn open(&self) -> bool {
        self.speech.get().is_none() && self.since.elapsed() < super::STREAM_TTL
    }
}
type Cache = Fifo<(String, usize), Arc<Timeline>>;

/// One attempt, and how much of it may go to a decoder another play is using.
const ATTEMPT: Duration = Duration::from_secs(18);
const SLOT_WAIT: Duration = Duration::from_secs(6);
const MAX_RETRY: Duration = Duration::from_secs(8);
/// A play that has just started has the disk, the network and the CPU to itself for this long.
const HOLD: Duration = Duration::from_secs(12);
/// ...and for longer while its screen says it is still filling up, but not for ever.
const LONGEST_HOLD: Duration = Duration::from_secs(45);
const ASK_SCREEN_AGAIN: Duration = Duration::from_secs(2);
/// Media ahead of the playhead that a player can live off while something else reads.
const AHEAD_MS: u64 = 10_000;

/// Part of every stored verdict's key. Raise it when listening gets better at its job, and
/// everything is heard afresh.
const LISTENER: u32 = 1;

pub struct Service {
    jobs: Mutex<Fifo<String, Arc<Job>>>,
    cache: Mutex<Cache>,
    /// Embedded tracks the soundtrack proved wrong, by source identity.
    rejected: Mutex<Fifo<String, Vec<u32>>>,
    plays: Mutex<Plays>,
    /// The soundtrack each play is on, and the order it was chosen in.
    soundtracks: Mutex<Fifo<Play, (u64, usize)>>,
    order: AtomicU64,
    slots: Arc<Semaphore>,
    workers: Semaphore,
    stop: watch::Sender<u64>,
    /// Something a running decoder depends on changed: check again now.
    changed: Notify,
    starting: AtomicUsize,
    #[cfg(test)]
    unheld: AtomicBool,
}
impl Default for Service {
    fn default() -> Self {
        Self {
            jobs: Mutex::default(),
            cache: Mutex::default(),
            rejected: Mutex::default(),
            plays: Mutex::default(),
            soundtracks: Mutex::default(),
            order: AtomicU64::new(0),
            slots: Arc::new(Semaphore::new(1)),
            workers: Semaphore::new(4),
            stop: watch::channel(0).0,
            changed: Notify::new(),
            starting: AtomicUsize::new(0),
            #[cfg(test)]
            unheld: AtomicBool::new(false),
        }
    }
}
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
pub struct Priority<'a>(&'a Service);
impl Drop for Priority<'_> {
    fn drop(&mut self) {
        self.0.starting.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Plays {
    fn set(&mut self, play: &str, authority: Authority) {
        if let Some(standing) = self.known.get_mut(&play.to_owned()) {
            standing.authority = authority;
        } else {
            self.known
                .insert(play.to_owned(), Standing::new(authority, None), 256);
        }
    }
    fn show(&mut self, screen: &str, play: &str, unit: Option<PlayheadKey>) {
        let showing = Showing {
            play: play.to_owned(),
            unit,
            dropped: false,
        };
        self.screens.insert(screen.to_owned(), showing, 256);
    }
    /// `dropped` never started, so it was `by` that took over from whatever it was to replace.
    fn pass_on(&mut self, dropped: &str, by: &Authority) {
        let replaced = Authority::Superseded(dropped.to_owned());
        for standing in self.known.map.values_mut() {
            if standing.authority == replaced {
                standing.authority = by.clone();
            }
        }
    }
}

fn identity(s: &SourceRecord) -> String {
    let key = match s.origin() {
        SourceOrigin::Http { url, headers } => format!("http:{url:?}:{headers:?}"),
        SourceOrigin::Local(local) => format!(
            "local:{}:{}:{:?}",
            local.file.library_id, local.file.rel_path, local.file.revision
        ),
        SourceOrigin::Adapter { source, .. } => format!(
            "adapter:{}:{}:{}:{}",
            source.adapter_id, source.variant_uid, source.revision, source.generation
        ),
        SourceOrigin::Addon { relay, .. } => format!("relay:{}", relay.id().to_hex()),
    };
    velvet_artwork::sha256_hex(key.as_bytes())
}
/// The same for a file's content, wherever it was found: what a verdict that outlives this
/// process is filed under. `None` where nothing names the content for good, as a bare URL does
/// not. Whatever goes in here only ever leaves as part of a digest.
fn content(s: &SourceRecord, size: Option<u64>) -> Option<String> {
    Some(match s.origin() {
        SourceOrigin::Local(local) => {
            // Not the device: Btrfs and Docker number those afresh at every mount.
            let r = &local.file.revision;
            format!("local:{}:{}:{}", r.ino, r.size_bytes, r.mtime_ns)
        }
        SourceOrigin::Adapter { source, .. } => format!(
            "adapter:{}:{}:{}:{}",
            source.adapter_id, source.variant_uid, source.revision, source.size_bytes
        ),
        SourceOrigin::Http { .. } | SourceOrigin::Addon { .. } => {
            let hash = s.info_hash.as_deref().filter(|h| !h.is_empty())?;
            format!(
                "release:{}:{}:{}",
                hash.to_ascii_lowercase(),
                s.file_key?,
                size?
            )
        }
    })
}
pub fn eligible(source: &SourceRecord, peer: Peer, watch: bool) -> bool {
    peer.is_some()
        && (watch
            || !matches!(source.origin(), SourceOrigin::Http { .. })
            || canonical(peer) == source.sync_lan)
}
fn candidate(s: &ExternalSubtitle, id: String) -> Option<Candidate> {
    if s.hash_match || s.forced {
        return None;
    }
    let file = s.url.strip_prefix("/api/v1/subtitles/file/")?.to_owned();
    Some(Candidate { id, file })
}
fn online(s: &ExternalSubtitle, mut others: Vec<Candidate>) -> Option<Subject> {
    let first = candidate(s, String::new())?;
    others.retain(|c| c.file != first.file);
    others.truncate(2);
    others.insert(0, first.clone());
    Some(Subject::Online(
        LeasedSubtitle {
            file: first.file,
            language: crate::subtitles::normalize_lang_code(&s.language)?,
            hearing_impaired: s.hearing_impaired,
        },
        others,
    ))
}
impl Service {
    #[cfg(test)]
    pub(super) fn stop_signal(&self) -> watch::Receiver<u64> {
        self.stop.subscribe()
    }
    /// One attempt at this lease has finished, whatever it found.
    #[cfg(test)]
    pub(super) async fn ready(&self, id: &str) {
        self.job(id).unwrap().ready.notified().await;
    }
    #[cfg(test)]
    pub(super) async fn slot(&self) -> sample::Slot {
        Arc::new(self.slots.clone().acquire_owned().await.unwrap())
    }
    /// As if every play had been running for a while.
    #[cfg(test)]
    pub(super) fn never_hold(&self) {
        self.unheld.store(true, Ordering::SeqCst);
    }
    #[cfg(test)]
    pub(super) fn hold_again(&self) {
        self.unheld.store(false, Ordering::SeqCst);
    }
    /// A viewer is waiting on a remux, so nothing may be sampled.
    #[cfg(test)]
    pub(crate) fn held_back(&self) -> bool {
        self.starting.load(Ordering::SeqCst) != 0
    }
    #[cfg(test)]
    pub(super) fn slot_free(&self) -> bool {
        self.slots.available_permits() == 1
    }
    #[cfg(test)]
    pub(super) fn seed_timeline(&self, source: &SourceRecord, audio: usize, windows: Vec<Window>) {
        let speech = OnceCell::new_with(Some((Instant::now(), Arc::new(windows))));
        let timeline = Timeline::new(speech, sample::Reading::default());
        lock(&self.cache).insert((identity(source), audio), timeline, 16);
    }
    /// Start this soundtrack off with only so many bytes left to read.
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn limit_reading(&self, source: &SourceRecord, audio: usize, bytes: u64) {
        let timeline = Timeline::new(OnceCell::new(), sample::Reading::with_budget(bytes));
        lock(&self.cache).insert((identity(source), audio), timeline, 16);
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn bytes_left(&self, source: &SourceRecord, audio: usize) -> u64 {
        let cache = lock(&self.cache);
        let timeline = cache.get(&(identity(source), audio)).unwrap();
        timeline.reading.bytes_left()
    }
    /// Whether anyone has tried to hear this soundtrack yet.
    #[cfg(test)]
    pub(super) fn known(&self, source: &SourceRecord, audio: usize) -> bool {
        lock(&self.cache).get(&(identity(source), audio)).is_some()
    }
    /// How many attempts are reading this soundtrack or waiting for the one that is.
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn attempts(&self, source: &SourceRecord, audio: usize) -> usize {
        let cache = lock(&self.cache);
        let timeline = cache.get(&(identity(source), audio));
        timeline.map_or(0, |t| Arc::strong_count(t) - 1)
    }
    pub fn preempt(&self) {
        self.stop.send_modify(|v| *v = v.wrapping_add(1));
    }
    pub fn playback(&self) -> Priority<'_> {
        self.starting.fetch_add(1, Ordering::SeqCst);
        self.preempt();
        Priority(self)
    }
    /// A play just started, or came back by the viewer's own hand: it may be sampled.
    pub fn begin(&self, play: &str) {
        let mut plays = lock(&self.plays);
        plays.set(play, Authority::Active);
        if let Some(standing) = plays.known.get_mut(&play.to_owned()) {
            standing.since = Instant::now();
        }
    }
    /// ...on this TV, so whatever else it was playing is over.
    pub fn begin_on(&self, play: &str, screen: &str, unit: Option<PlayheadKey>) {
        let mut plays = lock(&self.plays);
        let before = plays.screens.get(&screen.to_owned());
        if let Some(dropped) = before.filter(|now| now.dropped).map(|now| now.play.clone()) {
            plays.pass_on(&dropped, &Authority::Superseded(play.to_owned()));
        }
        for (id, other) in &mut plays.known.map {
            if id != play
                && other.screen.as_deref() == Some(screen)
                && other.authority == Authority::Active
            {
                other.authority = Authority::Superseded(play.to_owned());
            }
        }
        let standing = Standing::new(Authority::Active, Some(screen));
        plays.known.insert(play.to_owned(), standing, 256);
        plays.show(screen, play, unit);
        drop(plays);
        self.changed.notify_waiters();
    }
    /// Its source was (re-)registered. That never revives a play that ended.
    pub fn registered(&self, play: &str, screen: Option<&str>) {
        let mut plays = lock(&self.plays);
        if plays.known.get(&play.to_owned()).is_none() {
            let standing = Standing::new(Authority::Active, screen);
            plays.known.insert(play.to_owned(), standing, 256);
        }
    }
    /// The play reported progress as the owner of `unit`. A `sequenced` report is newer than any
    /// stop the brain has seen; an unsequenced one may be a straggler. Each title has an owner of
    /// its own, so owning one says nothing about a screen that has since moved on to another.
    pub fn continued(&self, play: &str, sequenced: bool, unit: Option<&PlayheadKey>) {
        let mut plays = lock(&self.plays);
        let Some(standing) = plays.known.get(&play.to_owned()) else {
            return;
        };
        if standing.authority == Authority::Active
            || (standing.authority == Authority::Stopped && !sequenced)
        {
            return;
        }
        if let Some(screen) = standing.screen.clone() {
            let newer = plays.screens.get(&screen).filter(|now| now.play != play);
            if let Some(newer) = newer {
                if newer.dropped {
                    // The TV never left what the dropped play was to replace.
                    if standing.authority != Authority::Superseded(newer.play.clone()) {
                        return;
                    }
                } else if newer.unit.is_none() || newer.unit.as_ref() != unit {
                    return;
                } else {
                    // The same title can only be this play's again if the newer one lost it.
                    let newer = newer.play.clone();
                    plays.set(&newer, Authority::Superseded(play.to_owned()));
                }
            }
            plays.show(&screen, play, unit.cloned());
        }
        plays.set(play, Authority::Active);
        drop(plays);
        self.changed.notify_waiters();
    }
    pub fn stop(&self, play: &str) {
        lock(&self.plays).set(play, Authority::Stopped);
        self.changed.notify_waiters();
    }
    /// `by` took the title from `play`.
    pub fn supersede(&self, play: &str, by: &str) {
        if play == by {
            return;
        }
        if let Some(standing) = lock(&self.plays).known.get_mut(&play.to_owned())
            && standing.authority == Authority::Active
        {
            standing.authority = Authority::Superseded(by.to_owned());
        }
        self.changed.notify_waiters();
    }
    /// The switch to `play` was dropped: what its screen was playing never stopped. The database
    /// says which play that is (`restored`), however many switches ago it started. Guests hold no
    /// leases there, so for them it is the `guest` play this one replaced.
    pub fn abandon(&self, play: &str, restored: Option<&str>, guest: impl Fn(&str) -> bool) {
        let mut plays = lock(&self.plays);
        let standing = plays.known.get(&play.to_owned());
        let screen = standing.and_then(|s| s.screen.clone());
        let newer = standing.map(|s| s.authority.clone());
        plays.set(play, Authority::Stopped);
        let showing = screen.as_ref().and_then(|s| plays.screens.get(s));
        // Something newer is on that screen: nothing comes back to it.
        if showing.is_none_or(|now| now.play == play) {
            let unit = showing.and_then(|now| now.unit.clone());
            let back = match restored {
                Some(id) => Some(id.to_owned()),
                None if guest(play) => {
                    let replaced = Authority::Superseded(play.to_owned());
                    let mut known = plays.known.map.iter();
                    known
                        .find(|(id, s)| s.authority == replaced && s.screen == screen && guest(id))
                        .map(|(id, _)| id.clone())
                }
                None => None,
            };
            if let Some(screen) = &screen {
                plays.show(screen, back.as_deref().unwrap_or(play), unit);
                if back.is_none()
                    && let Some(now) = plays.screens.get_mut(screen)
                {
                    now.dropped = true;
                }
            }
            if let Some(standing) = back.and_then(|id| plays.known.get_mut(&id))
                && matches!(standing.authority, Authority::Superseded(_))
            {
                standing.authority = Authority::Active;
            }
        } else if let Some(newer @ Authority::Superseded(_)) = newer {
            plays.pass_on(play, &newer);
        }
        drop(plays);
        self.changed.notify_waiters();
    }
    pub(crate) fn authorized(&self, play: &str) -> bool {
        let plays = lock(&self.plays);
        let standing = plays.known.get(&play.to_owned());
        standing.is_some_and(|s| s.authority == Authority::Active)
    }

    /// How long this play has been running.
    fn age(&self, play: &str) -> Option<Duration> {
        #[cfg(test)]
        if self.unheld.load(Ordering::SeqCst) {
            return None;
        }
        let plays = lock(&self.plays);
        Some(plays.known.get(&play.to_owned())?.since.elapsed())
    }

    /// The soundtrack proved an embedded track wrong. Whatever was timed against it, here or
    /// by a legacy Cue-Clock lease, is decided again without it.
    fn reject(&self, state: &BrainState, source: &SourceRecord, origin: &str, track: u32) {
        let mut rejected = lock(&self.rejected);
        let mut tracks = rejected
            .get(&origin.to_owned())
            .cloned()
            .unwrap_or_default();
        if tracks.contains(&track) || tracks.len() >= 64 {
            return;
        }
        tracks.push(track);
        rejected.insert(origin.to_owned(), tracks, 64);
        for job in lock(&self.jobs).map.values().filter(|j| j.origin == origin) {
            let mut flight = lock(&job.flight);
            if matches!(&flight.result, Some(Some(out)) if out.source == SOURCE_MKV_CUES) {
                *flight = Flight::default();
            }
        }
        if let SourceOrigin::Http { url, .. } = source.origin() {
            state.subsync.reject_reference(url, track);
        }
    }

    /// Record the soundtrack a job reads. Only a newer choice replaces the one on record, and
    /// replacing it stops the decoder reading the old one.
    fn hear(&self, job: &Job, audio: usize) {
        let order = job.order.load(Ordering::SeqCst);
        let mut on = lock(&self.soundtracks);
        let previous = on.get(&job.play()).copied();
        if previous.is_none_or(|(at, _)| at < order) {
            on.insert(job.play(), (order, audio), 64);
            if previous.is_some_and(|(_, was)| was != audio) {
                self.changed.notify_waiters();
            }
        }
    }
    fn superseded(&self, job: &Job, audio: usize) -> bool {
        lock(&self.soundtracks)
            .get(&job.play())
            .is_some_and(|&(at, on)| on != audio && at > job.order.load(Ordering::SeqCst))
    }

    fn issue(
        &self,
        source: &SourceRecord,
        session: Option<&str>,
        peer: Peer,
        audio: Option<usize>,
        track: String,
        subject: Subject,
    ) -> Option<String> {
        let peer = canonical(peer);
        if !eligible(source, peer, session.is_some()) {
            return None;
        }
        let origin = identity(source);
        let order = self.order.fetch_add(1, Ordering::SeqCst) + 1;
        let excluded = lock(&self.rejected)
            .get(&origin)
            .cloned()
            .unwrap_or_default();
        let mut jobs = lock(&self.jobs);
        let known = jobs.map.iter().find(|(_, j)| {
            j.source.source_id == source.source_id
                && j.origin == origin
                && j.peer == peer
                && j.session.as_deref() == session
                && j.track == track
                && j.audio == audio
                && match (&j.subject, &subject) {
                    (Subject::Online(_, a), Subject::Online(_, b)) => a == b,
                    (Subject::Embedded(_, a), Subject::Embedded(_, b)) => a == b,
                    _ => false,
                }
                && j.reusable()
        });
        if let Some(id) = known.map(|(id, _)| id.clone()) {
            // Still in use, so among the last to be forgotten.
            let job = jobs.remove(&id)?;
            job.order.store(order, Ordering::SeqCst);
            jobs.insert(id.clone(), job, 256);
            return Some(id);
        }
        let id = lease_id()?;
        jobs.insert(
            id.clone(),
            Arc::new(Job {
                source: source.clone(),
                origin,
                session: session.map(str::to_owned),
                peer,
                audio,
                against: OnceLock::new(),
                track,
                subject,
                excluded,
                issued: Instant::now(),
                order: order.into(),
                flight: Mutex::default(),
                listens: false.into(),
                waited: false.into(),
                #[cfg(test)]
                ready: Notify::new(),
            }),
            256,
        );
        Some(id)
    }
    pub fn search(
        &self,
        source: &SourceRecord,
        peer: Peer,
        audio: Option<usize>,
        subs: &mut [ExternalSubtitle],
    ) {
        let pool: Vec<_> = subs.iter().take(64).cloned().collect();
        for s in subs.iter_mut().take(64) {
            let others = pool
                .iter()
                .filter(|o| {
                    o.language == s.language
                        && o.hearing_impaired == s.hearing_impaired
                        && o.provider == s.provider
                        && s.provider.eq_ignore_ascii_case("OpenSubtitles")
                })
                .filter_map(|o| candidate(o, o.id.clone()))
                .take(3)
                .collect();
            if let Some(subject) = online(s, others) {
                s.sync_id = self.issue(source, None, peer, audio, s.url.clone(), subject);
            }
        }
    }
    #[allow(clippy::too_many_arguments)]
    pub fn inventory(
        &self,
        source: &SourceRecord,
        session: Option<&str>,
        peer: Peer,
        audio: Option<usize>,
        index: Option<&Arc<CueIndex>>,
        entries: &[SessionSubEntry],
        out: &mut [WatchSubtitle],
    ) {
        let visible: Vec<_> = out.iter().map(|s| s.id).collect();
        for sub in out {
            let Some(entry) = entries.iter().find(|e| e.id == sub.id) else {
                continue;
            };
            if entry.forced || entry.hash_match {
                continue;
            }
            let subject = match &entry.kind {
                SessionSubKind::Embedded { track_slot, .. } => {
                    let Some((idx, t)) = index.and_then(|i| Some((i, i.tracks.get(*track_slot)?)))
                    else {
                        continue;
                    };
                    if !matches!(
                        t.sub.codec,
                        SubCodec::Srt | SubCodec::Webvtt | SubCodec::Tx3g
                    ) || t
                        .sub
                        .title
                        .as_deref()
                        .is_some_and(crate::preflight::names_commentary)
                    {
                        continue;
                    }
                    sub.track_idx = Some(t.sub.track_idx);
                    Subject::Embedded(idx.clone(), *track_slot)
                }
                SessionSubKind::External(s) => {
                    let others = entries
                        .iter()
                        .filter_map(|e| {
                            if let SessionSubKind::External(o) = &e.kind
                                && visible.contains(&e.id)
                                && o.language == s.language
                                && o.provider == s.provider
                                && s.provider.eq_ignore_ascii_case("OpenSubtitles")
                                && o.hearing_impaired == s.hearing_impaired
                            {
                                candidate(o, e.id.to_string())
                            } else {
                                None
                            }
                        })
                        .take(3)
                        .collect();
                    let Some(item) = online(s, others) else {
                        continue;
                    };
                    item
                }
            };
            sub.sync_id = self.issue(source, session, peer, audio, sub.id.to_string(), subject);
        }
    }
    /// Forget jobs whose lease is over.
    pub fn expire(&self) {
        lock(&self.jobs).retain(|job| job.issued.elapsed() < LEASE_TTL);
    }
    fn job(&self, id: &str) -> Option<Arc<Job>> {
        if !super::valid_lease_id(id) {
            return None;
        }
        self.jobs
            .lock()
            .ok()?
            .get(&id.to_owned())
            .filter(|j| j.issued.elapsed() < LEASE_TTL)
            .cloned()
    }
    /// A recommendation belongs to the winner's own stable inventory id.
    pub fn ranked(&self, tracks: &[WatchSubtitle], auto: Option<u32>) -> Option<u32> {
        let track = tracks.iter().find(|s| Some(s.id) == auto)?;
        let job = self.job(track.sync_id.as_deref()?)?;
        let winner = job.outcome()?.winner.as_deref()?.parse::<u32>().ok()?;
        tracks.iter().any(|t| t.id == winner).then_some(winner)
    }
    pub fn accepts(&self, id: &str, file: &str, peer: Peer) -> Option<bool> {
        let job = self.job(id)?;
        Some(
            job.track == format!("/api/v1/subtitles/file/{file}")
                && job.session.is_none()
                && job.peer == canonical(peer),
        )
    }
    pub fn variant(
        &self,
        id: &str,
        source: &SourceRecord,
        session: Option<&str>,
        track: u32,
        peer: Peer,
    ) -> Option<Model> {
        let j = self.job(id)?;
        if j.source.source_id != source.source_id
            || j.origin != identity(source)
            || j.session.as_deref() != session
            || j.track != track.to_string()
            || (session.is_none() && j.peer != canonical(peer))
        {
            return None;
        }
        let model = j.outcome()?.model;
        (model != Model::IDENTITY).then_some(model)
    }
    pub fn verify_bytes(&self, id: &str, data: &[u8]) -> Option<()> {
        let job = self.job(id)?;
        (job.outcome()?.digest.as_ref()? == &velvet_artwork::sha256_hex(data)).then_some(())
    }
    pub fn retime(&self, id: &str, mime: &str, data: &[u8]) -> Option<Vec<u8>> {
        let job = self.job(id)?;
        let out = job.outcome()?;
        if out.model == Model::IDENTITY {
            return None;
        }
        Some(
            timing::retime(
                std::str::from_utf8(data).ok()?,
                SubFormat::from_mime(mime)?,
                &out.model,
            )
            .into_bytes(),
        )
    }
    pub fn status(
        &self,
        state: &Arc<BrainState>,
        id: &str,
        peer: Peer,
    ) -> Option<serde_json::Value> {
        let job = self.job(id)?;
        if job.peer != canonical(peer) || !job.bound(state) {
            return None;
        }
        let live = job.live(state);
        // The soundtrack being asked about is the one playing now, decided or not: nothing may
        // go on reading the one before it.
        if live && let Some(audio) = job.listening_to(state) {
            self.hear(&job, audio);
        }
        let result = {
            let mut flight = lock(&job.flight);
            if flight.result.is_none()
                && !flight.running
                && flight.retry_at.is_none_or(|at| Instant::now() >= at)
                && live
            {
                flight.running = true;
                let job = job.clone();
                let state = state.clone();
                tokio::spawn(async move { job.attempt(&state).await });
            }
            flight.result.clone()
        };
        Some(match result {
            None => serde_json::json!({"state":"pending","source":SOURCE_AUDIO_VAD}),
            Some(None) => serde_json::json!({"state":"unavailable","source":SOURCE_AUDIO_VAD}),
            Some(Some(out)) => {
                let timed = out.model != Model::IDENTITY;
                let fps = super::align::RATIOS.iter().skip(1).find_map(|&(n, d)| {
                    ((out.model.ratio - n as f64 / d as f64).abs() < 0.0005).then_some(n)
                });
                serde_json::json!({"state":if timed{"timed"}else{"unchanged"},"source":out.source,
                    "variant":timed.then_some(id),"from_fps_milli":fps,"offset_ms":timed.then(||out.model.offset_ms.round() as i64),
                    "ratio_ppm":((out.model.ratio-1.)*1e6).round() as i64,"auto_subtitle":out.winner})
            }
        })
    }
}
impl Job {
    fn play(&self) -> Play {
        (self.source.source_id.clone(), self.session.clone())
    }
    fn outcome(&self) -> Option<Arc<Outcome>> {
        lock(&self.flight).result.clone()?
    }
    /// A decision is worth keeping for the lease's whole life, an open question only while it
    /// may still read the stream. A refusal gets a fresh lease the next time it is asked for.
    fn reusable(&self) -> bool {
        let life = match lock(&self.flight).result {
            Some(Some(_)) => LEASE_TTL,
            None => LEASE_IO_WINDOW,
            Some(None) => return false,
        };
        self.issued.elapsed() < life
    }
    /// The play this lease was issued for still exists as it was.
    fn bound(&self, state: &BrainState) -> bool {
        if let Some(sid) = &self.session {
            state
                .watch
                .session(sid)
                .is_some_and(|s| !s.is_closed() && s.source.source_id == self.source.source_id)
        } else {
            state
                .watch
                .source(&self.source.source_id)
                .is_some_and(|src| {
                    eligible(&src, self.peer, false) && identity(&src) == self.origin
                })
        }
    }
    /// ...and is still being watched, so its soundtrack may be read and its answer used.
    fn live(&self, state: &BrainState) -> bool {
        let play = self.playback_id(state);
        play.is_some_and(|id| state.watch.speech.authorized(&id)) && self.bound(state)
    }
    fn playback_id(&self, state: &BrainState) -> Option<String> {
        match &self.session {
            Some(sid) => Some(state.watch.session(sid)?.playback_id.clone()),
            None => Some(self.source.source_id.clone()),
        }
    }
    /// What the TV last said of its player, where it says so.
    fn buffer(&self, state: &BrainState) -> Option<velvet_proto::PlaybackBuffer> {
        let device = self.source.owner_device.as_deref()?;
        let sample = state.hub.playback_sample(device, &self.source.source_id)?;
        sample.buffer
    }
    fn rebuffering(&self, state: &BrainState) -> bool {
        self.buffer(state).is_some_and(|b| b.rebuffering)
    }
    /// When this may start reading, if the play still needs everything for itself.
    fn held(&self, state: &BrainState) -> Option<Instant> {
        let age = state.watch.speech.age(&self.playback_id(state)?)?;
        if age < HOLD {
            return Some(Instant::now() + (HOLD - age));
        }
        let filling = |b: velvet_proto::PlaybackBuffer| {
            !b.started || b.loading && b.buffered_ms.is_some_and(|ms| ms < AHEAD_MS)
        };
        (age < LONGEST_HOLD && self.buffer(state).is_some_and(filling))
            .then(|| Instant::now() + ASK_SCREEN_AGAIN)
    }
    /// Resolves once this job may no longer read the soundtrack.
    async fn halted(&self, state: &BrainState, audio: usize) {
        let svc = &state.watch.speech;
        loop {
            let changed = svc.changed.notified();
            if !self.live(state) || svc.superseded(self, audio) || self.rebuffering(state) {
                return;
            }
            tokio::select! {
                _ = changed => {}
                _ = tokio::time::sleep(Duration::from_millis(200)) => {}
            }
        }
    }

    async fn attempt(&self, state: &BrainState) {
        self.waited.store(false, Ordering::SeqCst);
        let done = match timeout(ATTEMPT, self.prepare(state, Instant::now())).await {
            Ok(done) => done,
            Err(_) if self.waited.load(Ordering::SeqCst) => Err(Fail::Busy),
            Err(_) => Err(Fail::Declined),
        };
        // Held to the end, so a track rejected while this ran cannot slip past it.
        let rejected = lock(&state.watch.speech.rejected);
        let current = rejected.get(&self.origin).map_or(&[][..], |t| t);
        let done = match done {
            Ok(_) if !self.live(state) => Err(Fail::Busy),
            Ok((out, used))
                if out.source == SOURCE_MKV_CUES && current.iter().any(|t| !used.contains(t)) =>
            {
                Err(Fail::Busy)
            }
            Ok((out, _)) => Ok(Some(Arc::new(out))),
            Err(Fail::Declined) => Ok(None),
            Err(_) if self.issued.elapsed() >= LEASE_IO_WINDOW => Ok(None),
            Err(fail) => Err(fail),
        };
        let mut flight = lock(&self.flight);
        flight.running = false;
        match done {
            Ok(result) => flight.result = Some(result),
            Err(Fail::Held(until)) => flight.retry_at = Some(until),
            Err(_) => {
                let wait = Duration::from_secs(1 << flight.attempts.min(4)).min(MAX_RETRY);
                flight.attempts += 1;
                flight.retry_at = Some(Instant::now() + wait);
            }
        }
        #[cfg(test)]
        self.ready.notify_one();
    }

    fn soundtrack(&self, p: &ProbedSource) -> Option<usize> {
        self.audio
            .or_else(|| p.facts.main_audio.map(|a| a.index))
            .or_else(|| {
                p.facts
                    .audio_tracks
                    .iter()
                    .find(|a| !a.is_commentary)?
                    .stream_index
            })
    }
    /// The soundtrack this job is for, as far as is known without reading anything.
    fn listening_to(&self, state: &BrainState) -> Option<usize> {
        self.audio
            .or_else(|| self.against.get().copied())
            .or_else(|| self.soundtrack(&*state.watch.probed(&self.source.source_id)?))
    }
    /// Speech already heard for this file, without reading anything.
    fn heard(&self, svc: &Service, p: &ProbedSource) -> Option<Arc<Vec<Window>>> {
        let key = (self.origin.clone(), self.soundtrack(p)?);
        let timeline = lock(&svc.cache).get(&key)?.clone();
        let (at, windows) = timeline.speech.get()?;
        (at.elapsed() < super::STREAM_TTL).then(|| windows.clone())
    }
    /// Listen to the soundtrack, or remember it. With a `proof`, only until that holds: `None`
    /// then says that `cues` are in sync.
    async fn timeline(
        &self,
        state: &BrainState,
        p: &ProbedSource,
        cues: &[(i64, i64)],
        proof: Option<correlate::Proof>,
        began: Instant,
    ) -> Result<Option<Arc<Vec<Window>>>, Fail> {
        let audio = self.soundtrack(p).ok_or(Fail::Declined)?;
        let svc = &state.watch.speech;
        let _ = self.against.set(audio);
        svc.hear(self, audio);
        if let Some(windows) = self.heard(svc, p) {
            return Ok(Some(windows));
        }
        if let Some(until) = self.held(state) {
            self.listens.store(true, Ordering::SeqCst);
            return Err(Fail::Held(until));
        }
        // One for every attempt at this soundtrack, whichever subtitle asks.
        let timeline = {
            let mut cache = lock(&svc.cache);
            let key = (self.origin.clone(), audio);
            if let Some(t) = cache.get(&key).filter(|t| t.open()) {
                t.clone()
            } else {
                let t = Timeline::new(OnceCell::new(), sample::Reading::default());
                cache.insert_keeping(key, t.clone(), 16, |v| Arc::strong_count(v) > 1);
                t
            }
        };
        let reading = &timeline.reading;
        if reading.given_up() {
            return Err(Fail::Declined);
        }
        // Until the decoder is ours, time spent here is another job's.
        self.waited.store(true, Ordering::SeqCst);
        let entered = Instant::now();
        // `Err(None)` is proof. It answers for these cues only, so the soundtrack stays open.
        let read = timeline.speech.get_or_try_init(|| async {
            // It may have been given up on while this one waited for its turn.
            if reading.given_up() {
                return Err(Some(Fail::Declined));
            }
            let halted = self.halted(state, audio);
            tokio::pin!(halted);
            let slot = tokio::select! {
                biased;
                _ = &mut halted => return Err(Some(Fail::Busy)),
                slot = timeout(SLOT_WAIT, svc.slots.clone().acquire_owned()) => match slot {
                    Ok(Ok(slot)) => Arc::new(slot),
                    _ => return Err(Some(Fail::Busy)),
                }
            };
            if entered.elapsed() < Duration::from_secs(1) {
                self.waited.store(false, Ordering::SeqCst);
            }
            let stop = svc.stop.subscribe();
            if svc.starting.load(Ordering::SeqCst) != 0 {
                return Err(Some(Fail::Busy));
            }
            let preempted = stop.clone();
            let windows = tokio::select! {
                biased;
                // Dropping the decoder kills it. The slot stays taken until it is reaped.
                _ = &mut halted => return Err(Some(Fail::Busy)),
                w = sample::sample(
                    state, &self.source, p, audio, cues, proof, stop, slot, reading,
                ) => w,
            };
            match windows {
                Some(Verdict::Heard(w)) => Ok((Instant::now(), Arc::new(w))),
                Some(Verdict::InSync) => Err(None),
                None if preempted.has_changed().unwrap_or(true) => Err(Some(Fail::Busy)),
                None => Err(Some(Fail::Declined)),
            }
        });
        // Leave room to settle for what is already known.
        let read = match timeout_at(began + ATTEMPT - Duration::from_secs(1), read).await {
            Ok(Ok((_, windows))) => Ok(Some(windows.clone())),
            Ok(Err(None)) => Ok(None),
            Ok(Err(Some(fail))) => Err(fail),
            Err(_) if self.waited.load(Ordering::SeqCst) => Err(Fail::Busy),
            Err(_) => Err(Fail::Declined),
        };
        // Waiting for a turn is free. Reading, and being cut off, only so many times.
        read.map_err(|fail| {
            if reading.given_up() {
                Fail::Declined
            } else {
                fail
            }
        })
    }

    /// What the verdict on this subtitle is kept under: the file's content, the soundtrack, and
    /// `timing`, which stands for every time in the subtitle.
    fn fingerprint(&self, p: &ProbedSource, timing: &str) -> Option<String> {
        let f = &p.facts;
        let audio = self.soundtrack(p)?;
        let track = f
            .audio_tracks
            .iter()
            .find(|a| a.stream_index == Some(audio))?;
        let key = format!(
            "speech:{LISTENER}|{}|{:?}|{audio}:{}:{:?}|{timing}",
            content(&self.source, f.size_bytes.or(self.source.size_bytes))?,
            f.duration_ms,
            track.codec.as_str(),
            track.channels,
        );
        Some(velvet_artwork::sha256_hex(key.as_bytes()))
    }
    async fn recall(&self, state: &BrainState, key: Option<&str>) -> Option<Option<Model>> {
        let now = chrono::Utc::now().timestamp();
        match state.db.speech_verdict(key?, now).await {
            Ok(Some(SpeechVerdict::Timed { ratio, offset_ms })) => {
                let model = Model { ratio, offset_ms };
                // Nothing this could have come up with is any further off.
                let sane =
                    (ratio - 1.).abs() < 0.1 && offset_ms.abs() <= super::align::WINDOW_MS as f64;
                sane.then_some(Some(model))
            }
            Ok(Some(SpeechVerdict::Refused)) => Some(None),
            Ok(None) => None,
            Err(err) => {
                tracing::debug!(error = %err, "could not look up a speech verdict");
                None
            }
        }
    }
    /// Only for an answer the soundtrack itself gave. Being too busy to listen is not one.
    async fn keep(&self, state: &BrainState, key: Option<&str>, model: Option<Model>) {
        let Some(key) = key else { return };
        let verdict = match model {
            Some(Model { ratio, offset_ms }) => SpeechVerdict::Timed { ratio, offset_ms },
            None => SpeechVerdict::Refused,
        };
        let now = chrono::Utc::now().timestamp();
        if let Err(err) = state.db.put_speech_verdict(key, verdict, now).await {
            tracing::debug!(error = %err, "could not keep a speech verdict");
        }
    }

    /// The outcome, and the embedded tracks it refused to use as a clock.
    async fn prepare(
        &self,
        state: &BrainState,
        began: Instant,
    ) -> Result<(Outcome, Vec<u32>), Fail> {
        const NO: Fail = Fail::Declined;
        if self.issued.elapsed() >= LEASE_IO_WINDOW {
            return Err(NO);
        }
        if !self.live(state) {
            return Err(Fail::Busy);
        }
        // What is known already may settle this at once. Finding out what is not has to wait.
        let probed = match self.source.origin() {
            SourceOrigin::Addon { relay, addons } => addons.is_probed(relay),
            _ => state.watch.probed(&self.source.source_id).is_some(),
        };
        if (self.listens.load(Ordering::SeqCst) || !probed)
            && let Some(until) = self.held(state)
        {
            return Err(Fail::Held(until));
        }
        // Bound provider I/O and CPU work separately from the single decoder.
        let svc = &state.watch.speech;
        let _worker = svc.workers.try_acquire().map_err(|_| Fail::Busy)?;
        let mut p = crate::plans::probe_source(state, &self.source)
            .await
            .ok_or(NO)?;
        // Before a duration is borrowed from the player, which may put it differently next time.
        let known = p.clone();
        if p.facts.duration_ms.is_none() {
            // Live-muxed Matroska can omit both Duration and Cues.
            let secs = self
                .session
                .as_deref()
                .and_then(|id| state.watch.session(id)?.meta.duration_secs)
                .or_else(|| {
                    let device = self.source.owner_device.as_deref()?;
                    let sample = state.hub.playback_sample(device, &self.source.source_id)?;
                    Some(sample.duration_secs)
                })
                .ok_or(NO)?;
            if !(120.0..=86400.0).contains(&secs) {
                return Err(NO);
            }
            Arc::make_mut(&mut p).facts.duration_ms = Some((secs * 1000.).round() as u64);
        }
        let duration = i64::try_from(p.facts.duration_ms.ok_or(NO)?).map_err(|_| NO)?;
        // Read now, not when the lease was issued: another track may have failed since.
        let mut excluded = self.excluded.clone();
        if let Some(tracks) = lock(&svc.rejected).get(&self.origin) {
            excluded.extend(tracks);
        }
        match &self.subject {
            Subject::Embedded(idx, slot) => {
                let track = idx.tracks.get(*slot).ok_or(NO)?;
                let spans = track.spans();
                if spans.len() < super::align::MIN_CUES {
                    return Err(NO);
                }
                let times: Vec<u8> = spans
                    .iter()
                    .flat_map(|(a, b)| [a.to_le_bytes(), b.to_le_bytes()].concat())
                    .collect();
                let timing = format!(
                    "embedded:{}:{}",
                    track.sub.track_idx,
                    velvet_artwork::sha256_hex(&times)
                );
                let key = self.fingerprint(&known, &timing);
                let model = match self.recall(state, key.as_deref()).await {
                    Some(model) => model.ok_or(NO)?,
                    None => {
                        let proof = correlate::Proof::new(&spans, duration);
                        let windows = self.timeline(state, &p, &spans, Some(proof), began).await?;
                        let model = match windows {
                            None => Some(Model::IDENTITY),
                            Some(windows) => tokio::task::spawn_blocking(move || {
                                correlate::fit(&windows, duration, &spans, true)
                            })
                            .await
                            .map_err(|_| NO)?
                            .map(|fit| fit.model),
                        };
                        self.keep(state, key.as_deref(), model).await;
                        model.ok_or(NO)?
                    }
                };
                if !self.live(state) {
                    return Err(Fail::Busy);
                }
                if model != Model::IDENTITY {
                    svc.reject(state, &self.source, &self.origin, track.sub.track_idx);
                }
                let out = Outcome {
                    model,
                    source: SOURCE_AUDIO_VAD,
                    winner: None,
                    digest: None,
                };
                Ok((out, excluded))
            }
            Subject::Online(sub, candidates) => {
                let mut sets = Vec::new();
                for c in candidates {
                    let Some((mime, bytes)) =
                        state.subtitles.fetch_file(&c.file).await.ok().flatten()
                    else {
                        continue;
                    };
                    let Some(fmt) = SubFormat::from_mime(&mime) else {
                        continue;
                    };
                    let text = std::str::from_utf8(&bytes).map_err(|_| NO)?;
                    let spans = timing::cue_spans(text, fmt);
                    if spans.len() >= super::align::MIN_CUES {
                        sets.push((
                            c.id.clone(),
                            spans,
                            velvet_artwork::sha256_hex(&bytes),
                            timing::has_timed_overrides(text, fmt),
                        ));
                    }
                }
                let (id, spans, digest, animated) = sets.first().cloned().ok_or(NO)?;
                let first = id.is_empty();
                let mut cue = None;
                if first
                    && let Some(index) = p.cue_index.clone()
                    && let index = without(index, &excluded)
                    && !super::references(&index, sub).is_empty()
                {
                    let s = sub.clone();
                    let times = spans.clone();
                    let d = tokio::task::spawn_blocking(move || {
                        super::decide_against(&index, &s, &times)
                    })
                    .await
                    .map_err(|_| NO)?;
                    if d.status.state != "unavailable" {
                        cue = Some(d.model.unwrap_or(Model::IDENTITY));
                    }
                }
                // The same question about the same file has one answer. A refusal also depends on
                // what else there was to recommend.
                let asked = cue.map_or("none".into(), |m| format!("{}:{}", m.ratio, m.offset_ms));
                let digests: Vec<_> = sets.iter().map(|s| s.2.as_str()).collect();
                let own = first.then(|| format!("online:{asked}:{digest}"));
                let own = own.and_then(|timing| self.fingerprint(&known, &timing));
                let all = format!("choice:{first}:{asked}:{}", digests.join(":"));
                let all = self.fingerprint(&known, &all);
                let mut out = Outcome {
                    model: cue.unwrap_or(Model::IDENTITY),
                    source: if cue.is_some() {
                        SOURCE_MKV_CUES
                    } else {
                        SOURCE_AUDIO_VAD
                    },
                    winner: None,
                    digest: first.then_some(digest),
                };
                // The file's own subtitles can be the ones that are off. Moving a subtitle on
                // their word alone is checked against the soundtrack where it can be heard;
                // agreeing with it as published only uses speech that is already there.
                let model = match self.recall(state, own.as_deref()).await {
                    None => self.recall(state, all.as_deref()).await,
                    known => known,
                };
                if let Some(model) = model {
                    out.model = model.ok_or(NO)?;
                    if cue != Some(out.model) {
                        out.source = SOURCE_AUDIO_VAD;
                    }
                    return Ok((out, excluded));
                }
                let windows = if cue.is_none_or(|m| m != Model::IDENTITY) || sets.len() > 1 {
                    // Proof settles it only where nothing else says the subtitle is off.
                    let proof = (first && cue.is_none_or(|m| m == Model::IDENTITY))
                        .then(|| correlate::Proof::new(&spans, duration));
                    match self.timeline(state, &p, &spans, proof, began).await {
                        Ok(Some(windows)) => Some(windows),
                        Ok(None) => {
                            self.keep(state, own.as_deref(), Some(Model::IDENTITY))
                                .await;
                            return Ok((out, excluded));
                        }
                        // Not heard yet is not the same as cannot be heard.
                        Err(Fail::Declined) if cue.is_some() => None,
                        Err(fail) => return Err(fail),
                    }
                } else {
                    self.heard(svc, &p)
                };
                let listened = windows.is_some();
                if let Some(windows) = windows {
                    let (heard, winner) = tokio::task::spawn_blocking(move || {
                        let mut own = None;
                        let mut best = None;
                        let mut score = 0.;
                        for (id, spans, _, animated) in sets {
                            let Some(f) = correlate::fit(&windows, duration, &spans, false) else {
                                continue;
                            };
                            if id.is_empty() {
                                let overruled = cue.is_some_and(|c| {
                                    correlate::contradicts(&f, &c, &windows, duration, &spans)
                                });
                                own = Some((f.model, overruled));
                            }
                            if (!animated || f.model.ratio == 1.) && f.score > score + 0.04 {
                                score = f.score;
                                best = Some(id);
                            }
                        }
                        (own, best.filter(|s| !s.is_empty()))
                    })
                    .await
                    .map_err(|_| NO)?;
                    out.winner = winner;
                    match heard {
                        Some((heard, true)) => {
                            out.model = heard;
                            out.source = SOURCE_AUDIO_VAD;
                        }
                        Some((heard, _)) if cue.is_none() && (!animated || heard.ratio == 1.) => {
                            out.model = heard;
                        }
                        _ if cue.is_none() && out.winner.is_none() => {
                            self.keep(state, all.as_deref(), None).await;
                            return Err(NO);
                        }
                        _ => {}
                    }
                }
                if animated && out.model.ratio != 1. {
                    return Err(NO);
                }
                // A better subtitle is only known by its place in this search.
                if listened && out.winner.is_none() {
                    self.keep(state, own.as_deref(), Some(out.model)).await;
                }
                Ok((out, excluded))
            }
        }
    }
}
pub async fn mp4_index(
    state: &BrainState,
    s: &SourceRecord,
    p: &ProbedSource,
) -> Option<Arc<CueIndex>> {
    if p.facts.container != Container::Mp4
        || !p.facts.sub_tracks.iter().any(|t| t.codec == SubCodec::Tx3g)
    {
        return None;
    }
    let reader = Reader::new(&state.watch, s, p.facts.size_bytes.or(s.size_bytes)?);
    timeout(
        Duration::from_secs(4),
        crate::preflight::mp4::subtitles::index(&reader, &p.facts.sub_tracks),
    )
    .await
    .ok()?
    .map(Arc::new)
}
