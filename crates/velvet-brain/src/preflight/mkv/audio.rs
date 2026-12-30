//! One soundtrack of a Matroska file, copied out without its video.
//!
//! Speech-Clock listens to a few seconds of dialogue here and there in a file that is nearly all
//! video. [`Tap`] walks the clusters around one of those moments and copies only the chosen
//! track's blocks, onto a clock of the caller's choosing. Behind [`Soundtrack::head`] they form a
//! small audio-only Matroska stream, so one decoder can take every moment in a row, and never
//! sees the source, its video or the network.
//!
//! The walk does no I/O. It says which bytes it wants next, so a local file can jump over the
//! video and a remote one can be read straight through.
use super::{
    Children, Hdr, ID_AUDIO, ID_CLUSTER, ID_EBML, ID_INFO, ID_SEGMENT, ID_TIMESTAMP_SCALE,
    ID_TRACK_ENTRY, ID_TRACKS, TRACK_AUDIO, parse_track_entry, read_header, read_uint,
};

const ID_TIMESTAMP: u32 = 0xE7;
const ID_BLOCK_GROUP: u32 = 0xA0;
const ID_BLOCK: u32 = 0xA1;
const ID_SIMPLE_BLOCK: u32 = 0xA3;

/// An ID, a size, and the start of a block: its track number, relative time and flags.
const PEEK: usize = 12 + 11;
/// No audio packet comes near this. A bigger one is damage.
const MAX_BLOCK: u64 = 1 << 20;
/// Tracks are interleaved. One silent for this much longer than the moment asked for has ended.
const INTERLEAVE_MS: i64 = 30_000;

/// What it takes to copy one audio track out of a file.
pub(crate) struct Soundtrack {
    head: Vec<u8>,
    track: u64,
    scale: u64,
}

impl Soundtrack {
    /// `b` is the start of the file, `ordinal` the track's place among all its audio tracks.
    /// `None` when `b` does not hold all of `Info` and `Tracks`.
    pub fn read(b: &[u8], ordinal: usize) -> Option<Self> {
        let element = |at: usize| match read_header(b.get(at..)?) {
            Hdr::Ok(h) => Some((h.id, at + h.len, h.size)),
            _ => None,
        };
        let (id, at, size) = element(0)?;
        if id != ID_EBML {
            return None;
        }
        let (id, mut at, _) = element(at.checked_add(usize::try_from(size?).ok()?)?)?;
        if id != ID_SEGMENT {
            return None;
        }
        let (mut scale, mut entry) = (None, None);
        for _ in 0..128 {
            if scale.is_some() && entry.is_some() {
                break;
            }
            let (id, body, size) = element(at)?;
            if id == ID_CLUSTER {
                break;
            }
            at = body.checked_add(usize::try_from(size?).ok()?)?;
            if id == ID_INFO {
                let info = Children::new(b.get(body..at)?);
                let found = info.into_iter().find(|c| c.id == ID_TIMESTAMP_SCALE);
                scale = Some(match found {
                    Some(c) if (1..=8).contains(&c.data.len()) => read_uint(c.data),
                    Some(_) => return None,
                    None => 1_000_000,
                });
            } else if id == ID_TRACKS {
                entry = Children::new(b.get(body..at)?)
                    .filter(|c| c.id == ID_TRACK_ENTRY && c.complete)
                    .map(|c| (parse_track_entry(c.data), c.data))
                    .filter(|(t, _)| t.kind == TRACK_AUDIO)
                    .nth(ordinal)
                    .map(|(t, data)| (u64::from(t.number), data));
                entry?;
            }
        }
        let ((track, entry), scale) = (entry?, scale?);
        if track == 0 || !(1..=1_000_000_000).contains(&scale) {
            return None;
        }
        // An audio entry that says nothing about audio is not one a decoder can use.
        Children::new(entry).find(|c| c.id == ID_AUDIO)?;
        let mut head = vec![];
        let doctype = [
            &[0x42, 0x82, 0x88][..],
            b"matroska",
            &[0x42, 0x87, 0x81, 4, 0x42, 0x85, 0x81, 2],
        ];
        put(&mut head, ID_EBML, &[&doctype.concat()]);
        // A segment of unknown size: it ends when the input does.
        head.extend(ID_SEGMENT.to_be_bytes());
        head.push(0xff);
        let mut info = vec![];
        put(&mut info, ID_TIMESTAMP_SCALE, &[&scale.to_be_bytes()]);
        put(&mut head, ID_INFO, &[&info]);
        let mut tracks = vec![];
        put(&mut tracks, ID_TRACK_ENTRY, &[entry]);
        put(&mut head, ID_TRACKS, &[&tracks]);
        Some(Self { head, track, scale })
    }

    /// What every copy starts with, once.
    pub fn head(&self) -> &[u8] {
        &self.head
    }

    /// Copy `[from, to)` ms, moved so that `from` lands on `onto`. `at` is a cluster at or
    /// before `from` in a file of `size` bytes.
    pub fn tap(&self, at: u64, size: u64, from: i64, to: i64, onto: i64) -> Tap {
        Tap {
            track: self.track,
            scale: self.scale,
            from,
            to,
            shift: self.ticks(onto) - self.ticks(from),
            at,
            size,
            clock: None,
            out_clock: None,
            last: None,
        }
    }

    fn ticks(&self, ms: i64) -> i64 {
        (i128::from(ms) * 1_000_000 / i128::from(self.scale)) as i64
    }
}

/// Append one element, its size always four bytes long.
fn put(out: &mut Vec<u8>, id: u32, parts: &[&[u8]]) {
    let id = id.to_be_bytes();
    out.extend(&id[id.iter().take_while(|b| **b == 0).count()..]);
    let len: usize = parts.iter().map(|p| p.len()).sum();
    out.extend((0x1000_0000 | len as u32).to_be_bytes());
    parts.iter().for_each(|p| out.extend(*p));
}

/// One walk (see [`Soundtrack::tap`]).
pub(crate) struct Tap {
    track: u64,
    scale: u64,
    from: i64,
    to: i64,
    shift: i64,
    at: u64,
    size: u64,
    /// The time of the cluster being walked, in ticks.
    clock: Option<i64>,
    /// ...and of the last cluster written.
    out_clock: Option<i64>,
    /// Where the last block copied is in the output, and its time in the file, in ms.
    last: Option<(std::ops::Range<usize>, i64)>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Go on with at least `len` bytes from `at`, which may be far past the last ones.
    Need {
        at: u64,
        len: usize,
    },
    Done,
}

impl Tap {
    /// Where to start reading.
    pub fn at(&self) -> u64 {
        self.at
    }

    /// The time in the file of the last block copied, if any was.
    pub fn last(&self) -> Option<i64> {
        Some(self.last.as_ref()?.1)
    }

    /// Repeat the last block at `ms` (in the file's time). A decoder waits for what comes after
    /// a gap, and a soundtrack that ends early leaves one that nothing follows.
    pub fn repeat(&mut self, ms: i64, out: &mut Vec<u8>) -> Option<()> {
        let block = out.get(self.last.as_ref()?.0.clone())?.to_vec();
        let ticks = i128::from(ms) * 1_000_000 / i128::from(self.scale);
        let (_, len) = track_number(&block)?;
        self.copy(i64::try_from(ticks).ok()?, len, &block, out)
    }

    /// Walk what `buf` (read from `base`) holds, appending to `out`. `None` is a file this
    /// cannot follow.
    pub fn walk(&mut self, base: u64, buf: &[u8], out: &mut Vec<u8>) -> Option<Step> {
        loop {
            let left = self.size.saturating_sub(self.at);
            if left == 0 {
                return Some(Step::Done);
            }
            let rest = usize::try_from(self.at.checked_sub(base)?)
                .ok()
                .and_then(|skip| buf.get(skip..))
                .unwrap_or_default();
            let peek = left.min(PEEK as u64) as usize;
            if rest.len() < peek {
                return self.need(peek);
            }
            let Hdr::Ok(h) = read_header(rest) else {
                return None;
            };
            let body = self.at + h.len as u64;
            match h.id {
                ID_CLUSTER => {
                    self.clock = None;
                    self.at = body;
                    continue;
                }
                // Its children are told apart from a cluster's own, so there is no need to
                // remember being inside one.
                ID_BLOCK_GROUP => {
                    self.at = body;
                    continue;
                }
                _ => {}
            }
            // Only a cluster may leave its size open.
            let size = h.size?;
            let next = body.checked_add(size).filter(|&end| end <= self.size)?;
            match h.id {
                ID_TIMESTAMP => {
                    let len = usize::try_from(size).ok().filter(|n| *n <= 8)?;
                    let ticks = read_uint(rest.get(h.len..h.len + len)?);
                    let ticks = i64::try_from(ticks).ok()?;
                    if self.ms(ticks)? > self.to.saturating_add(INTERLEAVE_MS) {
                        return Some(Step::Done);
                    }
                    self.clock = Some(ticks);
                }
                ID_SIMPLE_BLOCK | ID_BLOCK => {
                    let block = rest.get(h.len..)?;
                    let (track, len) = track_number(block)?;
                    if size < len as u64 + 3 {
                        return None;
                    }
                    if track == self.track {
                        let time = block.get(len..len + 2)?;
                        let time = i64::from(i16::from_be_bytes([time[0], time[1]]));
                        let ticks = self.clock?.checked_add(time)?;
                        let ms = self.ms(ticks)?;
                        if ms >= self.to {
                            return Some(Step::Done);
                        }
                        if ms >= self.from {
                            if size > MAX_BLOCK {
                                return None;
                            }
                            let Some(block) = block.get(..size as usize) else {
                                return self.need(h.len + size as usize);
                            };
                            self.copy(ticks, len, block, out)?;
                        }
                    }
                }
                _ => {}
            }
            self.at = next;
        }
    }

    fn need(&self, len: usize) -> Option<Step> {
        Some(Step::Need { at: self.at, len })
    }

    fn ms(&self, ticks: i64) -> Option<i64> {
        i64::try_from(i128::from(ticks) * i128::from(self.scale) / 1_000_000).ok()
    }

    /// `block` as it stands, but for its time and the flags that only mean something in place.
    fn copy(&mut self, ticks: i64, len: usize, block: &[u8], out: &mut Vec<u8>) -> Option<()> {
        let ticks = ticks.checked_add(self.shift).filter(|t| *t >= 0)?;
        let relative = |clock: Option<i64>| i16::try_from(ticks - clock?).ok().filter(|r| *r >= 0);
        let time = match relative(self.out_clock) {
            Some(time) => time,
            None => {
                out.extend(ID_CLUSTER.to_be_bytes());
                out.push(0xff);
                put(out, ID_TIMESTAMP, &[&ticks.to_be_bytes()]);
                self.out_clock = Some(ticks);
                0
            }
        };
        let lacing = block.get(len + 2)? & 0x06;
        let ms = self.ms(ticks - self.shift)?;
        put(
            out,
            ID_SIMPLE_BLOCK,
            &[
                &block[..len],
                &time.to_be_bytes(),
                &[0x80 | lacing],
                &block[len + 3..],
            ],
        );
        self.last = Some((out.len() - block.len()..out.len(), ms));
        Some(())
    }
}

/// The track a block belongs to, and how many bytes said so.
fn track_number(block: &[u8]) -> Option<(u64, usize)> {
    let len = block.first()?.leading_zeros() as usize + 1;
    if len > 8 {
        return None;
    }
    Some((read_uint(block.get(..len)?) & ((1 << (7 * len)) - 1), len))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn element(id: u32, body: &[u8]) -> Vec<u8> {
        let mut out = vec![];
        put(&mut out, id, &[body]);
        out
    }
    fn number(id: u32, v: u64) -> Vec<u8> {
        element(id, &v.to_be_bytes())
    }
    fn track(number_: u64, kind: u64) -> Vec<u8> {
        let mut body = [number(0xD7, number_), number(0x83, kind)].concat();
        if kind == TRACK_AUDIO {
            body.extend(element(ID_AUDIO, &number(0x9F, 6)));
        }
        element(ID_TRACK_ENTRY, &body)
    }
    fn block(id: u32, track: u8, time: i16, flags: u8, data: &[u8]) -> Vec<u8> {
        let [hi, lo] = time.to_be_bytes();
        element(id, &[&[0x80 | track, hi, lo, flags][..], data].concat())
    }

    /// Two audio tracks around bulky video, in sized and open clusters, in groups and out.
    fn film(scale: u64) -> (Vec<u8>, usize) {
        let mut b = element(ID_EBML, &[]);
        b.extend(ID_SEGMENT.to_be_bytes());
        b.push(0xff);
        b.extend(element(0xEC, &[0; 40]));
        b.extend(element(ID_INFO, &number(ID_TIMESTAMP_SCALE, scale)));
        let tracks = [track(1, 1), track(2, TRACK_AUDIO), track(3, TRACK_AUDIO)];
        b.extend(element(ID_TRACKS, &tracks.concat()));
        let start = b.len();
        for c in 0..60_u64 {
            let mut body = number(ID_TIMESTAMP, c * 1000);
            for i in 0..10_i16 {
                let tag = [c as u8, i as u8];
                body.extend(block(ID_SIMPLE_BLOCK, 1, i * 100, 0x80, &[7; 5000]));
                body.extend(block(
                    ID_SIMPLE_BLOCK,
                    2,
                    i * 100,
                    0x84,
                    &[2, tag[0], tag[1]],
                ));
                let duration = number(0x9B, 100);
                let grouped = block(ID_BLOCK, 3, i * 100, 0x02, &[3, tag[0], tag[1]]);
                body.extend(element(ID_BLOCK_GROUP, &[duration, grouped].concat()));
            }
            if c % 2 == 0 {
                b.extend(element(ID_CLUSTER, &body));
            } else {
                b.extend(ID_CLUSTER.to_be_bytes());
                b.push(0xff);
                b.extend(body);
            }
        }
        b.extend(element(0x1C53_BB6B, &[0; 100]));
        (b, start)
    }

    /// Reads `page` bytes at a time. Returns the copy and how much was read for it.
    fn run(film: &[u8], mut tap: Tap, page: usize) -> Option<(Vec<u8>, usize, bool)> {
        let (mut out, mut read) = (vec![], 0);
        let (mut base, mut buf) = (tap.at(), vec![]);
        loop {
            match tap.walk(base, &buf, &mut out)? {
                Step::Done => return Some((out, read, tap.last().is_some())),
                Step::Need { at, len } => {
                    base = at;
                    let at = at as usize;
                    buf = film[at..film.len().min(at + len.max(page))].to_vec();
                    read += buf.len();
                }
            }
        }
    }

    /// `(time in ticks, flags, payload)` of every block in a copy.
    fn blocks(copy: &[u8]) -> Vec<(i64, u8, Vec<u8>)> {
        let (mut at, mut clock, mut out) = (0, 0, vec![]);
        while at < copy.len() {
            let Hdr::Ok(h) = read_header(&copy[at..]) else {
                panic!("damaged copy")
            };
            at += h.len;
            if h.id == ID_CLUSTER {
                continue;
            }
            let body = &copy[at..at + h.size.unwrap() as usize];
            at += body.len();
            if h.id == ID_TIMESTAMP {
                clock = read_uint(body) as i64;
            } else {
                assert_eq!(h.id, ID_SIMPLE_BLOCK);
                let time = i64::from(i16::from_be_bytes([body[1], body[2]]));
                out.push((clock + time, body[3], body[4..].to_vec()));
            }
        }
        out
    }

    #[test]
    fn copies_one_track_onto_a_new_clock_whatever_the_reads_look_like() {
        let (film, start) = film(1_000_000);
        for ordinal in 0..2 {
            let audio = Soundtrack::read(&film, ordinal).unwrap();
            let Hdr::Ok(h) = read_header(audio.head()) else {
                panic!()
            };
            assert_eq!(h.id, ID_EBML);
            let track = ordinal as u8 + 2;
            let expected: Vec<_> = (205..=399)
                .map(|i| {
                    let lacing = [0x04, 0x02][ordinal];
                    let data = vec![track, (i / 10) as u8, (i % 10) as u8];
                    (i * 100 - 20_450 + 700, 0x80 | lacing, data)
                })
                .collect();
            for page in [1, 64, 4096, 1 << 20] {
                let tap = audio.tap(start as u64, film.len() as u64, 20_450, 40_000, 700);
                let (copy, read, heard) = run(&film, tap, page).unwrap();
                assert!(heard);
                assert_eq!(blocks(&copy), expected, "page {page}");
                if page == 64 {
                    assert!(read < film.len() / 10, "it jumps over the video: {read}");
                }
            }
        }
        assert!(Soundtrack::read(&film, 2).is_none());
        assert!(Soundtrack::read(&film[..start - 1], 0).is_none());
    }

    #[test]
    fn keeps_time_on_any_scale_and_ends_with_the_film() {
        let (film, start) = film(500_000);
        let audio = Soundtrack::read(&film, 0).unwrap();
        // Half-millisecond ticks: the film lasts thirty seconds.
        let tap = audio.tap(start as u64, film.len() as u64, 29_000, 60_000, 1_000);
        let (copy, _, _) = run(&film, tap, 512).unwrap();
        let copy = blocks(&copy);
        assert_eq!((copy[0].0, copy.len()), (2_000, 20));
        // A soundtrack that ends early can be told to say one more thing.
        let mut tap = audio.tap(start as u64, film.len() as u64, 29_000, 60_000, 1_000);
        let mut out = vec![];
        assert_eq!(tap.walk(0, &film, &mut out), Some(Step::Done));
        assert_eq!(tap.last(), Some(29_950));
        tap.repeat(60_000, &mut out).unwrap();
        let copy = blocks(&out);
        let (last, again) = (&copy[19], &copy[20]);
        assert_eq!((again.0, &again.2), (64_000, &last.2));
        let tap = audio.tap(start as u64, film.len() as u64, 40_000, 60_000, 0);
        assert!(!run(&film, tap, 512).unwrap().2, "nothing left to hear");
    }

    /// Damage ends the walk. It never loops, panics or reads past the file.
    #[test]
    fn survives_damage() {
        let (film, start) = film(1_000_000);
        let mut seed = 9_u64;
        let mut roll = |n: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) as usize % n
        };
        for _ in 0..300 {
            let mut bad = film.clone();
            for _ in 0..20 {
                let at = roll(bad.len());
                bad[at] = roll(256) as u8;
            }
            bad.truncate(bad.len() - roll(bad.len() / 2));
            for ordinal in 0..2 {
                if let Some(audio) = Soundtrack::read(&bad, ordinal) {
                    let tap = audio.tap(start as u64, bad.len() as u64, 5_000, 50_000, 0);
                    let _ = run(&bad, tap, 1 + roll(9000));
                }
            }
        }
    }
}
