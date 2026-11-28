use velvet_proto::{DeviceProfile, OpticalAudioBadge, ParsedRelease, StreamCandidate};

/// Contract between `velvet-ranker` (Goose C-emitted kernel) and `velvet-brain`.
pub fn parse_release(title: &str, filename: Option<&str>) -> ParsedRelease {
    let _ = (title, filename);
    ParsedRelease::default()
}

pub fn score_candidate(
    parsed: &ParsedRelease,
    size_bytes: u64,
    seeders: u32,
    cached: bool,
    device: &DeviceProfile,
) -> (i32, OpticalAudioBadge) {
    let _ = (parsed, size_bytes, seeders, cached, device);
    (0, OpticalAudioBadge::Unknown)
}

pub fn rank_candidates(candidates: &mut [StreamCandidate], device: &DeviceProfile) {
    for c in candidates.iter_mut() {
        c.parsed = parse_release(&c.raw_title, c.filename.as_deref());
        let (score, badge) = score_candidate(&c.parsed, c.size_bytes, c.seeders, c.cached, device);
        c.score = score;
        c.optical_badge = badge;
    }
    candidates.sort_by(|a, b| b.score.cmp(&a.score));
}

pub fn kernel_engine_name() -> &'static str {
    "stub"
}
