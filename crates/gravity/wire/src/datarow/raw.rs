//! The DataRow writer's unsafe steps (rule R6, the module's raw home): the varlena payload reads of the fast text and
//! numeric paths, the block framers' raw stores, the node's two held contexts, and the output / send function results
//! read as the cstring / bytea images their contracts promise.
#![allow(unsafe_code)]

use core::ffi::CStr;

use super::*;

/// The payload of a plain inline varlena at `p` (`siphash::varlena`'s decode: the 1-byte header, else the 4-byte header when its compressed bit is clear); None for an external or compressed image.
/// # Safety — `p` is a live varlena image.
#[inline]
pub(super) unsafe fn text_payload(p: *const u8) -> Option<(*const u8, usize)> {
    let b0 = *p;
    if b0 & 1 == 1 {
        if b0 == 1 {
            return None;
        }
        return Some((p.add(1), (b0 >> 1) as usize - 1));
    }
    let w = p.cast::<u32>().read_unaligned();
    if w & 2 != 0 {
        return None;
    }
    Some((p.add(4), (w >> 2) as usize - 4))
}

/// The payload of the plain inline varlena at `p` as a slice (`text_payload`); None for an external or compressed image.
/// # Safety — `p` is a live varlena image.
#[inline]
pub(super) unsafe fn payload<'a>(p: *const u8) -> Option<&'a [u8]> {
    let (d, n) = text_payload(p)?;
    Some(core::slice::from_raw_parts(d, n))
}

/// The inline bytes of a non-null FAST_TEXT value when no conversion is needed.
#[inline]
pub(super) fn put_inline_text(buf: &mut StringInfo<'_>, v: u64) -> PgResult<bool> {
    // SAFETY: the datum is a live varlena for the duration of the row send.
    let Some(s) = (unsafe { payload(v as usize as *const u8) }) else { return Ok(false) };
    if s.contains(&0) {
        return Ok(false); // retain the output function's cstring semantics
    }
    pq_sendint32(buf, s.len() as u32)?;
    buf.append_bytes_nt(s)?;
    Ok(true)
}

/// The resolved renderer reads DateStyle and TimeZone when called, not at Bind.
pub(super) fn put_byval_text(buf: &mut StringInfo<'_>, into: &types_fmgr::OutInto, attr: Datum) -> PgResult<bool> {
    let Some(bound) = (into.bound)(attr) else { return Ok(false) };
    let at = buf.len();
    // The actual text may still fit when its upper bound would exceed the row limit.
    if bound >= mcx::MAX_ALLOC_SIZE.saturating_sub(at + 4) {
        return Ok(false);
    }
    pq_sendint32(buf, 0)?;
    let mut rendered = Ok(0);
    buf.append_written(bound, |dst| {
        // SAFETY: append_written reserves bound bytes. Initialize them before a
        // renderer borrows the destination as a fixed-size date or time buffer.
        rendered = unsafe {
            dst.write_bytes(0, bound);
            (into.render)(attr, dst)
        };
        rendered.as_ref().copied().unwrap_or(0)
    })?;
    buf.overwrite_fixed(at, (rendered? as u32).to_be_bytes());
    Ok(true)
}

/// Render the builtin jsonb_out payload directly after its DataRow length.
pub(super) fn put_jsonb_text(buf: &mut StringInfo<'_>, out: Mcx<'_>, attr: Datum) -> PgResult<bool> {
    // SAFETY: the row owns a live non-null jsonb image until rendering is
    // complete. The builtin expands short images and detoasts as in jsonb_out.
    let image = unsafe { adt_jsonb::builtins::jsonb_payload_from_datum(out, attr) }?;
    let payload = image.as_bytes();
    let estimate = payload.len() + 4;
    let at = buf.len();
    // The serializer's initial reservation can exceed the actual text length.
    // Keep the separate output buffer if the estimate alone could hit the row limit.
    if estimate.max(64) >= mcx::MAX_ALLOC_SIZE.saturating_sub(at + 4) {
        return Ok(false);
    }
    pq_sendint32(buf, 0)?;
    adt_jsonb::io::jsonb_to_cstring_into(out, buf, payload, estimate)?;
    let len = (buf.len() - at - 4) as u32;
    buf.overwrite_fixed(at, len.to_be_bytes());
    Ok(true)
}

/// The non-null numeric datum `v` of a row being sent, rendered into `out` when the fast path takes it (`put_numeric`).
#[inline]
pub(super) fn numeric_text(v: u64, out: &mut [u8]) -> Option<usize> {
    // SAFETY: a non-null numeric datum points at a live image.
    put_numeric(unsafe { payload(v as usize as *const u8) }?, out)
}

/// A text output function's result: its cstring's bytes.
#[inline]
pub(super) fn cstring_bytes<'a>(out: Datum) -> &'a [u8] {
    // SAFETY: text output fns return a NUL-terminated cstring datum (the contract C's DatumGetCString trusts).
    unsafe { CStr::from_ptr(out.as_usize() as *const core::ffi::c_char) }.to_bytes()
}

/// A send function's result as its bytea image.
#[inline]
pub(super) fn bytea_image<'a>(out: Datum) -> PackedVarlena<'a> {
    // SAFETY: send fns return an untoasted bytea image (C's DatumGetByteaP).
    unsafe { PackedVarlena::from_ptr(out.as_usize() as *const u8) }
}

/// `frame_rows` for a format with `FAST_TEXT` / `FAST_NUMERIC` columns: the block's frame bytes measured first (a text cell's payload length, a numeric's
/// `NUM_MAX`), then written; false when a text cell is compressed or external or a numeric cell is not the fast path's (the caller sends the block
/// row by row through the output function), `out` untouched.
pub fn frame_rows_text(out: &mut Vec<u8>, fmt: &WireFormat, values: &[u64], isnull: &[u8], rows: usize) -> bool {
    frame_variable::<false>(out, fmt, values, isnull, rows)
}

pub(super) fn frame_variable<const PAGE: bool>(out: &mut Vec<u8>, fmt: &WireFormat, values: &[u64], isnull: &[u8], rows: usize) -> bool {
    let natts = fmt.natts as usize;
    assert!(values.len() >= rows * natts && isnull.len() >= rows * natts);
    let mut total = 0usize;
    for r in 0..rows {
        total += 7;
        for i in 0..natts {
            let cell = r * natts + i;
            let kind = fmt.kinds[i];
            if isnull[cell] != 0 {
                total += 4;
            } else if kind == FAST_TEXT {
                // SAFETY: a non-null text datum of a pushed block points at a live image (the out region's copy).
                let Some((_, n)) = (unsafe { text_payload(values[cell] as usize as *const u8) }) else { return false };
                total += 4 + n;
            } else if kind == FAST_NUMERIC {
                // SAFETY: as a text cell's: a live numeric image.
                if unsafe { payload(values[cell] as usize as *const u8) }.and_then(num_head).is_none() {
                    return false;
                }
                total += 4 + NUM_MAX;
            } else {
                total += 4 + fast_max(kind);
            }
            // A page row keeps a small session frame. Reject a wide cell
            // before counting another or growing the reusable buffer.
            if PAGE && total > FRAME_KEEP {
                return false;
            }
        }
    }
    if PAGE {
        if out.try_reserve_exact(total.next_power_of_two()).is_err() { // alloc: Exec charged by WireNode::keep_frame
            return false;
        }
    } else {
        out.reserve(total); // alloc: Exec charged by the caller's charge on `out` (WireNode::send_rows: keep_frame fits frame_charge, the session's, to the frame; exec legs: the framed ChargedVec, its room reserved first)
    }
    let base = out.as_mut_ptr();
    let mut len = out.len();
    // The reserved tail is uninitialized and a narrow last field can
    // leave less room than the formatter's scratch slice.
    let mut text = [0u8; FAST_MAX];
    let mut numeric = [0u8; NUM_MAX];
    // SAFETY: every store lands within the reserved `total` bytes past `len`: a text cell writes exactly its measured payload, every other cell at most its kind's width.
    unsafe {
        for r in 0..rows {
            let start = len;
            *base.add(len) = PQMSG_DATA_ROW;
            len += 5;
            core::ptr::copy_nonoverlapping((natts as u16).to_be_bytes().as_ptr(), base.add(len), 2);
            len += 2;
            for i in 0..natts {
                let cell = r * natts + i;
                if *isnull.get_unchecked(cell) != 0 {
                    core::ptr::copy_nonoverlapping((-1i32).to_be_bytes().as_ptr(), base.add(len), 4);
                    len += 4;
                    continue;
                }
                let v = *values.get_unchecked(cell);
                let kind = *fmt.kinds.get_unchecked(i);
                let n = if kind == FAST_TEXT {
                    let (p, n) = text_payload(v as usize as *const u8).unwrap_unchecked();
                    core::ptr::copy_nonoverlapping(p, base.add(len + 4), n);
                    n
                } else if kind == FAST_NUMERIC {
                    let n = numeric_text(v, &mut numeric).expect("checked during measurement");
                    core::ptr::copy_nonoverlapping(numeric.as_ptr(), base.add(len + 4), n);
                    n
                } else {
                    let n = put_fast(kind, v, &mut text);
                    debug_assert!(n <= fast_max(kind));
                    core::ptr::copy_nonoverlapping(text.as_ptr(), base.add(len + 4), n);
                    n
                };
                core::ptr::copy_nonoverlapping((n as u32).to_be_bytes().as_ptr(), base.add(len), 4);
                len += 4 + n;
            }
            core::ptr::copy_nonoverlapping(((len - start - 1) as u32).to_be_bytes().as_ptr(), base.add(start + 1), 4);
        }
        out.set_len(len);
    }
    true
}

/// `rows` DataRow messages for `values` / `isnull` (row-major, `fmt.natts` per row) appended to `out`: byte for byte what `WireNode::send_row` writes
/// for text-format integer columns (`'D'`, the int32 length, the int16 column count, then `-1` or the digits' length and the digits). One reserve for
/// the block's worst case, then raw stores with no per-value capacity checks.
pub fn frame_rows(out: &mut Vec<u8>, fmt: &WireFormat, values: &[u64], isnull: &[u8], rows: usize) {
    let natts = fmt.natts as usize;
    assert!(values.len() >= rows * natts && isnull.len() >= rows * natts);
    debug_assert!(!fmt.kinds[..natts].iter().any(|k| matches!(*k, FAST_TEXT | FAST_NUMERIC)), "a text or numeric column frames through frame_rows_text");
    out.reserve(rows * frame_row_max(fmt)); // alloc: Exec charged by the caller's charge on `out` (WireNode::send_rows: keep_frame fits frame_charge, the session's, to the frame; exec legs: the framed ChargedVec, its room reserved first)
    let base = out.as_mut_ptr();
    let mut len = out.len();
    let mut text = [0u8; FAST_MAX];
    // SAFETY: every store lands within the reserved `rows * frame_row_max` bytes past `len`: each row writes at most that row's
    // maximum, and only the formatted bytes (at most `fast_max` for that kind) are copied.
    unsafe {
        for r in 0..rows {
            let start = len;
            *base.add(len) = PQMSG_DATA_ROW;
            len += 5;
            core::ptr::copy_nonoverlapping((natts as u16).to_be_bytes().as_ptr(), base.add(len), 2);
            len += 2;
            for i in 0..natts {
                let cell = r * natts + i;
                if *isnull.get_unchecked(cell) != 0 {
                    core::ptr::copy_nonoverlapping((-1i32).to_be_bytes().as_ptr(), base.add(len), 4);
                    len += 4;
                    continue;
                }
                let v = *values.get_unchecked(cell);
                let kind = *fmt.kinds.get_unchecked(i);
                let n = put_fast(kind, v, &mut text);
                debug_assert!(n <= fast_max(kind));
                core::ptr::copy_nonoverlapping(text.as_ptr(), base.add(len + 4), n);
                core::ptr::copy_nonoverlapping((n as u32).to_be_bytes().as_ptr(), base.add(len), 4);
                len += 4 + n;
            }
            core::ptr::copy_nonoverlapping(((len - start - 1) as u32).to_be_bytes().as_ptr(), base.add(start + 1), 4);
        }
        out.set_len(len);
    }
}

impl WireNode {
    pub(super) fn mcx(&self) -> Mcx<'static> {
        // SAFETY: `node_ctx` outlives every object placed in it: they are
        // fields of the same struct, declared before it, so they drop first.
        unsafe { self.node_ctx.held() }
    }

    pub(super) fn desc_mcx(&self) -> Mcx<'static> {
        // SAFETY: as `mcx`; `rowdesc` is dropped before every reset.
        unsafe { self.desc_ctx.held() }
    }
}
