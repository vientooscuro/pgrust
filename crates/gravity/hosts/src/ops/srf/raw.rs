//! `ops::srf`'s raw reads in hosts (PLAN-v5 §3.2 R6 / R7): the `unsafe` the store reader (store.rs `ScanStore`, H-c / H-d /
//! H-e) needs, each a named function with its SAFETY text: the window's words, the node's lifetimes over its executor
//! state, the store's rows, a by-reference value's copy and the head's three entries. Moved unchanged from store.rs and
//! store_row.rs (construct bundle srf-04).
#![allow(unsafe_code)]
use executils::EStateData;
use gravity_abi::Ctx;
use mcx::Mcx;
use nodefunctionscan::exec_init_function_scan;
use nodenamedtuplestorescan::exec_init_named_tuplestore_scan;
use nodetablefuncscan::exec_init_table_func_scan;
use tuplestore::Tuplestore;
use types_error::PgResult;
use types_nodes::bitmapset::Bitmapset;
use types_nodes::plannodes::{FunctionScan, PlannedStmt};
use types_nodes::Node;
use types_portal::{ParamListHandle, QueryEnvHandle};
use types_slot::EXEC_FLAG_REWIND;
use types_tuple::varatt;

use crate::ops::srf::store::{win_valid, ScanStore, Store, StoreHead, WIN_N, WIN_VALUES};
use crate::ops::srf::store_row::Fixed;

/// Row count `n` into the window's `WIN_N` word (store.rs `ScanStore::batch`).
pub(super) fn put_count(win: *mut u8, n: usize) {
    // SAFETY: the window holds `win_bytes(natts, max)` bytes.
    unsafe { win.add(WIN_N).cast::<u64>().write(n as u64) };
}

/// A changed rewind's chgParam `set` at the node's lifetime for its rescan (store.rs `ScanStore::rewind`).
pub(super) fn chg_param<'s, 'm: 's>(set: &'s Bitmapset<'_>) -> &'s Bitmapset<'m> {
    // SAFETY: `set`'s words live in `chgcx`, reset only at the next changed rewind; the rescan only reads it.
    unsafe { &*(set as *const Bitmapset<'_>).cast::<Bitmapset<'_>>() }
}

/// The execution's statement, parameters and query environment into the store's fresh executor state (store.rs
/// `Run::start`).
pub(super) fn bind(es: &mut EStateData<'_>, pstmt: &'static PlannedStmt<'static>, params: ParamListHandle, query_env: QueryEnvHandle) {
    // SAFETY: the `'static` plan outlives this statement-lived state (`querydesc::shorten_pstmt`'s narrowing, as
    // prune.rs `over_state`); the parameters and the environment outlive the execution (their registrants').
    es.es_plannedstmt = Some(unsafe { &*(pstmt as *const PlannedStmt<'static>).cast::<PlannedStmt<'_>>() });
    es.es_param_list_info = (!params.is_null()).then(|| unsafe { types_portal::params::resolve(params) });
    // D2834: a PL list's slot left to evaluation time is its owner's fetch's, as execMain's start takes it
    es.es_param_fetch = types_portal::params::fetch_hook(params);
    es.es_queryEnv = (!query_env.is_null()).then(|| unsafe { queryenvironment::hold::resolve(query_env) });
}

/// The node's `ExecInit*` over executor state `es` (store.rs `Run::start`): `bare`'s copy when it made one, else the
/// plan's FunctionScan, TableFuncScan or NamedTuplestoreScan.
pub(super) fn init<'m>(mcx: Mcx<'m>, es: &mut EStateData<'m>, plan: Node<'static>, bare: Option<&'m FunctionScan<'m>>) -> PgResult<Box<dyn Store<'static>>> {
    let node: Box<dyn Store<'_> + '_> = unsafe {
        if let Some(b) = bare {
            Box::new(exec_init_function_scan(mcx, b, es, EXEC_FLAG_REWIND)?) // alloc: Exec
        } else if let Some(f) = plan.as_function_scan() {
            Box::new(exec_init_function_scan(mcx, &*(f as *const FunctionScan<'static>).cast(), es, EXEC_FLAG_REWIND)?) // alloc: Exec
        } else if let Some(t) = plan.as_table_func_scan() {
            Box::new(exec_init_table_func_scan(mcx, &*(t as *const types_nodes::plannodes::TableFuncScan<'static>).cast(), es)?) // alloc: Exec
        } else {
            let n = plan.as_named_tuplestore_scan().expect("ScanStore::new admits three kinds");
            Box::new(exec_init_named_tuplestore_scan(mcx, &*(n as *const types_nodes::plannodes::NamedTuplestoreScan<'static>).cast(), es, EXEC_FLAG_REWIND)?) // alloc: Exec
        }
    };
    // SAFETY: the node's data lives in the state's query context, which outlives it (`Drop for Run`).
    Ok(unsafe { core::mem::transmute::<Box<dyn Store<'_> + '_>, Box<dyn Store<'static>>>(node) })
}

/// The node at the executor state's lifetime for one call (store.rs `Run::with`).
pub(super) fn narrow<'s, 'a>(node: &'s mut (dyn Store<'static> + 's)) -> &'s mut (dyn Store<'a> + 's) {
    // SAFETY: the node lives in this state (`start`); the lifetime narrows to the call.
    unsafe { core::mem::transmute::<&mut dyn Store<'static>, &mut (dyn Store<'_> + '_)>(node) }
}

/// The window's validity bitmaps (`natts * max / 64` words after the values) cleared; their address (store.rs `Run::pull`).
pub(super) fn clear_valid(win: *mut u8, natts: usize, max: usize) -> *mut u64 {
    // SAFETY: the bitmaps are `natts * max / 64` words inside the window.
    let valid = unsafe { win.add(win_valid(natts, max)) } as *mut u64;
    unsafe { core::ptr::write_bytes(valid, 0, natts * max / 64) };
    valid
}

/// The node's store behind `s` (store.rs `Run::pull`, `Store::rows`).
pub(super) fn store_of<'a>(s: *mut Tuplestore) -> &'a mut Tuplestore {
    // SAFETY: `rows` is the node's store, which only its rescan and end (never inside a pull) end or move.
    unsafe { &mut *s }
}

/// Column `c` of row `n` into the window: datum `v` and its NOT NULL bit (store.rs `Run::pull`).
pub(super) fn put(win: *mut u8, valid: *mut u64, max: usize, c: usize, n: usize, v: u64) {
    // SAFETY: column c row n is inside the window (c < natts, n < max).
    unsafe {
        win.add(WIN_VALUES + (c * max + n) * 8).cast::<u64>().write(v);
        *valid.add(c * max / 64 + n / 64) |= 1 << (n % 64);
    }
}

impl Fixed {
    /// The slot's minimal tuple deformed straight into row `n` of the window when it holds no NULL (store_row.rs `Fixed`;
    /// store.rs `Run::pull`).
    pub(crate) fn deform(&self, slot: &types_slot::SlotData<'_>, win: *mut u8, valid: *mut u64, max: usize, n: usize, need: u64) -> bool {
        // SAFETY: `win` / `valid` are the window of `max` rows and `natts = cols.len()` columns; `n < max` (the reader's
        // window, store.rs `Run::pull`); the slot holds the store's tuple until the next get.
        unsafe {
            let types_slot::SlotData::Minimal(m) = slot else { return false };
            let Some(p) = m.mintuple else { return false };
            let t = p.as_ref();
            let Some(body) = (t.t_hoff as usize).checked_sub(types_tuple::MINIMAL_TUPLE_OFFSET) else { return false };
            if t.t_infomask & types_tuple::HEAP_HASNULL != 0 || (t.natts() as usize) < self.cols.len() || (t.t_len as usize) < body + self.end {
                return false;
            }
            let tp = p.as_ptr().cast::<u8>().add(body);
            // bounded("key-columns: one cell per column of the scan's row, at most MaxTupleAttributeNumber (1664) columns")
            for (c, &(off, len)) in self.cols.iter().enumerate().filter(|&(c, _)| c >= 64 || need >> c & 1 != 0) {
                let v = types_tuple::tupmacs::fetch_att(tp.add(off), true, len as i32).as_usize() as u64;
                win.add(WIN_VALUES + (c * max + n) * 8).cast::<u64>().write(v);
                *valid.add(c * max / 64 + n / 64) |= 1 << (n % 64);
            }
            true
        }
    }
}

/// Only self-contained numeric constants can be copied by image past
/// the end of the plan pin. External images include indirect pointers.
pub(super) fn copy_inline_numeric(mcx: Mcx<'_>, value: datum::Datum) -> PgResult<Option<datum::Datum>> {
    let p = value.as_usize() as *const u8;
    // SAFETY: the caller checked a non-null numeric Const with length -1.
    // Its cached plan is pinned for the duration of this read.
    if p.is_null() || unsafe { types_tuple::varatt::varatt_is_1b_e(p) } {
        return Ok(None);
    }
    Ok(Some(datum::Datum::from_u64(copy(mcx, p, -1)?)))
}

/// A by-reference datum's bytes in the reader's region (a varlena whole, toast pointer included; a cstring with its NUL).
pub(super) fn copy(mcx: Mcx<'_>, p: *const u8, attlen: i16) -> PgResult<u64> {
    // SAFETY: `p` is a live datum of the column's type in the slot; `d` holds `n` bytes (8-aligned: `alloc_bytes`).
    unsafe {
        let n = match attlen {
            -1 => varatt::varsize_any(p),
            -2 => core::ffi::CStr::from_ptr(p.cast()).to_bytes_with_nul().len(),
            l => l as usize,
        };
        let d = mcx.alloc_bytes(n)?.as_ptr();
        core::ptr::copy_nonoverlapping(p, d, n);
        Ok(d as u64)
    }
}

pub(super) unsafe fn batch_of(h: *mut StoreHead, _ctx: *mut Ctx, ptr: u32, max: u32, natts: u32, need: u64) -> Result<u64, ()> {
    (*(h as *mut ScanStore)).batch(ptr, max, natts, need).map_err(gravity_fn::stash_error)
}

pub(super) unsafe fn rewind_of(h: *mut StoreHead, _ctx: *mut Ctx, ptr: u32) -> Result<(), ()> {
    (*(h as *mut ScanStore)).rewind(ptr).map_err(gravity_fn::stash_error)
}

pub(super) unsafe fn param_of(h: *mut StoreHead, _ctx: *mut Ctx, id: u32, value: u64, flags: u64, changed: bool) -> Result<(), ()> {
    (*(h as *mut ScanStore)).param(id, value, flags, changed).map_err(gravity_fn::stash_error)
}

/// Only inspect expanded or plain array headers. Toasted and short values
/// keep their normal detoast and validation path.
pub(super) fn empty_array(value: datum::Datum, element: u32) -> bool {
    // SAFETY: the caller resolved the argument of unnest(anyarray) to a live
    // non-null parameter of its planned type. No pointer escapes this read.
    unsafe {
        if let Some(h) = arrayfuncs::expanded_array(value) {
            return (*h).ndims == 0 && (*h).element_type == element;
        }
        let p = value.as_u64() as *const u8;
        if *p & 3 != 0 || arrayfuncs::arr_size(core::slice::from_raw_parts(p, 4)) != 16 {
            return false;
        }
        let header = core::slice::from_raw_parts(p, 16);
        arrayfuncs::arr_ndim(header) == 0 && arrayfuncs::arr_elemtype(header) == element
    }
}

/// A short inline JSON array. The first word includes all the
/// type bits, so JSONB scalars are not singletons. Element decoding stays
/// with the original jsonb_to_recordset, including non-object errors.
pub(super) fn small_jsonb_array(value: datum::Datum) -> Option<usize> {
    use types_tuple::varatt;
    const JB_FARRAY: u32 = 0x4000_0000;
    let p = value.as_u64() as *const u8;
    // SAFETY: the non-null JSONB parameter owns this image through the
    // fetch. Read only the root of an inline, uncompressed, sized datum.
    unsafe {
        if p.is_null() || varatt::varatt_is_1b_e(p) {
            return None;
        }
        let offset = if varatt::varatt_is_1b(p) {
            1
        } else if varatt::varatt_is_4b_u(p) {
            4
        } else {
            return None;
        };
        let len = varatt::varsize_any(p).checked_sub(offset)?;
        if len < 4 {
            return None;
        }
        match p.add(offset).cast::<u32>().read_unaligned() {
            JB_FARRAY if len == 4 => Some(0),
            x => {
                let n = x.checked_sub(JB_FARRAY)? as usize;
                ((1..=super::recordset::MAX_ROWS).contains(&n) && len >= 4 + n * 4).then_some(n)
            }
        }
    }
}

/// Keep the aligned image (including an unpacked short varlena) inside
/// the fetch. The returned built-in values contain no borrowed data.
pub(super) fn jsonb_rows<const N: usize>(
    mcx: Mcx<'_>,
    value: datum::Datum,
    desc: &types_tuple::TupleDescData<'_>,
    rows: &mut [([datum::Datum; N], [bool; N])],
) -> PgResult<()> {
    // SAFETY: the checked non-null jsonb parameter is pinned for the entire
    // fetch. Its scratch context ends before that parameter can change.
    let image = unsafe { adt_jsonb::builtins::jsonb_payload_from_datum(mcx, value)? };
    adt_jsonb::populate::jsonb_to_recordset_rows(mcx, image.as_bytes(), desc, rows)
}

/// Borrow the live parameter's non-null, one-dimensional composite elements.
/// Both a flat image and any expanded elements remain owned by the SPI parameter.
pub(super) fn composites(value: datum::Datum, element: u32, output: &mut [datum::Datum]) -> Option<usize> {
    fn flat(img: &[u8], element: u32, output: &mut [datum::Datum]) -> Option<usize> {
        if img.len() < 24
            || img[0] & 3 != 0
            || arrayfuncs::arr_elemtype(img) != element
            || arrayfuncs::arr_ndim(img) != 1
            || arrayfuncs::arr_hasnull(img)
        {
            return None;
        }
        let n = usize::try_from(arrayfuncs::arr_dim(img, 0)).ok().filter(|&n| n > 0)?;
        let mut off = arrayfuncs::arr_data_offset(img);
        for out in output.get_mut(..n)? {
            let item = img.get(off..)?;
            if item.len() < 4 || item[0] & 3 != 0 {
                return None;
            }
            let size = arrayfuncs::arr_size(item);
            if size < core::mem::size_of::<types_tuple::HeapTupleHeaderData>() || size > item.len() {
                return None;
            }
            *out = datum::Datum::from_u64(item.as_ptr() as u64);
            // A named composite has double alignment, checked by the caller.
            off = off.checked_add(size)?.checked_next_multiple_of(8)?;
        }
        Some(n)
    }
    // SAFETY: the caller checked the non-null argument to unnest(anyarray)
    // against the live parameter and the named, composite whole-row Var.
    unsafe {
        if let Some(p) = arrayfuncs::expanded_array(value) {
            let h = &*p;
            if h.ndims != 1 || h.element_type != element || h.typlen != -1 || h.typbyval || h.typalign != b'd' {
                return None;
            }
            let n = usize::try_from(h.dims[0]).ok().filter(|&n| n > 0 && n <= output.len())?;
            if let Some((items, nulls)) = h.dvalues() {
                if nulls.is_some_and(|v| v.get(..n).is_none_or(|flags| flags.iter().any(|&b| b))) {
                    return None;
                }
                output[..n].copy_from_slice(items.get(..n)?);
                return Some(n);
            }
            return flat(h.fvalue()?, element, output).filter(|&len| len == n);
        }
        let p = value.as_u64() as *const u8;
        if p.is_null() || *p & 3 != 0 {
            return None;
        }
        let len = arrayfuncs::arr_size(core::slice::from_raw_parts(p, 4));
        flat(core::slice::from_raw_parts(p, len), element, output)
    }
}

pub(super) fn read_composite(
    item: datum::Datum,
    desc: &types_tuple::TupleDescData<'_>,
    values: &mut [datum::Datum],
    nulls: &mut [bool],
) -> bool {
    use types_tuple::{HeapTupleData, HeapTupleHeaderData, ItemPointerData};
    // SAFETY: item comes from composites. Only a full aligned image
    // with the current type and attribute count is handed to heap_deform_tuple.
    let p = item.as_u64() as *const u8;
    unsafe {
        if p.is_null() || *p & 3 != 0 || !p.cast::<HeapTupleHeaderData>().is_aligned() {
            return false;
        }
        let len = types_tuple::varatt::varsize_any(p);
        if len < core::mem::size_of::<HeapTupleHeaderData>() || len > 8192 {
            return false;
        }
        let hdr = &*p.cast::<HeapTupleHeaderData>();
        if hdr.type_id() != desc.tdtypeid || hdr.natts() as i32 != desc.natts || hdr.typmod() != desc.tdtypmod {
            return false;
        }
        let row = HeapTupleData::from_raw_parts(p, hdr.datum_length(), ItemPointerData::invalid(), 0);
        types_tuple::heap_deform_tuple(&row, desc, values, nulls);
    }
    true
}
