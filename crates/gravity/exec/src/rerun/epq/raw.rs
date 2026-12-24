//! exec::rerun::epq's raw half (rule R6: the module's unsafe code lives here): the node context block's read after a
//! recheck (`recheck`), and the COPY rows a recheck reads (`own_copies`). Owner lockrows.
#![allow(unsafe_code)]
use gravity_abi::ScanPos;
use gravity_program::protos::ProtoKind;
use gravity_program::{Program, SiteKind};
use types_tuple::varatt;

/// The `n` words from `base` of the recheck's own copy `own` put back into the statement's parameter words `params`.
pub(super) fn put_back(params: &[u64], own: &[u64], base: usize, n: usize) {
    let end = (base + n).min(params.len()).min(own.len());
    for i in base..end {
        // SAFETY: a bound execution's parameter words are the runner's own buffer, written by the running program through the
        // node's context (`Ctx::params`) between and in its calls; no call is running here, on this thread alone, and `i` is
        // inside the slice
        unsafe { core::ptr::write_volatile(params.as_ptr().cast_mut().add(i), own[i]) };
    }
}

/// Whether the node context block `ctx` asks the statement to resume (`resume != RESUME_NONE`) once the recheck ran.
pub(super) fn resumes(ctx: *mut gravity_abi::Ctx) -> bool {
    // SAFETY: the node's context block lives as long as the node (`Exec::node().ctx()`, read while the node runs).
    unsafe { (*ctx).resume != gravity_abi::ctx::RESUME_NONE }
}

/// `positions` with each COPY row that pipeline `stopped`'s marks store (lowerv4 marks.rs `store`, the CopyRow protos) in a
/// plain image of its own, pushed to `images`. The record may lie in the scratch its projection formed it in, which the
/// recheck's own by-reference values write over while the row's fields still point into it. Any other pipeline's word is
/// cleared unread: its record may be gone with its slot. `None` without a COPY site.
pub(super) fn own_copies(program: &Program, stopped: usize, positions: &[ScanPos], images: &mut Vec<Vec<u64>>) -> Option<Vec<ScanPos>> {
    let site = |i: usize| positions.get(i).is_some_and(ScanPos::is_valid) && matches!(program.sites[i].kind, SiteKind::Copy);
    if !(0..program.sites.len()).any(site) {
        return None;
    }
    let mine = |i: usize| program.v4.iter().flat_map(|d| d.protos.iter()).any(|p| p.kind == ProtoKind::CopyRow && usize::from(p.pipeline) == stopped && p.site == i as i16);
    let mut own = positions.to_vec(); // alloc: Cold
    for i in (0..program.sites.len()).filter(|&i| site(i)) {
        if !mine(i) {
            own[i] = ScanPos::NONE;
            continue;
        }
        let img = u64::from(own[i].rel) | u64::from(own[i].block) << 32;
        if img == 0 {
            continue; // the empty copy: a null-extended row
        }
        let at = img as usize as *const u8;
        // SAFETY: the stopped pipeline stored its row's record datum before the host call that stopped it, live until the
        // recheck runs; `len` is the image's own size past its header.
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
        (own[i].rel, own[i].block) = (to as u32, (to >> 32) as u32);
        images.push(image); // alloc: Cold
    }
    Some(own)
}

#[cfg(test)]
mod tests {
    use super::own_copies;
    use gravity_abi::ScanPos;
    use gravity_program::protos::{Proto, ProtoKind, V4Descs};
    use gravity_program::{Arena, Code, End, Layout, Pipeline, Program, Reason, SiteDesc, WritePlan};

    fn at(p: u64) -> ScanPos {
        ScanPos { rel: p as u32, block: (p >> 32) as u32, ..ScanPos::row(0, 0, 0) }
    }

    /// The stopped pipeline's record is copied with a plain header; a word another pipeline left is dropped unread (an
    /// address that would fault), and an empty copy stays one.
    #[test]
    fn a_recheck_reads_its_own_pipelines_copies_alone() {
        let st = Arena::new(1 << 16);
        let sites = [1, 2, 3].map(|rti| SiteDesc::copy(st.handle(), rti));
        let layout = Layout { nsites: 3, out_natts: 0, out_rows: 1, scratch_bytes: 0, exec_bytes: 0 };
        let sink = || Pipeline::serial(-1, End::Sink, Reason::NoDrivingSite);
        let p = Program::with_pipelines(layout, &sites, &[], WritePlan::SELECT, [(sink(), Code::hand(crate::ops::ctescan::raw::test_noop))]);
        let row = |k: u16, s: i16| Proto::new(ProtoKind::CopyRow, k).site(s);
        let p = p.with_v4(V4Descs::new(vec![row(0, 0), row(1, 1), row(0, 2)])); // alloc: Cold
        let short = [(4u8 << 1) | 1, 7, 8, 9]; // a 1-byte header over three bytes
        let positions = [at(short.as_ptr() as usize as u64), at(8), at(0)];
        let mut images = Vec::new(); // alloc: Cold
        let own = own_copies(&p, 0, &positions, &mut images).expect("a COPY row");
        assert_eq!(images.len(), 1, "one record copied");
        let word = images[0][0].to_ne_bytes();
        assert_eq!((&word[..4], &word[4..7]), (&datum::varlena::set_varsize_4b(7)[..], &[7u8, 8, 9][..]), "a plain image");
        assert_eq!((own[0].rel, own[0].block), (images[0].as_ptr() as usize as u64 as u32, (images[0].as_ptr() as usize as u64 >> 32) as u32));
        assert!(!own[1].is_valid(), "another pipeline's word");
        assert!(own[2].is_valid() && (own[2].rel, own[2].block) == (0, 0), "a null-extended row");
        assert!(own_copies(&p, 0, &[ScanPos::NONE; 3], &mut images).is_none(), "no stored row");
    }
}
