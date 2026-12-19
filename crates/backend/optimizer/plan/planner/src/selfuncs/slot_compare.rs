//! Avoid constructing an fmgr frame for each integer in a statistics slot.
//! Dispatch on the resolved body so a wrapper or user operator still runs.
use super::{Datum, FmgrInfo};

#[inline]
pub(super) fn compare(f: &FmgrInfo, left: Datum, right: Datum) -> Option<bool> {
    if !f.is_builtin_body(f.fn_oid) {
        return None;
    }
    Some(match f.fn_body {
        // int4 and date (including the two infinity sentinels).
        65 | 1086 => left.as_i32() == right.as_i32(),
        66 | 1087 => left.as_i32() < right.as_i32(),
        149 | 1088 => left.as_i32() <= right.as_i32(),
        147 | 1089 => left.as_i32() > right.as_i32(),
        150 | 1090 => left.as_i32() >= right.as_i32(),
        144 | 1091 => left.as_i32() != right.as_i32(),
        // Only same-type int8, timestamp or timestamptz. Cross-type
        // timestamp operations can depend on the session time zone.
        467 | 1152 | 2052 => left.as_i64() == right.as_i64(),
        469 | 1154 | 2054 => left.as_i64() < right.as_i64(),
        471 | 1155 | 2055 => left.as_i64() <= right.as_i64(),
        470 | 1157 | 2057 => left.as_i64() > right.as_i64(),
        472 | 1156 | 2056 => left.as_i64() >= right.as_i64(),
        468 | 1153 | 2053 => left.as_i64() != right.as_i64(),
        _ => return None,
    })
}

// Preserve the nested loop's left order, including which duplicate on
// the right is consumed first. The callers still sum the original f32
// products in that order. Only the matching work changes.
pub(super) fn match_common_values(
    f: &FmgrInfo,
    left: &[Datum],
    right: &[Datum],
    used_left: &mut [bool],
    used_right: &mut [bool],
    mut pair: impl FnMut(usize, usize),
) -> Option<i32> {
    if left.len() < 8 || !(16..=128).contains(&right.len()) || !f.is_builtin_body(f.fn_oid) {
        return None;
    }
    let mask = match f.fn_body {
        65 | 1086 => u32::MAX as u64,
        467 | 1152 | 2052 => u64::MAX,
        _ => return None,
    };
    let key = |v: Datum| (v.as_i64() as u64) & mask;
    let bucket = |k: u64| (k.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56) as u8;
    // One-based offsets leave zero empty. No deletion, at most half full.
    let mut positions = [0u8; 256];
    for (j, &v) in right.iter().enumerate() {
        let mut slot = bucket(key(v));
        while positions[slot as usize] != 0 {
            slot = slot.wrapping_add(1);
        }
        positions[slot as usize] = (j + 1) as u8;
    }
    let mut count = 0;
    for (i, &v) in left.iter().enumerate() {
        let k = key(v);
        let mut slot = bucket(k);
        while positions[slot as usize] != 0 {
            let j = positions[slot as usize] as usize - 1;
            if !used_right[j] && key(right[j]) == k {
                used_left[i] = true;
                used_right[j] = true;
                pair(i, j);
                count += 1;
                break;
            }
            slot = slot.wrapping_add(1);
        }
    }
    Some(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_comparisons_match_builtin_results_at_signed_boundaries() {
        crate::tests::install_fixtures();
        let scratch = mcx::MemoryContext::new_wholesale("slot comparisons");
        let mcx = scratch.mcx();
        let narrow = [65, 66, 149, 147, 150, 144, 1086, 1087, 1088, 1089, 1090, 1091];
        let wide = [467, 469, 471, 470, 472, 468, 1152, 1154, 1155, 1157, 1156, 1153,
                    2052, 2054, 2055, 2057, 2056, 2053];
        for oid in narrow.into_iter().chain(wide) {
            let mut f = fmgr_core::fmgr_info(oid).unwrap();
            let values = if narrow.contains(&oid) {
                [i32::MIN, -1, 0, 1, i32::MAX].map(Datum::from_i32)
            } else {
                [i64::MIN, -1, 0, 1, i64::MAX].map(Datum::from_i64)
            };
            for a in values {
                for b in values {
                    let expected = types_fmgr::function_call2_coll_in(&mut f, 0, mcx, a, b).unwrap();
                    assert_eq!(compare(&f, a, b), Some(expected.as_bool()), "oid {oid}");
                }
            }
            f.set_resolution(types_fmgr::FnKind::SecurityDefiner, oid);
            assert_eq!(compare(&f, values[0], values[1]), None);
        }
    }

    #[test]
    fn mcv_matching_preserves_pair_order_and_first_unused_duplicate() {
        crate::tests::install_fixtures();
        let values = [i64::MIN, -7, 1, 9, 8, 8, 8, 12, -7, 17, 71, 22, 0, 1 << 32, i64::MAX, -1];
        let left = values.map(Datum::from_i64);
        let mut right = left;
        right.rotate_left(7);
        right[3] = Datum::from_i64(34);
        for oid in [65, 1086, 467, 1152, 2052] {
            let mut f = fmgr_core::fmgr_info(oid).unwrap();
            let mut want = Vec::new();
            let mut found = [false; 16];
            for (i, &a) in left.iter().enumerate() {
                for (j, &b) in right.iter().enumerate() {
                    if !found[j] && compare(&f, a, b) == Some(true) {
                        found[j] = true;
                        want.push((i, j));
                        break;
                    }
                }
            }
            let (mut a, mut b) = ([false; 16], [false; 16]);
            let mut got = Vec::new();
            let n = match_common_values(&f, &left, &right, &mut a, &mut b, |i, j| got.push((i, j)));
            assert_eq!(n, Some(want.len() as i32));
            assert_eq!(got, want);
            assert_eq!(b, found);
            for (i, &matched) in a.iter().enumerate() {
                assert_eq!(matched, want.iter().any(|&(l, _)| l == i));
            }
            f.set_resolution(types_fmgr::FnKind::SecurityDefiner, oid);
            assert!(match_common_values(&f, &left, &right, &mut a, &mut b, |_, _| panic!()).is_none());
        }
        // int84eq and int48eq must compare sign-extended values, not the
        // common low word of i64::MIN, 1 << 32 and zero.
        for oid in [474, 852] {
            let f = fmgr_core::fmgr_info(oid).unwrap();
            let (mut a, mut b) = ([false; 16], [false; 16]);
            assert!(match_common_values(&f, &left, &right, &mut a, &mut b, |_, _| panic!()).is_none());
            assert!(!a.contains(&true) && !b.contains(&true));
        }
    }
}
