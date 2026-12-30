//! `ops::ctescan`'s raw half in exec (PLAN-v5 §3.2 R6; setop_rec-0043): each CTE a rerun set re-arms, found through its
//! handle word in the caller's context params (exec rerun/mod.rs `run`, after `rearm_sets`), and the runner's frame a CTE
//! object holds; and the object itself: its head, laid at each execution's prepare, and the operation behind
//! `m8_cte_pull`.
#![allow(unsafe_code)]
use gravity_abi::status::ERROR;
use gravity_abi::Ctx;
use gravity_kernels::ops::shared::object::entries::CTE_PULL_DUE;
use types_error::PgResult;

use super::proto::{bad, pull, CteRt, Head, CTE_MAGIC, OP_CTE_PULL, WORDS};

use crate::glue;
use crate::ops::Frame;

/// Each CTE whose handle word is in `ctes` re-armed (ops/ctescan/proto.rs `rearm`). `ctx` is the caller's context, bound
/// for this call (`m8_rerun`'s first argument), its params holding the handle words, each one the object proto.rs `lay`
/// laid, live until the execution's end. No CTE: no read.
pub(crate) fn rearm_ctes(ctx: *mut Ctx, ctes: &[usize]) -> PgResult<()> {
    if ctes.is_empty() {
        return Ok(());
    }
    if ctx.is_null() {
        return Err(glue::internal("gravity: m8_rerun: a CTE to re-arm with no context (setop_rec-0043)"));
    }
    for &h in ctes {
        // SAFETY: the caller's bound context (above); its params hold the handle words, a nonzero one the object's head, its
        // magic checked before any other read
        let o = unsafe { *(*(ctx as *const u8).add(gravity_abi::ctx::hdr::PARAMS).cast::<*const u64>()).add(h) } as *const Head;
        // SAFETY: as above: a nonzero handle word is a laid object's head
        if o.is_null() || unsafe { (*o).magic } != CTE_MAGIC {
            return Err(glue::internal("gravity: m8_rerun: a re-armed CTE's handle word is not its object (setop_rec-0043)"));
        }
        // SAFETY: the trailing word names the state `lay` made beside this object; both live until the execution's end
        super::proto::rearm(unsafe { &*(*o.cast::<u64>().add(WORDS - 1) as *const CteRt) })?;
    }
    Ok(())
}

/// The CTE whose object the handle word `h` names (proto.rs `lay`; 0: none laid) read on to its end (`read_on`). `words`:
/// the first of its store's pull words (the budget, then the rows taken), two of the statement's parameter words.
pub(crate) fn read_on(h: u64, words: *const u64) -> PgResult<()> {
    let o = h as *const Head;
    // SAFETY: a Cte proto's nonzero handle word is the object `lay` laid for this execution, live until its end; the magic
    // is checked before any other read, and the trailing word names the state beside it
    unsafe {
        if o.is_null() {
            return Ok(());
        }
        if (*o).magic != CTE_MAGIC {
            return Err(glue::internal("gravity: a CTE's handle word is not its object before a recheck"));
        }
        let words = words as *mut u64;
        // the words are the execution's own (`BindingParts::params`), written by the plan's IR alike; no reader runs now
        super::proto::read_on(&*(*o.cast::<u64>().add(WORDS - 1) as *const CteRt), &mut |n| {
            words.write(n);
            words.add(1).write(0);
        })
    }
}

/// The runner's frame `f` a CTE object holds (published by the runner on this thread while it runs the program), for one
/// call made inside one of the runner's calls, nothing else using the frame meanwhile.
pub(crate) fn on_demand(f: &mut Frame) -> &mut (dyn gravity_driver::OnDemand + 'static) {
    // SAFETY: the frame is the runner's own object, alive while it is published (the CTE object drops its copy when the
    // runner unpublishes it: `Live::frame(None)`); this thread only
    unsafe { f.as_mut() }
}

/// The object laid in `cell` (WORDS words, proto.rs `lay`): the head, whose operation is `op` below, then the address of
/// `rt`, the state `lay` made beside it; both live in the Live to the execution's end.
pub(crate) fn lay_head(cell: &mut [u64], rt: &CteRt) {
    assert_eq!(cell.len(), WORDS, "nest.cte's object is its head and its state's address");
    // SAFETY: `cell` is WORDS words: the head, then the state's address; both live in the Live to the execution's end.
    unsafe {
        let c = cell.as_mut_ptr();
        c.cast::<Head>().write(Head { magic: CTE_MAGIC, op });
        c.add(WORDS - 1).write(rt as *const CteRt as u64);
    }
}

/// The object's `Head::op`: `OP_CTE_PULL` (`a` = the rows to take, `CTE_PULL_DUE` beside them) only. Under `one_by_one` a
/// pull of rows that may never be asked for takes one, the budget word its plan's end stops by set to it.
unsafe fn op(h: *mut Head, ctx: *mut Ctx, code: u64, a: u64, _b: u64) -> i64 {
    // SAFETY: the trailing word names the state `lay` made beside this object; both live until the execution's end.
    let rt = &*(*h.cast::<u64>().add(WORDS - 1) as *const CteRt);
    let r = match code {
        OP_CTE_PULL => {
            let (due, a) = (a & CTE_PULL_DUE != 0, a & !CTE_PULL_DUE);
            if rt.one_by_one && !due && a > 1 && !ctx.is_null() {
                // SAFETY: the reader's bound context; its params hold the CTE's words, which this reader's IR wrote just now
                // and the plan's end reads inside this call
                unsafe { (*(ctx as *const u8).add(gravity_abi::ctx::hdr::PARAMS).cast::<*mut u64>()).add(rt.budget).write(1) };
                pull(rt, 1)
            } else {
                pull(rt, a)
            }
        }
        _ => Err(bad(&format!("nest.cte has no operation {code}"))), // alloc: Cold
    };
    r.unwrap_or_else(|e| {
        gravity_fn::stash_error(e);
        ERROR
    })
}

/// A test's frame over `rec`, its lifetime erased as the runner's publish erases it (gravity_parallel `publish`): the
/// test keeps `rec` alive and unborrowed while the frame is set.
#[cfg(test)]
pub(crate) fn test_frame(rec: &mut dyn gravity_driver::OnDemand) -> Frame {
    // SAFETY: the same pointer with its lifetime erased; the test drops the frame before `rec` goes
    unsafe { core::mem::transmute(core::ptr::NonNull::from(rec)) }
}

/// A test program's pipeline code that does nothing.
#[cfg(test)]
pub(crate) unsafe extern "C-unwind" fn test_noop(_: *mut Ctx) -> i64 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::ctescan::proto::{tests as t, CteRt};
    use gravity_driver::Pulled;

    /// The budget a pull of `a` rows gives the plan, and the budget word its plan's end reads.
    fn asked(one_by_one: bool, a: u64) -> (u64, u64) {
        let mut rec = t::Rec { pulls: Vec::new(), answer: vec![Ok(Pulled::Stopped)] }; // alloc: Cold
        let mut rt = t::rt(&[3]);
        (rt.one_by_one, rt.budget) = (one_by_one, 1);
        let mut params = [0u64, a & !CTE_PULL_DUE];
        let mut ctx = vec![0u64; gravity_abi::ctx::hdr::PARAMS / 8 + 1]; // alloc: Cold
        ctx[gravity_abi::ctx::hdr::PARAMS / 8] = params.as_mut_ptr() as u64;
        let mut obj = [0u64; WORDS];
        obj[WORDS - 1] = &rt as *const CteRt as u64;
        // SAFETY: the object's trailing word names `rt`, the context's params word `params`; both outlive the call
        let r = t::with_frame(&rt, &mut rec, |_| unsafe { op(obj.as_mut_ptr().cast(), ctx.as_mut_ptr().cast(), OP_CTE_PULL, a, 0) });
        assert_eq!(r, 0, "the plan has more rows");
        (rec.pulls[0].1, params[1])
    }

    #[test]
    fn a_pull_under_serializable_takes_one_row_unless_every_row_is_due() {
        assert_eq!(asked(false, 4096), (4096, 4096));
        assert_eq!(asked(false, 4096 | CTE_PULL_DUE), (4096, 4096));
        assert_eq!(asked(true, 4096), (1, 1));
        assert_eq!(asked(true, 4096 | CTE_PULL_DUE), (4096, 4096));
    }
}
