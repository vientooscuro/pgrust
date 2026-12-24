//! exec::rerun::epq's raw half (rule R6: the module's unsafe code lives here): the node context block's read after a
//! recheck (`recheck`), and the COPY rows a recheck reads (`own_copies`). Owner lockrows.
#![allow(unsafe_code)]
use gravity_abi::ScanPos;
use gravity_program::{Program, SiteKind};
use types_tuple::varatt;

/// Whether the node context block `ctx` asks the statement to resume (`resume != RESUME_NONE`) once the recheck ran.
pub(super) fn resumes(ctx: *mut gravity_abi::Ctx) -> bool {
    // SAFETY: the node's context block lives as long as the node (`Exec::node().ctx()`, read while the node runs).
    unsafe { (*ctx).resume != gravity_abi::ctx::RESUME_NONE }
}

/// `positions` with each COPY mark's stored record (lowerv4 marks.rs `store`) in a plain image of its own, pushed to
/// `images`. The record may lie in the scratch its projection formed it in, which the recheck's own by-reference values
/// write over while the row's fields still point into it. `None` without a COPY row.
pub(super) fn own_copies(program: &Program, positions: &[ScanPos], images: &mut Vec<Vec<u64>>) -> Option<Vec<ScanPos>> {
    let mut own: Option<Vec<ScanPos>> = None;
    for (i, p) in positions.iter().enumerate().filter(|(_, p)| p.is_valid()) {
        let img = u64::from(p.rel) | u64::from(p.block) << 32;
        if img == 0 || !program.sites.get(i).is_some_and(|d| matches!(d.kind, SiteKind::Copy)) {
            continue;
        }
        let at = img as usize as *const u8;
        // SAFETY: a valid COPY position holds the stopped row's record datum, live until the recheck runs; `len` is the
        // image's own size past its header.
        let (from, len) = unsafe {
            if varatt::varatt_is_4b_u(at) {
                (at.add(4), varatt::varsize_4b(at) - 4)
            } else if varatt::varatt_is_1b(at) && !varatt::varatt_is_1b_e(at) {
                (at.add(1), varatt::varsize_1b(at) - 1)
            } else {
                continue; // no whole-row record has another form (copy_row/raw.rs `copy_field` names it)
            }
        };
        let mut image = vec![0u64; (len + 4).div_ceil(8)]; // alloc: Cold
        let to = image.as_mut_ptr().cast::<u8>();
        // SAFETY: `image` holds `len + 4` bytes.
        unsafe {
            to.cast::<[u8; 4]>().write(datum::varlena::set_varsize_4b(len + 4));
            core::ptr::copy_nonoverlapping(from, to.add(4), len);
        }
        let to = to as usize as u64;
        let own = own.get_or_insert_with(|| positions.to_vec()); // alloc: Cold
        own[i] = ScanPos { rel: to as u32, block: (to >> 32) as u32, ..*p };
        images.push(image); // alloc: Cold
    }
    own
}
