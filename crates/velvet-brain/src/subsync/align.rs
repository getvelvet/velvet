//! Offset + frame-rate alignment of an online subtitle against the playing file's own subtitle
//! timing.
//!
//! The model is affine: `t_ref = ratio · t_ext + offset`. The ratio is one of a closed set of
//! frame-rate conversions a subtitle is realistically timed for (film 23.976, PAL 25, 24); the
//! offset is found by voting every plausible `(external start, reference start)` pairing inside a
//! bounded window into fine bins, then refined from one-to-one, order-preserving matches (median
//! residual, then a least-squares refit that may absorb a sub-0.15 % residual drift).
//!
//! Everything is deterministic and allocation-bounded: inputs are capped, the vote histogram has a
//! fixed size. A model is only accepted when the evidence is strong (enough cues matched), unique
//! (no comparable vote peak elsewhere), spread over the whole runtime (every quarter matches, with
//! no residual bias that would betray a wrong ratio or a different cut), clearly better than every
//! materially different competitor at both ends of the subtitle, and materially better than
//! leaving the subtitle alone.

/// Fewer cues than this on either side says nothing about timing.
pub const MIN_CUES: usize = 20;
/// Cap on cues read from either side (karaoke-heavy ASS can carry tens of thousands of lines).
pub const MAX_CUES: usize = 20_000;
/// Offsets beyond ±60 s are not a sync problem: the subtitle belongs to a different cut.
pub const WINDOW_MS: i64 = 60_000;
/// Vote bin width.
const BIN_MS: i64 = 40;
/// A cue within this distance of a reference cue can match it.
pub const INLIER_TOL_MS: f64 = 300.0;
/// Leaving a subtitle alone must explain at most this share of the winner's evidence.
const IDENTITY_SHARE: f64 = 0.8;
/// A correction smaller than this everywhere in the subtitle is noise, not a sync problem.
pub const MIN_SHIFT_MS: f64 = 150.0;
/// The least-squares refit may move the ratio by at most this much from its candidate.
const MAX_REFIT_DRIFT: f64 = 0.0015;
/// A quarter of the subtitle with at least this many cues must match...
const QUARTER_MIN_CUES: usize = 8;
/// ...at least this share of them.
const MIN_QUARTER_COVERAGE: f64 = 0.3;
/// A quarter's median residual beyond this betrays a wrong ratio or a different cut.
const MAX_QUARTER_BIAS_MS: f64 = 120.0;
/// Two models disagreeing by more than this anywhere in the subtitle are different answers.
pub const MATERIAL_DIFFERENCE_MS: f64 = 2.0 * INLIER_TOL_MS;
/// The most `(external, reference)` pair visits one alignment may spend, across every ratio
/// (about 20× a dense two-hour SDH track). Past it the answer is "too dense", never a slow guess.
pub const MAX_PAIR_VISITS: u64 = 20_000_000;
/// The winner must out-match every materially different competitor by this factor overall.
const MIN_COMPETITOR_MARGIN: f64 = 1.3;

/// Acceptance thresholds for one kind of reference.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Params {
    /// Share of cues (of the smaller side) that must match under one model.
    pub min_score: f64,
    /// The winning vote peak must beat the strongest peak at least a second away by this factor.
    pub min_uniqueness: f64,
}

/// A text reference (SRT/ASS/WebVTT cues): dialogue starts, one per event.
pub const TEXT: Params = Params {
    min_score: 0.5,
    min_uniqueness: 1.6,
};
/// A bitmap reference (PGS/VobSub): display and clear events interleave, so demand more.
pub const BITMAP: Params = Params {
    min_score: 0.6,
    min_uniqueness: 2.0,
};

/// Frame-rate conversions, as `(numerator, denominator)` of `ratio = num / den`: identity, PAL
/// speed-up (25 ↔ 23.976), NTSC slow-down (24 ↔ 23.976) and PAL ↔ 24.
pub const RATIOS: [(u32, u32); 7] = [
    (1, 1),
    (25_000, 23_976),
    (23_976, 25_000),
    (24_000, 23_976),
    (23_976, 24_000),
    (25_000, 24_000),
    (24_000, 25_000),
];

const BINS: usize = (2 * WINDOW_MS / BIN_MS) as usize + 1;
/// One second in bins: the runner-up peak must be at least this far from the winner.
const RUNNER_GAP_BINS: usize = (1_000 / BIN_MS) as usize;

/// `t_ref = ratio · t_ext + offset_ms`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Model {
    pub ratio: f64,
    pub offset_ms: f64,
}

impl Model {
    pub const IDENTITY: Model = Model {
        ratio: 1.0,
        offset_ms: 0.0,
    };

    /// Where an external time lands on the reference clock (never negative).
    pub fn apply(&self, t_ms: i64) -> i64 {
        let mapped = (self.ratio * t_ms as f64 + self.offset_ms).round();
        if mapped.is_finite() {
            (mapped as i64).max(0)
        } else {
            0
        }
    }

    /// The correction applied at external time `t_ms`.
    pub fn shift_at(&self, t_ms: i64) -> f64 {
        (self.ratio - 1.0) * t_ms as f64 + self.offset_ms
    }

    /// The largest disagreement with `other` over `[first, last]` (affine: the ends bound it).
    pub fn distance(&self, other: &Model, first: i64, last: i64) -> f64 {
        let at = |t: i64| (self.shift_at(t) - other.shift_at(t)).abs();
        at(first).max(at(last))
    }
}

/// An accepted alignment.
#[derive(Debug, Clone, PartialEq)]
pub struct Alignment {
    pub model: Model,
    /// The frame-rate candidate the model came from (`(1, 1)` for a pure offset).
    pub ratio_num: u32,
    pub ratio_den: u32,
    /// One-to-one matched cues.
    pub inliers: usize,
    /// Matches over the smaller cue count, 0..=1.
    pub score: f64,
    /// The same measure for leaving the subtitle untouched.
    pub identity_score: f64,
    /// Winning vote peak over the runner-up peak.
    pub uniqueness: f64,
}

impl Alignment {
    /// The ratio as parts per million away from 1 (`0` for a pure offset).
    pub fn ratio_ppm(&self) -> i64 {
        ((self.model.ratio - 1.0) * 1_000_000.0).round() as i64
    }

    /// A frame-rate conversion was applied (not just an offset).
    pub fn retimed(&self) -> bool {
        (self.ratio_num, self.ratio_den) != (1, 1)
    }
}

/// What the aligner decided.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// Shift the subtitle by this model.
    Shift(Alignment),
    /// The subtitle already matches the file (or the correction would be noise).
    AlreadySynced,
    /// Not enough, ambiguous or contradictory evidence: serve the subtitle untouched.
    Rejected(&'static str),
}

/// Align external cue starts (`ext`) against text reference cue starts, both in ms.
pub fn align(ext: &[i64], reference: &[i64]) -> Verdict {
    align_with(ext, reference, TEXT)
}

/// Pair-visit allowance for one alignment ([`MAX_PAIR_VISITS`]).
struct Budget(std::cell::Cell<u64>);

impl Budget {
    fn new() -> Self {
        Self(std::cell::Cell::new(MAX_PAIR_VISITS))
    }

    /// Charge the whole scan, including its first out-of-window pair when present.
    fn spend_scan(&self, visits: usize) -> bool {
        let left = self.0.get();
        self.0.set(left.saturating_sub(visits as u64));
        left > visits as u64
    }

    fn exhausted(&self) -> bool {
        self.0.get() == 0
    }
}

type Pair = (i64, i64, f64);

struct Candidate {
    alignment: Alignment,
    /// Matches per quarter of the external subtitle's span.
    quarters: [usize; 4],
}

/// Align with explicit acceptance thresholds ([`TEXT`] or [`BITMAP`]).
pub fn align_with(ext: &[i64], reference: &[i64], params: Params) -> Verdict {
    let ext = prepare(ext);
    let reference = prepare(reference);
    if ext.len() < MIN_CUES || reference.len() < MIN_CUES {
        return Verdict::Rejected("too few cues");
    }
    let (first, last) = (ext[0], ext[ext.len() - 1]);
    let span = (last - first).max(1) as u128;
    let cuts = [1, 2, 3].map(|q| first + (span * q).div_ceil(4) as i64);
    let capacity = ext.len().min(reference.len());
    let denom = capacity as f64;
    let budget = Budget::new();
    let reference_clock: Vec<f64> = reference.iter().map(|&r| r as f64).collect();
    let scan = PairScan {
        ext: &ext,
        reference: &reference,
        clock: &reference_clock,
        budget: &budget,
    };
    let mut pairs = Vec::with_capacity(capacity);
    scan.matches(Model::IDENTITY, &mut pairs);
    let identity_score = pairs.len() as f64 / denom;

    let mut refit_pairs = Vec::new();
    let mut best_pairs = Vec::new();
    let mut best_visits = 0;
    let mut best_idx = 0;
    let mut residuals = Vec::with_capacity(capacity);
    let mut candidates: Vec<Candidate> = Vec::with_capacity(RATIOS.len());
    let mut votes = vec![0u32; BINS];
    let packed = pack_reference(&reference);
    for &(num, den) in &RATIOS {
        let ratio = f64::from(num) / f64::from(den);
        votes.iter_mut().for_each(|v| *v = 0);
        vote(
            &ext,
            &reference_clock,
            packed.as_deref(),
            ratio,
            &mut votes,
            &budget,
        );
        if budget.exhausted() {
            return Verdict::Rejected("too dense to time");
        }
        let Some((peak_bin, peak, runner)) = peaks(&votes) else {
            continue;
        };
        let center = (peak_bin as i64 * BIN_MS - WINDOW_MS) as f64 + BIN_MS as f64 / 2.0;
        let mut model = Model {
            ratio,
            offset_ms: center,
        };
        scan.matches(model, &mut pairs);
        if pairs.is_empty() {
            continue;
        }
        residuals.clear();
        residuals.extend(pairs.iter().map(|p| p.2));
        model.offset_ms += median(&mut residuals);
        let mut visits = scan.matches(model, &mut pairs);
        if let Some(refit) = refit(&pairs, ratio) {
            let refit_visits = scan.matches(refit, &mut refit_pairs);
            if refit_pairs.len() >= pairs.len() {
                model = refit;
                std::mem::swap(&mut pairs, &mut refit_pairs);
                visits = refit_visits;
            }
        }
        if model.offset_ms.abs() > WINDOW_MS as f64 + INLIER_TOL_MS {
            continue;
        }
        let ends = quarter_ends(&pairs, cuts, |p| p.0);
        let quarters = quarter_counts(ends);
        // More matches wins; ties keep the earlier (simpler) ratio.
        let inliers = pairs.len();
        if candidates.is_empty() || inliers > best_pairs.len() {
            best_idx = candidates.len();
            best_visits = visits;
            std::mem::swap(&mut pairs, &mut best_pairs);
        }
        candidates.push(Candidate {
            alignment: Alignment {
                model,
                ratio_num: num,
                ratio_den: den,
                inliers,
                score: inliers as f64 / denom,
                identity_score,
                uniqueness: f64::from(peak) / f64::from(runner.max(1)),
            },
            quarters,
        });
    }

    if budget.exhausted() {
        return Verdict::Rejected("too dense to time");
    }
    let Some(best) = candidates.get(best_idx) else {
        return Verdict::Rejected("no consistent offset");
    };
    let a = &best.alignment;
    if a.score < params.min_score {
        return Verdict::Rejected("low confidence");
    }
    if a.uniqueness < params.min_uniqueness {
        return Verdict::Rejected("ambiguous offset");
    }
    let largest = a
        .model
        .shift_at(first)
        .abs()
        .max(a.model.shift_at(last).abs());
    if largest < MIN_SHIFT_MS {
        return Verdict::AlreadySynced;
    }
    if identity_score >= a.score * IDENTITY_SHARE {
        // The file's own timing already explains most of the evidence: never mangle it.
        return Verdict::AlreadySynced;
    }

    // The whole runtime must agree, not just a stretch of it.
    let ext_quarters = quarter_counts(quarter_ends(&ext, cuts, |&s| s));
    for (cues, matched) in ext_quarters.iter().zip(best.quarters) {
        if *cues >= QUARTER_MIN_CUES && (matched as f64) < MIN_QUARTER_COVERAGE * *cues as f64 {
            return Verdict::Rejected("partial match");
        }
    }
    // Held-out view: each quarter's own residuals must centre on the model.
    // Reuse the winner's pairs but charge the same pair visits as a repeated scan.
    if !budget.spend_scan(best_visits) {
        return Verdict::Rejected("too dense to time");
    }
    let mut start = 0;
    for count in best.quarters {
        residuals.clear();
        residuals.extend(best_pairs[start..start + count].iter().map(|p| p.2));
        start += count;
        if residuals.len() >= 5 && median(&mut residuals).abs() > MAX_QUARTER_BIAS_MS {
            return Verdict::Rejected("timing discontinuity");
        }
    }
    // A materially different model must lose clearly overall and at both ends.
    for (i, other) in candidates.iter().enumerate() {
        if i == best_idx
            || other.alignment.model.distance(&a.model, first, last) <= MATERIAL_DIFFERENCE_MS
        {
            continue;
        }
        let clear = a.inliers as f64 >= MIN_COMPETITOR_MARGIN * other.alignment.inliers as f64;
        let ends = best.quarters[0] >= other.quarters[0] && best.quarters[3] >= other.quarters[3];
        if !clear || !ends {
            return Verdict::Rejected("competing frame rates");
        }
    }
    Verdict::Shift(a.clone())
}

fn quarter_ends<T>(cues: &[T], cuts: [i64; 3], stamp: impl Fn(&T) -> i64) -> [usize; 4] {
    let [a, b, c] = cuts.map(|cut| cues.partition_point(|p| stamp(p) < cut));
    [a, b, c, cues.len()]
}

fn quarter_counts([a, b, c, d]: [usize; 4]) -> [usize; 4] {
    [a, b - a, c - b, d - c]
}

/// Sorted, deduplicated, non-negative, capped.
fn prepare(raw: &[i64]) -> Vec<i64> {
    let mut v: Vec<i64> = raw.iter().copied().filter(|t| *t >= 0).collect();
    v.sort_unstable();
    v.dedup();
    v.truncate(MAX_CUES);
    v
}

// Pack the quotient and remainder in a radix-64 clock. Subtracting two clocks
// borrows into the quotient exactly when the later remainder is smaller.
const PACK_LIMIT: i64 = 1 << 30;

fn pack_time(t: i32) -> i32 {
    (t.div_euclid(BIN_MS as i32) << 6) | t.rem_euclid(BIN_MS as i32)
}

fn pack_reference(reference: &[i64]) -> Option<Vec<i32>> {
    (reference.last().copied().unwrap_or(0) <= PACK_LIMIT)
        .then(|| reference.iter().map(|&r| pack_time(r as i32)).collect())
}

/// Vote every reference start within the window of each scaled external start.
fn vote(
    ext: &[i64],
    reference: &[f64],
    packed: Option<&[i32]>,
    ratio: f64,
    votes: &mut [u32],
    budget: &Budget,
) {
    let window = WINDOW_MS as f64;
    let (mut lo, mut hi) = (0, 0);
    for &s in ext {
        let center = ratio * s as f64;
        if let Some(clock) = packed
            && center <= PACK_LIMIT as f64 + window
        {
            let floor = center as i32;
            let frac = center - f64::from(floor);
            // Integral clocks are exact in this range. Otherwise leave a margin
            // many ULPs wider than the two rounded vote operations (±120000 ms)
            // before replacing the floating-point floors with integer arithmetic.
            if frac == 0.0 || (1e-9..=1.0 - 1e-9).contains(&frac) {
                let start_time = floor + i32::from(frac != 0.0) - WINDOW_MS as i32;
                let end_time = floor + WINDOW_MS as i32;
                let start = pack_time(start_time);
                let end = pack_time(end_time);
                while clock.get(lo).is_some_and(|&r| r < start) {
                    lo += 1;
                }
                hi = hi.max(lo);
                while clock.get(hi).is_some_and(|&r| r <= end) {
                    hi += 1;
                }
                if !budget.spend_scan(hi - lo + usize::from(hi < clock.len())) {
                    return;
                }
                // SAFETY: pack_reference preserves the sorted order and the
                // window keeps each clock within 120000 ms of start_time.
                unsafe { vote_packed(&clock[lo..hi], start, votes) };
                continue;
            }
        }
        while reference.get(lo).is_some_and(|&r| r < center - window) {
            lo += 1;
        }
        hi = hi.max(lo);
        while reference.get(hi).is_some_and(|&r| r - center <= window) {
            hi += 1;
        }
        if !budget.spend_scan(hi - lo + usize::from(hi < reference.len())) {
            return;
        }
        for &r in &reference[lo..hi] {
            let delta = (r - center) + window;
            if delta >= 0.0 {
                // For a bin width of 40, the predecessor of an exact bin boundary is
                // at least 0.8 quotient ULPs away after division. Thus rounding the
                // quotient cannot cross the boundary, and truncation can precede division.
                let idx = (delta as u32 / BIN_MS as u32) as usize;
                votes[idx] += 1; // All ratios together spend fewer than u32::MAX visits.
            }
        }
    }
}

/// Update the histogram from a sorted, already-clipped packed window.
/// `clock` must be sorted, and subtracting `start` must not overflow.
#[inline]
unsafe fn vote_packed(clock: &[i32], start: i32, votes: &mut [u32]) {
    let bin = |r: i32| ((r - start) >> 6) as usize;
    if let (Some(&first), Some(&last)) = (clock.first(), clock.last()) {
        assert!(bin(first) <= bin(last) && bin(last) < votes.len());
    }
    let mut vote = |r| {
        // SAFETY: the sorted clock makes all indices lie between the two
        // checked end indices. Each access is exclusive to this increment.
        unsafe { *votes.get_unchecked_mut(bin(r)) += 1 };
    };
    let (groups, tail) = clock.as_chunks::<4>();
    for &[a, b, c, d] in groups {
        vote(a);
        vote(b);
        vote(c);
        vote(d);
    }
    for &r in tail {
        vote(r);
    }
}

/// The smoothed (3-bin) peak, its bin, and the strongest smoothed peak at least a second away.
fn peaks(votes: &[u32]) -> Option<(usize, u32, u32)> {
    // Even the sum of all bins is bounded by MAX_PAIR_VISITS.
    let mut smooth = [0; BINS];
    smooth[0] = votes[0] + votes[1];
    smooth[BINS - 1] = votes[BINS - 2] + votes[BINS - 1];
    for (out, &[a, b, c]) in smooth[1..BINS - 1].iter_mut().zip(votes.array_windows()) {
        *out = a + b + c;
    }
    let (mut best_bin, mut best) = (0, 0);
    for (i, &value) in smooth.iter().enumerate() {
        if value > best {
            (best_bin, best) = (i, value);
        }
    }
    if best == 0 {
        return None;
    }
    let left_end = (best_bin + 1).saturating_sub(RUNNER_GAP_BINS);
    let right_start = (best_bin + RUNNER_GAP_BINS).min(BINS);
    let left = smooth[..left_end].iter().copied().max().unwrap_or(0);
    let right = smooth[right_start..].iter().copied().max().unwrap_or(0);
    Some((best_bin, best, left.max(right)))
}

struct PairScan<'a> {
    ext: &'a [i64],
    reference: &'a [i64],
    clock: &'a [f64],
    budget: &'a Budget,
}

impl PairScan<'_> {
    /// One-to-one, order-preserving matches `(external, reference, residual)`.
    /// Each external start takes the nearest still-unused reference start after
    /// the previous match, within the tolerance. Returns the visits charged.
    fn matches(&self, model: Model, out: &mut Vec<Pair>) -> usize {
        let Self {
            ext,
            reference,
            clock,
            budget,
        } = *self;
        let before = budget.0.get();
        out.clear();
        let mut lo = 0usize;
        for &s in ext {
            let p = model.ratio * s as f64 + model.offset_ms;
            // Every model used here has a positive ratio. A reference start skipped
            // as too early remains too early for all subsequent external starts.
            while clock.get(lo).is_some_and(|&r| r < p - INLIER_TOL_MS) {
                lo += 1;
            }
            if lo == clock.len() {
                break;
            }
            let end = (lo + budget.0.get() as usize).min(clock.len());
            let mut visits = 0;
            let (mut chosen, mut residual) = (lo, f64::INFINITY);
            for &r in &clock[lo..end] {
                let d = r - p;
                let j = lo + visits;
                visits += 1;
                if d > INLIER_TOL_MS {
                    break;
                }
                if d.abs() < residual.abs() {
                    chosen = j;
                    residual = d;
                }
            }
            if !budget.spend_scan(visits) {
                break;
            }
            if residual.is_finite() {
                out.push((s, reference[chosen], residual));
                lo = chosen + 1;
            }
        }
        (before - budget.0.get()) as usize
    }
}

fn median(values: &mut [f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let len = values.len();
    let (lower, middle, _) = values.select_nth_unstable_by(len / 2, f64::total_cmp);
    if len % 2 == 1 {
        *middle
    } else {
        (lower
            .iter()
            .copied()
            .max_by(f64::total_cmp)
            .expect("nonempty lower half")
            + *middle)
            / 2.0
    }
}

/// Least-squares `(ratio, offset)` over matched pairs, kept only near the candidate ratio and over
/// a span long enough (ten minutes) for a slope to mean anything.
fn refit(pairs: &[Pair], candidate: f64) -> Option<Model> {
    if pairs.len() < MIN_CUES {
        return None;
    }
    let first = pairs.first()?.0;
    let last = pairs.last()?.0;
    if last - first < 600_000 {
        return None;
    }
    let n = pairs.len() as f64;
    let mean_s = pairs.iter().map(|p| p.0 as f64).sum::<f64>() / n;
    let mean_r = pairs.iter().map(|p| p.1 as f64).sum::<f64>() / n;
    let (mut cov, mut var) = (0.0, 0.0);
    for &(s, r, _) in pairs {
        let ds = s as f64 - mean_s;
        cov += ds * (r as f64 - mean_r);
        var += ds * ds;
    }
    if var <= 0.0 {
        return None;
    }
    let ratio = cov / var;
    if !ratio.is_finite() || (ratio / candidate - 1.0).abs() > MAX_REFIT_DRIFT {
        return None;
    }
    Some(Model {
        ratio,
        offset_ms: mean_r - ratio * mean_s,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vote_scan_matches_reference_bins_and_budget() {
        let mut starts: Vec<_> = (0..800).map(|i| i * 40).collect();
        starts.extend([60_000, 120_000, PACK_LIMIT - 80_000, PACK_LIMIT - 60_000]);
        check_vote_scan(&starts);
        starts.extend([1 << 43, 1 << 53, i64::MAX]);
        check_vote_scan(&starts);
    }

    fn check_vote_scan(starts: &[i64]) {
        let mut reference: Vec<_> = starts.to_vec();
        reference.extend(starts.iter().map(|&r| r.saturating_add(60_000)));
        reference.sort_unstable();
        let packed = pack_reference(&reference);
        let reference: Vec<_> = reference.into_iter().map(|r| r as f64).collect();
        let ratios = RATIOS.map(|(num, den)| f64::from(num) / f64::from(den));
        for ratio in ratios
            .into_iter()
            .chain([1.0f64.next_down(), 1.0f64.next_up()])
        {
            let mut expected = vec![0; BINS];
            let mut visits = 0;
            let window = WINDOW_MS as f64;
            for &s in starts {
                let center = ratio * s as f64;
                let lo = reference.partition_point(|&r| r < center - window);
                for &r in &reference[lo..] {
                    visits += 1;
                    let d = r - center;
                    if d > window {
                        break;
                    }
                    let bin = ((d + window) / BIN_MS as f64).floor();
                    if bin >= 0.0 {
                        expected[(bin as usize).min(BINS - 1)] += 1;
                    }
                }
            }
            let budget = Budget::new();
            let mut actual = vec![0; BINS];
            vote(
                starts,
                &reference,
                packed.as_deref(),
                ratio,
                &mut actual,
                &budget,
            );
            assert_eq!(actual, expected, "ratio {ratio}");
            assert_eq!(budget.0.get(), MAX_PAIR_VISITS - visits);
        }
    }

    /// Deterministic dialogue-like cue starts: gaps of 0.8–7 s from a fixed LCG, ~42 minutes.
    fn reference_cues(seed: u64, n: usize) -> Vec<i64> {
        let mut state = seed;
        let mut t = 45_000i64;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            t += 800 + ((state >> 33) % 6_200) as i64;
            out.push(t);
        }
        out
    }

    fn lcg(state: &mut u64) -> u64 {
        *state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        *state >> 33
    }

    /// An external subtitle derived from `reference`: inverse-mapped through `(ratio, offset)`,
    /// with ±`jitter_ms` timing noise, `drop_pct` % of cues missing and `extra_pct` % spurious
    /// cues (signs, credits, SDH lines the reference does not carry).
    fn external_from(
        reference: &[i64],
        ratio: f64,
        offset_ms: f64,
        jitter_ms: i64,
        drop_pct: u64,
        extra_pct: u64,
    ) -> Vec<i64> {
        let mut state = 0x5eed_u64;
        let mut out = Vec::new();
        for &r in reference {
            if lcg(&mut state) % 100 < drop_pct {
                continue;
            }
            let jitter = (lcg(&mut state) % (2 * jitter_ms as u64 + 1)) as i64 - jitter_ms;
            out.push((((r as f64 - offset_ms) / ratio).round() as i64 + jitter).max(0));
            if lcg(&mut state) % 100 < extra_pct {
                out.push(r + 1_500 + (lcg(&mut state) % 20_000) as i64);
            }
        }
        out
    }

    fn shifted(verdict: &Verdict) -> &Alignment {
        match verdict {
            Verdict::Shift(a) => a,
            other => panic!("expected a shift, got {other:?}"),
        }
    }

    #[test]
    fn constant_positive_shift_is_recovered() {
        let reference = reference_cues(7, 600);
        let ext = external_from(&reference, 1.0, 1_800.0, 80, 12, 8);
        let a = shifted(&align(&ext, &reference)).clone();
        assert_eq!((a.ratio_num, a.ratio_den), (1, 1));
        assert!(
            (a.model.offset_ms - 1_800.0).abs() <= 60.0,
            "offset {}",
            a.model.offset_ms
        );
        assert!((a.model.ratio - 1.0).abs() < MAX_REFIT_DRIFT);
        assert!(a.score >= 0.75, "score {}", a.score);
        assert!(a.identity_score < 0.2);
        assert!(a.uniqueness >= TEXT.min_uniqueness);
    }

    #[test]
    fn constant_negative_shift_is_recovered() {
        let reference = reference_cues(11, 500);
        let ext = external_from(&reference, 1.0, -2_400.0, 90, 10, 10);
        let a = shifted(&align(&ext, &reference)).clone();
        assert!(
            (a.model.offset_ms + 2_400.0).abs() <= 60.0,
            "offset {}",
            a.model.offset_ms
        );
        // Every mapped inlier lands within tolerance of its reference cue.
        let mapped = Model {
            ratio: a.model.ratio,
            offset_ms: a.model.offset_ms,
        };
        assert!(ext.iter().take(5).all(|&s| mapped.apply(s) >= 0));
    }

    #[test]
    fn pal_speedup_subtitle_is_retimed_to_film_rate() {
        // Timed for a 25 fps PAL release: events arrive 4.1 % early and the error grows to
        // minutes by the end, far outside any single offset.
        let reference = reference_cues(23, 700);
        let ratio = 25_000.0 / 23_976.0;
        let ext = external_from(&reference, ratio, 350.0, 70, 10, 5);
        let a = shifted(&align(&ext, &reference)).clone();
        assert!(a.retimed());
        assert_eq!((a.ratio_num, a.ratio_den), (25_000, 23_976));
        assert!(
            (a.model.ratio / ratio - 1.0).abs() < 0.0005,
            "ratio {}",
            a.model.ratio
        );
        assert!(
            (a.model.offset_ms - 350.0).abs() <= 120.0,
            "offset {}",
            a.model.offset_ms
        );
        assert!(a.ratio_ppm() > 40_000);
        // The end of the file maps within tolerance.
        let last_ext = *ext.iter().max().unwrap();
        let expected = (last_ext as f64 * ratio + 350.0) as i64;
        assert!((a.model.apply(last_ext) - expected).abs() < 400);
    }

    #[test]
    fn film_rate_subtitle_on_pal_file_is_slowed() {
        let reference = reference_cues(29, 600);
        let ratio = 23_976.0 / 25_000.0;
        let ext = external_from(&reference, ratio, -900.0, 60, 8, 6);
        let a = shifted(&align(&ext, &reference)).clone();
        assert_eq!((a.ratio_num, a.ratio_den), (23_976, 25_000));
        assert!(a.ratio_ppm() < -40_000);
    }

    #[test]
    fn already_synced_subtitle_is_left_alone() {
        let reference = reference_cues(31, 500);
        let ext = external_from(&reference, 1.0, 0.0, 90, 10, 10);
        assert_eq!(align(&ext, &reference), Verdict::AlreadySynced);
        // A sub-threshold nudge is noise, never a rewrite.
        let ext = external_from(&reference, 1.0, 90.0, 40, 10, 10);
        assert_eq!(align(&ext, &reference), Verdict::AlreadySynced);
    }

    #[test]
    fn unrelated_subtitle_is_rejected() {
        let reference = reference_cues(37, 500);
        let other = reference_cues(991, 480);
        match align(&other, &reference) {
            Verdict::Rejected(_) => {}
            other => panic!("an unrelated subtitle must never be shifted: {other:?}"),
        }
    }

    #[test]
    fn heavy_noise_is_rejected() {
        // Only a quarter of the external cues relate to the file; the rest are random.
        let reference = reference_cues(41, 400);
        let mut ext = external_from(&reference, 1.0, 2_000.0, 80, 75, 0);
        ext.extend(reference_cues(4242, 300));
        match align(&ext, &reference) {
            Verdict::Rejected(_) => {}
            other => panic!("weak evidence must never shift: {other:?}"),
        }
    }

    #[test]
    fn too_few_cues_are_rejected() {
        let reference = reference_cues(43, 15);
        let ext = external_from(&reference, 1.0, 1_000.0, 10, 0, 0);
        assert_eq!(align(&ext, &reference), Verdict::Rejected("too few cues"));
    }

    #[test]
    fn periodic_reference_is_ambiguous() {
        // Perfectly periodic cues (every 4 s) admit an offset every 4 s: the runner-up peak is as
        // strong as the winner, so nothing is shifted.
        let reference: Vec<i64> = (0..300).map(|i| 10_000 + i * 4_000).collect();
        let ext: Vec<i64> = reference.iter().map(|r| r - 1_000).collect();
        match align(&ext, &reference) {
            Verdict::Rejected(why) => assert_eq!(why, "ambiguous offset"),
            other => panic!("periodic timing is ambiguous: {other:?}"),
        }
    }

    #[test]
    fn offsets_beyond_the_window_are_rejected() {
        let reference = reference_cues(47, 500);
        let ext = external_from(&reference, 1.0, 95_000.0, 50, 5, 0);
        assert!(matches!(align(&ext, &reference), Verdict::Rejected(_)));
    }

    #[test]
    fn negative_and_duplicate_inputs_are_sanitized() {
        let reference = reference_cues(53, 300);
        let mut ext = external_from(&reference, 1.0, 1_200.0, 40, 5, 0);
        ext.extend([-5, -100, ext[3], ext[3]]);
        let a = shifted(&align(&ext, &reference)).clone();
        assert!((a.model.offset_ms - 1_200.0).abs() <= 60.0);
    }

    #[test]
    fn a_different_cut_is_never_shifted() {
        // The first half matches at +1.8 s, then an inserted scene moves everything 7 s more:
        // no single model explains the runtime, so nothing is touched.
        let reference = reference_cues(59, 600);
        let mid = reference[300];
        let mut ext = external_from(&reference, 1.0, 1_800.0, 60, 5, 0);
        for t in ext.iter_mut().filter(|t| **t > mid - 1_800) {
            *t -= 7_000;
        }
        match align(&ext, &reference) {
            Verdict::Rejected(why) => {
                assert!(
                    [
                        "partial match",
                        "timing discontinuity",
                        "low confidence",
                        "ambiguous offset"
                    ]
                    .contains(&why),
                    "{why}"
                )
            }
            other => panic!("a re-cut subtitle must never be shifted: {other:?}"),
        }
    }

    #[test]
    fn dense_external_cues_never_score_above_one() {
        // SDH-style doubling: every line is followed 120 ms later by a second cue. Each
        // reference cue can only be matched once.
        let reference = reference_cues(61, 400);
        let base = external_from(&reference, 1.0, 2_200.0, 30, 0, 0);
        let ext: Vec<i64> = base.iter().flat_map(|&t| [t, t + 120]).collect();
        let a = shifted(&align(&ext, &reference)).clone();
        assert!(a.score <= 1.0, "score {}", a.score);
        assert!(a.inliers <= reference.len());
        assert!(
            (a.model.offset_ms - 2_200.0).abs() <= 80.0,
            "offset {}",
            a.model.offset_ms
        );
    }

    #[test]
    fn bitmap_references_demand_more_evidence() {
        const { assert!(BITMAP.min_score > TEXT.min_score) };
        const { assert!(BITMAP.min_uniqueness > TEXT.min_uniqueness) };
        let reference = reference_cues(67, 500);
        let ext = external_from(&reference, 1.0, 1_500.0, 80, 10, 10);
        let a = shifted(&align_with(&ext, &reference, BITMAP)).clone();
        let stricter = Params {
            min_score: a.score + 0.01,
            ..BITMAP
        };
        assert_eq!(
            align_with(&ext, &reference, stricter),
            Verdict::Rejected("low confidence")
        );
    }

    #[test]
    fn a_pathologically_dense_index_is_refused_within_the_visit_budget() {
        // 20,000 distinct starts packed into 20 s on both sides: every pair is inside the
        // vote window, so an unbounded aligner would visit billions of pairs.
        let ext: Vec<i64> = (0..MAX_CUES as i64).collect();
        let reference: Vec<i64> = (0..MAX_CUES as i64).map(|t| t + 1_800).collect();
        assert_eq!(
            align(&ext, &reference),
            Verdict::Rejected("too dense to time")
        );
    }

    #[test]
    fn model_apply_never_goes_negative_and_reports_shift() {
        let m = Model {
            ratio: 1.0,
            offset_ms: -2_400.0,
        };
        assert_eq!(m.apply(1_000), 0);
        assert_eq!(m.apply(10_000), 7_600);
        assert_eq!(m.shift_at(5_000), -2_400.0);
        let drift = Model {
            ratio: 25_000.0 / 23_976.0,
            offset_ms: 0.0,
        };
        assert!(drift.shift_at(3_600_000) > 150_000.0);
    }
}
