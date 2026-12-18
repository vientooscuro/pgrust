//! PostgreSQL 19's in-memory permutation for a leading signed sort word.
//! The order of the swaps matters when a page ends in a group of equal keys.
use core::cmp::Ordering;

use super::polled::{Poll, Stopped};
use super::rowsort::{sort_by_order_polled, Order};

pub(super) const MIN_ROWS: usize = 40;

fn quick<T: Copy>(poll: &mut Poll<'_>, rows: &mut [T], cmp: &dyn Fn(T, T) -> Ordering) -> Result<(), Stopped> {
    if rows.len() < 2 {
        return Ok(());
    }
    sort_by_order_polled(poll, rows, &mut [], Order::Lenient, cmp)
}

// A single displaced row closes the cycle. An ordinary two-pointer partition
// would reverse some of the ties in both the null and the non-null group.
fn split_nulls<T: Copy>(poll: &mut Poll<'_>, rows: &mut [T], key: &dyn Fn(T) -> [u64; 2]) -> Result<(usize, bool), Stopped> {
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
    poll: &mut Poll<'_>, rows: &mut [T], width: u8, key: &dyn Fn(T) -> [u64; 2], cmp: &dyn Fn(T, T) -> Ordering,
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
            return distribute(poll, values, &word, cmp);
        }
    }
    Ok(())
}

// At most eight stack frames. The only per-row storage is the caller's
// existing array of run offsets, including for a spill.
fn distribute<T: Copy>(
    poll: &mut Poll<'_>, rows: &mut [T], word: &dyn Fn(T) -> u64, cmp: &dyn Fn(T, T) -> Ordering,
) -> Result<(), Stopped> {
    poll.tick()?;
    let first = word(rows[0]);
    let mut varying = 0u64;
    for (i, &row) in rows.iter().enumerate() {
        poll.batch(i)?;
        varying |= first ^ word(row);
    }
    if varying == 0 {
        return quick(poll, rows, cmp);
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
            distribute(poll, part, word, cmp)?;
        } else if part.len() > 1 {
            quick(poll, part, cmp)?;
        }
    }
    Ok(())
}
