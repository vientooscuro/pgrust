//! D2592: a rerun set's marking hash probe (RIGHT / FULL / RIGHT SEMI / RIGHT ANTI: `marks`, which the join's drain reads)
//! over a table kept across the set's re-runs (its build in no set holding the probe). PG 18.6's ExecReScanHashJoin
//! reuses the one-batch table and resets its match flags at every rescan (ExecHashTableResetMatchFlags). v4 keeps the
//! marks in the build's region (L0-d, build.rs `MARKS`: one byte per record, the keyed ones then the NULL-key ones), laid
//! out once, so each run of the set zeroes them before anything of the run marks or reads one: a frame word per table,
//! stored 0 by the set's owner just before every run (`Scope::OwnerRun`), is set by whichever opens first, a marking probe
//! (in its prologue: before its first row, whatever rows the outer then has) or the drain (its first window). No one
//! opener can be named: a union's arms probe one table a pipeline each, and the runner never calls a probe an empty build
//! below it masks (driver `runs_empty`) or an arm its pruning skips (exec rerun/mod.rs `pruned_whole`). A resumed call
//! finds the word set. The set's run re-opens its members and runs them on the leader, never as a section (parallel's
//! `members`: the lazy arm), and the probe's pipeline is serial (`StepMech::serial`). A region not laid out yet (a lazy
//! build still pending) holds no marks. A kept table that may spill (a spill pair) keeps marks this does not reach:
//! refused by name (`KEPT_SPILL`).
use gravity_decompose::join::JoinDesc;
use gravity_decompose::Op;
use gravity_ir::builder::FunctionBuilder;
use gravity_ir::{IntBinOp, IntCond, Type, Value};
use mcx::GrowIn;

use crate::admit::refusal::{Reason, ShapeWhy};
use crate::frame::env::Env;
use crate::frame::px::{Px, WordKey};
use crate::lifetime::{Declared, Place, Scope};
use crate::ops::hashjoin::build::{region, ALLOW, A_MARKS, KEPT, MARKS, N, PHASE};

/// The Shape of a member's marking probe over a kept table that may spill.
pub(crate) const KEPT_SPILL: &str = "a rerun set's RIGHT / FULL / RIGHT SEMI / RIGHT ANTI hash probe over a table kept across re-runs that may spill (its spilled partitions' match marks outlive a run, where PG's rescan resets them: ExecHashTableResetMatchFlags; D2592)";

/// The Shape of a kept table some of whose marking probes a set runs again and some not: clearing would lose the marks of
/// those that do not run.
pub(crate) const KEPT_SPLIT: &str = "a hash table kept across re-runs whose RIGHT / FULL / RIGHT SEMI / RIGHT ANTI probes a rerun set runs again only in part (the match marks of the rest would be lost)";

/// The Shape of a drain a rerun set runs again over marking probes it keeps, where another set's run fills those again: the
/// drain cannot tell a run whose fill cleared the marks from one that left them.
pub(crate) const KEPT_REFILLED: &str = "a hash join's unmatched rows read again at every run of a rerun set over RIGHT / FULL / RIGHT SEMI / RIGHT ANTI probes kept across the runs and filled again when an outer parameter changes (D4120)";

/// A kept table's marks zeroed once per run of the set that marks them again.
#[derive(Clone, Copy)]
pub(crate) struct Reset {
    /// The frame word (byte offset) set once this run's marks are clear.
    cleared: i32,
}

/// The reset of build pipeline `b`'s marks when a rerun set that does not hold `b` runs the probes marking it: a marking
/// probe's (`drain` `None`), or that of their drain, pipeline `drain`. Over probes PG keeps (`graph.kept`: run once, their
/// marks read again at every later run) a drain kept with them runs at a fill alone and clears as they do; any other has none.
pub(crate) fn of(px: &mut Px<'_, '_>, b: usize, node: i32, drain: Option<usize>) -> Option<Reset> {
    let gx = px.gx;
    let ps = gx.pipelines();
    let marks = |p: usize| ps[p].ops.iter().any(|o| matches!(o, Op::Join(JoinDesc::Probe { slot, marks: true, catalog: false, .. }) if gx.life_of(p, *slot).is_some_and(|l| l.0 as usize == b)));
    let probes = || (0..ps.len()).filter(|&p| marks(p));
    let holds = |s: usize, p: usize| gx.graph.reruns[s].pipelines.contains(&(p as u16));
    let runs = |s: usize, p: usize| holds(s, p) && !crate::rerun::sets::nested_away(gx, s, p as u16);
    let set = (0..gx.graph.reruns.len()).find(|&s| !holds(s, b) && probes().any(|p| runs(s, p)))?;
    let kept = |p: usize| gx.graph.kept.contains(&(p as u16));
    let first = probes().next().is_some_and(kept);
    if probes().any(|p| !runs(set, p) || kept(p) != first) {
        crate::refuse!(node, Reason::Shape { why: ShapeWhy(KEPT_SPLIT) });
    }
    if first && drain.is_some_and(|d| !kept(d)) {
        if gx.graph.refills.iter().any(|&(_, s)| s as usize == set) {
            crate::refuse!(node, Reason::Shape { why: ShapeWhy(KEPT_REFILLED) });
        }
        return None;
    }
    let cleared = px.frame_word(WordKey::Marks { build: b as u32 }) as i32 * 8;
    let word = Declared { what: "a kept hash table's marks cleared this run", scope: Scope::OwnerRun { set: set as u16 }, place: Place::Word { off: cleared, ty: Type::I64, init: 0 } };
    if px.lifetimes.declare(word).is_err() {
        crate::refuse!(node, Reason::Bug { payload: "a kept hash table's marks reset after its rerun set's owner captured the words each run starts with" });
    }
    Some(Reset { cleared })
}

impl Reset {
    /// While this run has not cleared them: the marks of the build `consumed` reads zeroed, when its region is laid out
    /// (PHASE 2) with marks (ALLOW's A_MARKS) at a MARKS offset: N + KEPT bytes, words first, then the bytes past them.
    pub(crate) fn once(&self, b: &mut FunctionBuilder<'_>, env: &mut Env, consumed: usize) {
        let w = env.load_word(b, self.cleared);
        let fresh = b.icmp(IntCond::Eq, w, env.zero);
        let (l_reset, l_on) = (b.create_block(&[]), b.create_block(&[]));
        b.cond_br(fresh, (l_reset, &[]), (l_on, &[]));
        b.switch_to(l_reset);
        env.store_word(b, self.cleared, env.one);
        let r = region(b, env, Some(consumed));
        let phase = b.load_zext(Type::I8, r, PHASE as i32);
        let two = b.iconst(Type::I64, 2);
        let laid = b.icmp(IntCond::Eq, phase, two);
        let allow = b.load_zext(Type::I8, r, ALLOW as i32);
        let am = b.iconst(Type::I64, A_MARKS as i64);
        let bit = b.int_bin(IntBinOp::And, allow, am);
        let marked = b.icmp(IntCond::Ne, bit, env.zero);
        let at = b.load(Type::I64, r, MARKS as i32);
        let placed = b.icmp(IntCond::Ne, at, env.zero);
        let ok = b.int_bin(IntBinOp::And, laid, marked);
        let ok = b.int_bin(IntBinOp::And, ok, placed);
        let (n, kept) = (b.load(Type::I64, r, N as i32), b.load(Type::I64, r, KEPT as i32));
        let len = b.int_bin(IntBinOp::Add, n, kept);
        let len = b.select(ok, len, env.zero);
        let p = b.ptr_add(r, at, 1, 0);
        let three = b.iconst(Type::I64, 3);
        let words = b.int_bin(IntBinOp::Ushr, len, three);
        let wend = b.int_bin(IntBinOp::Shl, words, three);
        let z64 = b.iconst(Type::I64, 0);
        let zero = env.zero;
        let l_bytes = zero_loop(b, env, (p, zero, words, 8), z64);
        b.switch_to(l_bytes);
        let z8 = b.iconst(Type::I8, 0);
        let l_done = zero_loop(b, env, (p, wend, len, 1), z8);
        b.switch_to(l_done);
        b.br(l_on, &[]);
        b.switch_to(l_on);
    }
}

/// A loop storing `zero` (one `scale`-byte unit) at `p + scale * i` for `i` in `[from, to)`, entered from the current
/// block; the block after it (not switched to). Bounded by the table's records (`env.bounded`, as a probe's chain walk or a
/// function store's row loop): a store per unit, no call.
fn zero_loop(b: &mut FunctionBuilder<'_>, env: &mut Env, (p, from, to, scale): (Value, Value, Value, u8), zero: Value) -> gravity_ir::Block {
    let (l_head, l_body, l_out) = (b.create_block(&[Type::I64]), b.create_block(&[]), b.create_block(&[]));
    b.br(l_head, &[from]);
    b.switch_to(l_head);
    b.mark_loop_header(l_head);
    env.bounded.push_in(l_head);
    let i = b.block_params(l_head)[0];
    let more = b.icmp(IntCond::Ult, i, to);
    b.cond_br(more, (l_body, &[]), (l_out, &[]));
    b.switch_to(l_body);
    let q = b.ptr_add(p, i, scale, 0);
    b.store_unaligned(q, 0, zero);
    let next = b.int_bin(IntBinOp::Add, i, env.one);
    b.br(l_head, &[next]);
    l_out
}
