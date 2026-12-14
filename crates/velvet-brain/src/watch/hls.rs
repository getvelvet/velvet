//! Playlists and text tracks for Watch Here.
//!
//! * **VOD**: segments are cut at every cued keyframe (`ffmpeg -hls_time 0.001` cuts at
//!   each one), so the playlist computed from the MKV `Cues` matches what any generation
//!   produces from any start, and the phone gets the whole timeline up front.
//! * **Event**: no keyframe index, so the playlist is `ffmpeg`'s own, re-pointed at the
//!   brain's generation-scoped URLs as it grows.
//! * **WebVTT**: SubRip / WebVTT / simple ASS dialogue converted for `<track>` and a
//!   single-segment rendition playlist for native HLS.

/// One VOD segment: `[start, start + duration)` seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Segment {
    pub start: f64,
    pub duration: f64,
}

/// Segment grid from keyframe timestamps (ms) and the running time. Keyframes past the
/// end, duplicates and a missing zero are tolerated; `None` when nothing usable remains.
pub fn segments_from_keyframes(keyframes_ms: &[i64], duration_ms: u64) -> Option<Vec<Segment>> {
    let end = duration_ms as f64 / 1000.0;
    let mut starts: Vec<f64> = keyframes_ms
        .iter()
        .filter(|ms| **ms >= 0 && (**ms as u64) < duration_ms)
        .map(|ms| *ms as f64 / 1000.0)
        .collect();
    starts.dedup();
    if starts.is_empty() || end <= 0.0 {
        return None;
    }
    // The first segment always starts at the file's first keyframe.
    let mut segments = Vec::with_capacity(starts.len());
    for (i, start) in starts.iter().enumerate() {
        let next = starts.get(i + 1).copied().unwrap_or(end);
        let duration = next - start;
        if duration > 0.0 {
            segments.push(Segment {
                start: *start,
                duration,
            });
        }
    }
    (!segments.is_empty()).then_some(segments)
}

/// The segment that holds `secs`.
pub fn segment_at(segments: &[Segment], secs: f64) -> usize {
    match segments.binary_search_by(|s| {
        s.start
            .partial_cmp(&secs)
            .unwrap_or(std::cmp::Ordering::Less)
    }) {
        Ok(i) => i,
        Err(0) => 0,
        Err(i) => i - 1,
    }
}

/// Where a generation that starts at segment `n` seeks to: just past its keyframe (FFmpeg
/// backs a dts-seek off by ~0.13 s, which would otherwise land a keyframe early), never
/// past the next one.
pub fn seek_for(segments: &[Segment], n: usize) -> Option<f64> {
    if n == 0 {
        return None;
    }
    let seg = segments.get(n)?;
    Some(seg.start + (seg.duration / 2.0).min(0.25))
}

/// Full VOD media playlist. `query` (`?c=…`) is appended to every URI.
pub fn vod_playlist(segments: &[Segment], query: &str) -> String {
    vod_playlist_from(segments, query, 0.0)
}

/// Full VOD media playlist with an optional `#EXT-X-START` offset so native HLS
/// players (iOS Safari / AVPlayer) jump directly to `start_secs` without fetching
/// segment 0 and triggering a double-respawn thrash on mid-movie catches or resumes.
pub fn vod_playlist_from(segments: &[Segment], query: &str, start_secs: f64) -> String {
    let target = segments
        .iter()
        .map(|s| s.duration)
        .fold(1.0f64, f64::max)
        .ceil() as u64;
    let mut out = String::with_capacity(96 + segments.len() * 40);
    out.push_str(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-INDEPENDENT-SEGMENTS\n",
    );
    out.push_str(&format!(
        "#EXT-X-TARGETDURATION:{target}\n#EXT-X-MEDIA-SEQUENCE:0\n"
    ));
    if start_secs.is_finite() && start_secs > 0.0 && !segments.is_empty() {
        let base = segments[0].start;
        let total: f64 = segments.iter().map(|s| s.duration).sum();
        let idx = segment_at(segments, start_secs);
        let rel = (start_secs - base).max(0.0);
        if idx > 0 || rel >= 0.5 {
            // Snap to segment boundary if within 10 ms so AVPlayer doesn't fetch two segments.
            let seg_rel = (segments[idx].start - base).max(0.0);
            let chosen = if (rel - seg_rel).abs() <= 0.01 {
                seg_rel
            } else {
                rel
            };
            let offset = chosen.min((total - 0.25).max(0.0));
            if offset > 0.0 {
                out.push_str(&format!(
                    "#EXT-X-START:TIME-OFFSET={offset:.3},PRECISE=YES\n"
                ));
            }
        }
    }
    out.push_str(&format!("#EXT-X-MAP:URI=\"init.mp4{query}\"\n"));
    for (i, s) in segments.iter().enumerate() {
        out.push_str(&format!("#EXTINF:{:.6},\nseg/{i}.m4s{query}\n", s.duration));
    }
    out.push_str("#EXT-X-ENDLIST\n");
    out
}

/// What a parked event session answers before it ever served a playlist: valid, empty,
/// still growing (a player keeps waiting instead of erroring).
pub const EMPTY_EVENT_PLAYLIST: &str = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:EVENT\n";

/// Parse `ffmpeg`'s own event playlist into a sequential segment timeline (`0.m4s`, `1.m4s`, …)
/// matching VOD's [`Segment`] layout so Event remuxes share identical lead pacing and behind-pruning.
pub fn event_segments(raw: &str) -> Option<Vec<Segment>> {
    let mut segments = Vec::new();
    let mut start = 0.0;
    let mut pending_dur: Option<f64> = None;
    for line in raw.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("#EXTINF:") {
            pending_dur = rest
                .split(',')
                .next()
                .and_then(|s| s.trim().parse::<f64>().ok())
                .filter(|d| d.is_finite() && *d >= 0.0);
        } else if let Some(n) = line
            .strip_suffix(".m4s")
            .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|n| n.parse::<usize>().ok())
            && let Some(duration) = pending_dur.take()
            && n == segments.len()
        {
            segments.push(Segment { start, duration });
            start += duration;
        }
    }
    (!segments.is_empty()).then_some(segments)
}

/// Re-point `ffmpeg`'s own event playlist at generation-scoped brain URLs.
pub fn rewrite_event_playlist(raw: &str, generation: u32, query: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 256);
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            if rest.contains("init.mp4") {
                out.push_str(&format!(
                    "#EXT-X-MAP:URI=\"ev/{generation}/init.mp4{query}\"\n"
                ));
            }
            continue;
        }
        if line.starts_with('#') {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        // Only numeric segment names written by our own argv survive.
        if let Some(n) = line
            .strip_suffix(".m4s")
            .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        {
            out.push_str(&format!("ev/{generation}/{n}.m4s{query}\n"));
        }
    }
    out
}

/// Master playlist for native HLS with WebVTT subtitle renditions.
pub fn master_playlist(
    media_uri: &str,
    mime_codecs: Option<&str>,
    subtitles: &[(u32, String, Option<String>)],
    query: &str,
) -> String {
    let mut out = String::from("#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-INDEPENDENT-SEGMENTS\n");
    for (id, label, lang) in subtitles {
        let lang = lang
            .as_deref()
            .map(|l| format!(",LANGUAGE=\"{}\"", sanitize_attr(l)))
            .unwrap_or_default();
        out.push_str(&format!(
            "#EXT-X-MEDIA:TYPE=SUBTITLES,GROUP-ID=\"subs\",NAME=\"{}\"{lang},AUTOSELECT=NO,DEFAULT=NO,URI=\"subs/{id}.m3u8{query}\"\n",
            sanitize_attr(label)
        ));
    }
    let codecs = mime_codecs
        .and_then(|m| m.split("codecs=\"").nth(1))
        .and_then(|c| c.split('"').next())
        .map(|c| {
            c.chars()
                .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | ',' | '-'))
                .take(96)
                .collect::<String>()
        })
        .map(|c| format!(",CODECS=\"{c}\""))
        .unwrap_or_default();
    let subs = if subtitles.is_empty() {
        ""
    } else {
        ",SUBTITLES=\"subs\""
    };
    out.push_str(&format!(
        "#EXT-X-STREAM-INF:BANDWIDTH=20000000{codecs}{subs}\n{media_uri}{query}\n"
    ));
    out
}

fn sanitize_attr(raw: &str) -> String {
    raw.chars()
        .filter(|c| !matches!(c, '"' | '\n' | '\r' | ','))
        .take(64)
        .collect()
}

/// Single-segment WebVTT rendition playlist (complete external/local tracks).
pub fn vtt_playlist(id: u32, duration_secs: f64, query: &str) -> String {
    let dur = duration_secs.max(1.0).ceil() as u64;
    format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:{dur}\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXTINF:{dur}.000,\n{id}.vtt{query}\n#EXT-X-ENDLIST\n"
    )
}

/// Multi-segment WebVTT VOD rendition playlist for progressive embedded MKV tracks on
/// native HLS (iOS/Safari), fetching 60 s windows on demand as playback advances or seeks.
pub fn vtt_segmented_playlist(
    id: u32,
    duration_secs: f64,
    segment_secs: u64,
    query: &str,
) -> String {
    let seg_len = segment_secs.max(10);
    let total = duration_secs.max(1.0).ceil() as u64;
    let count = total.div_ceil(seg_len).clamp(1, 480);
    let sep = if query.contains('?') { '&' } else { '?' };
    let mut out = format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:{seg_len}\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n"
    );
    for idx in 0..count {
        let start = idx * seg_len;
        let rem = total.saturating_sub(start);
        let dur = if idx + 1 == count && rem > 0 {
            rem.min(seg_len)
        } else {
            seg_len
        };
        out.push_str(&format!(
            "#EXTINF:{dur}.000,\n{id}.vtt{query}{sep}seg={idx}\n"
        ));
    }
    out.push_str("#EXT-X-ENDLIST\n");
    out
}

/// Shift every WebVTT cue `offset` seconds earlier (a growing playlist starts at the
/// catch point). Cues that end before zero are dropped.
pub fn shift_webvtt(vtt: &str, offset: f64) -> String {
    let mut out = String::with_capacity(vtt.len());
    let mut blocks = vtt.split("\n\n");
    if let Some(header) = blocks.next() {
        out.push_str(header);
        out.push_str("\n\n");
    }
    for block in blocks {
        let mut lines = block.lines();
        let mut kept = Vec::new();
        let mut timing_ok = true;
        for line in lines.by_ref() {
            if let Some((a, b)) = line.split_once(" --> ") {
                let (b, settings) = b.split_once(' ').map_or((b, ""), |(t, s)| (t, s));
                match (parse_vtt_time(a.trim()), parse_vtt_time(b.trim())) {
                    (Some(a), Some(b)) if b - offset > 0.0 => {
                        let line = format!(
                            "{} --> {}{}{}",
                            vtt_time((a - offset).max(0.0)),
                            vtt_time(b - offset),
                            if settings.is_empty() { "" } else { " " },
                            settings
                        );
                        kept.push(line);
                    }
                    _ => timing_ok = false,
                }
                break;
            }
            kept.push(line.to_string());
        }
        if !timing_ok {
            continue;
        }
        kept.extend(lines.map(str::to_string));
        if kept.iter().any(|l| l.contains(" --> ")) {
            out.push_str(&kept.join("\n"));
            out.push_str("\n\n");
        }
    }
    out
}

fn parse_vtt_time(raw: &str) -> Option<f64> {
    let parts: Vec<&str> = raw.split(':').collect();
    let (h, m, s) = match parts.as_slice() {
        [h, m, s] => (
            h.parse::<f64>().ok()?,
            m.parse::<f64>().ok()?,
            s.parse::<f64>().ok()?,
        ),
        [m, s] => (0.0, m.parse::<f64>().ok()?, s.parse::<f64>().ok()?),
        _ => return None,
    };
    Some(h * 3600.0 + m * 60.0 + s)
}

fn vtt_time(secs: f64) -> String {
    let ms = (secs * 1000.0).round() as u64;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        (ms / 60_000) % 60,
        (ms / 1000) % 60,
        ms % 1000
    )
}

/// Convert a subtitle file to WebVTT. SubRip, WebVTT, and ASS/SSA dialogue lines
/// are cleaned and sanitized for browser Watch Here output. `None` for image subtitles
/// and anything unreadable.
pub fn to_webvtt(raw: &[u8], mime: &str) -> Option<String> {
    super::subtitle_text::to_webvtt(raw, mime)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyframe_grid_matches_ffmpeg_cuts_and_seeks_land_inside_the_keyframe() {
        let segs =
            segments_from_keyframes(&[0, 2000, 4000, 6000, 8000, 10_000, 10_000, 99_000], 11_968)
                .unwrap();
        assert_eq!(segs.len(), 6);
        assert_eq!(
            segs[0],
            Segment {
                start: 0.0,
                duration: 2.0
            }
        );
        assert!((segs[5].duration - 1.968).abs() < 1e-9);
        assert_eq!(segment_at(&segs, 0.0), 0);
        assert_eq!(segment_at(&segs, 7.9), 3);
        assert_eq!(segment_at(&segs, 6.0), 3);
        assert_eq!(segment_at(&segs, 500.0), 5);
        assert_eq!(seek_for(&segs, 0), None);
        assert_eq!(seek_for(&segs, 3), Some(6.25));
        assert!(segments_from_keyframes(&[], 1000).is_none());
        assert!(segments_from_keyframes(&[5000], 1000).is_none());
    }

    #[test]
    fn vod_playlist_lists_every_segment_with_the_capability_and_ends() {
        let segs = segments_from_keyframes(&[0, 2000, 4000], 5_500).unwrap();
        let playlist = vod_playlist(&segs, "?c=cap");
        assert!(playlist.starts_with("#EXTM3U\n"));
        assert!(playlist.contains("#EXT-X-PLAYLIST-TYPE:VOD"));
        assert!(playlist.contains("#EXT-X-MAP:URI=\"init.mp4?c=cap\""));
        assert!(playlist.contains("#EXTINF:1.500000,\nseg/2.m4s?c=cap\n"));
        assert!(playlist.trim_end().ends_with("#EXT-X-ENDLIST"));
        assert!(playlist.contains("#EXT-X-TARGETDURATION:2"));
        assert!(!playlist.contains("#EXT-X-START:"));

        let mid = vod_playlist_from(&segs, "?c=cap", 3.5);
        assert!(mid.contains("#EXT-X-START:TIME-OFFSET=3.500,PRECISE=YES\n"));
        let clamped = vod_playlist_from(&segs, "?c=cap", 99.0);
        assert!(clamped.contains("#EXT-X-START:TIME-OFFSET=5.250,PRECISE=YES\n"));
    }

    #[test]
    fn event_rewrite_keeps_only_numeric_segments_under_the_generation() {
        let raw = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-PLAYLIST-TYPE:EVENT\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:2.0,\n0.m4s\n#EXTINF:2.0,\n../../etc/passwd\n#EXTINF:2.0,\n1.m4s\n";
        let out = rewrite_event_playlist(raw, 4, "?c=x");
        assert!(out.contains("#EXT-X-MAP:URI=\"ev/4/init.mp4?c=x\""));
        assert!(out.contains("ev/4/0.m4s?c=x"));
        assert!(out.contains("ev/4/1.m4s?c=x"));
        let shifted = shift_webvtt(
            "WEBVTT\n\n1\n00:00:05.000 --> 00:00:07.000\nGone\n\n2\n00:01:00.500 --> 00:01:02.000 line:90%\nKept",
            30.0,
        );
        assert!(!shifted.contains("Gone"));
        assert!(
            shifted.contains("00:00:30.500 --> 00:00:32.000 line:90%\nKept"),
            "{shifted}"
        );
        assert!(!out.contains("passwd"));
        assert!(!out.contains("#EXT-X-ENDLIST"));
    }

    #[test]
    fn subtitles_convert_to_webvtt_and_get_a_rendition_playlist() {
        let srt = b"\xEF\xBB\xBF1\r\n00:00:01,000 --> 00:00:02,500\r\n<i>Hello</i> & <script>\r\n\r\n2\r\n00:00:03,000 --> 00:00:04,000\r\nWorld\r\n";
        let vtt = to_webvtt(srt, "application/x-subrip").unwrap();
        assert!(vtt.starts_with(
            "WEBVTT\n\n00:00:01.000 --> 00:00:02.500\n<i>Hello</i> &amp; &lt;script&gt;\n"
        ));
        assert!(vtt.contains("00:00:03.000 --> 00:00:04.000\nWorld\n"));
        let ass = "[Script Info]\nTitle: x\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:05.10,0:00:06.20,Default,,0,0,0,,{\\i1}Line one\\Nline, two\n";
        let vtt = to_webvtt(ass.as_bytes(), "text/x-ssa").unwrap();
        assert!(
            vtt.contains("00:00:05.100 --> 00:00:06.200\n<i>Line one</i>\n<i>line, two</i>\n"),
            "{vtt}"
        );
        assert!(to_webvtt(b"\x00\x01binary", "image/pgs").is_none());
        let playlist = vtt_playlist(2, 5400.2, "?c=k");
        assert!(playlist.contains("#EXTINF:5401.000,\n2.vtt?c=k\n#EXT-X-ENDLIST"));
        let master = master_playlist(
            "index.m3u8",
            Some("video/mp4; codecs=\"hvc1.2.4.L153.B0,ec-3\""),
            &[(2, "English \"SDH\"".into(), Some("en".into()))],
            "?c=k",
        );
        assert!(master.contains("URI=\"subs/2.m3u8?c=k\""));
        assert!(master.contains("NAME=\"English SDH\""));
        assert!(
            master.contains("CODECS=\"hvc1.2.4.L153.B0,ec-3\""),
            "{master}"
        );
        assert!(master.contains("SUBTITLES=\"subs\"\nindex.m3u8?c=k"));
    }
}
