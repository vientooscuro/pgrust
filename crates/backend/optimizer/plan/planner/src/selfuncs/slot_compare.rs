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
}
