//! Reduced inverse transforms for downscales. A basis row is the average of
//! the original cosine basis over 2 or 4 adjacent pixel centers (Q12).

use super::{FINAL_BIAS, Idct};

const FOUR: [[i32; 8]; 2] = [
    [4096, 5249, 3784, 1843, 0, -1232, -1567, -1044],
    [4096, 2174, -3784, -4450, 0, 2973, 1567, -432],
];
const TWO: [i32; 8] = [4096, 3711, 0, -1303, 0, 871, 0, -738];

#[inline]
fn line<const N: usize>(p: [i32; 8], bias: i32) -> [i32; N] {
    let [a, b, c, d, e, f, g, h] = p;
    let mut out = [0; N];
    if N == 8 {
        out.copy_from_slice(&butterfly!([a, b, c, d, e, f, g, h], bias));
    } else {
        let rows: &[[i32; 8]] = if N == 4 {
            &FOUR
        } else {
            std::slice::from_ref(&TWO)
        };
        for (i, &[_, w1, w2, w3, _, w5, w6, w7]) in rows.iter().enumerate() {
            let even = a * 4096 + bias + c * w2 + g * w6;
            let odd = b * w1 + d * w3 + f * w5 + h * w7;
            out[i] = even + odd;
            out[N - 1 - i] = even - odd;
        }
    }
    out
}

fn transform<const W: usize, const H: usize>(coeff: &[i16; 64], out: &mut [u8; 64]) {
    let mut tmp = [[0; 8]; H];
    for x in 0..8 {
        if used(W, x) {
            let p = std::array::from_fn(|y| i32::from(coeff[y * 8 + x]));
            for (row, value) in tmp.iter_mut().zip(line::<H>(p, 512)) {
                row[x] = value >> 10;
            }
        }
    }
    for (dst, p) in out[..W * H].as_chunks_mut::<W>().0.iter_mut().zip(tmp) {
        *dst = line::<W>(p, FINAL_BIAS).map(|v| (v >> 17).clamp(0, 255) as u8);
    }
}

const fn used(size: usize, k: usize) -> bool {
    match size {
        8 => true,
        4 => k != 4,
        _ => k == 0 || k % 2 == 1,
    }
}

pub(super) fn mask(w: usize, h: usize, zigzag: &[usize; 64]) -> u64 {
    zigzag.iter().enumerate().fold(0, |bits, (k, &i)| {
        bits | (u64::from(used(w, i % 8) && used(h, i / 8)) << k)
    })
}

pub(super) fn select(w: usize, h: usize) -> Idct {
    match (w, h) {
        (4, 8) => transform::<4, 8>,
        (8, 4) => transform::<8, 4>,
        (4, 4) => transform::<4, 4>,
        (2, 4) => transform::<2, 4>,
        (4, 2) => transform::<4, 2>,
        (2, 2) => transform::<2, 2>,
        (8, 8) => super::kernels().0,
        _ => unreachable!("unsupported scaled IDCT shape"),
    }
}
