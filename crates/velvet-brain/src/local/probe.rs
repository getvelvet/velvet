use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::time::Instant;

use crate::preflight::{
    HEAD_WINDOW, MAX_NEED, ProbeReport, mkv,
    model::{Container, ContainerFacts, CuesState, SparseBytes, Step},
    mp4, oshash, sniff,
};

pub fn read_at(file: &File, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0; len];
    file.read_exact_at(&mut bytes, offset)?;
    Ok(bytes)
}

pub fn probe(file: &File, size: u64) -> io::Result<Option<ProbeReport>> {
    let started = Instant::now();
    let head = read_at(file, 0, HEAD_WINDOW as usize)?;
    let container = sniff(&head);
    if container == Container::Unknown {
        return Ok(None);
    }
    let tail = read_at(file, size - HEAD_WINDOW, HEAD_WINDOW as usize)?;
    let os_file_hash = oshash::opensubtitles_hash(&head, &tail, size);
    let mut sparse = SparseBytes::new(Some(size));
    sparse.insert(0, head);
    sparse.insert(size - HEAD_WINDOW, tail);
    let mut windows = 2;
    let mut facts = loop {
        let (step, partial) = match container {
            Container::Mkv => (
                mkv::probe_step(&sparse, None).0,
                mkv::parse_mkv_partial as fn(_) -> _,
            ),
            Container::Mp4 => (
                mp4::parse_mp4(&sparse),
                mp4::parse_mp4_partial as fn(_) -> _,
            ),
            _ => {
                break ContainerFacts {
                    container,
                    ..ContainerFacts::default()
                };
            }
        };
        let needs = match step {
            Step::Done(facts) => break facts,
            Step::Fail(_) => return Ok(None),
            Step::Need { offset, len } => vec![(offset, len)],
            Step::NeedMany(needs) => needs,
        };
        let mut progress = false;
        for (offset, len) in needs {
            let len = len.min(size.saturating_sub(offset)).min(MAX_NEED) as usize;
            if len == 0 || windows >= 64 || sparse.get(offset, len).is_some() {
                continue;
            }
            sparse.insert(offset, read_at(file, offset, len)?);
            windows += 1;
            progress = true;
        }
        if !progress {
            let Some(facts) = partial(&sparse) else {
                return Ok(None);
            };
            break facts;
        }
    };
    if container == Container::Mkv {
        if facts.cues == CuesState::Unknown {
            facts.cues = mkv::scan_local_cues(&sparse, size, |at, len| read_at(file, at, len))?;
        }
    } else {
        facts.cues = CuesState::Absent;
    }
    facts.size_bytes = Some(size);
    Ok(Some(ProbeReport {
        facts,
        os_file_hash,
        windows,
        elapsed: started.elapsed(),
    }))
}
