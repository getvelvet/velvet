//! Streams an addon serves itself, read by the brain for Watch Here,
//! handoff, container probes and embedded subtitles (`docs/AIOSTREAMS.md`,
//! section 5).
//!
//! A TV plays such a stream from the addon media route under a grant
//! ([`crate::addon_media`]). Everything else that reads one comes through
//! here, with the Watch Here session's own capability and no grant. The
//! plugin host holds the stream's links: this module has a handle and
//! bytes, and nothing in it can hold or print a URL or a header.
//!
//! Two kinds of read are kept apart, because each request to the addon's
//! server may be slow and a refresh of the stream's link can cost what a
//! press of play costs:
//!
//! - **A viewer's range** ([`AddonSources::relay`]): the browser's file
//!   route and `ffmpeg`'s loopback input. It goes through the shared relay
//!   engine and its limits, and the plugin host treats it as someone
//!   watching.
//! - **A look at the file** ([`AddonSources::probe`],
//!   [`AddonRangeSource`]): the container probe and the embedded subtitle
//!   windows. It never asks the playback link for a new target, is charged
//!   to nobody, takes no playback slot, and has a small pool of its own.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use axum::http::StatusCode;
use axum::response::Response;
use futures::StreamExt;
use futures::future::BoxFuture;
use tokio::sync::{Semaphore, watch};
use tokio::time::Instant;
use velvet_plugins::{AddonRelay, PlaybackError, PluginHost, RelayHold, RelayId};

use crate::addon_media::{AddonMedia, DOWNSTREAM_STALL, HEAD_WAIT, open_failed};
use crate::preflight::model::Container;
use crate::preflight::{CuesState, HEAD_WINDOW, MAX_NEED};
use crate::relay::{
    MediaHead, Relay, RelayLimits, RelayPolicy, Span, head_response, sandbox_status, unsatisfiable,
};
use crate::sparse_probe::{Parsed, ProbeRanges, ProbeReply, SparseProbe};
use crate::watch::ProbedSource;
use crate::watch::lanes::SourceFacts;
use crate::watch::proxy::{ByteRange, RelayCtx};

/// How long the container probe of a relayed stream may take, the wait for
/// a probe slot included. A plain URL gets four seconds: an addon that
/// fetches the file as it is asked for is slower to answer.
pub(crate) const PROBE_BUDGET: Duration = Duration::from_secs(10);
/// A probe that told nothing about a relay that is still live is not tried
/// again for this long. A plan, the tap that follows it and the commit
/// would otherwise each spend the whole budget, and its requests, again.
const PROBE_RETRY: Duration = Duration::from_secs(60);
/// One range of an embedded subtitle window is answered within this, as an
/// adapter's is.
const SUBTITLE_RANGE_WAIT: Duration = Duration::from_secs(10);
/// Looks at relayed files at once, all relays together: the ranges of
/// container probes and of subtitle windows. They wait here, inside their
/// own deadlines, and never for a playback slot.
const PROBE_SLOTS: usize = 4;
/// Relays whose container facts are remembered.
const MAX_PROBED: usize = 64;

/// What one container probe came to, for everyone who waited for it.
type Probed = Option<Arc<ProbedSource>>;

/// What is known about a relayed file's container.
enum Probe {
    /// Being read now. Everyone who asks meanwhile waits for this answer;
    /// `partial` is what an earlier, incomplete read found.
    Flying {
        answer: watch::Receiver<Option<Probed>>,
        partial: Probed,
    },
    /// Read. `again` is set when the read was incomplete (it ran out of
    /// time or budget before the cues): it may be tried once more then.
    Known {
        probed: Arc<ProbedSource>,
        again: Option<Instant>,
    },
    /// It could not be read, on a relay that was still live. Not tried
    /// again before `until`.
    Failed { until: Instant },
}

/// The brain's reader of relayed addon streams, for everything but a TV's
/// play. One per brain; a source record of such a stream carries it with
/// the relay's handle, as an adapter's carries its service.
pub(crate) struct AddonSources {
    plugins: PluginHost,
    /// The one limiter for every stream the brain relays.
    limits: Arc<RelayLimits>,
    /// What relayed files were found to be from their names and first
    /// bytes, shared with the TV's media route.
    media: Arc<AddonMedia>,
    probe_slots: Semaphore,
    probes: Mutex<HashMap<RelayId, Probe>>,
    /// [`PROBE_BUDGET`], in milliseconds. Only tests shorten it.
    probe_budget_ms: AtomicU64,
}

impl AddonSources {
    pub(crate) fn new(
        plugins: PluginHost,
        limits: Arc<RelayLimits>,
        media: Arc<AddonMedia>,
    ) -> Self {
        Self {
            plugins,
            limits,
            media,
            probe_slots: Semaphore::new(PROBE_SLOTS),
            probes: Mutex::new(HashMap::new()),
            probe_budget_ms: AtomicU64::new(PROBE_BUDGET.as_millis() as u64),
        }
    }

    /// How long one container probe may take.
    pub(crate) fn probe_budget(&self) -> Duration {
        Duration::from_millis(self.probe_budget_ms.load(Ordering::Relaxed))
    }

    /// Test hook: how long a container probe may take.
    pub(crate) fn set_probe_budget(&self, budget: Duration) {
        self.probe_budget_ms
            .store(budget.as_millis() as u64, Ordering::Relaxed);
    }

    fn probes(&self) -> std::sync::MutexGuard<'_, HashMap<RelayId, Probe>> {
        self.probes.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether [`Self::probe`] would answer from memory.
    pub(crate) fn is_probed(&self, relay: &AddonRelay) -> bool {
        let now = Instant::now();
        match self.probes().get(&relay.id()) {
            Some(Probe::Known { again, .. }) => again.is_none_or(|again| now < again),
            Some(Probe::Failed { until }) => now < *until,
            Some(Probe::Flying { .. }) | None => false,
        }
    }

    /// Whether `relay` can still be read. Costs no request.
    pub(crate) fn is_live(&self, relay: &AddonRelay) -> bool {
        self.plugins.relay_is_live(relay)
    }

    /// Why `relay` can no longer be played, if it cannot.
    pub(crate) fn ended(&self, relay: &AddonRelay) -> Option<PlaybackError> {
        self.plugins.relay_ended(relay)
    }

    /// A hold on `relay` for a session that starts on a file another play
    /// resolved (a catch of a TV's play). `None` when the relay is over:
    /// the catch is stale. The addon is asked nothing.
    pub(crate) fn hold(&self, relay: &AddonRelay) -> Option<RelayHold> {
        self.plugins.hold_relay(relay)
    }

    /// What `relay`'s file is, as far as its name or its first bytes have
    /// said. Never a guess: a file nothing has told apart is `Unknown`, and
    /// is not taken for Matroska.
    pub(crate) fn container(&self, relay: &AddonRelay) -> Container {
        self.media.known_type(relay).container()
    }

    /// Serve `range` of `relay` to a Watch Here session: the browser's file
    /// route, an external player's ticket, or `ffmpeg`'s loopback input.
    ///
    /// One viewer's range is opened through the plugin host, at where the
    /// stream was resolved to. A `HEAD` and a range outside the file are
    /// answered from the size pinned at resolve time, with no request. The
    /// stream ends at once when its session does, when the relay is
    /// retired (its addon removed or changed, its time up) and when the
    /// brain shuts down, wherever it is waiting.
    pub(crate) async fn relay(
        &self,
        relay: &AddonRelay,
        range: ByteRange,
        head: bool,
        mime: &'static str,
        ctx: RelayCtx<'_>,
        on_bytes: impl Fn(u64) + Send + Sync + 'static,
    ) -> Response {
        if *ctx.shutdown.borrow() || *ctx.session_cancel.borrow() {
            return sandbox_status(StatusCode::SERVICE_UNAVAILABLE);
        }
        // A relay that is over opens nothing, and the addon is not asked
        // in order to find that out.
        if !self.plugins.relay_is_live(relay) {
            return sandbox_status(StatusCode::GONE);
        }
        let total = relay.size().get();
        if head {
            return head_response(mime, Some(total));
        }
        let asked = Span::normalize(range, total).and_then(|span| {
            let (first, last) = span.bounds();
            Some((span, relay.span(first, last)?))
        });
        let Some((span, want)) = asked else {
            return unsatisfiable(Some(total));
        };
        let Some(permits) = self.limits.try_acquire_relay(relay) else {
            return sandbox_status(StatusCode::SERVICE_UNAVAILABLE);
        };
        // A browser or an external player that takes nothing for two
        // minutes loses its stream and comes back with a `Range`, as a TV
        // does. The session's own `ffmpeg` is paced by the brain and
        // stopped by it: its slow reading is not a client that went away.
        let downstream_timeout = (!ctx.supervised_reader).then_some(DOWNSTREAM_STALL);
        let mut engine = Relay::new(
            permits,
            Some(ctx),
            RelayPolicy {
                pinned_size: Some(total),
                downstream_timeout,
            },
        );
        let deadline = Instant::now() + HEAD_WAIT;
        let opening = self.plugins.open_relay(relay, want, deadline);
        let opened = match engine.until_cancelled(opening).await {
            // The session ended, its relay was retired, or the brain is
            // stopping.
            None => return sandbox_status(StatusCode::SERVICE_UNAVAILABLE),
            Some(Ok(opened)) => opened,
            Some(Err(err)) => return open_failed(relay, err),
        };
        if opened.span != want || opened.total != total {
            return sandbox_status(StatusCode::BAD_GATEWAY);
        }
        engine.respond(
            MediaHead {
                range,
                mime,
                span: Some(span),
                length: Some(span.len()),
            },
            opened.body,
            velvet_plugins::RelayBody::upstream_timed_out,
            || true,
            on_bytes,
        )
    }

    /// The bytes `offset..offset + len` of `relay`'s file, cut at its end,
    /// read as a look at the file: through the probe pool, by `deadline`,
    /// and never more than the sparse parser's largest window at once.
    async fn read_span(
        &self,
        relay: &AddonRelay,
        offset: u64,
        len: usize,
        deadline: Instant,
    ) -> Result<Vec<u8>> {
        let total = relay.size().get();
        if len == 0 || offset >= total {
            return Ok(Vec::new());
        }
        let len = (len as u64).min(total - offset).min(MAX_NEED);
        let span = relay
            .span(offset, offset + len - 1)
            .ok_or_else(|| anyhow!("range outside the relayed file"))?;
        let read = async {
            let _slot = self
                .probe_slots
                .acquire()
                .await
                .map_err(|_| anyhow!("probe pool closed"))?;
            // A look, not a viewer's range: it never asks the playback
            // link again, and its failure is nobody's failed start.
            let mut opened = self
                .plugins
                .probe_relay(relay, span, deadline)
                .await
                .map_err(|err| anyhow!("{}", err.for_remote()))?;
            if opened.span != span || opened.total != total {
                bail!("the relayed range was not the one asked for");
            }
            let mut bytes = Vec::with_capacity(len as usize);
            // The body is exactly the span, or an error.
            while let Some(chunk) = opened.body.next().await {
                bytes.extend_from_slice(&chunk.map_err(|err| anyhow!("{err}"))?);
            }
            Ok(bytes)
        };
        tokio::time::timeout_at(deadline, read)
            .await
            .map_err(|_| anyhow!("the relayed range was not read in time"))?
    }

    /// What `relay`'s container holds: its tracks, and for Matroska its
    /// cues. `None` when the relay is over, and when the file could not be
    /// read in time: the caller plans with what is known.
    ///
    /// The probe reads sparse ranges through the plugin host under the
    /// caps every sparse probe has (bytes, range count) and one
    /// [`PROBE_BUDGET`]. One probe of a relay runs at a time and everyone
    /// who asks meanwhile shares its answer. It is detached, so a caller
    /// that gives up at `wait_until` does not cancel what the next one
    /// would pay for again. What it found is remembered for as long as the
    /// relay is known, and that it found nothing for a minute. Liveness is
    /// checked before anything remembered is used.
    pub(crate) async fn probe(
        self: &Arc<Self>,
        relay: &AddonRelay,
        wait_until: Instant,
    ) -> Option<Arc<ProbedSource>> {
        if !self.plugins.relay_is_live(relay) {
            self.probes().remove(&relay.id());
            return None;
        }
        let (mut answer, partial) = {
            let mut probes = self.probes();
            let now = Instant::now();
            match probes.get(&relay.id()) {
                Some(Probe::Known { probed, again }) if again.is_none_or(|again| now < again) => {
                    return Some(probed.clone());
                }
                Some(Probe::Failed { until }) if now < *until => return None,
                // A probe is running (its sender is alive and silent).
                Some(Probe::Flying { answer, partial })
                    if answer.borrow().is_none() && answer.has_changed().is_ok() =>
                {
                    (answer.clone(), partial.clone())
                }
                known => {
                    let partial = match known {
                        Some(Probe::Known { probed, .. }) => Some(probed.clone()),
                        Some(Probe::Flying { partial, .. }) => partial.clone(),
                        _ => None,
                    };
                    if probes.len() >= MAX_PROBED {
                        let flying = |probe: &Probe| matches!(probe, Probe::Flying { .. });
                        probes.retain(|id, probe| {
                            flying(probe) || self.plugins.lookup_relay(id).is_some()
                        });
                        if probes.len() >= MAX_PROBED {
                            probes.retain(|_, probe| flying(probe));
                        }
                    }
                    let (tx, answer) = watch::channel(None);
                    probes.insert(
                        relay.id(),
                        Probe::Flying {
                            answer: answer.clone(),
                            partial: partial.clone(),
                        },
                    );
                    tokio::spawn(self.clone().fly_probe(relay.clone(), partial.clone(), tx));
                    (answer, partial)
                }
            }
        };
        let waited = tokio::time::timeout_at(wait_until, answer.wait_for(Option::is_some)).await;
        match waited.ok().and_then(Result::ok) {
            Some(found) => found.clone().flatten(),
            // This caller is out of time, or the probe was lost.
            None => partial,
        }
    }

    /// One probe of `relay`, for everyone waiting on `tx`.
    async fn fly_probe(
        self: Arc<Self>,
        relay: AddonRelay,
        partial: Probed,
        tx: watch::Sender<Option<Probed>>,
    ) {
        let deadline = Instant::now() + self.probe_budget();
        let read = self.read_container(&relay, deadline).await;
        let again = Instant::now() + PROBE_RETRY;
        let known = match read {
            Some((probed, whole)) => Probe::Known {
                probed,
                again: (!whole).then_some(again),
            },
            None => match partial {
                Some(probed) => Probe::Known {
                    probed,
                    again: Some(again),
                },
                None => Probe::Failed { until: again },
            },
        };
        let found = match &known {
            Probe::Known { probed, .. } => Some(probed.clone()),
            _ => None,
        };
        // The memory first, then the waiters: a caller that arrives in
        // between finds the answer here. Nothing is kept for a relay that
        // ended meanwhile.
        {
            let mut probes = self.probes();
            if self.plugins.relay_is_live(&relay) {
                probes.insert(relay.id(), known);
            } else {
                probes.remove(&relay.id());
            }
        }
        let _ = tx.send(Some(found));
    }

    /// Read `relay`'s container by `deadline`: what it holds, and whether
    /// that is everything there was to read.
    async fn read_container(
        &self,
        relay: &AddonRelay,
        deadline: Instant,
    ) -> Option<(Arc<ProbedSource>, bool)> {
        let ranges = AddonProbe {
            sources: self,
            relay,
            deadline,
        };
        let probe = SparseProbe::start(&ranges, HEAD_WINDOW as usize, deadline)
            .await
            .ok()?;
        // What the first bytes say the file is stands, whatever becomes of
        // the rest of the read: the file route and a TV's play serve it as
        // that.
        self.media.note_head(relay, &probe.head().bytes);
        let Parsed {
            facts,
            cues,
            complete,
            ..
        } = probe.parse().await.ok()?;
        let whole = complete && (facts.cues != CuesState::Present || cues.is_some());
        let keyframes_ms = cues
            .as_ref()
            .map(|index| index.keyframes_ms.clone())
            .filter(|keyframes| keyframes.len() >= 2);
        let probed = ProbedSource {
            facts: SourceFacts::from_container(&facts, facts.video_sample_entry),
            keyframes_ms,
            cue_index: cues,
        };
        Some((Arc::new(probed), whole))
    }

    /// A range reader over `relay` for embedded subtitle windows.
    pub(crate) fn ranges(self: &Arc<Self>, relay: &AddonRelay) -> AddonRangeSource {
        AddonRangeSource {
            sources: self.clone(),
            relay: relay.clone(),
        }
    }
}

/// The sparse parser's reader over a relayed file. Every range shares the
/// probe's one deadline. The plugin host holds every answer to the file's
/// pinned size and its first strong `ETag`, and ends the relay when either
/// changes, so there is no validator of the brain's own to compare.
struct AddonProbe<'a> {
    sources: &'a AddonSources,
    relay: &'a AddonRelay,
    deadline: Instant,
}

impl ProbeRanges for AddonProbe<'_> {
    fn read(&self, offset: u64, len: usize) -> BoxFuture<'_, Result<ProbeReply>> {
        Box::pin(async move {
            let bytes = self
                .sources
                .read_span(self.relay, offset, len, self.deadline)
                .await?;
            Ok(ProbeReply {
                bytes,
                total: self.relay.size().get(),
                validator: None,
            })
        })
    }
}

/// Byte ranges of a relayed file for an embedded subtitle window: each one
/// a look at the file through the probe pool, never a viewer's range.
pub(crate) struct AddonRangeSource {
    sources: Arc<AddonSources>,
    relay: AddonRelay,
}

impl crate::preflight::mkv::subblocks::RangeSource for AddonRangeSource {
    fn read_range<'a>(
        &'a self,
        offset: u64,
        len: usize,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<u8>>> + Send + 'a>> {
        Box::pin(async move {
            let deadline = Instant::now() + SUBTITLE_RANGE_WAIT;
            self.sources
                .read_span(&self.relay, offset, len, deadline)
                .await
        })
    }
}

#[cfg(test)]
impl AddonSources {
    /// Probe slots that are free right now.
    pub(crate) fn free_probe_slots(&self) -> usize {
        self.probe_slots.available_permits()
    }
}
