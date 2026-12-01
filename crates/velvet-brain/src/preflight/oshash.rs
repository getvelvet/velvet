//! The OpenSubtitles "moviehash": the file size plus the wrapping sum of the
//! little-endian `u64` words of the first and the last 64 KiB.

const CHUNK: usize = 64 * 1024;

/// Hash a file of `size` bytes from its first 64 KiB (`head`, at least that long; extra
/// bytes are ignored) and its last 64 KiB (`tail`, a slice ending at the file's last
/// byte; only its final 64 KiB are used). Returns 16 lowercase hex digits.
///
/// Files under 128 KiB have no hash, as in the OpenSubtitles reference implementation
/// (its head and tail chunks would overlap); `None` also when either slice is short.
pub fn opensubtitles_hash(head: &[u8], tail: &[u8], size: u64) -> Option<String> {
    if size < 2 * CHUNK as u64 {
        return None;
    }
    let head = head.get(..CHUNK)?;
    let tail = tail.get(tail.len().checked_sub(CHUNK)?..)?;
    let mut hash = size;
    for chunk in [head, tail] {
        let (words, _) = chunk.as_chunks::<8>();
        for word in words {
            hash = hash.wrapping_add(u64::from_le_bytes(*word));
        }
    }
    Some(format!("{hash:016x}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reference algorithm written out independently: read 8192 signed 64-bit
    /// little-endian words from each end and keep the sum mod 2^64 (the Python
    /// reference masks with 0xFFFFFFFFFFFFFFFF after every add).
    fn reference(file: &[u8]) -> String {
        let mut hash: u128 = file.len() as u128;
        let words = |chunk: &[u8]| -> Vec<i64> {
            (0..CHUNK / 8)
                .map(|i| i64::from_le_bytes(chunk[i * 8..i * 8 + 8].try_into().unwrap()))
                .collect()
        };
        for w in words(&file[..CHUNK])
            .into_iter()
            .chain(words(&file[file.len() - CHUNK..]))
        {
            hash = (hash + (w as u64) as u128) & 0xFFFF_FFFF_FFFF_FFFF;
        }
        format!("{hash:016x}")
    }

    fn pseudo_file(len: usize, seed: u64) -> Vec<u8> {
        let mut state = seed;
        (0..len)
            .map(|_| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (state >> 56) as u8
            })
            .collect()
    }

    #[test]
    fn matches_the_reference_algorithm() {
        for (len, seed) in [
            (131_072, 1),
            (131_073, 2),
            (1_000_003, 3),
            (4 * 1024 * 1024 + 17, 4),
        ] {
            let file = pseudo_file(len, seed);
            let got =
                opensubtitles_hash(&file[..CHUNK + 100], &file[len - CHUNK - 50..], len as u64);
            assert_eq!(got.as_deref(), Some(reference(&file).as_str()), "len {len}");
        }
    }

    #[test]
    fn known_answer_for_constant_bytes() {
        // All 0xFF: each word is u64::MAX (== -1), so 16384 words subtract 16384.
        let file = vec![0xFFu8; 200_000];
        let expected = format!("{:016x}", 200_000u64.wrapping_sub(16_384));
        assert_eq!(opensubtitles_hash(&file, &file, 200_000), Some(expected));
        assert_eq!(
            opensubtitles_hash(&file, &file, 200_000).unwrap(),
            "000000000002cd40"
        );
        // All zero: the hash is the size.
        let zeros = vec![0u8; CHUNK];
        assert_eq!(
            opensubtitles_hash(&zeros, &zeros, 734_003_200).as_deref(),
            Some("000000002bc00000")
        );
    }

    #[test]
    fn small_files_and_short_slices_have_no_hash() {
        let file = vec![1u8; 131_071];
        assert_eq!(opensubtitles_hash(&file, &file, 131_071), None);
        assert_eq!(opensubtitles_hash(&file[..CHUNK - 1], &file, 1 << 20), None);
        assert_eq!(opensubtitles_hash(&file, &file[..CHUNK - 1], 1 << 20), None);
    }
}
