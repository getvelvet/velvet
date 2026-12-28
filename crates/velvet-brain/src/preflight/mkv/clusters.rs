//! Locate an independently decodable cluster without libavformat scanning
//! the movie from byte zero. Never copy SeekHead offsets into the projection.
use super::*;
use crate::watch::sample_proxy::{Projection, Reader};
use std::sync::Arc;
fn header(b: &[u8]) -> Option<(Vec<u8>, u64, u64)> {
    let Hdr::Ok(e) = read_header(b) else {
        return None;
    };
    if e.id != ID_EBML {
        return None;
    }
    let end = e.len.checked_add(usize::try_from(e.size?).ok()?)?;
    let mut out = b.get(..end)?.to_vec();
    let Hdr::Ok(s) = read_header(&b[end..]) else {
        return None;
    };
    if s.id != ID_SEGMENT {
        return None;
    }
    out.extend([0x18, 0x53, 0x80, 0x67, 0xff]);
    let mut at = end + s.len;
    let mut scale = 1_000_000;
    let mut tracks = false;
    for _ in 0..128 {
        let Hdr::Ok(h) = read_header(b.get(at..)?) else {
            return None;
        };
        if h.id == ID_CLUSTER {
            return tracks.then_some((out, at as u64, scale));
        }
        let next = (at + h.len).checked_add(usize::try_from(h.size?).ok()?)?;
        if h.id == ID_INFO || h.id == ID_TRACKS {
            out.extend(b.get(at..next)?);
            if h.id == ID_TRACKS {
                tracks = true;
            } else if let Some(c) =
                Children::new(&b[at + h.len..next]).find(|c| c.id == ID_TIMESTAMP_SCALE)
            {
                if !(1..=8).contains(&c.data.len()) {
                    return None;
                }
                scale = read_uint(c.data);
            }
        }
        at = next;
    }
    None
}
fn locate(b: &[u8], scale: u64) -> Option<(u64, i64)> {
    for (at, _) in b
        .windows(4)
        .enumerate()
        .filter(|(_, w)| *w == ID_CLUSTER.to_be_bytes())
        .take(64)
    {
        let Hdr::Ok(h) = read_header(&b[at..]) else {
            continue;
        };
        if let Some(t) = Children::new(&b[at + h.len..])
            .take(4)
            .find(|c| c.id == 0xe7 && c.complete && (1..=8).contains(&c.data.len()))
        {
            return Some((
                at as u64,
                (read_uint(t.data).checked_mul(scale)? / 1_000_000) as i64,
            ));
        }
    }
    None
}
pub(crate) async fn project(
    reader: Arc<Reader>,
    target: i64,
    duration: i64,
) -> Option<(Projection, i64)> {
    let b = reader.read(0, 1 << 20).await?;
    let (prefix, mut lo, scale) = header(&b)?;
    let (_, mut t) = locate(&b[lo as usize..], scale)?;
    let (mut hi, mut until) = (reader.size, duration);
    let mut bisect = false;
    for _ in 0..10 {
        if (target - t).abs() < 4000 {
            break;
        }
        if until <= t || target < t || hi <= lo + 1 {
            return None;
        }
        // Interpolate on approximately constant-rate files. If two guesses
        // find the same upper cluster, bisect instead of repeating the read.
        let fraction = if bisect {
            0.5
        } else {
            (target - t) as f64 / (until - t) as f64
        };
        let at = lo + ((fraction * (hi - lo) as f64) as u64).clamp(1, hi - lo - 1);
        let mut block = at;
        let mut found = None;
        for _ in 0..8 {
            let buf = reader.read(block, 1 << 20).await?;
            if let Some((delta, time)) = locate(&buf, scale) {
                found = Some((block + delta, time));
                break;
            }
            // Keep split EBML headers and the Timestamp in the next page.
            block = block.checked_add((buf.len() as u64).checked_sub(64)?)?;
            if block > hi {
                break;
            }
        }
        let (pos, time) = found?;
        if time < t || time > until || pos > hi {
            return None;
        }
        if time > target + 3500 {
            bisect = pos == hi;
            hi = pos;
            until = time;
        } else {
            bisect = false;
            lo = pos;
            t = time;
        }
    }
    ((target - t).abs() < 5000).then(|| {
        (
            Projection {
                reader,
                prefix: prefix.into(),
                base: lo,
            },
            t,
        )
    })
}
