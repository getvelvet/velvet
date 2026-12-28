//! 20 ms activity mask. The decoder supplies signed 8 kHz PCM, never stored.
pub const FRAME: i64 = 20;
const N: usize = 160;

#[derive(Clone)]
pub struct Window {
    pub start: i64,
    pub frames: Vec<bool>,
}

#[derive(Default)]
struct Band {
    prev: f32,
    high: f32,
    low: f32,
}
impl Band {
    fn sample(&mut self, x: f32) -> f32 {
        // One-pole 200 Hz high pass, then a 3.4 kHz low pass.
        self.high = 0.855 * (self.high + x - self.prev);
        self.prev = x;
        self.low += 0.931 * (self.high - self.low);
        self.low
    }
}

pub fn detect(start: i64, pcm: &[u8], surround: bool) -> Window {
    let stride = if surround { 6 } else { 2 };
    let mut filters: [Band; 3] = Default::default();
    let mut features = Vec::new();
    for frame in pcm.chunks_exact(stride * N) {
        let mut power = [0.0; 3];
        let mut crossings = [0; 2];
        let mut last = [0.0; 2];
        for chunk in frame.chunks_exact(stride) {
            let mut bands = [0.0; 3];
            for (i, b) in chunk.as_chunks::<2>().0.iter().enumerate() {
                let x = i16::from_le_bytes([b[0], b[1]]) as f32;
                bands[i] = filters[i].sample(x);
                power[i] += bands[i] * bands[i];
            }
            for (i, x) in [bands[0], (bands[1] + bands[2]) * 0.5]
                .into_iter()
                .enumerate()
            {
                crossings[i] += i32::from(x * last[i] < 0.);
                last[i] = x;
            }
        }
        features.push((power[0], (power[1] + power[2]) * 0.5, crossings));
    }
    // Decide layout once per window. Switching on quiet frames would promote
    // the score to dialogue in every pause between center-channel lines.
    let center = surround
        && features.iter().map(|x| x.0).sum::<f32>()
            > features.iter().map(|x| x.1).sum::<f32>() * 0.001;
    let stereo = surround && !center;
    let energy = |a: f32, b: f32| if stereo { b } else { a };
    let mut powers: Vec<_> = features.iter().map(|&(a, b, _)| energy(a, b)).collect();
    powers.sort_unstable_by(f32::total_cmp);
    let floor = powers
        .get(powers.len() / 6)
        .copied()
        .unwrap_or_default()
        .max(64. * N as f32);
    let mut frames: Vec<_> = features
        .iter()
        .map(|&(a, b, z)| {
            let p = energy(a, b);
            p > floor * 3. && (!center || a > b * 1.3) && (2..122).contains(&z[usize::from(stereo)])
        })
        .collect();
    // Reject clicks, bridge only short dropouts.
    for value in [true, false] {
        let mut i = 0;
        while i < frames.len() {
            let begin = i;
            while i < frames.len() && frames[i] == value {
                i += 1;
            }
            if i - begin < 4 && (value || begin > 0 && i < frames.len()) {
                frames[begin..i].fill(!value);
            }
            i += 1;
        }
    }
    Window { start, frames }
}
