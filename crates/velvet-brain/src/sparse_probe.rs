//! Bounded sparse container reads. The caller owns source identity, cache
//! policy and the deadline, including any time spent revalidating the head.
use std::sync::Arc;

use anyhow::{Result, bail};
use futures::future::BoxFuture;
use tokio::time::Instant;

use crate::preflight::model::{Container, ContainerFacts, CuesState, SparseBytes, Step};
use crate::preflight::{HEAD_WINDOW, MAX_NEED, cues, mkv, mp4, sniff};

const PROBE_BYTES: usize = 8 * 1024 * 1024;
const PROBE_RANGES: usize = 24;

pub(crate) struct ProbeReply {
    pub bytes: Vec<u8>,
    pub total: u64,
    pub validator: Option<[u8; 32]>,
}

/// Return exactly the requested window, clipped at EOF. Validate the offset
/// and cap the body while reading it, before allocating a whole response.
pub(crate) trait ProbeRanges: Send + Sync {
    fn read(&self, offset: u64, len: usize) -> BoxFuture<'_, Result<ProbeReply>>;
}

#[derive(Debug)]
pub(crate) struct Parsed {
    pub facts: ContainerFacts,
    pub cues: Option<Arc<cues::CueIndex>>,
    pub seek_positions: [Option<u64>; 5],
    pub complete: bool,
}

pub(crate) struct SparseProbe<'a> {
    source: &'a dyn ProbeRanges,
    deadline: Instant,
    head: ProbeReply,
}

impl<'a> SparseProbe<'a> {
    /// A cache may start with a smaller head and stop here on a hit.
    pub(crate) async fn start(
        source: &'a dyn ProbeRanges,
        first: usize,
        deadline: Instant,
    ) -> Result<Self> {
        if first == 0 || first > HEAD_WINDOW as usize {
            bail!("invalid probe head size");
        }
        let head = tokio::time::timeout_at(deadline, source.read(0, first)).await??;
        if head.bytes.len() as u64 != head.total.min(first as u64) {
            bail!("probe head length mismatch");
        }
        Ok(Self {
            source,
            deadline,
            head,
        })
    }

    pub(crate) fn head(&self) -> &ProbeReply {
        &self.head
    }

    pub(crate) async fn parse(self) -> Result<Parsed> {
        let Self {
            source,
            deadline,
            head,
        } = self;
        let first = head.bytes.len();
        let size = head.total;
        let validator = head.validator;

        let mut read = Reader {
            source,
            validator,
            deadline,
            bytes_left: PROBE_BYTES - head.bytes.len(),
            ranges_left: PROBE_RANGES - 1,
            sparse: SparseBytes::new(Some(size)),
            size,
        };
        read.sparse.insert(0, head.bytes);
        if first < HEAD_WINDOW as usize {
            read.fetch(vec![(0, HEAD_WINDOW)]).await?;
        }
        let container = sniff(read.sparse.available_from(0));
        let mut complete = true;
        let mut facts = loop {
            let (step, settle): (Step, fn(&SparseBytes) -> Option<ContainerFacts>) = match container
            {
                Container::Mkv => (
                    mkv::probe_step(&read.sparse, None).0,
                    mkv::parse_mkv_partial,
                ),
                Container::Mp4 => (mp4::parse_mp4(&read.sparse), mp4::parse_mp4_partial),
                Container::Unknown => bail!("unsupported container"),
                container => {
                    break ContainerFacts {
                        container,
                        ..ContainerFacts::default()
                    };
                }
            };
            let needs = match step {
                Step::Done(facts) => break facts,
                Step::Fail(_) => bail!("invalid container"),
                Step::Need { offset, len } => vec![(offset, len)],
                Step::NeedMany(needs) => needs,
            };
            if !read.fetch(needs).await? {
                complete = false;
                break settle(&read.sparse)
                    .ok_or_else(|| anyhow::anyhow!("probe budget exhausted"))?;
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

        let seek_positions = if complete && container == Container::Mkv {
            mkv::seek_positions(&read.sparse)
        } else {
            [None; 5]
        };
        Ok(Parsed {
            facts,
            cues,
            seek_positions,
            complete,
        })
    }
}

struct Reader<'a> {
    source: &'a dyn ProbeRanges,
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
        let replies = tokio::time::timeout_at(
            self.deadline,
            futures::future::join_all(batch.iter().map(|&(at, len)| self.source.read(at, len))),
        )
        .await?;
        for ((at, len), reply) in batch.into_iter().zip(replies) {
            let reply = reply?;
            if reply.total != self.size || reply.validator != self.validator {
                return Err(Changed.into());
            }
            if reply.bytes.len() != len {
                bail!("probe window length mismatch");
            }
            self.sparse.insert(at, reply.bytes);
        }
        Ok(true)
    }
}

#[derive(Debug)]
pub(crate) struct Changed;

impl std::fmt::Display for Changed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("source changed between probe ranges")
    }
}

impl std::error::Error for Changed {}

#[cfg(all(test, any(target_os = "linux", target_os = "macos", windows)))]
mod tests {
    use super::*;
    use crate::preflight::PROBE_BUDGET;
    use std::sync::Mutex;

    struct File {
        bytes: Vec<u8>,
        reads: Mutex<Vec<(u64, usize)>>,
        validator: Option<[u8; 32]>,
        next_validator: Option<[u8; 32]>,
    }

    impl File {
        fn new(bytes: Vec<u8>) -> Self {
            Self {
                bytes,
                reads: Mutex::default(),
                validator: None,
                next_validator: None,
            }
        }

        async fn parse(&self, first: usize) -> Result<Parsed> {
            SparseProbe::start(self, first, Instant::now() + PROBE_BUDGET)
                .await?
                .parse()
                .await
        }
    }

    impl ProbeRanges for File {
        fn read(&self, offset: u64, len: usize) -> BoxFuture<'_, Result<ProbeReply>> {
            Box::pin(async move {
                assert!(len > 0 && len <= MAX_NEED as usize);
                let mut reads = self.reads.lock().unwrap();
                let validator = if reads.is_empty() {
                    self.validator
                } else {
                    self.next_validator
                };
                reads.push((offset, len));
                let start = offset as usize;
                Ok(ProbeReply {
                    bytes: self.bytes[start..(start + len).min(self.bytes.len())].to_vec(),
                    total: self.bytes.len() as u64,
                    validator,
                })
            })
        }
    }

    #[tokio::test]
    async fn sparse_reads_reach_mkv_cues_and_mp4_moov_without_rereading_the_head() {
        for (bytes, container, cues) in [
            (cues::indexed_fixture(), Container::Mkv, CuesState::Present),
            (mp4::local_fixture(), Container::Mp4, CuesState::Absent),
        ] {
            let file = File::new(bytes);
            let result = file.parse(4096).await.unwrap();
            assert!(result.complete);
            assert_eq!(result.facts.container, container);
            assert_eq!(result.facts.size_bytes, Some(file.bytes.len() as u64));
            assert_eq!(result.facts.audio_tracks.len(), 1);
            assert_eq!(result.facts.cues, cues);
            if container == Container::Mkv {
                let index = result.cues.unwrap();
                assert_eq!(index.keyframes_ms, [0, 64_000]);
                assert_eq!(index.tracks[0].starts(), [61_250, 64_000, 70_500]);
            } else {
                assert!(result.cues.is_none());
            }
            let reads = file.reads.lock().unwrap();
            assert_eq!(reads[..2], [(0, 4096), (4096, HEAD_WINDOW as usize - 4096)]);
            assert!(reads.iter().any(|&(at, _)| at >= 1 << 20));
            assert!(reads.iter().map(|&(_, len)| len).sum::<usize>() < file.bytes.len());
        }
    }

    #[tokio::test]
    async fn validator_must_stay_identical_including_absence() {
        // A changed representation even during optional cue reads invalidates the probe.
        let mut file = File::new(cues::indexed_fixture());
        for (head, next) in [
            (Some([1; 32]), Some([2; 32])),
            (None, Some([1; 32])),
            (Some([1; 32]), None),
            (Some([1; 32]), Some([1; 32])),
        ] {
            file.reads.get_mut().unwrap().clear();
            file.validator = head;
            file.next_validator = next;
            let parsed = file.parse(HEAD_WINDOW as usize).await;
            if head == next {
                assert!(parsed.unwrap().complete);
            } else {
                assert!(parsed.unwrap_err().is::<Changed>());
            }
        }
    }

    #[tokio::test]
    async fn overlapping_windows_coalesce_before_reserving_bytes_and_ranges() {
        let file = File::new(vec![0; 100]);
        let mut reader = Reader {
            source: &file,
            sparse: SparseBytes::new(Some(100)),
            validator: None,
            size: 100,
            deadline: Instant::now() + PROBE_BUDGET,
            bytes_left: 20,
            ranges_left: 2,
        };
        assert!(
            reader
                .fetch(vec![(85, 20), (80, 10), (u64::MAX, 4)])
                .await
                .unwrap()
        );
        assert!(!reader.fetch(vec![(5, 1)]).await.unwrap());
        reader.bytes_left = 10;
        assert!(reader.fetch(vec![(1, 1), (5, 1)]).await.unwrap());
        assert!(!reader.fetch(vec![(5, 1)]).await.unwrap());
        assert_eq!(*file.reads.lock().unwrap(), [(80, 20), (1, 1)]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_followup_shares_the_original_deadline() {
        struct Stalled;
        impl ProbeRanges for Stalled {
            fn read(&self, offset: u64, len: usize) -> BoxFuture<'_, Result<ProbeReply>> {
                Box::pin(async move {
                    if offset != 0 {
                        return std::future::pending().await;
                    }
                    Ok(ProbeReply {
                        bytes: vec![0; len],
                        total: HEAD_WINDOW,
                        validator: None,
                    })
                })
            }
        }
        let deadline = Instant::now() + PROBE_BUDGET;
        let probe = SparseProbe::start(&Stalled, 4096, deadline).await.unwrap();
        tokio::time::advance(PROBE_BUDGET / 2).await;
        assert!(
            probe
                .parse()
                .await
                .unwrap_err()
                .is::<tokio::time::error::Elapsed>()
        );
        assert!((deadline..deadline + PROBE_BUDGET / 2).contains(&Instant::now()));
    }
}
