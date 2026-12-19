//! PostgreSQL 19's in-memory permutation for a leading signed sort word.
//! The order of the swaps matters when a page ends in a group of equal keys.
use core::cmp::Ordering;

use super::polled::{Poll, Stopped, BATCH};
use super::rowsort::SortSpec;

pub(super) const MIN_ROWS: usize = 40;

// Only a fixed run whose comparison ends after the first pair may
// bypass the comparator. Never infer that from the radix width alone.
pub(super) fn only_word(nkey: usize, spec: SortSpec) -> bool {
    nkey == 2 && spec.key(0).1 == 0
}

fn quick<T: Copy>(poll: &mut Poll<'_>, rows: &mut [T], cmp: &impl Fn(T, T) -> Ordering) -> Result<(), Stopped> {
    if rows.len() < 2 {
        return Ok(());
    }
    // Order::Lenient, with the key access inlined into the leaf sort.
    let mut k = 0usize;
    gravity_fn::pg_qsort::pg_qsort_interruptible(rows, |&a, &b| cmp(a, b) as i32, || {
        k += 1;
        poll.batch(k)
    })
}

// A presorted equal group has no swaps. The interruptible qsort checks
// once on entry and once per adjacent pair for n >= 7. Its first batch
// tick is at BATCH - 1 because the counter is incremented before batch().
fn equal_group(poll: &mut Poll<'_>, n: usize) -> Result<(), Stopped> {
    for _ in (BATCH - 1..=n).step_by(BATCH) {
        poll.tick()?;
    }
    Ok(())
}

// A single displaced row closes the cycle. An ordinary two-pointer partition
// would reverse some of the ties in both the null and the non-null group.
fn split_nulls<T: Copy>(poll: &mut Poll<'_>, rows: &mut [T], key: &impl Fn(T) -> [u64; 2]) -> Result<(usize, bool), Stopped> {
    let mut at = 0;
    while at < rows.len() && key(rows[at])[0] == 1 {
        poll.batch(at)?;
        at += 1;
    }
    if at == rows.len() {
        return Ok((at, false));
    }
    let first = key(rows[at])[0] == 0;
    if first {
        at = 0;
        while at < rows.len() && key(rows[at])[0] == 0 {
            poll.batch(at)?;
            at += 1;
        }
    }
    if at + 1 < rows.len() {
        let displaced = rows[at];
        for pos in at + 1..rows.len() {
            poll.batch(pos)?;
            rows[pos - 1] = rows[at];
            rows[at] = rows[pos];
            at += usize::from((key(rows[at])[0] != 1) == first);
        }
        rows[rows.len() - 1] = rows[at];
        rows[at] = displaced;
    }
    Ok((at, first))
}

pub(super) fn sort<T: Copy>(
    poll: &mut Poll<'_>, rows: &mut [T], width: u8, key: &impl Fn(T) -> [u64; 2], cmp: &impl Fn(T, T) -> Ordering,
    single: bool,
) -> Result<(), Stopped> {
    if single {
        by_key::<T, true>(poll, rows, width, key, &|a, b| key(a).cmp(&key(b)))
    } else {
        by_key::<T, false>(poll, rows, width, key, cmp)
    }
}

fn by_key<T: Copy, const SINGLE: bool>(
    poll: &mut Poll<'_>, rows: &mut [T], width: u8, key: &impl Fn(T) -> [u64; 2], cmp: &impl Fn(T, T) -> Ordering,
) -> Result<(), Stopped> {
    poll.tick()?;
    let (pos, first) = split_nulls(poll, rows, key)?;
    let (left, right) = rows.split_at_mut(pos);
    let (nulls, values) = if first { (left, right) } else { (right, left) };
    quick(poll, nulls, cmp)?;
    if values.len() < MIN_ROWS {
        return quick(poll, values, cmp);
    }
    for (i, pair) in values.windows(2).enumerate() {
        poll.batch(i)?;
        if cmp(pair[0], pair[1]).is_gt() {
            // Our signed pairs are sign-extended before folding the sign
            // bit. int4 and date instead partition on their low 32 bits.
            let word = |row| {
                let w = key(row)[1];
                if width == 32 { u64::from(w as u32 ^ (1 << 31)) } else { w }
            };
            return distribute::<T, SINGLE>(poll, values, &word, cmp);
        }
    }
    Ok(())
}

// At most eight stack frames. The only per-row storage is the caller's
// existing array of run offsets, including for a spill.
fn distribute<T: Copy, const SINGLE: bool>(
    poll: &mut Poll<'_>, rows: &mut [T], word: &impl Fn(T) -> u64, cmp: &impl Fn(T, T) -> Ordering,
) -> Result<(), Stopped> {
    poll.tick()?;
    let first = word(rows[0]);
    let mut varying = 0u64;
    for (i, &row) in rows.iter().enumerate() {
        poll.batch(i)?;
        varying |= first ^ word(row);
    }
    if varying == 0 {
        return if SINGLE { equal_group(poll, rows.len()) } else { quick(poll, rows, cmp) };
    }
    let shift = (63 - varying.leading_zeros()) & !7;
    let digit = |row| (word(row) >> shift) as u8 as usize;
    let mut end = [0u32; 256];
    let mut next = [0u32; 256];
    for (i, &row) in rows.iter().enumerate() {
        poll.batch(i)?;
        end[digit(row)] += 1;
    }
    for i in 1..256 {
        next[i] = end[i - 1];
        end[i] += next[i];
    }

    // Finish a pass in increasing bucket order. A row swapped back into
    // the current bucket waits for the next pass. One unfinished bucket
    // already contains only its own rows.
    loop {
        poll.tick()?;
        let mut left = 0;
        let mut steps = 0;
        for b in 0..256 {
            for i in next[b]..end[b] {
                steps += 1;
                poll.batch(steps)?;
                let d = digit(rows[i as usize]);
                let dest = next[d];
                next[d] += 1;
                rows.swap(i as usize, dest as usize);
            }
            left += usize::from(next[b] < end[b]);
        }
        if left <= 1 {
            break;
        }
    }
    let mut start = 0;
    for stop in end {
        let part = &mut rows[start..stop as usize];
        start = stop as usize;
        if part.len() >= MIN_ROWS && shift != 0 {
            distribute::<T, SINGLE>(poll, part, word, cmp)?;
        } else if SINGLE && shift == 0 {
            // The last differing byte was partitioned. The higher bytes
            // agree, and a signed 32-bit word has a canonical extension.
            equal_group(poll, part.len())?;
        } else if part.len() > 1 {
            quick(poll, part, cmp)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::Cell;

    #[test]
    fn signed_word_keeps_the_postgres_page_at_forty_nonnull_rows() {
        // The tied keys straddle the page bound. Compare row identities,
        // including the null group, not just the values at those positions.
        let ascending = [1,8,36,43,29,15,3,10,17,24,31,38,5,12,19,26,40,21,42,14,35,7,28,2,9,16,23,30,37,4,18,25,32,39,6,13,20,41,27,34,0,22,33,11,44];
        let descending = [0,11,22,33,44,6,13,20,27,41,34,18,25,32,4,39,9,2,37,16,30,23,7,14,21,35,28,42,12,19,26,5,40,10,31,38,3,24,17,1,8,15,36,43,29];
        for (desc, want) in [(false, ascending), (true, descending)] {
            let key = |i: u32| {
                let w = (1u64 << 63) ^ u64::from((i * 11 + 17) % 7);
                if i % 11 == 0 { [if desc { 0 } else { 2 }, 0] } else { [1, if desc { !w } else { w }] }
            };
            for width in [32, 64] {
                let mut rows: Vec<u32> = (0..45).collect();
                let cmp = |a, b| key(a).cmp(&key(b));
                by_key::<_, true>(&mut Poll::new(&|| false), &mut rows, width, &key, &cmp).unwrap();
                assert_eq!(rows, want);
                let mut offsets: Vec<usize> = (0..45).collect();
                let pair = |i: usize| key(i as u32);
                sort(&mut Poll::new(&|| false), &mut offsets, width, &pair, &|a, b| pair(a).cmp(&pair(b)), true).unwrap();
                assert_eq!(offsets, want.map(|i| i as usize));
            }
        }
    }

    #[test]
    fn signed_boundaries_match_full_comparison_with_duplicates() {
        let vals = [i32::MIN, -1, 0, 127, 128, 255, 256, i32::MAX, 0, -256];
        for width in [32, 64] {
            for n in [39, 40, 41, 256, 257, 4097] {
                for desc in [false, true] {
                    let key = |i: usize| {
                        let v = i64::from(vals[(i * 11 + i / 3) % vals.len()]);
                        let w = (if width == 32 { v } else { v << 32 }) as u64 ^ (1 << 63);
                        [1, if desc { !w } else { w }]
                    };
                    let cmp = |a, b| key(a).cmp(&key(b));
                    let mut direct: Vec<_> = (0..n).collect();
                    let mut full = direct.clone();
                    by_key::<_, true>(&mut Poll::new(&|| false), &mut direct, width, &key, &cmp).unwrap();
                    by_key::<_, false>(&mut Poll::new(&|| false), &mut full, width, &key, &cmp).unwrap();
                    assert_eq!(direct, full);
                    assert!(direct.windows(2).all(|p| !cmp(p[0], p[1]).is_gt()));
                    direct.sort_unstable();
                    assert!(direct.into_iter().eq(0..n));
                }
            }
        }
    }

    #[test]
    fn tails_and_secondary_keys_still_order_equal_words() {
        let plain = SortSpec::pack(&[(None, true)]).unwrap();
        assert!(only_word(2, plain));
        assert!(!only_word(4, plain));
        assert!(!only_word(2, SortSpec::pack(&[(Some((16, 4)), false)]).unwrap()));
        let key = |i: usize| [1, ((i % 2) as u64) << 40];
        let cmp = |a: usize, b: usize| key(a).cmp(&key(b)).then_with(|| b.cmp(&a));
        let mut rows: Vec<_> = (0..257).collect();
        by_key::<_, false>(&mut Poll::new(&|| false), &mut rows, 64, &key, &cmp).unwrap();
        assert!(rows.into_iter().eq((0..257).rev().step_by(2).chain((0..256).rev().step_by(2))));
    }

    #[test]
    fn equal_word_preserves_qsort_interrupts_and_aborted_permutations() {
        fn run<const SINGLE: bool>(n: usize, shift: u32, stop: usize) -> (Result<(), Stopped>, usize, Vec<usize>) {
            let mut rows: Vec<_> = (0..=n).collect();
            let ticks = Cell::new(0usize);
            let pending = || { ticks.set(ticks.get() + 1); ticks.get() == stop };
            let key = |i: usize| [1, u64::from(i == 0) << shift];
            let result = by_key::<_, SINGLE>(&mut Poll::new(&pending), &mut rows, 64, &key, &|a, b| key(a).cmp(&key(b)));
            (result, ticks.get(), rows)
        }
        for n in [BATCH - 2, BATCH - 1, BATCH, 2 * BATCH - 1] {
            for shift in [0, 48] {
                let full = run::<false>(n, shift, 0);
                assert_eq!(full.0, Ok(()));
                assert_eq!(run::<true>(n, shift, 0), full);
                for stop in 1..=full.1 {
                    let expected = run::<false>(n, shift, stop);
                    assert_eq!(expected.0, Err(Stopped));
                    assert_eq!(run::<true>(n, shift, stop), expected);
                }
            }
        }
    }
}
