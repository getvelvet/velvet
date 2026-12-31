use std::fs::File;
use std::io;
use std::time::Instant;

use super::fs_safe;
use crate::preflight::{
    HEAD_WINDOW, MAX_NEED, ProbeReport, mkv,
    model::{Container, ContainerFacts, CuesState, SparseBytes, Step},
    mp4, oshash, sniff,
};

pub fn read_at(file: &File, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    fs_safe::read_exact_at(file, offset, len)
}

/// Only a potential move/remount of a previously hashed file warrants a
/// tail comparison. No parser request can trigger I/O during indexing.
pub(super) fn index(
    size: u64,
    verify_hash: impl FnOnce(&str) -> bool,
    mut read: impl FnMut(u64, usize) -> io::Result<Vec<u8>>,
) -> io::Result<Option<(String, ProbeReport)>> {
    let started = Instant::now();
    let head = read(0, HEAD_WINDOW as usize)?;
    let container = sniff(&head);
    if container == Container::Unknown {
        return Ok(None);
    }
    let head_hash = velvet_artwork::sha256_hex(&head);
    let mut sparse = SparseBytes::new(Some(size));
    sparse.insert(0, head);
    let mut facts = match container {
        Container::Mkv => match mkv::parse_mkv_partial(&sparse) {
            Some(facts) => facts,
            // A large Void can put even the Segment header beyond the head.
            None if matches!(mkv::probe_step(&sparse, None).0, Step::Need { .. }) => {
                ContainerFacts::default()
            }
            None => return Ok(None),
        },
        Container::Mp4 => match mp4::parse_mp4(&sparse) {
            Step::Fail(_) => return Ok(None),
            Step::Done(facts) => facts,
            // moov may follow the media data. Keep the candidate even
            // when no track metadata fits in the opening window.
            Step::Need { .. } | Step::NeedMany(_) => {
                mp4::parse_mp4_partial(&sparse).unwrap_or_default()
            }
        },
        _ => ContainerFacts::default(),
    };
    facts.container = container;
    facts.size_bytes = Some(size);
    if container != Container::Mkv {
        facts.cues = CuesState::Absent;
    }
    let os_file_hash = if verify_hash(&head_hash) {
        let tail = read(size - HEAD_WINDOW, HEAD_WINDOW as usize)?;
        oshash::opensubtitles_hash(sparse.available_from(0), &tail, size)
    } else {
        None
    };
    Ok(Some((
        head_hash,
        ProbeReport {
            facts,
            windows: 1 + usize::from(os_file_hash.is_some()),
            os_file_hash,
            elapsed: started.elapsed(),
        },
    )))
}

/// A recognized container can yield a valid movie hash even when the
/// parser rejects its metadata. Only parsed reports can inform Watch Here.
pub(super) struct Attempt {
    pub report: ProbeReport,
    pub parsed: bool,
}

/// Playback can follow sparse metadata and Cues. A known movie hash never
/// requires fetching the tail again.
pub(super) fn probe(
    size: u64,
    known_hash: Option<String>,
    known_cues: CuesState,
    mut read: impl FnMut(u64, usize) -> io::Result<Vec<u8>>,
) -> io::Result<Option<Attempt>> {
    let started = Instant::now();
    let head = read(0, HEAD_WINDOW as usize)?;
    let container = sniff(&head);
    if container == Container::Unknown {
        return Ok(None);
    }
    let mut sparse = SparseBytes::new(Some(size));
    let mut windows = 1;
    let os_file_hash = if let Some(hash) = known_hash {
        Some(hash)
    } else {
        let tail = read(size - HEAD_WINDOW, HEAD_WINDOW as usize)?;
        let hash = oshash::opensubtitles_hash(&head, &tail, size);
        sparse.insert(size - HEAD_WINDOW, tail);
        windows += 1;
        hash
    };
    sparse.insert(0, head);
    let facts = loop {
        let (step, partial) = match container {
            Container::Mkv => (
                mkv::probe_step(&sparse, None).0,
                mkv::parse_mkv_partial as fn(_) -> _,
            ),
            Container::Mp4 => (
                mp4::parse_mp4(&sparse),
                mp4::parse_mp4_partial as fn(_) -> _,
            ),
            _ => break Some(ContainerFacts::default()),
        };
        let needs = match step {
            Step::Done(facts) => break Some(facts),
            Step::Fail(_) => break None,
            Step::Need { offset, len } => vec![(offset, len)],
            Step::NeedMany(needs) => needs,
        };
        let mut progress = false;
        for (offset, len) in needs {
            let len = len.min(size.saturating_sub(offset)).min(MAX_NEED) as usize;
            if len == 0 || windows >= 64 || sparse.get(offset, len).is_some() {
                continue;
            }
            sparse.insert(offset, read(offset, len)?);
            windows += 1;
            progress = true;
        }
        if !progress {
            break partial(&sparse);
        }
    };
    let parsed = facts.is_some();
    let mut facts = facts.unwrap_or_default();
    facts.container = container;
    if container == Container::Mkv {
        if parsed && facts.cues == CuesState::Unknown {
            facts.cues = match known_cues {
                CuesState::Unknown => mkv::scan_local_cues(&sparse, size, |at, len| {
                    windows += 1;
                    read(at, len)
                })?,
                known => known,
            };
        }
    } else {
        facts.cues = CuesState::Absent;
    }
    facts.size_bytes = Some(size);
    Ok(Some(Attempt {
        parsed,
        report: ProbeReport {
            facts,
            os_file_hash,
            windows,
            elapsed: started.elapsed(),
        },
    }))
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos", windows)))]
mod tests {
    use super::*;

    #[test]
    fn cold_index_reads_only_the_head_even_for_distant_metadata() {
        for bytes in [
            mkv::local_fixture(true),
            mkv::local_fixture(false),
            mp4::local_fixture(),
        ] {
            let mut reads = Vec::new();
            let (digest, report) = index(
                bytes.len() as u64,
                |_| false,
                |at, len| {
                    reads.push((at, len));
                    Ok(bytes[at as usize..at as usize + len].to_vec())
                },
            )
            .unwrap()
            .unwrap();
            assert_eq!(reads, [(0, HEAD_WINDOW as usize)]);
            assert_eq!(
                digest,
                velvet_artwork::sha256_hex(&bytes[..HEAD_WINDOW as usize])
            );
            assert_eq!(report.os_file_hash, None);
            match report.facts.container {
                Container::Mkv => {
                    assert_eq!(report.facts.cues, CuesState::Unknown);
                    assert!(report.facts.tracks_complete);
                }
                Container::Mp4 => assert!(!report.facts.tracks_complete),
                _ => panic!("unexpected container"),
            }
        }
    }
}
