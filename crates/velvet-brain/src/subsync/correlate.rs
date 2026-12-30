//! Correlate interval masks in observed file time, counting silence as well
//! as speech. Unsampled time and truncated edge events cast no negative vote.
use super::{
    align::{self, Model},
    vad::{FRAME, Window},
};

#[derive(Clone, Copy)]
pub struct Fit {
    pub model: Model,
    pub score: f64,
}
/// The winner must out-score every materially different competitor by this factor.
const RIVAL_FACTOR: f64 = 1.3;
struct Mask {
    start: i64,
    quarter: usize,
    sum: Vec<i64>,
}
impl Mask {
    /// `None` when nothing can be told from the window: silence, or noise, all through.
    fn new(w: &Window, duration: i64) -> Option<Self> {
        let mut sum = vec![0];
        for &f in &w.frames {
            sum.push(sum.last()? + i64::from(f));
        }
        let n = w.frames.len() as i64;
        let active = *sum.last()?;
        (active >= 10 && n - active >= 10).then(|| Self {
            start: w.start,
            quarter: ((w.start + n * FRAME / 2) * 4 / duration).clamp(0, 3) as usize,
            sum,
        })
    }

    /// Count this window against `cues` moved by `offset`. `None` once `visits` is spent.
    fn count(&self, cues: &[(i64, i64)], offset: i64, visits: &mut u64) -> Option<Counts> {
        let n = self.sum.len() as i64 - 1;
        let mut c = Counts {
            n,
            voice: self.sum[n as usize],
            ..Counts::default()
        };
        let start = self.start - offset;
        let first = cues.partition_point(|&(_, b)| b <= start);
        for &(a, b) in &cues[first..] {
            if a >= start + n * FRAME {
                break;
            }
            *visits += 1;
            if *visits > align::MAX_PAIR_VISITS {
                return None;
            }
            let frame = |t: i64| ((t - start + FRAME / 2) / FRAME).clamp(0, n);
            let (l, r) = (frame(a), frame(b));
            c.both += self.sum[r as usize] - self.sum[l as usize];
            c.subs += r - l;
        }
        Some(c)
    }
}
#[derive(Clone, Copy, Default)]
struct Counts {
    both: i64,
    subs: i64,
    voice: i64,
    n: i64,
}
impl std::ops::AddAssign for Counts {
    fn add_assign(&mut self, c: Self) {
        self.both += c.both;
        self.subs += c.subs;
        self.voice += c.voice;
        self.n += c.n;
    }
}
impl Counts {
    fn score(self) -> f64 {
        // Correlation coefficient of the two binary activity masks.
        let Self {
            both,
            subs,
            voice,
            n,
        } = self;
        let denom = (subs * (n - subs)) as f64 * (voice * (n - voice)) as f64;
        if denom <= 0. {
            0.
        } else {
            (both * n - subs * voice) as f64 / denom.sqrt()
        }
    }
}
/// A quarter's own rival must beat the winner there by this much, and be credible alone,
/// before one short middle window can veto the whole-runtime answer.
const QUARTER_RIVAL_MARGIN: f64 = 0.15;
const QUARTER_RIVAL_SCORE: f64 = 0.55;
/// The end quarters hold two windows and anchor the ratio, so any better rival there counts.
const END_RIVAL_MARGIN: f64 = 0.04;

/// Usable windows and which quarters of the runtime they cover.
struct Heard {
    masks: Vec<Mask>,
    active: [bool; 4],
}
impl Heard {
    fn new(windows: &[Window], duration: i64) -> Option<Self> {
        if duration <= 0 {
            return None;
        }
        let masks: Vec<_> = windows
            .iter()
            .filter_map(|w| Mask::new(w, duration))
            .collect();
        let mut active = [false; 4];
        for m in &masks {
            active[m.quarter] = true;
        }
        (active[0] && active[3] && active.iter().filter(|&&x| x).count() >= 3)
            .then_some(Self { masks, active })
    }

    /// Per-quarter correlation of the soundtrack with `cues` moved by `offset`. `None` once
    /// the shared `visits` budget is spent.
    fn quarters(&self, cues: &[(i64, i64)], offset: i64, visits: &mut u64) -> Option<[f64; 4]> {
        let mut counts = [Counts::default(); 4];
        for w in &self.masks {
            counts[w.quarter] += w.count(cues, offset, visits)?;
        }
        Some(counts.map(Counts::score))
    }

    fn mean(&self, quarters: &[f64; 4]) -> f64 {
        quarters.iter().sum::<f64>() / self.active.iter().filter(|&&x| x).count() as f64
    }

    /// A materially different answer explains some quarter clearly better than `best` does.
    fn outheard(&self, best: &[f64; 4], rival: &[f64; 4]) -> bool {
        (0..4).any(|i| {
            self.active[i]
                && if i == 0 || i == 3 {
                    rival[i] > best[i] + END_RIVAL_MARGIN
                } else {
                    rival[i] >= QUARTER_RIVAL_SCORE && rival[i] > best[i] + QUARTER_RIVAL_MARGIN
                }
        })
    }
}

fn merged(cues: &[(i64, i64)], duration: i64) -> Vec<(i64, i64)> {
    let mut sorted = cues.to_vec();
    sorted.sort_unstable();
    let mut merged: Vec<(i64, i64)> = Vec::new();
    for (a, b) in sorted {
        if a < 0 || b <= a || b > duration.saturating_mul(2) + 120_000 {
            continue;
        }
        if let Some(last) = merged.last_mut()
            && a <= last.1
        {
            last.1 = last.1.max(b);
        } else {
            merged.push((a, b));
        }
    }
    merged
}

fn scale(cues: &[(i64, i64)], ratio: f64) -> Vec<(i64, i64)> {
    let at = |t: i64| (t as f64 * ratio).round() as i64;
    cues.iter().map(|&(a, b)| (at(a), at(b))).collect()
}

/// The best answer may lie this far from "as published" and still mean "in sync".
const PROOF_REACH_MS: i64 = 140;
const PROOF_SCORE: f64 = 0.35;
/// ...and must beat every materially different one by this factor.
const PROOF_RIVAL: f64 = 1.15;
/// Each end of the film on its own must agree at least this well...
const PROOF_END_SCORE: f64 = 0.2;
/// ...and, where the subtitles are, nearly as well as it does anywhere...
const PROOF_END_SHARE: f64 = 0.9;
/// ...let alone close by, which is how a slightly wrong rate or a small cut shows.
const PROOF_END_NEARBY: f64 = 0.95;

/// Evidence, gathered a window at a time, that subtitles already sit on the soundtrack.
///
/// [`fit`] picks one answer out of tens of thousands, so it asks for a lot of speech. This only
/// asks whether one answer known beforehand, "leave them alone", is the best there is. A
/// subtitle that is off passes only if the wrong answer it happens to prefer is, of all the
/// offsets there are, that one. So much less speech will do, as long as it comes from both ends
/// of the film: a wrong rate or another cut can cross zero at one end, not at both.
///
/// It never says how far a subtitle is off. Anything short of proof is left to [`fit`].
pub struct Proof {
    cues: Vec<(i64, i64)>,
    duration: i64,
    /// By offset: everything heard, then the first and the last quarter alone.
    all: Vec<Counts>,
    ends: [Vec<Counts>; 2],
    visits: u64,
}
impl Proof {
    const STEPS: i64 = align::WINDOW_MS / FRAME;

    pub fn new(cues: &[(i64, i64)], duration: i64) -> Self {
        let none = vec![Counts::default(); 2 * Self::STEPS as usize + 1];
        Self {
            cues: merged(cues, duration),
            duration,
            all: none.clone(),
            ends: [none.clone(), none],
            visits: 0,
        }
    }

    /// Add one window. Whether everything heard so far is proof.
    pub fn hear(&mut self, w: &Window) -> bool {
        if self.duration <= 0 {
            return false;
        }
        let Some(mask) = Mask::new(w, self.duration) else {
            return false;
        };
        let end = [0, 3].iter().position(|&q| q == mask.quarter);
        for i in 0..self.all.len() {
            let offset = (i as i64 - Self::STEPS) * FRAME;
            let Some(counts) = mask.count(&self.cues, offset, &mut self.visits) else {
                return false;
            };
            self.all[i] += counts;
            if let Some(end) = end {
                self.ends[end][i] += counts;
            }
        }
        self.holds()
    }

    fn holds(&self) -> bool {
        // Counts are the same at every offset but for the subtitles' share of them.
        if self.ends.iter().any(|e| e[0].n == 0) {
            return false;
        }
        let near = |from: usize, reach: i64| {
            let reach = (reach / FRAME) as usize;
            from.saturating_sub(reach)..(from + reach + 1).min(self.all.len())
        };
        let scores: Vec<f64> = self.all.iter().map(|c| c.score()).collect();
        let highest = |s: &[f64]| s.iter().copied().fold(0., f64::max);
        let zero = near(Self::STEPS as usize, PROOF_REACH_MS);
        let score = highest(&scores[zero.clone()]);
        if score < PROOF_SCORE {
            return false;
        }
        let Some(best) = zero.into_iter().find(|&i| scores[i] == score) else {
            return false;
        };
        let same = near(best, align::MATERIAL_DIFFERENCE_MS as i64);
        // Best of its surroundings, and well ahead of everything outside them.
        highest(&scores[same.clone()]) <= score
            && highest(&scores[..same.start]).max(highest(&scores[same.end..])) * PROOF_RIVAL
                <= score
            && self.ends.iter().all(|end| {
                let scores: Vec<f64> = end.iter().map(|c| c.score()).collect();
                let zero = Self::STEPS as usize;
                let here = highest(&scores[near(zero, PROOF_REACH_MS)]);
                let nearby = near(zero, align::MATERIAL_DIFFERENCE_MS as i64);
                let nearby = highest(&scores[nearby]);
                // Two ends that lean opposite ways do not agree on staying put.
                scores[best] >= (PROOF_END_SHARE * nearby).max(PROOF_END_SCORE)
                    && here >= PROOF_END_SHARE * highest(&scores)
                    && here >= PROOF_END_NEARBY * nearby
            })
    }
}

/// Whether the soundtrack's own answer rules out `other`: the two differ materially, and the
/// winner explains the speech by the same margin [`fit`] demands of any competitor.
pub fn contradicts(
    fit: &Fit,
    other: &Model,
    windows: &[Window],
    duration: i64,
    cues: &[(i64, i64)],
) -> bool {
    if fit.model.distance(other, 0, duration) <= align::MATERIAL_DIFFERENCE_MS {
        return false;
    }
    let Some(heard) = Heard::new(windows, duration) else {
        return false;
    };
    let cues = scale(&merged(cues, duration), other.ratio);
    heard
        .quarters(&cues, other.offset_ms.round() as i64, &mut 0)
        .is_some_and(|q| fit.score >= RIVAL_FACTOR * heard.mean(&q))
}

pub fn fit(windows: &[Window], duration: i64, cues: &[(i64, i64)], embedded: bool) -> Option<Fit> {
    if cues.len() < align::MIN_CUES || cues.len() > align::MAX_CUES {
        return None;
    }
    let heard = Heard::new(windows, duration)?;
    let active = heard.active;
    let merged = merged(cues, duration);
    let mut results = Vec::new();
    let mut visits = 0;
    for (num, den) in align::RATIOS {
        let ratio = num as f64 / den as f64;
        let scaled = scale(&merged, ratio);
        for offset in (-align::WINDOW_MS..=align::WINDOW_MS).step_by(FRAME as usize) {
            let q = heard.quarters(&scaled, offset, &mut visits)?;
            results.push((
                Fit {
                    model: Model {
                        ratio,
                        offset_ms: offset as f64,
                    },
                    score: heard.mean(&q),
                },
                q,
            ));
        }
    }
    let &(best, q) = results
        .iter()
        .max_by(|a, b| a.0.score.total_cmp(&b.0.score))?;
    if best.score < 0.55 || (0..4).any(|i| active[i] && q[i] < 0.30) {
        return None;
    }
    let mut identity = None;
    for (f, parts) in results {
        if f.model == Model::IDENTITY {
            identity = Some((f, parts));
        }
        if best.model.distance(&f.model, 0, duration) <= align::MATERIAL_DIFFERENCE_MS {
            continue;
        }
        if best.score < RIVAL_FACTOR * f.score || heard.outheard(&q, &parts) {
            return None;
        }
    }
    let (zero, base) = identity?;
    let drift = (best.model.ratio - 1.).abs() * duration as f64;
    if best.model.distance(&Model::IDENTITY, 0, duration) < align::MIN_SHIFT_MS
        || zero.score >= best.score * 0.8
    {
        return (zero.score >= 0.5).then_some(zero);
    }
    if embedded
        && drift <= 250.
        && (best.model.offset_ms.abs() <= 250.
            || (0..4).any(|i| active[i] && q[i] < base[i] + 0.08))
    {
        return None;
    }
    Some(best)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 3_600_000;

    /// Lines of 2.6 s at irregular 4-13 s intervals through the hour, but for the second
    /// quarter: there 1.3 s lines fall on about half the beats of a 3 s rhythm, so a 3 s
    /// shift still half fits.
    fn lines() -> Vec<(i64, i64)> {
        let mut seed = 7_u64;
        let mut at = 6_000;
        let mut out = Vec::new();
        while at < HOUR - 5_000 {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let roll = ((seed >> 33) % 9_000) as i64;
            if (900_000..1_800_000).contains(&at) {
                at = at / 3_000 * 3_000 + 3_000;
                if roll < 4_300 {
                    out.push((at, at + 1_300));
                }
            } else {
                out.push((at, at + 2_600));
                at += 4_000 + roll;
            }
        }
        out
    }
    fn hear(lines: &[(i64, i64)], start: i64) -> Window {
        let at = |t: i64| lines.iter().any(|&(a, b)| (a..b).contains(&t));
        Window {
            start,
            frames: (0..1250).map(|i| at(start + i * FRAME)).collect(),
        }
    }

    /// How many windows, in the order they are listened to, it takes to call `cues` in sync.
    fn proven(cues: &[(i64, i64)], spoken: &[(i64, i64)]) -> Option<usize> {
        let mut proof = Proof::new(cues, HOUR);
        [100_000, 3_400_000, 1_300_000, 2_200_000, 600_000, 3_000_000]
            .iter()
            .position(|&start| proof.hear(&hear(spoken, start)))
            .map(|i| i + 1)
    }

    #[test]
    fn both_ends_in_place_are_proof_and_nothing_else_is() {
        let spoken = lines();
        let moved = |ratio: f64, offset: f64| {
            let at = |t: i64| (t as f64 * ratio + offset).round() as i64;
            spoken
                .iter()
                .map(|&(a, b)| (at(a), at(b)))
                .collect::<Vec<_>>()
        };
        for small in [0., 80., -120.] {
            assert_eq!(proven(&moved(1., small), &spoken), Some(2), "{small}");
        }
        for off in [
            200., -200., 450., -700., 1_500., -3_000., 12_800., 45_000., -90_000.,
        ] {
            assert_eq!(proven(&moved(1., off), &spoken), None, "{off}");
        }
        for (num, den) in align::RATIOS.into_iter().skip(1) {
            let ratio = num as f64 / den as f64;
            // Off everywhere but the start, the end, or the middle.
            for still in [0., 0.5, 1.] {
                let offset = still * HOUR as f64 * (1. - ratio);
                let cues = moved(ratio, offset);
                assert_eq!(proven(&cues, &spoken), None, "{num}/{den} from {still}");
            }
        }
        // Another cut: in place until a scene the subtitles know nothing of.
        for scene in [400, 800, 2_000, 30_000] {
            let cut = |t: i64| if t < 1_000_000 { t } else { t + scene };
            let cues: Vec<_> = spoken.iter().map(|&(a, b)| (cut(a), cut(b))).collect();
            assert_eq!(proven(&cues, &spoken), None, "{scene}");
        }
        let others: Vec<_> = spoken
            .iter()
            .map(|&(a, _)| (HOUR - a, HOUR - a + 2_600))
            .rev()
            .collect();
        assert_eq!(proven(&others, &spoken), None);
    }

    /// Scores of `[1, 0.34, 1, 1]` for a +3 s shift average well past every whole-film test,
    /// while the second quarter alone says, just as clearly, that nothing should move.
    #[test]
    fn a_middle_quarter_that_plainly_disagrees_vetoes_the_shift() {
        let cues = lines();
        let spoken: Vec<_> = cues.iter().map(|&(a, b)| (a + 3_000, b + 3_000)).collect();
        let starts = [100_000, 600_000, 1_300_000, 2_200_000, 3_000_000, 3_400_000];
        let mut windows: Vec<_> = starts.iter().map(|&t| hear(&spoken, t)).collect();
        let whole = fit(&windows, HOUR, &cues, false).expect("one consistent shift");
        assert_eq!(whole.model.offset_ms, 3_000.);

        let mut odd = 0;
        for start in (1_000_000..1_700_000).step_by(10_000) {
            windows[2] = hear(&cues, start);
            let heard = Heard::new(&windows, HOUR).unwrap();
            let q = |offset| heard.quarters(&cues, offset, &mut 0).unwrap();
            let (shifted, still) = (q(3_000), q(0));
            if (0.32..0.40).contains(&shifted[1]) {
                odd += 1;
                assert!(still[1] > 0.95);
                assert!(shifted[0] > 0.95 && shifted[2] > 0.95 && shifted[3] > 0.95);
                assert!(heard.mean(&shifted) >= RIVAL_FACTOR * heard.mean(&still));
                assert!(fit(&windows, HOUR, &cues, false).is_none(), "{shifted:?}");
            }
        }
        assert!(odd > 0, "no window reproduced the scores");
    }

    /// One short window can prefer another offset by chance. That is not a verdict.
    #[test]
    fn a_slightly_better_middle_quarter_is_noise() {
        let heard = Heard {
            masks: vec![],
            active: [true, true, false, true],
        };
        let best = [0.8, 0.5, 0., 0.8];
        assert!(!heard.outheard(&best, &[0.1, 0.62, 0., 0.1]));
        assert!(heard.outheard(&best, &[0.1, 0.7, 0., 0.1]));
        assert!(!heard.outheard(&best, &[0.1, 0.1, 1., 0.1]), "never heard");
        assert!(heard.outheard(&best, &[0.1, 0.1, 0., 0.86]));
        assert!(!heard.outheard(&[0.8, 0.31, 0., 0.8], &[0.1, 0.5, 0., 0.1]));
    }
}
