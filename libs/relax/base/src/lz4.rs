//! LZ4 blocks for Relax's private cache. The size-prefixed representation is
//! a cache envelope, not the LZ4 frame interchange format.

const MIN_MATCH: usize = 4;
const LAST_LITERALS: usize = 5;
const MATCH_LIMIT: usize = 12;

#[inline]
fn word(src: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(src[at..at + 4].try_into().unwrap())
}

fn length(out: &mut Vec<u8>, n: usize) {
    if n >= 15 {
        let extra = n - 15;
        out.resize(out.len() + extra / 255, 255);
        out.push((extra % 255) as u8);
    }
}

fn sequence(out: &mut Vec<u8>, literals: &[u8], match_code: usize) {
    out.push(((literals.len().min(15) << 4) | match_code.min(15)) as u8);
    length(out, literals.len());
    out.extend_from_slice(literals);
}

/// Encode a standard independent LZ4 block, including its final literal sequence.
pub fn compress_block(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    encode(src, &mut out);
    out
}

fn encode(src: &[u8], out: &mut Vec<u8>) {
    let mut table = [0u32; 4096];
    let mut anchor = 0;
    let mut at = 1;
    let mut misses = 0;
    while at <= src.len().saturating_sub(MATCH_LIMIT) {
        let w = word(src, at);
        let bucket = (w.wrapping_mul(2654435761) >> 20) as usize;
        // Only a 64 KiB window is addressable. Even after 4 GiB, a hash hit
        // is just a candidate in that window, checked against the actual bytes.
        let distance = (at as u32).wrapping_sub(table[bucket]) as usize;
        table[bucket] = at as u32;
        if distance == 0 || distance > u16::MAX as usize || distance > at
            || word(src, at - distance) != w
        {
            at += 1 + (misses >> 6);
            misses += 1;
            continue;
        }
        let mut start = at;
        while start > anchor && start > distance && src[start - 1] == src[start - distance - 1] {
            start -= 1;
        }
        at += MIN_MATCH;
        let limit = src.len() - LAST_LITERALS;
        while limit - at >= 8 {
            let a = u64::from_le_bytes(src[at..at + 8].try_into().unwrap());
            let b = u64::from_le_bytes(src[at - distance..at - distance + 8].try_into().unwrap());
            let diff = a ^ b;
            if diff != 0 {
                at += (diff.trailing_zeros() / 8) as usize;
                break;
            }
            at += 8;
        }
        while at < limit && src[at] == src[at - distance] {
            at += 1;
        }
        let code = at - start - MIN_MATCH;
        sequence(out, &src[anchor..start], code);
        out.extend_from_slice(&(distance as u16).to_le_bytes());
        length(out, code);
        let prev = at - 2;
        table[(word(src, prev).wrapping_mul(2654435761) >> 20) as usize] = prev as u32;
        anchor = at;
        misses = 0;
    }
    sequence(out, &src[anchor..], 0);
}

#[inline]
fn read_length(nibble: u8, src: &mut &[u8]) -> Option<usize> {
    let mut n = nibble as usize;
    if n == 15 {
        loop {
            let (&b, rest) = src.split_first()?;
            *src = rest;
            n = n.checked_add(b as usize)?;
            if b != 255 { break; }
        }
    }
    Some(n)
}

#[inline]
fn copy_match(dst: &mut [std::mem::MaybeUninit<u8>], at: usize, offset: usize, n: usize) {
    let from = at - offset;
    if n <= offset {
        dst.copy_within(from..from + n, at);
    } else if offset == 1 {
        let byte = dst[from];
        dst[at..at + n].fill(byte);
    } else {
        // Double the initialized pattern on each copy. Its length stays a
        // multiple of the offset until the final partial copy.
        let mut end = at;
        while end < at + n {
            let step = (end - from).min(at + n - end);
            dst.copy_within(from..from + step, end);
            end += step;
        }
    }
}

fn decode_into(mut src: &[u8], dst: &mut [std::mem::MaybeUninit<u8>]) -> Option<()> {
    let mut at = 0;
    loop {
        let (&token, rest) = src.split_first()?;
        src = rest;
        let literals = (token >> 4) as usize;
        let code = token & 15;
        // Two common short lengths. Fixed-width copies compile to loads and
        // stores. Only the logical prefix is used as match history.
        if literals < 15 && code < 15 && src.len() >= 16 && dst.len() - at >= 37 {
            let offset = u16::from_le_bytes(src[literals..literals + 2].try_into().ok()?) as usize;
            if offset != 0 && offset <= at + literals {
                dst[at..at + 16].write_copy_of_slice(&src[..16]);
                src = &src[literals + 2..];
                at += literals;
                if offset >= 8 {
                    let from = at - offset;
                    dst.copy_within(from..from + 8, at);
                    dst.copy_within(from + 8..from + 16, at + 8);
                    dst.copy_within(from + 16..from + 18, at + 16);
                } else {
                    copy_match(dst, at, offset, code as usize + MIN_MATCH);
                }
                at += code as usize + MIN_MATCH;
                continue;
            }
        }
        let n = read_length(token >> 4, &mut src)?;
        let (bytes, rest) = src.split_at_checked(n)?;
        dst.get_mut(at..)?.get_mut(..n)?.write_copy_of_slice(bytes);
        at += n;
        if rest.is_empty() {
            return (at == dst.len() && code == 0).then_some(());
        }
        let (offset, rest) = rest.split_first_chunk::<2>()?;
        let offset = u16::from_le_bytes(*offset) as usize;
        if offset == 0 || offset > at { return None; }
        src = rest;
        let n = read_length(code, &mut src)?.checked_add(MIN_MATCH)?;
        // Standard block termination: the last match starts at least twelve
        // bytes before the end and leaves at least five literals.
        let remaining = dst.len() - at;
        if remaining < MATCH_LIMIT || n > remaining - LAST_LITERALS { return None; }
        copy_match(dst, at, offset, n);
        at += n;
    }
}

fn decode(src: &[u8], dst: &mut Vec<u8>, expected: usize) -> Option<()> {
    // Each length-extension byte adds at most 255 output bytes.
    if expected > src.len().saturating_mul(255) { return None; }
    dst.try_reserve_exact(expected).ok()?;
    decode_into(src, &mut dst.spare_capacity_mut()[..expected])?;
    // SAFETY: decode_into succeeds only after initializing exactly this
    // prefix with literals and copies of earlier, initialized output.
    unsafe { dst.set_len(expected); }
    Some(())
}

/// Decode into reusable storage. A failed decode leaves the vector empty.
pub fn decompress_block_into(src: &[u8], dst: &mut Vec<u8>, expected_len: usize) -> bool {
    dst.clear();
    if decode(src, dst, expected_len).is_some() { return true; }
    dst.clear();
    false
}

pub fn decompress_block(src: &[u8], expected_len: usize) -> Option<Vec<u8>> {
    let mut dst = Vec::new();
    decode(src, &mut dst, expected_len)?;
    Some(dst)
}

/// A little-endian u32 output length followed by a block. The all-ones
/// sentinel extends the length to u64 for buffers of 4 GiB or more.
pub fn compress_framed(src: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let n = src.len();
    out.extend_from_slice(&(n.min(u32::MAX as usize) as u32).to_le_bytes());
    if n >= u32::MAX as usize {
        out.extend_from_slice(&(n as u64).to_le_bytes());
    }
    encode(src, &mut out);
    out
}

pub fn decompress_framed(src: &[u8], max_len: usize) -> Option<Vec<u8>> {
    let (n, mut block) = src.split_first_chunk::<4>()?;
    let mut n = u32::from_le_bytes(*n) as usize;
    if n == u32::MAX as usize {
        let (wide, rest) = block.split_first_chunk::<8>()?;
        n = usize::try_from(u64::from_le_bytes(*wide)).ok()?;
        if n < u32::MAX as usize { return None; }
        block = rest;
    }
    if n > max_len { return None; }
    decompress_block(block, n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(b: &[u8]) {
        assert_eq!(decompress_block(&compress_block(b), b.len()).as_deref(), Some(b));
        let frame = compress_framed(b);
        assert_eq!(decompress_framed(&frame, b.len()).as_deref(), Some(b));
        if !b.is_empty() { assert!(decompress_framed(&frame, b.len() - 1).is_none()); }
    }

    #[test]
    fn block_and_frame_roundtrips() {
        let random: Vec<u8> = (0..70000).scan(73u32, |state, _| {
            *state ^= *state << 13;
            *state ^= *state >> 17;
            *state ^= *state << 5;
            Some(*state as u8)
        }).collect();
        roundtrip(&random);
        for n in 0..=64 { roundtrip(&random[..n]); }
        for period in [1, 2, 3, 4, 7, 8, 15, 16] {
            let data: Vec<_> = (0..70000).map(|i| (i % period) as u8).collect();
            roundtrip(&data);
            assert!(compress_block(&data).len() < data.len() / 100);
        }
        let rows: Vec<_> = (0..65536u64).flat_map(|i| {
            [i / 4, i & 255, 0, i % 397].into_iter().flat_map(u64::to_le_bytes)
        }).collect();
        roundtrip(&rows);
    }

    #[test]
    fn decodes_independently_constructed_sequences() {
        for offset in [1usize, 2, 3, 4, 7, 8, 15, 16, 65535] {
            let mut encoded = vec![((offset.min(15) as u8) << 4) | 15];
            // Independent literal length encoding, including the maximum offset.
            if offset >= 15 {
                let mut extra = offset - 15;
                while extra >= 255 { encoded.push(255); extra -= 255; }
                encoded.push(extra as u8);
            }
            let prefix: Vec<_> = (0..offset).map(|i| (i % 251) as u8).collect();
            encoded.extend_from_slice(&prefix);
            encoded.extend_from_slice(&(offset as u16).to_le_bytes());
            encoded.extend_from_slice(&[255, 1, 0x50, 1, 2, 3, 4, 5]);
            let mut want = prefix.clone();
            want.extend(prefix.iter().copied().cycle().take(275));
            want.extend_from_slice(&[1, 2, 3, 4, 5]);
            assert_eq!(decompress_block(&encoded, want.len()).as_ref(), Some(&want));
        }
    }

    #[test]
    fn malformed_blocks_fail_without_publishing_partial_output() {
        let mut dst = vec![17; 30];
        for (src, n) in [
            (&[][..], 0), (&[0x01], 0), (&[0x10], 1), (&[0xf0, 255], 270),
            (&[0x10, 7, 1], 13), (&[0x10, 7, 0, 0], 13), (&[0x10, 7, 2, 0], 13),
            (&[0x1f, 7, 1, 0, 255], 300), (&[0x10, 7], 0), (&[0x10, 7, 0], 1),
            (&[0], usize::MAX), (&[0x10, 9], 2),
        ] {
            assert!(!decompress_block_into(src, &mut dst, n), "{src:?}, {n}");
            assert!(dst.is_empty());
        }
        assert!(decompress_framed(&[255; 8], usize::MAX).is_none());
        let src = vec![9; 1000];
        let good = compress_block(&src);
        for n in 0..good.len() { assert!(decompress_block(&good[..n], src.len()).is_none()); }
    }
}
