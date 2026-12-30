//! Server-side repair for empty HEVC `hvcC` boxes in fragmented MP4 init segments.
//!
//! Some HEVC sources carry no container decoder configuration record (no `CodecPrivate` in
//! Matroska, or no `hvcC` in MP4), storing VPS/SPS/PPS in-band in the length-prefixed
//! video samples instead. When `ffmpeg` remuxes such a file to `hvc1` fragmented MP4, it
//! writes an empty `hvcC` (an 8-byte header-only box on current FFmpeg, or a 31-byte box
//! with `numOfArrays == 0` on FFmpeg 5.1). FFmpeg's `extract_extradata` bitstream filter
//! only accepts Annex B start codes and fails on length-prefixed HVCC samples, leaving
//! browsers (Chrome/Firefox MSE, ManagedMediaSource, and Safari native HLS) unable to
//! initialize the decoder.
//!
//! Rebuilding the empty `hvcC` from the first video fragment's VPS/SPS/PPS at the Brain
//! boundary fixes every Watch Here client at once while leaving valid `hvcC` init segments
//! byte-for-byte unchanged.

use crate::preflight::codec::parse_hevc_sps_hvcc_fields;

/// Spec-aligned caps on parameter sets collected into a rebuilt `hvcC`.
const MAX_VPS_COUNT: usize = 16;
const MAX_SPS_COUNT: usize = 16;
const MAX_PPS_COUNT: usize = 64;
/// Maximum total parameter-set payload bytes collected from a sample.
const MAX_PARAM_SET_BYTES: usize = 64 * 1024;
/// Maximum leading samples per `trun` inspected for in-band parameter sets.
const MAX_SAMPLES_TO_SCAN: usize = 8;

#[derive(Clone, Copy, Debug)]
struct Mp4Box {
    box_type: [u8; 4],
    offset: usize,
    header_len: usize,
    /// Total box size in bytes (including header).
    size: usize,
    /// True when the raw 32-bit size field was `0` (extends to container end).
    unbounded: bool,
}

impl Mp4Box {
    fn payload_start(self) -> usize {
        self.offset + self.header_len
    }

    fn end(self) -> usize {
        self.offset + self.size
    }
}

#[derive(Clone, Copy, Debug)]
struct ParentBox {
    offset: usize,
    header_len: usize,
    unbounded: bool,
}

#[derive(Clone, Debug)]
struct HvccLocation {
    hvcc: Mp4Box,
    track_id: u32,
    trex_default_sample_size: u32,
    parents: Vec<ParentBox>,
}

fn read_u32_be(buf: &[u8], off: usize) -> Option<u32> {
    let bytes: [u8; 4] = buf.get(off..off.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

fn read_u64_be(buf: &[u8], off: usize) -> Option<u64> {
    let bytes: [u8; 8] = buf.get(off..off.checked_add(8)?)?.try_into().ok()?;
    Some(u64::from_be_bytes(bytes))
}

fn iter_boxes(buf: &[u8], start: usize, end: usize) -> impl Iterator<Item = Mp4Box> + '_ {
    let end = end.min(buf.len());
    let mut pos = start;
    std::iter::from_fn(move || {
        if pos.checked_add(8)? > end {
            return None;
        }
        let size32 = read_u32_be(buf, pos)?;
        let box_type: [u8; 4] = buf.get(pos + 4..pos + 8)?.try_into().ok()?;
        let (header_len, size, unbounded) = match size32 {
            0 => (8usize, end - pos, true),
            1 => {
                if pos.checked_add(16)? > end {
                    return None;
                }
                let size64 = usize::try_from(read_u64_be(buf, pos + 8)?).ok()?;
                if size64 < 16 || pos.checked_add(size64)? > end {
                    return None;
                }
                (16usize, size64, false)
            }
            s if s >= 8 => {
                let s = s as usize;
                if pos.checked_add(s)? > end {
                    return None;
                }
                (8usize, s, false)
            }
            _ => return None,
        };
        let b = Mp4Box {
            box_type,
            offset: pos,
            header_len,
            size,
            unbounded,
        };
        pos += size;
        Some(b)
    })
}

fn find_trex_default_sample_size(init: &[u8], moov: Mp4Box, track_id: u32) -> u32 {
    for mvex in iter_boxes(init, moov.payload_start(), moov.end()) {
        if &mvex.box_type != b"mvex" {
            continue;
        }
        for trex in iter_boxes(init, mvex.payload_start(), mvex.end()) {
            if &trex.box_type != b"trex" {
                continue;
            }
            // FullBox: version(1) + flags(3) + track_ID(4) + default_sample_description_index(4)
            // + default_sample_duration(4) + default_sample_size(4) = 20 payload bytes.
            let p = trex.payload_start();
            if trex.end() >= p + 20 && read_u32_be(init, p + 4) == Some(track_id) {
                return read_u32_be(init, p + 16).unwrap_or(0);
            }
        }
    }
    0
}

fn find_hevc_config_box(init: &[u8]) -> Option<HvccLocation> {
    if init.len() < 16 {
        return None;
    }
    for moov in iter_boxes(init, 0, init.len()) {
        if &moov.box_type != b"moov" {
            continue;
        }
        for trak in iter_boxes(init, moov.payload_start(), moov.end()) {
            if &trak.box_type != b"trak" {
                continue;
            }
            let mut track_id = None;
            let mut mdia_box = None;
            for child in iter_boxes(init, trak.payload_start(), trak.end()) {
                match &child.box_type {
                    b"tkhd" => {
                        let p = child.payload_start();
                        if p < child.end() {
                            let ver = init[p];
                            let id_off = if ver == 1 { p + 20 } else { p + 12 };
                            if id_off + 4 <= child.end() {
                                track_id = read_u32_be(init, id_off);
                            }
                        }
                    }
                    b"mdia" => mdia_box = Some(child),
                    _ => {}
                }
            }
            let Some(mdia) = mdia_box else {
                continue;
            };
            for minf in iter_boxes(init, mdia.payload_start(), mdia.end()) {
                if &minf.box_type != b"minf" {
                    continue;
                }
                for stbl in iter_boxes(init, minf.payload_start(), minf.end()) {
                    if &stbl.box_type != b"stbl" {
                        continue;
                    }
                    for stsd in iter_boxes(init, stbl.payload_start(), stbl.end()) {
                        if &stsd.box_type != b"stsd" {
                            continue;
                        }
                        // FullBox version/flags (4) + entry_count (4)
                        let Some(entries_start) = stsd.payload_start().checked_add(8) else {
                            continue;
                        };
                        if entries_start > stsd.end() {
                            continue;
                        }
                        for entry in iter_boxes(init, entries_start, stsd.end()) {
                            if &entry.box_type != b"hvc1" && &entry.box_type != b"hev1" {
                                continue;
                            }
                            // VisualSampleEntry fixed fields = 78 bytes after header.
                            let Some(children_start) = entry.payload_start().checked_add(78) else {
                                continue;
                            };
                            if children_start > entry.end() {
                                continue;
                            }
                            for hvcc in iter_boxes(init, children_start, entry.end()) {
                                if &hvcc.box_type == b"hvcC" {
                                    let tid = track_id.unwrap_or(1);
                                    let trex_default_sample_size =
                                        find_trex_default_sample_size(init, moov, tid);
                                    let parent = |b: Mp4Box| ParentBox {
                                        offset: b.offset,
                                        header_len: b.header_len,
                                        unbounded: b.unbounded,
                                    };
                                    return Some(HvccLocation {
                                        hvcc,
                                        track_id: tid,
                                        trex_default_sample_size,
                                        parents: vec![
                                            parent(moov),
                                            parent(trak),
                                            parent(mdia),
                                            parent(minf),
                                            parent(stbl),
                                            parent(stsd),
                                            parent(entry),
                                        ],
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    None
}

fn hvcc_is_empty(init: &[u8], hvcc: Mp4Box) -> bool {
    let body_len = hvcc.size.saturating_sub(hvcc.header_len);
    // Empty if body < 23 bytes (e.g. 8-byte box on modern FFmpeg) or numOfArrays == 0
    // (e.g. 31-byte box on FFmpeg 5.1).
    body_len < 23 || init.get(hvcc.payload_start() + 22).copied() == Some(0)
}

/// True when `init` contains an HEVC (`hvc1`/`hev1`) track whose `hvcC` box is empty.
pub(crate) fn hevc_config_is_empty(init: &[u8]) -> bool {
    find_hevc_config_box(init).is_some_and(|loc| hvcc_is_empty(init, loc.hvcc))
}

fn collect_param_sets_from_sample(sample: &[u8]) -> Option<Vec<u8>> {
    let mut vps: Vec<&[u8]> = Vec::new();
    let mut sps: Vec<&[u8]> = Vec::new();
    let mut pps: Vec<&[u8]> = Vec::new();
    let mut parsed_sps = None;
    let mut total_bytes = 0usize;

    let mut q = 0usize;
    while q + 4 <= sample.len() {
        let len = read_u32_be(sample, q)? as usize;
        if len < 2 || len > u16::MAX as usize {
            if len == 0 {
                break;
            }
            // Skip oversized non-parameter-set NALs (e.g. IDR slices > 64 KiB) cleanly.
            let next = q.checked_add(4)?.checked_add(len)?;
            if next > sample.len() {
                break;
            }
            q = next;
            continue;
        }
        let end = q.checked_add(4)?.checked_add(len)?;
        if end > sample.len() {
            break;
        }
        let nal = &sample[q + 4..end];
        q = end;

        // Only base-layer (nuh_layer_id == 0) parameter sets belong in `hvcC`.
        if (nal[0] & 1) != 0 || (nal[1] >> 3) != 0 {
            continue;
        }
        let nal_type = (nal[0] >> 1) & 0x3F;
        let (target, cap, sps_fields) = match nal_type {
            32 => (&mut vps, MAX_VPS_COUNT, None),
            33 => {
                // Validate each SPS before retaining so a truncated/malformed SPS is
                // never serialized alongside a valid one.
                let Some(fields) = parse_hevc_sps_hvcc_fields(nal) else {
                    continue;
                };
                (&mut sps, MAX_SPS_COUNT, Some(fields))
            }
            34 => (&mut pps, MAX_PPS_COUNT, None),
            _ => continue,
        };
        if target.len() >= cap || total_bytes.saturating_add(nal.len()) > MAX_PARAM_SET_BYTES {
            continue;
        }
        if !target.contains(&nal) {
            total_bytes += nal.len();
            target.push(nal);
            if parsed_sps.is_none() {
                parsed_sps = sps_fields;
            }
        }
    }

    if vps.is_empty() || sps.is_empty() || pps.is_empty() {
        return None;
    }
    let parsed = parsed_sps?;

    let mut rec =
        Vec::with_capacity(23 + 9 + total_bytes + 2 * (vps.len() + sps.len() + pps.len()));
    rec.push(1); // configurationVersion
    rec.extend_from_slice(&parsed.ptl);
    rec.push(0xF0); // reserved(4) + min_spatial_segmentation_idc[11..8]
    rec.push(0x00); // min_spatial_segmentation_idc[7..0]
    rec.push(0xFC); // reserved(6) + parallelismType(2)
    rec.push(0xFC | (parsed.chroma_format_idc & 0x03));
    rec.push(0xF8 | (parsed.bit_depth_luma_minus8 & 0x07));
    rec.push(0xF8 | (parsed.bit_depth_chroma_minus8 & 0x07));
    rec.push(0x00); // avgFrameRate high
    rec.push(0x00); // avgFrameRate low
    rec.push(
        (((parsed.max_sub_layers_minus1 + 1) & 0x07) << 3)
            | (u8::from(parsed.temporal_id_nesting) << 2)
            | 0x03, // lengthSizeMinusOne = 3 (4-byte NAL lengths)
    );
    rec.push(3); // numOfArrays (VPS, SPS, PPS)

    for (nal_type, list) in [(32u8, &vps), (33u8, &sps), (34u8, &pps)] {
        rec.push(0x80 | nal_type); // array_completeness = 1
        rec.extend_from_slice(&(list.len() as u16).to_be_bytes());
        for nal in list {
            rec.extend_from_slice(&(nal.len() as u16).to_be_bytes());
            rec.extend_from_slice(nal);
        }
    }

    let box_len = u32::try_from(8usize.checked_add(rec.len())?).ok()?;
    let mut hvcc_box = Vec::with_capacity(box_len as usize);
    hvcc_box.extend_from_slice(&box_len.to_be_bytes());
    hvcc_box.extend_from_slice(b"hvcC");
    hvcc_box.extend_from_slice(&rec);
    Some(hvcc_box)
}

fn extract_hvcc_box_from_fragment(
    fragment: &[u8],
    track_id: u32,
    trex_default_sample_size: u32,
) -> Option<Vec<u8>> {
    let mut current_moof: Option<Mp4Box> = None;
    for top in iter_boxes(fragment, 0, fragment.len()) {
        if &top.box_type == b"moof" {
            current_moof = Some(top);
            continue;
        }
        if &top.box_type != b"mdat" {
            continue;
        }
        let Some(moof) = current_moof else {
            continue;
        };
        let mdat_start = top.payload_start();
        let mdat_end = top.end();

        for traf in iter_boxes(fragment, moof.payload_start(), moof.end()) {
            if &traf.box_type != b"traf" {
                continue;
            }
            let mut tid: Option<u32> = None;
            let mut base_data_offset: Option<usize> = None;
            let mut default_base_is_moof = false;
            let mut default_sample_size = trex_default_sample_size;
            let mut prev_run_end: Option<usize> = None;

            for child in iter_boxes(fragment, traf.payload_start(), traf.end()) {
                if &child.box_type == b"tfhd" {
                    let p = child.payload_start();
                    if p + 8 > child.end() {
                        break;
                    }
                    let flags = ((fragment[p + 1] as u32) << 16)
                        | ((fragment[p + 2] as u32) << 8)
                        | (fragment[p + 3] as u32);
                    default_base_is_moof = (flags & 0x02_0000) != 0;
                    tid = read_u32_be(fragment, p + 4);
                    let mut cursor = p + 8;
                    if (flags & 0x00_0001) != 0 {
                        if cursor + 8 > child.end() {
                            break;
                        }
                        base_data_offset =
                            read_u64_be(fragment, cursor).and_then(|v| usize::try_from(v).ok());
                        cursor += 8;
                    }
                    if (flags & 0x00_0002) != 0 {
                        cursor = cursor.saturating_add(4);
                    }
                    if (flags & 0x00_0008) != 0 {
                        cursor = cursor.saturating_add(4);
                    }
                    if (flags & 0x00_0010) != 0 {
                        if cursor + 4 > child.end() {
                            break;
                        }
                        default_sample_size = read_u32_be(fragment, cursor).unwrap_or(0);
                    }
                } else if &child.box_type == b"trun" && tid == Some(track_id) {
                    let p = child.payload_start();
                    if p + 8 > child.end() {
                        continue;
                    }
                    let flags = ((fragment[p + 1] as u32) << 16)
                        | ((fragment[p + 2] as u32) << 8)
                        | (fragment[p + 3] as u32);
                    let sample_count = read_u32_be(fragment, p + 4).unwrap_or(0) as usize;
                    if sample_count == 0 {
                        continue;
                    }
                    let mut cursor = p + 8;
                    let data_offset: Option<i32> = if (flags & 0x00_0001) != 0 {
                        if cursor + 4 > child.end() {
                            continue;
                        }
                        let off = read_u32_be(fragment, cursor).map(|v| v as i32);
                        cursor += 4;
                        off
                    } else {
                        None
                    };
                    if (flags & 0x00_0004) != 0 {
                        if cursor + 4 > child.end() {
                            continue;
                        }
                        cursor += 4;
                    }

                    let base = match (
                        base_data_offset,
                        default_base_is_moof,
                        data_offset,
                        prev_run_end,
                    ) {
                        (_, _, None, Some(prev)) => prev,
                        (Some(off), _, _, _) => off,
                        (None, true, _, _) => moof.offset,
                        (None, false, Some(_), _) => moof.offset,
                        (None, false, None, None) => mdat_start,
                    };
                    let Ok(mut sample_off) =
                        usize::try_from((base as i128) + i128::from(data_offset.unwrap_or(0)))
                    else {
                        continue;
                    };

                    for idx in 0..sample_count {
                        let mut sample_size = default_sample_size as usize;
                        if (flags & 0x00_0100) != 0 {
                            if cursor + 4 > child.end() {
                                break;
                            }
                            cursor += 4;
                        }
                        if (flags & 0x00_0200) != 0 {
                            if cursor + 4 > child.end() {
                                break;
                            }
                            sample_size = read_u32_be(fragment, cursor).unwrap_or(0) as usize;
                            cursor += 4;
                        }
                        if (flags & 0x00_0400) != 0 {
                            if cursor + 4 > child.end() {
                                break;
                            }
                            cursor += 4;
                        }
                        if (flags & 0x00_0800) != 0 {
                            if cursor + 4 > child.end() {
                                break;
                            }
                            cursor += 4;
                        }
                        let Some(sample_end) = sample_off.checked_add(sample_size) else {
                            break;
                        };
                        if (sample_size == 0 && (flags & 0x00_0F00) == 0) || sample_end > mdat_end {
                            break;
                        }
                        if idx < MAX_SAMPLES_TO_SCAN
                            && sample_size > 0
                            && sample_off >= mdat_start
                            && sample_end <= mdat_end
                            && let Some(hvcc_box) =
                                collect_param_sets_from_sample(&fragment[sample_off..sample_end])
                        {
                            return Some(hvcc_box);
                        }
                        sample_off = sample_end;
                    }
                    prev_run_end = Some(sample_off);
                }
            }
        }
    }
    None
}

fn splice_hvcc_at(init: &[u8], loc: &HvccLocation, hvcc_box: &[u8]) -> Option<Vec<u8>> {
    if !hvcc_is_empty(init, loc.hvcc) || hvcc_box.len() < 31 {
        return None;
    }
    let old_size = loc.hvcc.size;
    let new_size = hvcc_box.len();
    let delta = i64::try_from(new_size)
        .ok()?
        .checked_sub(i64::try_from(old_size).ok()?)?;
    let out_len = usize::try_from(i64::try_from(init.len()).ok()?.checked_add(delta)?).ok()?;

    let mut out = Vec::with_capacity(out_len);
    out.extend_from_slice(&init[..loc.hvcc.offset]);
    out.extend_from_slice(hvcc_box);
    out.extend_from_slice(&init[loc.hvcc.end()..]);

    for parent in &loc.parents {
        if parent.unbounded {
            continue;
        }
        if parent.header_len == 16 {
            let cur = read_u64_be(&out, parent.offset + 8)?;
            let updated = u64::try_from(i128::from(cur) + i128::from(delta)).ok()?;
            out[parent.offset + 8..parent.offset + 16].copy_from_slice(&updated.to_be_bytes());
        } else {
            let cur = read_u32_be(&out, parent.offset)?;
            let updated = u32::try_from(i64::from(cur) + delta).ok()?;
            out[parent.offset..parent.offset + 4].copy_from_slice(&updated.to_be_bytes());
        }
    }
    Some(out)
}

/// Replace an empty `hvcC` in `init` with a previously built `hvcc_box` (e.g. cached across seeks).
/// Returns `None` if `init` already has a non-empty `hvcC` or is not an HEVC init segment.
pub(crate) fn splice_hvcc_box(init: &[u8], hvcc_box: &[u8]) -> Option<Vec<u8>> {
    let loc = find_hevc_config_box(init)?;
    splice_hvcc_at(init, &loc, hvcc_box)
}

/// If `init` carries an empty `hvcC` and `fragment` contains VPS/SPS/PPS for that HEVC
/// video track, returns `(repaired_init, hvcc_box)`. Returns `None` when `init` is already
/// valid (leaving it untouched) or when `fragment` has no usable parameter sets yet.
pub(crate) fn repair_empty_hevc_init(init: &[u8], fragment: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let loc = find_hevc_config_box(init)?;
    if !hvcc_is_empty(init, loc.hvcc) {
        return None;
    }
    let hvcc_box =
        extract_hvcc_box_from_fragment(fragment, loc.track_id, loc.trex_default_sample_size)?;
    let repaired = splice_hvcc_at(init, &loc, &hvcc_box)?;
    Some((repaired, hvcc_box))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn mp4_box(fourcc: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
        let payload_len: usize = parts.iter().map(|p| p.len()).sum();
        let total = (8 + payload_len) as u32;
        let mut out = Vec::with_capacity(total as usize);
        out.extend_from_slice(&total.to_be_bytes());
        out.extend_from_slice(fourcc);
        for p in parts {
            out.extend_from_slice(p);
        }
        out
    }

    fn mp4_box_largesize(fourcc: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
        let payload_len: usize = parts.iter().map(|p| p.len()).sum();
        let total = (16 + payload_len) as u64;
        let mut out = Vec::with_capacity(total as usize);
        out.extend_from_slice(&1u32.to_be_bytes());
        out.extend_from_slice(fourcc);
        out.extend_from_slice(&total.to_be_bytes());
        for p in parts {
            out.extend_from_slice(p);
        }
        out
    }

    fn push_bits(bits: &mut Vec<u8>, val: u32, n: u32) {
        for i in (0..n).rev() {
            bits.push(((val >> i) & 1) as u8);
        }
    }

    fn push_ue(bits: &mut Vec<u8>, v: u32) {
        let code = v + 1;
        let len = 31 - code.leading_zeros();
        for _ in 0..len {
            bits.push(0);
        }
        push_bits(bits, code, len + 1);
    }

    pub(crate) fn make_hevc_sps(
        level_idc: u8,
        bit_depth_minus8: u32,
        chroma_format_idc: u32,
        sub_layers: u8,
    ) -> Vec<u8> {
        let mut bits = Vec::new();
        if sub_layers > 0 {
            for _ in 0..sub_layers {
                bits.push(0); // sub_layer_profile_present_flag
                bits.push(1); // sub_layer_level_present_flag
            }
            bits.extend(std::iter::repeat_n(0, usize::from(8 - sub_layers) * 2));
            for _ in 0..sub_layers {
                push_bits(&mut bits, level_idc as u32, 8);
            }
        }
        push_ue(&mut bits, 0); // sps_seq_parameter_set_id
        push_ue(&mut bits, chroma_format_idc);
        if chroma_format_idc == 3 {
            bits.push(0); // separate_colour_plane_flag
        }
        push_ue(&mut bits, 3840);
        push_ue(&mut bits, 2160);
        bits.push(0); // conformance_window_flag
        push_ue(&mut bits, bit_depth_minus8);
        push_ue(&mut bits, bit_depth_minus8);
        bits.push(1); // rbsp_trailing_bits
        while !bits.len().is_multiple_of(8) {
            bits.push(0);
        }
        let mut tail = Vec::new();
        for chunk in bits.as_chunks::<8>().0 {
            let mut b = 0u8;
            for &bit in chunk {
                b = (b << 1) | bit;
            }
            tail.push(b);
        }
        let mut rbsp = vec![
            (sub_layers << 1) | 0x01, // vps_id=0, max_sub_layers_minus1, temporal_id_nesting=1
            0x02,                     // Main 10
            0x20,
            0x00,
            0x00,
            0x00,
            0xB0,
            0x00,
            0x00,
            0x00,
            0x00,
            0x00, // triggers emulation prevention bytes!
            level_idc,
        ];
        rbsp.extend_from_slice(&tail);

        let mut ebsp = Vec::new();
        let mut zeros = 0u8;
        for b in rbsp {
            if zeros == 2 && b <= 3 {
                ebsp.push(0x03);
                zeros = 0;
            }
            ebsp.push(b);
            zeros = if b == 0 { zeros.saturating_add(1) } else { 0 };
        }
        let mut nal = vec![0x42, 0x01]; // NAL type 33 (SPS), nuh_layer_id=0
        nal.extend_from_slice(&ebsp);
        nal
    }

    pub(crate) fn make_hevc_init(
        hvcc_body: &[u8],
        video_track_id: u32,
        include_audio_track_1: bool,
        largesize_moov: bool,
    ) -> Vec<u8> {
        let tkhd = |id: u32| {
            let mut b = vec![0u8; 84];
            b[12..16].copy_from_slice(&id.to_be_bytes());
            mp4_box(b"tkhd", &[&b])
        };
        let hvcc = mp4_box(b"hvcC", &[hvcc_body]);
        let visual_hdr = [0u8; 78];
        let hvc1 = mp4_box(b"hvc1", &[&visual_hdr, &hvcc]);
        let stsd = mp4_box(b"stsd", &[&[0u8; 4], &1u32.to_be_bytes(), &hvc1]);
        let stbl = mp4_box(b"stbl", &[&stsd]);
        let minf = mp4_box(b"minf", &[&stbl]);
        let mdia = mp4_box(b"mdia", &[&minf]);
        let video_trak = mp4_box(b"trak", &[&tkhd(video_track_id), &mdia]);

        let mut traks = Vec::new();
        if include_audio_track_1 {
            let mp4a = mp4_box(b"mp4a", &[&[0u8; 28]]);
            let a_stsd = mp4_box(b"stsd", &[&[0u8; 4], &1u32.to_be_bytes(), &mp4a]);
            let a_trak = mp4_box(
                b"trak",
                &[
                    &tkhd(1),
                    &mp4_box(
                        b"mdia",
                        &[&mp4_box(b"minf", &[&mp4_box(b"stbl", &[&a_stsd])])],
                    ),
                ],
            );
            traks.push(a_trak);
        }
        traks.push(video_trak);
        let trak_refs: Vec<&[u8]> = traks.iter().map(Vec::as_slice).collect();
        let moov = if largesize_moov {
            mp4_box_largesize(b"moov", &trak_refs)
        } else {
            mp4_box(b"moov", &trak_refs)
        };
        let ftyp = mp4_box(b"ftyp", &[&[0u8; 12]]);
        [ftyp, moov].concat()
    }

    fn len_pref(nal: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + nal.len());
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        out.extend_from_slice(nal);
        out
    }

    pub(crate) fn make_hevc_fragment(
        video_track_id: u32,
        video_nals: &[&[u8]],
        include_audio_track_1: bool,
    ) -> Vec<u8> {
        let video_sample: Vec<u8> = video_nals.iter().flat_map(|n| len_pref(n)).collect();
        let audio_sample = [0xDEu8, 0xAD, 0xBE, 0xEF];
        let make_traf = |tid: u32, sample_size: usize, data_offset: u32| {
            let tfhd = mp4_box(b"tfhd", &[&[0, 0x02, 0x00, 0x00], &tid.to_be_bytes()]);
            let trun = mp4_box(
                b"trun",
                &[
                    &[0, 0x00, 0x02, 0x01],
                    &1u32.to_be_bytes(),
                    &data_offset.to_be_bytes(),
                    &(sample_size as u32).to_be_bytes(),
                ],
            );
            mp4_box(b"traf", &[&tfhd, &trun])
        };

        let mut dummy = Vec::new();
        if include_audio_track_1 {
            dummy.push(make_traf(1, audio_sample.len(), 0));
        }
        dummy.push(make_traf(video_track_id, video_sample.len(), 0));
        let dummy_refs: Vec<&[u8]> = dummy.iter().map(Vec::as_slice).collect();
        let moof_size = mp4_box(b"moof", &dummy_refs).len() as u32;

        let mut real = Vec::new();
        if include_audio_track_1 {
            real.push(make_traf(1, audio_sample.len(), moof_size + 8));
        }
        let video_off = moof_size
            + 8
            + if include_audio_track_1 {
                audio_sample.len() as u32
            } else {
                0
            };
        real.push(make_traf(video_track_id, video_sample.len(), video_off));
        let real_refs: Vec<&[u8]> = real.iter().map(Vec::as_slice).collect();
        let moof = mp4_box(b"moof", &real_refs);
        let mdat = if include_audio_track_1 {
            mp4_box(b"mdat", &[&audio_sample, &video_sample])
        } else {
            mp4_box(b"mdat", &[&video_sample])
        };
        [moof, mdat].concat()
    }

    #[test]
    fn valid_hvcc_is_left_untouched() {
        let mut valid_rec = vec![0u8; 28];
        valid_rec[0] = 1;
        valid_rec[22] = 1;
        let init = make_hevc_init(&valid_rec, 1, false, false);
        assert!(!hevc_config_is_empty(&init));
        let vps = [0x40, 0x01, 0x0C, 0x01, 0xFF, 0xFF];
        let sps = make_hevc_sps(153, 2, 1, 0);
        let pps = [0x44, 0x01, 0xC1, 0x72, 0xB4, 0x62];
        let frag = make_hevc_fragment(1, &[&vps, &sps, &pps], false);
        assert!(repair_empty_hevc_init(&init, &frag).is_none());
    }

    #[test]
    fn rebuilds_8_byte_and_31_byte_empty_hvcc_and_non_track_1() {
        let vps = [0x40, 0x01, 0x0C, 0x01, 0xFF, 0xFF];
        let sps = make_hevc_sps(153, 2, 3, 2); // 10-bit 4:4:4 with 2 temporal sub-layers
        let pps = [0x44, 0x01, 0xC1, 0x72, 0xB4, 0x62];

        // 8-byte empty hvcC + 64-bit largesize moov
        let init8 = make_hevc_init(&[], 1, false, true);
        assert!(hevc_config_is_empty(&init8));
        let frag1 = make_hevc_fragment(1, &[&vps, &sps, &pps], false);
        let (repaired, hvcc_box) = repair_empty_hevc_init(&init8, &frag1).unwrap();
        assert!(!hevc_config_is_empty(&repaired));
        let rec = &hvcc_box[8..];
        assert_eq!(rec[0], 1);
        assert_eq!(rec[1], 0x02); // Main 10
        assert_eq!(&rec[6..12], &[0xB0, 0x00, 0x00, 0x00, 0x00, 0x00]); // unescaped EPB
        assert_eq!(rec[12], 153);
        assert_eq!(rec[16] & 0x03, 3); // 4:4:4
        assert_eq!(rec[17] & 0x07, 2); // 10-bit luma
        assert_eq!(rec[18] & 0x07, 2); // 10-bit chroma
        assert_eq!((rec[21] >> 3) & 0x07, 3); // maxSubLayersMinus1 + 1
        assert_eq!(rec[22], 3);
        // Verify 64-bit largesize moov was updated accurately.
        let moov_size64 = read_u64_be(&repaired, 20 + 8).unwrap() as usize;
        assert_eq!(moov_size64, repaired.len() - 20);

        // FFmpeg 5.1 31-byte empty hvcC (numOfArrays == 0) on track 2 + cached splice
        let mut empty31 = vec![0u8; 23];
        empty31[0] = 1;
        empty31[22] = 0;
        let init31 = make_hevc_init(&empty31, 2, true, false);
        assert!(hevc_config_is_empty(&init31));
        let frag2 = make_hevc_fragment(2, &[&vps, &sps, &pps], true);
        let (repaired2, box2) = repair_empty_hevc_init(&init31, &frag2).unwrap();
        assert!(!hevc_config_is_empty(&repaired2));
        let moov_size32 = read_u32_be(&repaired2, 20).unwrap() as usize;
        assert_eq!(moov_size32, repaired2.len() - 20);
        // Re-splicing cached hvcc_box onto a fresh empty init yields identical bytes.
        let spliced = splice_hvcc_box(&init31, &box2).unwrap();
        assert_eq!(spliced, repaired2);
    }

    #[test]
    fn truncated_sps_and_oversized_or_bad_bounds_are_rejected_cleanly() {
        let vps = [0x40, 0x01, 0x0C, 0x01, 0xFF, 0xFF];
        let sps = make_hevc_sps(153, 2, 1, 0);
        let pps = [0x44, 0x01, 0xC1, 0x72, 0xB4, 0x62];
        let init = make_hevc_init(&[], 1, false, false);

        // Truncated SPS must NOT silently fabricate an 8-bit 4:2:0 record.
        let trunc_sps = &sps[..16];
        let frag_trunc = make_hevc_fragment(1, &[&vps, trunc_sps, &pps], false);
        assert!(repair_empty_hevc_init(&init, &frag_trunc).is_none());

        // Oversized (> 65535 bytes) SPS must NOT truncate its 16-bit nalUnitLength.
        let mut huge_sps = sps.clone();
        huge_sps.resize(65536, 0xFF);
        let frag_huge = make_hevc_fragment(1, &[&vps, &huge_sps, &pps], false);
        assert!(repair_empty_hevc_init(&init, &frag_huge).is_none());

        // Multiple distinct valid parameter sets are preserved while duplicates, truncated
        // SPS units, and non-base-layer (nuh_layer_id > 0) NAL units are excluded.
        let sps2 = make_hevc_sps(150, 2, 1, 0);
        let mut enh_sps = sps.clone();
        enh_sps[1] |= 0x08; // nuh_layer_id = 1
        let frag_multi = make_hevc_fragment(
            1,
            &[&vps, trunc_sps, &enh_sps, &sps, &sps2, &sps, &pps],
            false,
        );
        let (_, hvcc_box) = repair_empty_hevc_init(&init, &frag_multi).unwrap();
        let rec = &hvcc_box[8..];
        let mut p = 23;
        let mut counts = [0u16; 3];
        for slot in &mut counts {
            *slot = u16::from_be_bytes([rec[p + 1], rec[p + 2]]);
            p += 3;
            for _ in 0..*slot {
                let nlen = u16::from_be_bytes([rec[p], rec[p + 1]]) as usize;
                p += 2 + nlen;
            }
        }
        assert_eq!(counts, [1, 2, 1]);
        assert_eq!(p, rec.len());
    }

    #[test]
    fn multi_trun_keeps_first_valid_sample_and_rejects_zero_count_and_out_of_mdat() {
        let vps = [0x40, 0x01, 0x0C, 0x01, 0xFF, 0xFF];
        let sps = make_hevc_sps(153, 2, 1, 0);
        let pps = [0x44, 0x01, 0xC1, 0x72, 0xB4, 0x62];
        let key_sample: Vec<u8> = [&vps[..], &sps[..], &pps[..]]
            .iter()
            .flat_map(|n| len_pref(n))
            .collect();
        let non_key_sample = len_pref(&[0x02, 0x01, 0xAA, 0xBB]);
        let init = make_hevc_init(&[], 1, false, false);

        // Two truns: first has keyframe with VPS/SPS/PPS, second has picture without them.
        let tfhd = mp4_box(
            b"tfhd",
            &[
                &[0, 0x02, 0x00, 0x10],
                &1u32.to_be_bytes(),
                &4u32.to_be_bytes(),
            ],
        );
        let make_trun = |cnt: u32, off: u32, sz: u32| {
            mp4_box(
                b"trun",
                &[
                    &[0, 0x00, 0x02, 0x01],
                    &cnt.to_be_bytes(),
                    &off.to_be_bytes(),
                    &sz.to_be_bytes(),
                ],
            )
        };
        let dummy_traf = mp4_box(
            b"traf",
            &[
                &tfhd,
                &make_trun(0, 0, 0),
                &make_trun(1, 0, key_sample.len() as u32),
                &make_trun(1, 0, non_key_sample.len() as u32),
            ],
        );
        let moof_size = mp4_box(b"moof", &[&dummy_traf]).len() as u32;
        let real_traf = mp4_box(
            b"traf",
            &[
                &tfhd,
                &make_trun(0, 0, 0), // cnt == 0 with defaultSampleSize > 0 must be skipped!
                &make_trun(1, moof_size + 8, key_sample.len() as u32),
                &make_trun(
                    1,
                    moof_size + 8 + key_sample.len() as u32,
                    non_key_sample.len() as u32,
                ),
            ],
        );
        let frag = [
            mp4_box(b"moof", &[&real_traf]),
            mp4_box(b"mdat", &[&key_sample, &non_key_sample]),
        ]
        .concat();
        assert!(repair_empty_hevc_init(&init, &frag).is_some());

        // Offset pointing inside moof header (before mdat payload) must not be sliced.
        let bad_traf = mp4_box(b"traf", &[&tfhd, &make_trun(1, 0, key_sample.len() as u32)]);
        let bad_frag = [
            mp4_box(b"moof", &[&bad_traf]),
            mp4_box(b"mdat", &[&key_sample]),
        ]
        .concat();
        assert!(repair_empty_hevc_init(&init, &bad_frag).is_none());
    }
}
