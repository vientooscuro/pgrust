//! heap_source's unsafe (lint R6; construct bundle scan-05; its raw.rs child), each with its safety contract, moved as is
//! from heap_source.rs: the page walks (`normal_line`, `collect_visible`, `walk`) whole, and one-call wrappers for the rest
//! (a pinned buffer's page, the statement snapshot's dereference, a fast default's image, the staged page's deform) whose
//! callers keep their reasons beside the call.
#![allow(unsafe_code)]
use super::*;
use heapam::HeapTupleHeaderGetUpdateXid;
use types_core::{InvalidTransactionId, TransactionIdIsValid};
use types_tuple::itemptr::ItemPointerGetOffsetNumber;

/// A by-reference fast default's image length: a varlena's `varsize_any`, a cstring's bytes through its NUL, else
/// `attlen` bytes. The caller passes a present by-reference attmissingval: `p` addresses its image in the relcache entry
/// (varlena: a plain or short header, never toasted in pg_attribute's array; cstring: NUL-terminated; else attlen bytes).
pub(super) fn missing_len(attlen: i16, p: *const u8) -> usize {
    // SAFETY: the caller's contract above.
    unsafe {
        match attlen {
            -1 => types_tuple::varatt::varsize_any(p),
            -2 => core::ffi::CStr::from_ptr(p as *const core::ffi::c_char).to_bytes_with_nul().len(),
            n => n as usize,
        }
    }
}

/// The `len` bytes at `p` into `img`. The caller passes an `img` of at least `len` bytes and a `p` addressing `len` bytes
/// (`missing_len`'s image).
pub(super) fn copy_missing(p: *const u8, img: &mut [u64], len: usize) {
    // SAFETY: the caller's contract above.
    unsafe { core::ptr::copy_nonoverlapping(p, img.as_mut_ptr() as *mut u8, len) };
}

/// The statement's snapshot at `p`, `None` when `p` is null. The caller passes `snapshot_ptr`'s pointer: the leader's
/// registered snapshot, alive from bind to unbind (null on a claimless bind).
pub(super) fn snapshot_opt<'a>(p: *const SnapshotData<'static>) -> Option<&'a SnapshotData<'static>> {
    // SAFETY: the caller's contract above.
    unsafe { p.as_ref() }
}

/// The statement's snapshot at `p`. The caller passes a non-null `snapshot_ptr` pointer: the leader's registered snapshot,
/// alive and immutable from bind to unbind.
pub(super) fn snapshot_at<'a>(p: *const SnapshotData<'static>) -> &'a SnapshotData<'static> {
    // SAFETY: the caller's contract above.
    unsafe { &*p }
}

/// The page of buffer `buf`. The caller holds `buf` pinned by this thread while it reads the page (share-locked too where
/// the read needs the lock).
pub(super) fn pinned_page<'a>(buf: Buffer) -> PageRef<'a> {
    // SAFETY: the caller's contract above.
    unsafe { PageRef::from_raw(bufmgr_seams::buffer_page_ptr(buf)) }
}

/// heap_window's `deform_rows` over the staged page. The caller keeps the page pinned while it is staged, `vis` holding
/// its normal line pointers.
pub(super) fn deform_page(page: &PageRef<'_>, blk: BlockNumber, s: &Shape<'_>, out: &mut Lanes<'_>, vis: &[u16], rows: Option<&[u32]>, upto: usize) -> PgResult<()> {
    // SAFETY: the caller's contract above.
    unsafe { deform_rows(page, blk, s, out, vis, rows, upto) }
}

/// Whether `off` is a normal line pointer on the pinned, share-locked page.
pub(super) fn normal_line(buf: Buffer, off: u16) -> PgResult<bool> {
    // SAFETY: `buf` is pinned and share-locked by the caller.
    let page = unsafe { PageRef::from_raw(bufmgr_seams::buffer_page_ptr(buf)) };
    let lines = page.max_offset_number();
    if lines as usize > MaxHeapTuplesPerPage {
        return Err(err("gravity: corrupted line pointer count"));
    }
    if off > lines {
        return Ok(false);
    }
    // SAFETY: off <= lines <= MaxHeapTuplesPerPage on a locked page.
    Ok(unsafe { page.item_id_unchecked(off) }.is_normal())
}


/// The page's visible line pointers and their `page_flags`, in one walk, as heapam's `page_collect_tuples`: a page marked
/// PD_ALL_VISIBLE under a snapshot not taken during recovery is answered from its line pointers (every normal one is visible,
/// no tuple test). A serializable read (`ssi`) runs its conflict check per tuple of any
/// other page; on such a one every tuple is live and visible, for which the check finds nothing (a delete or an update
/// clears the bit under the exclusive lock it marks the tuple under).
/// Returns `(nvis, flags, direct)`, `direct` when no tuple went through the MVCC seam.
#[inline(always)]
pub(super) fn collect_visible(buf: Buffer, blk: BlockNumber, heap: Oid, want: usize, snapshot: &SnapshotData<'_>, vis: &mut [u16; MaxHeapTuplesPerPage], ssi: Ssi<'_>) -> PgResult<(usize, u16, bool)> {
    // SAFETY: `buf` is pinned and share-locked by `stage`.
    let page = unsafe { PageRef::from_raw(bufmgr_seams::buffer_page_ptr(buf)) };
    let lines = page.max_offset_number();
    if lines as usize > MaxHeapTuplesPerPage {
        return Err(err("gravity: corrupted line pointer count"));
    }
    let all_visible = page.is_all_visible() && !snapshot.takenDuringRecovery;
    // SAFETY: lines <= MaxHeapTuplesPerPage on a locked page (the walk's contract).
    let (nvis, flags) = unsafe {
        if all_visible {
            crate::ops::scan::heap_window::walk_lines(&page, lines, want, vis)?
        } else {
            walk(&page, lines, buf, blk, heap, want, snapshot, vis, ssi)?
        }
    };
    // V4R-371: the offsets ascend without repeats, so as many as there are line pointers are exactly 1..=lines
    Ok((nvis, flags | (all_visible as u16) * PAGE_ALL_VISIBLE | (nvis == lines as usize) as u16 * PAGE_IOTA, all_visible))
}

/// # Safety — `lines <= MaxHeapTuplesPerPage` on a pinned, share-locked page.
#[allow(clippy::too_many_arguments)]
#[inline(always)]
unsafe fn walk(page: &PageRef<'_>, lines: u16, buf: Buffer, blk: BlockNumber, heap: Oid, want: usize, snapshot: &SnapshotData<'_>, vis: &mut [u16; MaxHeapTuplesPerPage], ssi: Ssi<'_>) -> PgResult<(usize, u16)> {
    let mut memo = XidVisMemo::new();
    let (mut nvis, mut nonulls, mut full) = (0usize, true, true);
    let mut hinted_n = 0u64;
    let mut off: u16 = 1;
    // bounded("small-fixed: one page's line pointers, at most MaxHeapTuplesPerPage (291 at 8 K pages), a visibility test each")
    while off <= lines {
        let lpp = page.item_id_unchecked(off);
        if lpp.is_normal() {
            let (ptr, len) = page.item_raw_unchecked(lpp);
            let mut tup = HeapTupleData::from_raw_parts(ptr, len, ItemPointerData::new(blk, off), heap);
            // H2: the hint bits settle an old committed live tuple before the MVCC seam (M2-inventory row 3)
            let hinted = hinted_visible(tup.t_data().t_infomask, tup.t_data().xmin_raw(), snapshot.xmin);
            hinted_n += hinted as u64;
            let valid = hinted || heapam_visibility_seams::heap_tuple_satisfies_mvcc_page::call(&mut tup, snapshot, buf, &mut memo)?;
            match ssi {
                Ssi::Off => {}
                Ssi::Backend(rel) => HeapCheckForSerializableConflictOut(valid, rel, &mut tup, buf, snapshot)?,
                Ssi::Claim => HeapCheckForSharedConflictOut(valid, &mut tup, buf)?,
            }
            if valid {
                let h = tup.t_data();
                nonulls &= h.t_infomask & HEAP_HASNULL == 0;
                full &= h.natts() as usize >= want;
                vis[nvis] = off;
                nvis += 1;
            }
        }
        off += 1;
    }
    count_hinted(hinted_n);
    Ok((nvis, (nonulls as u16) * PAGE_NONULLS | (full as u16) * PAGE_FULL))
}


/// The conflict-out checks of an index-driven read of the page, as `heap_hot_search_buffer` makes them: from each listed
/// line pointer along its HOT chain up to the member the snapshot sees (`vis`, `collect_visible`'s offsets). A write to
/// another tuple of the page is none of this read's conflicts. The caller holds the page pinned and share-locked.
pub(super) fn chain_conflicts(buf: Buffer, blk: BlockNumber, heap: Oid, listed: &PageBits, vis: &[u16], snapshot: &SnapshotData<'_>, ssi: Ssi<'_>) -> PgResult<()> {
    let page = pinned_page(buf);
    let lines = page.max_offset_number().min(MaxHeapTuplesPerPage as u16);
    // bounded("small-fixed: one page's line pointers, at most MaxHeapTuplesPerPage (291 at 8 K pages); the chains of a page are disjoint, so their members are no more")
    for root in 1..=lines {
        if listed[(root as usize - 1) / 64] >> ((root - 1) % 64) & 1 == 0 {
            continue;
        }
        let (mut off, mut start, mut prev_xmax) = (root, true, InvalidTransactionId);
        // bounded("small-fixed: one HOT chain, its members on the page once each; a corrupted chain ends at the page's line count")
        for _ in 0..lines {
            if off < 1 || off > lines {
                break;
            }
            // SAFETY: 1 <= off <= lines on a pinned, share-locked page.
            let lpp = unsafe { page.item_id_unchecked(off) };
            if !lpp.is_normal() {
                if !(lpp.is_redirected() && start) {
                    break;
                }
                (off, start) = (lpp.lp_off(), false);
                continue;
            }
            // SAFETY: an LP_NORMAL item of the page, held as above.
            let mut tup = unsafe {
                let (ptr, len) = page.item_raw_unchecked(lpp);
                HeapTupleData::from_raw_parts(ptr, len, ItemPointerData::new(blk, off), heap)
            };
            let h = tup.t_data();
            if start && h.is_heap_only() || TransactionIdIsValid(prev_xmax) && prev_xmax != h.xmin() {
                break;
            }
            let next = if h.is_hot_updated() { Some((ItemPointerGetOffsetNumber(&h.t_ctid), HeapTupleHeaderGetUpdateXid(h)?)) } else { None };
            let valid = vis.binary_search(&off).is_ok();
            match ssi {
                Ssi::Off => {}
                Ssi::Backend(rel) => HeapCheckForSerializableConflictOut(valid, rel, &mut tup, buf, snapshot)?,
                Ssi::Claim => HeapCheckForSharedConflictOut(valid, &mut tup, buf)?,
            }
            let Some((to, xmax)) = next.filter(|_| !valid) else { break };
            (off, start, prev_xmax) = (to, false, xmax);
        }
    }
    Ok(())
}
