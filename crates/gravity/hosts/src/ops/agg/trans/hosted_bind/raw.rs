//! FmgrInfo expression descriptors and by-reference values in the arena's init context.
#![allow(unsafe_code)]
use datum::Datum;
use types_core::fmgr::{AggFnArgTypes, FnExprErased};
use types_core::Oid;
use types_error::PgResult;

/// `types` as `'static`. memsig E-pub t3: the slice is in the arena's init context (`AggArena.keep`), which drops after
/// the arena's slots (declared after `slots`; in `AggArena::new`, a local declared before them), so it outlives every
/// FmgrInfo of the slots' calls reading it.
pub(super) fn static_oids(types: &[Oid]) -> &'static [Oid] {
    // SAFETY: the caller's contract above: the slice lives in the arena's init context as long as the FmgrInfo reading it.
    unsafe { &*(types as *const [Oid]) }
}

/// The descriptor shares the lifetime of its argument types in `AggArena.keep`.
pub(super) fn fn_expr(carrier: &AggFnArgTypes) -> FnExprErased {
    // SAFETY: the arena drops its slots and their FmgrInfo before the init context.
    unsafe { FnExprErased::from_node_ref(carrier) }
}

/// execexpr's datumCopy (GetAggInitVal's) of the non-NULL by-reference datum `v` of length `len` into `mcx`. The caller
/// passes a live datum: an input function's result while its FmgrInfo lives (D1280), or a constant of the live plan.
pub(super) fn datum_copy(mcx: mcx::Mcx<'_>, v: Datum, len: i16) -> PgResult<Datum> {
    // SAFETY: the caller's contract above.
    unsafe { execexpr::agg_datum_copy(mcx, v, len) }
}
