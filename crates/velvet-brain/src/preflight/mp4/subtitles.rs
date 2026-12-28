//! Bounded non-fragmented tx3g index. A cue's address pair is the absolute
//! sample offset and byte length, interpreted only by the tx3g extractor.
use super::*;
use crate::{
    preflight::{
        cues::{CueEvent, CueIndex, CueTrack},
        mkv::{
            TrackEncoding,
            subblocks::{
                DEFAULT_WINDOW_BYTE_BUDGET, ExtractedSubEvent, MAX_CONCURRENT_FETCHES, RangeSource,
                WindowExtractResult, merge_byte_windows,
            },
        },
    },
    watch::{MAX_SUB_WINDOW_EVENTS, sample_proxy::Reader},
};
use futures::{StreamExt, TryStreamExt, stream};

fn child<'a>(b: &'a [u8], typ: &[u8; 4]) -> Option<&'a [u8]> {
    Some(boxes(b).find(|x| x.complete && x.typ == *typ)?.body)
}
pub(crate) async fn index(reader: &Reader, subs: &[SubTrack]) -> Option<CueIndex> {
    let mut at = 0u64;
    for _ in 0..64 {
        let Hdr::Ok(h) = read_box(&reader.read(at, 32).await?) else {
            return None;
        };
        let size = h.size?;
        if &h.typ == b"moov" {
            let raw = reader.span(at, usize::try_from(size).ok()?).await?;
            let moov = &raw[h.len..];
            let mut movie = Movie::default();
            parse_mvhd(child(moov, b"mvhd")?, &mut movie);
            if movie.timescale == 0 || child(moov, b"mvex").is_some() {
                return None;
            }
            let mut index = CueIndex::default();
            for trak in boxes(moov)
                .filter(|x| x.complete && &x.typ == b"trak")
                .take(256)
            {
                let t = parse_trak(trak.body);
                if let Some(sub) = subs
                    .iter()
                    .find(|s| s.track_idx == t.track_id && s.codec == SubCodec::Tx3g)
                    && let Some(track) =
                        parse(trak.body, sub, t.timescale, movie.timescale, reader.size)
                {
                    index.tracks.push(track);
                    if index.tracks.len() == 16 {
                        break;
                    }
                }
            }
            return (!index.tracks.is_empty()).then_some(index);
        }
        at = at.checked_add(size)?;
    }
    None
}
fn parse(trak: &[u8], sub: &SubTrack, scale: u32, movie: u32, total: u64) -> Option<CueTrack> {
    if scale == 0 {
        return None;
    }
    let ms = |ticks: i64| ticks.checked_mul(1000)?.checked_div(i64::from(scale));
    let mut shift = 0;
    if let Some(edts) = child(trak, b"edts") {
        let list = child(edts, b"elst")?;
        let count = be32(list, 4)?;
        if !(1..=2).contains(&count) {
            return None;
        }
        for i in 0..count as usize {
            let (length, start, rate) = match list[0] {
                0 => (
                    be32(list, 8 + i * 12)? as i64,
                    be32(list, 12 + i * 12)? as i32 as i64,
                    be32(list, 16 + i * 12)?,
                ),
                1 => (
                    i64::try_from(be64(list, 8 + i * 20)?).ok()?,
                    be64(list, 16 + i * 20)? as i64,
                    be32(list, 24 + i * 20)?,
                ),
                _ => return None,
            };
            if rate != 65536 {
                return None;
            }
            if i == 0 && count == 2 && start == -1 {
                shift = length.checked_mul(1000)? / i64::from(movie);
            } else if i + 1 == count as usize && start >= 0 {
                shift = shift.checked_sub(ms(start)?)?;
            } else {
                return None;
            }
        }
    }
    let st = child(child(child(trak, b"mdia")?, b"minf")?, b"stbl")?;
    if child(st, b"ctts").is_some() {
        return None;
    }
    let sz = child(st, b"stsz")?;
    let fixed = be32(sz, 4)?;
    let n = be32(sz, 8)? as usize;
    if !(1..=40_000).contains(&n) {
        return None;
    }
    let tt = child(st, b"stts")?;
    let mut durations = Vec::with_capacity(n);
    for i in 0..be32(tt, 4)? as usize {
        let count = be32(tt, 8 + 8 * i)? as usize;
        if count == 0 || count > n - durations.len() {
            return None;
        }
        durations.resize(durations.len() + count, be32(tt, 12 + 8 * i)?);
    }
    if durations.len() != n {
        return None;
    }
    let sc = child(st, b"stsc")?;
    let entries = be32(sc, 4)? as usize;
    if entries == 0 || entries > n || be32(sc, 8)? != 1 {
        return None;
    }
    let (co, wide) = child(st, b"stco")
        .map(|b| (b, false))
        .or_else(|| Some((child(st, b"co64")?, true)))?;
    let chunks = be32(co, 4)? as usize;
    if chunks > n {
        return None;
    }
    let (mut run, mut sample, mut ticks) = (0, 0, 0_i64);
    let mut events = Vec::new();
    for i in 0..chunks {
        if run + 1 < entries && be32(sc, 20 + run * 12)? as usize == i + 1 {
            run += 1;
        }
        let per = be32(sc, 12 + run * 12)? as usize;
        if per == 0 || per > n - sample || be32(sc, 16 + run * 12)? != 1 {
            return None;
        }
        let mut pos = if wide {
            be64(co, 8 + i * 8)?
        } else {
            be32(co, 8 + i * 4)? as u64
        };
        for _ in 0..per {
            let len = if fixed == 0 {
                be32(sz, 12 + sample * 4)?
            } else {
                fixed
            } as u64;
            let end = pos.checked_add(len)?;
            if end > total || len > 65536 {
                return None;
            }
            let a = ms(ticks)?.checked_add(shift)?.max(0);
            ticks += i64::from(durations[sample]);
            let b = ms(ticks)?.checked_add(shift)?;
            if len > 2 && b > a {
                events.push(CueEvent {
                    start_ms: a,
                    dur_ms: Some(b - a),
                    cluster_pos: Some(pos),
                    rel_pos: Some(len),
                });
            }
            sample += 1;
            pos = end;
        }
    }
    if sample != n || run + 1 != entries || events.is_empty() {
        return None;
    }
    Some(CueTrack {
        sub: sub.clone(),
        cues: events.iter().map(|e| (e.start_ms, e.dur_ms)).collect(),
        events,
        codec_private: None,
        encoding: TrackEncoding::None,
        addressable: true,
    })
}
/// One sample's text (a 16-bit length, then UTF-8 or marked UTF-16), or `None` if malformed.
fn sample_text(data: &[u8]) -> Option<String> {
    let text = data.get(2..)?.get(..be16(data, 0)? as usize)?;
    let decode = match text {
        [0xfe, 0xff, ..] => u16::from_be_bytes,
        [0xff, 0xfe, ..] => u16::from_le_bytes,
        _ => return Some(std::str::from_utf8(text).ok()?.to_owned()),
    };
    let (units, rest) = text[2..].as_chunks::<2>();
    let units: Vec<_> = units.iter().map(|&b| decode(b)).collect();
    rest.is_empty().then(|| String::from_utf16(&units).ok())?
}

/// The cues overlapping `[from, to)`. Samples sit close together, so they are read the way
/// Matroska blocks are: as few merged ranges, a handful at a time.
pub(crate) async fn extract(
    src: &dyn RangeSource,
    track: &CueTrack,
    from: i64,
    to: i64,
) -> anyhow::Result<WindowExtractResult> {
    let mut picked: Vec<(&CueEvent, u64, u64)> = track
        .events
        .iter()
        .filter(|e| e.start_ms < to && e.start_ms + e.dur_ms.unwrap_or(0) > from)
        .filter_map(|e| Some((e, e.cluster_pos?, e.rel_pos?)))
        .collect();
    let capped = picked.len() > MAX_SUB_WINDOW_EVENTS;
    picked.truncate(MAX_SUB_WINDOW_EVENTS);
    let (ranges, over_budget) = merge_byte_windows(
        picked.iter().map(|&(_, at, len)| (at, len)).collect(),
        DEFAULT_WINDOW_BYTE_BUDGET,
    );
    let read: Vec<(u64, Vec<u8>)> = stream::iter(
        ranges
            .into_iter()
            .map(|(at, len)| async move { Ok((at, src.read_range(at, len as usize).await?)) }),
    )
    .buffered(MAX_CONCURRENT_FETCHES)
    .try_collect::<Vec<_>>()
    .await
    .map_err(|err: anyhow::Error| err)?;
    let events = picked
        .into_iter()
        .filter_map(|(e, at, len)| {
            let (start, bytes) = &read[read.partition_point(|r| r.0 <= at).checked_sub(1)?];
            let begin = usize::try_from(at - start).ok()?;
            let sample = bytes.get(begin..begin.checked_add(len as usize)?)?;
            Some(ExtractedSubEvent {
                start_ms: e.start_ms as u64,
                end_ms: (e.start_ms + e.dur_ms.unwrap_or(0)) as u64,
                // One bad sample costs its own line, not the minute around it.
                payload: sample_text(sample)?,
            })
        })
        .collect();
    Ok(WindowExtractResult {
        events,
        bytes_fetched: read.iter().map(|(_, bytes)| bytes.len() as u64).sum(),
        budget_exceeded: capped || over_budget,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{future::Future, pin::Pin, sync::Mutex};

    struct File(Vec<u8>, Mutex<Vec<(u64, usize)>>);
    impl RangeSource for File {
        fn read_range<'a>(
            &'a self,
            at: u64,
            len: usize,
        ) -> Pin<Box<dyn Future<Output = anyhow::Result<Vec<u8>>> + Send + 'a>> {
            self.1.lock().unwrap().push((at, len));
            Box::pin(async move { Ok(self.0[at as usize..at as usize + len].to_vec()) })
        }
    }

    /// A dense minute is a few reads, and one bad sample costs one line.
    #[tokio::test]
    async fn a_dense_window_is_read_in_a_few_ranges_and_survives_a_bad_sample() {
        let mut file = vec![0; 64];
        let mut events = Vec::new();
        for i in 0..200_i64 {
            if i == 100 {
                // Interleaved picture data, too much to read through.
                file.resize(file.len() + (128 << 10), 0);
            }
            let text = match i {
                7 => vec![0xc3, 0x28],
                8 => vec![0xfe, 0xff, 0x00],
                9 => [&[0xff, 0xfe][..], &[b'o', 0, b'k', 0]].concat(),
                _ => format!("Line {i}").into_bytes(),
            };
            let sample = [&(text.len() as u16).to_be_bytes()[..], &text].concat();
            events.push(CueEvent {
                start_ms: i * 250,
                dur_ms: Some(200),
                cluster_pos: Some(file.len() as u64),
                rel_pos: Some(sample.len() as u64),
            });
            file.extend(sample);
            file.extend([0; 300]);
        }
        let track = CueTrack {
            sub: SubTrack {
                track_idx: 3,
                codec: SubCodec::Tx3g,
                lang: None,
                title: None,
                is_default: false,
                is_forced: false,
                is_sdh: false,
            },
            cues: vec![],
            events,
            codec_private: None,
            encoding: TrackEncoding::None,
            addressable: true,
        };
        let file = File(file, Mutex::default());
        let out = extract(&file, &track, 0, 60_000).await.unwrap();
        assert!(!out.budget_exceeded);
        assert_eq!(out.events.len(), 198);
        assert_eq!(out.events[7].payload, "ok");
        assert_eq!(out.events[197].payload, "Line 199");
        assert_eq!(out.events[197].start_ms, 199 * 250);
        assert_eq!(file.1.lock().unwrap().len(), 2);
    }
}
