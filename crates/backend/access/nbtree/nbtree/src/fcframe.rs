use ::datum::Datum;
use ::types_core::{C_COLLATION_OID, POSIX_COLLATION_OID};
use ::types_error::{PgError, PgResult};
use ::types_fmgr::{LocalFcinfo, PackedVarlena};
use ::types_scan::scankey::ScanKeyData;

const F_INT8EQ: ::types_core::Oid = 467;
const F_BTINT2CMP: ::types_core::Oid = 350;
const F_BTNAMECMP: ::types_core::Oid = 359;

// name_ops may supply an unpadded cstring. Read the terminating NUL
// but never any following byte. A full-length probe need not have a NUL.
#[inline]
fn name_byte_cmp(mut pair_at: impl FnMut(usize) -> (u8, u8)) -> i32 {
    for i in 0..::types_core::NAMEDATALEN as usize {
        let (a, b) = pair_at(i);
        if a == 0 || a != b {
            return i32::from(a) - i32::from(b);
        }
    }
    0
}

// SAFETY: both arguments of these strict builtin procedures are live
// through the first NUL or NAMEDATALEN bytes, whichever comes first.
#[inline]
unsafe fn name_cmp_c(left: Datum, right: Datum) -> i32 {
    let a = left.as_usize() as *const u8;
    let b = right.as_usize() as *const u8;
    name_byte_cmp(|i| {
        // SAFETY: name_byte_cmp stops at a NUL in either argument.
        unsafe { (a.add(i).read(), b.add(i).read()) }
    })
}

// Scan-owned fcinfo carrier: per-tuple sk_func calls rewrite collation + args
// in place — never function_call2_coll's fresh 56B frame per tuple.
pub struct OrderProcFrame {
    fcinfo: LocalFcinfo<2>,
    /// D4560: the text order proc's collations resolved in this frame (an insertion's descent, a scan's binary
    /// searches): (collation, whether it sorts as C), the two most recent. A cache: a key with more collations than two
    /// resolves again on a miss. `bttextcmp` per compare resolved it through the fmgr frame, the proc scratch's
    /// thread-local and `pg_newlocale_from_collation` each time.
    text_coll: [Option<(::types_core::Oid, bool)>; 2],
}

/// D4560 A/B switch: `PGRUST_BT_INSERT_FAST=0` turns the resolved-once btree insert paths off (the text compare's
/// collation resolve, the target block read through the relation's smgr handle); default on. Read once per process.
pub(crate) fn insert_fast() -> bool {
    use core::sync::atomic::{AtomicU8, Ordering::Relaxed};
    static MODE: AtomicU8 = AtomicU8::new(0);
    match MODE.load(Relaxed) {
        1 => true,
        2 => false,
        _ => {
            let on = !std::env::var("PGRUST_BT_INSERT_FAST").is_ok_and(|v| v.trim() == "0");
            MODE.store(if on { 1 } else { 2 }, Relaxed);
            on
        }
    }
}

impl OrderProcFrame {
    #[inline]
    pub fn new() -> Self {
        OrderProcFrame {
            fcinfo: LocalFcinfo::<2>::new(0),
            text_coll: [None; 2],
        }
    }

    /// D4560: whether `collid` sorts as C (`varlena::collation_sorts_as_c`), resolved at the frame's first text
    /// compare under it (and again after two other collations displaced it).
    #[inline]
    fn text_sorts_as_c(&mut self, collid: ::types_core::Oid) -> bool {
        match self.text_coll {
            [Some((c, v)), _] if c == collid => v,
            [_, Some((c, v))] if c == collid => v,
            _ => {
                let v = ::varlena::collation_sorts_as_c(collid);
                self.text_coll = [Some((collid, v)), self.text_coll[0]];
                v
            }
        }
    }

    #[inline]
    fn call(&mut self, key: &mut ScanKeyData, left: Datum, right: Datum) -> PgResult<Datum> {
        let fcinfo = &mut self.fcinfo;
        with_proc_scratch(|mcx| {
            fcinfo.rearm(key.sk_collation);
            // SAFETY: the scratch borrow spans this whole call; reset happens
            // only on the next outermost acquisition.
            unsafe { fcinfo.set_result_mcx(mcx) };
            fcinfo.set_arg(0, left);
            fcinfo.set_arg(1, right);
            let r = key.sk_func.invoke(fcinfo)?;
            if fcinfo.isnull {
                return Err(returned_null(key));
            }
            Ok(r)
        })
    }

    /// FunctionCall2Coll(&key->sk_func, …) returning int32 (BTORDER_PROC).
    /// Known-set procs dispatch as inlined kernels (rule 4; execexpr CmpOp
    /// precedent; CI cluster: 1.06x->0.96x instr); args are non-null here (strict;
    /// null keys peel off before the proc call).
    #[inline]
    pub fn cmp(&mut self, key: &mut ScanKeyData, left: Datum, right: Datum) -> PgResult<i32> {
        match key.sk_func.fn_oid {
            F_BTINT2CMP if key.sk_func.is_builtin_body(F_BTINT2CMP) => {
                Ok(::nbt_compare::btint2cmp(left.as_i16(), right.as_i16()))
            }
            351 => Ok(::nbt_compare::btint4cmp(left.as_i32(), right.as_i32())),
            842 => Ok(::nbt_compare::btint8cmp(left.as_i64(), right.as_i64())),
            356 => Ok(::nbt_compare::btoidcmp(left.as_oid(), right.as_oid())),
            F_BTNAMECMP if key.sk_collation == C_COLLATION_OID
                && key.sk_func.is_builtin_body(F_BTNAMECMP) =>
            {
                // SAFETY: non-null name_ops arguments for builtin btnamecmp.
                Ok(unsafe { name_cmp_c(left, right) })
            }
            // Inline images only: external/compressed keys take the generic
            // proc call, which detoasts (C's bttextcmp PG_GETARG_TEXT_PP).
            360 if (key.sk_collation == C_COLLATION_OID
                || key.sk_collation == POSIX_COLLATION_OID)
                && unsafe { inline_image(left) && inline_image(right) } =>
            {
                // SAFETY: text BTORDER args are live non-null (possibly
                // packed) varlenas for the duration of the compare.
                let (a, b) = unsafe {
                    (
                        PackedVarlena::from_ptr(left.as_usize() as *const u8),
                        PackedVarlena::from_ptr(right.as_usize() as *const u8),
                    )
                };
                Ok(::varlena::varstrfastcmp_c(a.data(), b.data()))
            }
            // D4560: any other collation, inline images: fc_bttextcmp's own body (bttextcmp over the images, which it
            // reads unpacked as here) without the fmgr frame, its collation's C-ness resolved once per frame.
            360 if insert_fast() && unsafe { inline_image(left) && inline_image(right) } => {
                // SAFETY: as the arm above.
                let (a, b) = unsafe {
                    (
                        PackedVarlena::from_ptr(left.as_usize() as *const u8),
                        PackedVarlena::from_ptr(right.as_usize() as *const u8),
                    )
                };
                if self.text_sorts_as_c(key.sk_collation) {
                    Ok(::varlena::varstrfastcmp_c(a.data(), b.data()))
                } else {
                    ::varlena::bttextcmp(a.data(), b.data(), key.sk_collation)
                }
            }
            // numeric_cmp: the generic proc frame is mcx-less and short args
            // detoast-expand; the kernel realigns on the stack instead.
            1769 if unsafe { inline_image(left) && inline_image(right) } => {
                // SAFETY: numeric BTORDER args are live non-null (possibly
                // packed) varlenas for the duration of the compare.
                let (a, b) = unsafe {
                    (
                        PackedVarlena::from_ptr(left.as_usize() as *const u8),
                        PackedVarlena::from_ptr(right.as_usize() as *const u8),
                    )
                };
                Ok(::adt_numeric::sortsupport::numeric_fast_cmp(
                    a.data(),
                    b.data(),
                ))
            }
            _ => Ok(self.call(key, left, right)?.as_i32()),
        }
    }

    /// FunctionCall2Coll(&key->sk_func, …) returning bool (operator proc).
    /// D3652 P10: the by-value equality procs of the catalog scan keys (oideq, int4eq, int2eq, chareq, booleq; int8eq)
    /// dispatch as inline compares, as `cmp` does for the order procs; their C bodies are exactly these compares,
    /// collation-blind and strict (both args are non-null here: null keys and null tuple values peel off first).
    #[inline]
    pub fn test(&mut self, key: &mut ScanKeyData, left: Datum, right: Datum) -> PgResult<bool> {
        match key.sk_func.fn_oid {
            ::types_core::fmgr::F_OIDEQ => Ok(left.as_oid() == right.as_oid()),
            ::types_core::fmgr::F_INT4EQ => Ok(left.as_i32() == right.as_i32()),
            ::types_core::fmgr::F_INT2EQ => Ok(left.as_i16() == right.as_i16()),
            ::types_core::fmgr::F_INT2GT if key.sk_func.is_builtin_body(::types_core::fmgr::F_INT2GT) => {
                Ok(left.as_i16() > right.as_i16())
            }
            ::types_core::fmgr::F_CHAREQ => Ok(left.as_char() == right.as_char()),
            ::types_core::fmgr::F_BOOLEQ => Ok(left.as_bool() == right.as_bool()),
            F_INT8EQ => Ok(left.as_i64() == right.as_i64()),
            ::types_core::fmgr::F_NAMEEQ if key.sk_collation == C_COLLATION_OID
                && key.sk_func.is_builtin_body(::types_core::fmgr::F_NAMEEQ) =>
            {
                // SAFETY: non-null name_ops arguments for builtin nameeq.
                Ok(unsafe { name_cmp_c(left, right) } == 0)
            }
            _ => Ok(self.call(key, left, right)?.as_bool()),
        }
    }

    /// FunctionCall2Coll(orderproc, …) returning int32 — the so->orderProcs
    /// form used by array binary searches; same known-set dispatch as `cmp`.
    #[inline]
    pub fn cmp_proc(
        &mut self,
        proc: &mut ::types_fmgr::FmgrInfo,
        collation: ::types_core::Oid,
        left: Datum,
        right: Datum,
    ) -> PgResult<i32> {
        match proc.fn_oid {
            351 => Ok(::nbt_compare::btint4cmp(left.as_i32(), right.as_i32())),
            842 => Ok(::nbt_compare::btint8cmp(left.as_i64(), right.as_i64())),
            356 => Ok(::nbt_compare::btoidcmp(left.as_oid(), right.as_oid())),
            360 if (collation == C_COLLATION_OID || collation == POSIX_COLLATION_OID)
                && unsafe { inline_image(left) && inline_image(right) } =>
            {
                // SAFETY: text BTORDER args are live non-null (possibly
                // packed) varlenas for the duration of the compare.
                let (a, b) = unsafe {
                    (
                        PackedVarlena::from_ptr(left.as_usize() as *const u8),
                        PackedVarlena::from_ptr(right.as_usize() as *const u8),
                    )
                };
                Ok(::varlena::varstrfastcmp_c(a.data(), b.data()))
            }
            1769 if unsafe { inline_image(left) && inline_image(right) } => {
                // SAFETY: as `cmp`'s numeric arm.
                let (a, b) = unsafe {
                    (
                        PackedVarlena::from_ptr(left.as_usize() as *const u8),
                        PackedVarlena::from_ptr(right.as_usize() as *const u8),
                    )
                };
                Ok(::adt_numeric::sortsupport::numeric_fast_cmp(
                    a.data(),
                    b.data(),
                ))
            }
            _ => {
                let fcinfo = &mut self.fcinfo;
                with_proc_scratch(|mcx| {
                    fcinfo.rearm(collation);
                    // SAFETY: as `call` — the scratch borrow spans the invoke.
                    unsafe { fcinfo.set_result_mcx(mcx) };
                    fcinfo.set_arg(0, left);
                    fcinfo.set_arg(1, right);
                    let r = proc.invoke(fcinfo)?;
                    if fcinfo.isnull {
                        return Err(proc_returned_null(proc.fn_oid));
                    }
                    Ok(r.as_i32())
                })
            }
        }
    }
}

thread_local! {
    static PROC_SCRATCH: core::cell::RefCell<::mcx::MemoryContext> =
        core::cell::RefCell::new(::mcx::MemoryContext::new_wholesale("btproc scratch"));
}

// Detoast/deserialize scratch for the generic proc arm (C detoasts into the
// caller's current context; the compare's by-value result never escapes).
// Reset per outermost acquisition; the borrow spans the invoke, so re-entry
// (a cmp proc whose catalog lookup runs a nested index scan) sees the cell
// busy and takes a fresh short-lived context instead of resetting the
// outer's live copies.
pub(crate) fn with_proc_scratch<R>(
    f: impl for<'s> FnOnce(::mcx::Mcx<'s>) -> PgResult<R>,
) -> PgResult<R> {
    PROC_SCRATCH.with(|cell| match cell.try_borrow_mut() {
        Ok(mut ctx) => {
            ctx.reset();
            f(ctx.mcx())
        }
        Err(_) => {
            let ctx = ::mcx::MemoryContext::new_wholesale("btproc scratch (reentrant)");
            f(ctx.mcx())
        }
    })
}

#[track_caller]
#[cold]
#[inline(never)]
fn proc_returned_null(fn_oid: ::types_core::Oid) -> Box<PgError> {
    Box::new(PgError::error(format!("function {fn_oid} returned NULL")))
}

/// # Safety: `d` is a non-null varlena datum with a readable header byte.
#[inline]
unsafe fn inline_image(d: Datum) -> bool {
    let p = d.as_usize() as *const u8;
    // SAFETY: forwarded caller contract.
    unsafe {
        ::types_tuple::varatt::varatt_is_1b(p) && !::types_tuple::varatt::varatt_is_1b_e(p)
            || ::types_tuple::varatt::varatt_is_4b_u(p)
    }
}

#[track_caller]
#[cold]
#[inline(never)]
fn returned_null(key: &ScanKeyData) -> Box<PgError> {
    Box::new(PgError::error(format!(
        "function {} returned NULL",
        key.sk_func.fn_oid
    )))
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use ::types_core::fmgr::{F_INT2GT, F_NAMEEQ};
    use ::types_core::{InvalidOid, Oid};

    fn key(oid: Oid) -> ScanKeyData {
        let mut sk = ScanKeyData::empty();
        sk.sk_func = ::fmgr_core::fmgr_info(oid).unwrap();
        assert!(sk.sk_func.is_builtin_body(oid));
        sk.sk_collation = C_COLLATION_OID;
        sk
    }

    #[test]
    fn name_keys_respect_short_buffers_and_the_full_probe_width() {
        const N: usize = ::types_core::NAMEDATALEN as usize;
        let mut frame = OrderProcFrame::new();
        let mut cmp = key(F_BTNAMECMP);
        let mut eq = key(F_NAMEEQ);
        let mut check = |a: &[u8], b: &[u8]| {
            assert!([a, b].iter().all(|s| s.len() >= N || s.contains(&0)));
            let x = Datum::from_usize(a.as_ptr() as usize);
            let y = Datum::from_usize(b.as_ptr() as usize);
            let expected = frame.call(&mut cmp, x, y).unwrap().as_i32();
            let equal = frame.call(&mut eq, x, y).unwrap().as_bool();
            // Checked slices catch any request beyond a short key's NUL.
            assert_eq!(name_byte_cmp(|i| (a[i], b[i])), expected);
            assert_eq!(frame.cmp(&mut cmp, x, y).unwrap(), expected);
            assert_eq!(frame.test(&mut eq, x, y).unwrap(), equal);
            expected
        };

        for len in 0..N {
            let mut padded = [b'x'; N];
            padded[len] = 0;
            let short = &padded[..=len];
            let mut other = padded;
            other[len + 1..].fill(0xff);
            assert_eq!(check(short, &other), 0);
            assert_eq!(check(&other, short), 0);
            // At N - 1 this distinguishes a stored name from an uncut N-byte probe.
            assert_eq!(check(short, &[b'x'; N]), -120);
            assert_eq!(check(&[b'x'; N], short), 120);
        }
        let mut overlong = [255; N + 1];
        overlong[N] = 0;
        assert_eq!(check(&[255; N], &overlong), 0);
        assert_eq!(check(&[255; N + 1], &overlong), 0);
        assert_eq!(check(&[0; 1], &[255, 0]), -255);
        assert_eq!(check(b"ab\0", b"abc\0"), -99);
        assert_eq!(check("я\0".as_bytes(), "ю\0".as_bytes()), 1);
    }

    #[test]
    fn int2_keys_compare_signed_values_without_truncating_the_difference() {
        let mut frame = OrderProcFrame::new();
        let mut cmp = key(F_BTINT2CMP);
        let mut gt = key(F_INT2GT);
        for a in [i16::MIN, -1, 0, i16::MAX] {
            for b in [i16::MIN, -1, 0, i16::MAX] {
                let (x, y) = (Datum::from_i16(a), Datum::from_i16(b));
                assert_eq!(frame.cmp(&mut cmp, x, y).unwrap(), i32::from(a) - i32::from(b));
                assert_eq!(frame.test(&mut gt, x, y).unwrap(), a > b);
            }
        }
    }

    #[test]
    fn key_dispatch_respects_callback_identity_and_only_inlines_c_names() {
        use ::types_fmgr::{FmgrInfo, FnKind, FunctionCallInfoBaseData};
        fn fail(_: Option<&mut FmgrInfo>, _: &mut FunctionCallInfoBaseData) -> PgResult<Datum> {
            Err(Box::new(PgError::error("comparison callback")))
        }

        let mut frame = OrderProcFrame::new();
        for oid in [F_BTNAMECMP, F_NAMEEQ, F_BTINT2CMP, F_INT2GT] {
            let is_name = oid == F_BTNAMECMP || oid == F_NAMEEQ;
            let (x, y) = if is_name {
                let a = Datum::from_usize(b"a\0".as_ptr() as usize);
                let b = Datum::from_usize(b"c\0".as_ptr() as usize);
                (a, b)
            } else {
                (Datum::from_i16(-1), Datum::from_i16(0))
            };
            let mut sk = key(oid);
            let mut invoke = |sk: &mut ScanKeyData| {
                if oid == F_BTNAMECMP || oid == F_BTINT2CMP {
                    frame.cmp(sk, x, y).unwrap_err()
                } else {
                    frame.test(sk, x, y).unwrap_err()
                }
            };
            if is_name {
                sk.sk_collation = InvalidOid;
                let expected = OrderProcFrame::new().call(&mut sk, x, y).unwrap_err();
                let actual = invoke(&mut sk);
                assert_eq!(actual.sqlstate(), expected.sqlstate());
                assert_eq!(actual.message(), expected.message());
            }
            sk.sk_func = FmgrInfo::new(fail, oid, 2, true, false);
            sk.sk_collation = C_COLLATION_OID;
            for (kind, body) in [
                (FnKind::Direct, InvalidOid),
                (FnKind::SecurityDefiner, oid),
                (FnKind::Builtin, oid + 1),
            ] {
                sk.sk_func.set_resolution(kind, body);
                assert_eq!(invoke(&mut sk).message(), "comparison callback");
            }
            if is_name {
                sk.sk_func.set_resolution(FnKind::Builtin, oid);
                for coll in [POSIX_COLLATION_OID, ::types_core::catalog::DEFAULT_COLLATION_OID] {
                    sk.sk_collation = coll;
                    assert_eq!(invoke(&mut sk).message(), "comparison callback");
                }
            }
        }
    }
}
