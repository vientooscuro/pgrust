//! D3698: the TPDE view build (`FnView::build_in`) stays linear in a function's cold blocks, its edge hints and its
//! loops. A join chain's probe pipeline holds a thousand loops, a cold detour per check and a likely hint per branch in
//! one function of twenty thousand blocks; the view looked each hint up by a scan of its list for every edge of every
//! frequency round, every successor and every cold block, and tested every loop per edge, per block and per value: a
//! 200-table chain spent 29 % of its compile there.
//!
//! Two shapes at a size where those scans cost seconds, each built under a bound the linear build meets with a wide
//! margin: one row loop with a cold detour and a likely hint per check (48,000 checks: 5 to 11 s a build before, 0.1 s
//! after), and a chain of sibling loops whose state passes from each loop's exit join into the next loop's header, with
//! the entry's values read in every loop (16,000 loops: 7.5 s before, 0.13 s after; Graviton, opt-level 1 or 3).
//! `D3698_N=<n>` resizes both for a by-hand run.

use std::time::{Duration, Instant};

use gravity_ir::builder::ProgramBuilder;
use gravity_ir::*;
use gravity_tpde::view::{FnView, NoImm};

/// The bound on one view build: over ten times the linear build of either shape (0.15 s at opt-level 1), under a third
/// of the quadratic one at these sizes. An unoptimized build (the dev profile's opt-level 0) runs the linear build ~20x
/// slower (2.7 s and 3.2 s measured on Graviton, 2026-10-20) and the quadratic one with it, so its bound is 10 s: about
/// three times the linear build, still a small fraction of the quadratic one.
const BOUND: Duration = Duration::from_millis(if cfg!(debug_assertions) { 10_000 } else { 2000 });

fn size(default: usize) -> usize {
    std::env::var("D3698_N").ok().and_then(|s| s.parse().ok()).unwrap_or(default)
}

/// One row loop over `n` checks: check `k` loads a cell and branches to a cold detour (a store) when it is zero, the
/// other edge marked likely; the detour rejoins the next check. The loop's latch sums the cells.
fn detour_loop(n: usize) -> Program {
    let mut pb = ProgramBuilder::new();
    let f = pb.declare_func("f", &[Type::Ptr, Type::I64], &[Type::I64]);
    let mut fb = pb.define(f);
    let [p, len]: [Value; 2] = fb.params().try_into().unwrap();
    let header = fb.create_block(&[Type::I64, Type::I64]);
    let exit = fb.create_block(&[Type::I64]);
    let z = fb.iconst(Type::I64, 0);
    fb.br(header, &[z, z]);
    fb.switch_to(header);
    fb.mark_loop_header(header);
    let [i, acc]: [Value; 2] = fb.block_params(header).try_into().unwrap();
    let more = fb.icmp(IntCond::Slt, i, len);
    let first = fb.create_block(&[Type::I64]);
    fb.cond_br(more, (first, &[acc]), (exit, &[acc]));
    fb.set_likely(header, true);
    let mut check = first;
    for k in 0..n {
        fb.switch_to(check);
        let a = fb.block_params(check)[0];
        let x = fb.load(Type::I64, p, (8 * (k % 64)) as i32);
        let zero = fb.iconst(Type::I64, 0);
        let is_zero = fb.icmp(IntCond::Eq, x, zero);
        let cold = fb.create_block(&[]);
        let next = fb.create_block(&[Type::I64]);
        let a1 = fb.int_bin(IntBinOp::Add, a, x);
        fb.cond_br(is_zero, (cold, &[]), (next, &[a1]));
        fb.set_likely(check, false);
        fb.mark_cold(cold);
        fb.switch_to(cold);
        fb.store(p, 0, a);
        fb.br(next, &[a]);
        check = next;
    }
    fb.switch_to(check);
    let a = fb.block_params(check)[0];
    let one = fb.iconst(Type::I64, 1);
    let i1 = fb.int_bin(IntBinOp::Add, i, one);
    fb.br(header, &[i1, a]);
    fb.switch_to(exit);
    let r = fb.block_params(exit)[0];
    fb.ret(&[r]);
    pb.finish()
}

/// `n` sibling loops in sequence: loop `k`'s header takes (i, acc) from the join after loop `k - 1` (its exit edge's
/// state), its body reads the entry's pointer and length (live across every loop) with a likely-hinted check and a cold
/// detour, and its exit joins with the state for loop `k + 1`.
fn sibling_loops(n: usize) -> Program {
    let mut pb = ProgramBuilder::new();
    let f = pb.declare_func("f", &[Type::Ptr, Type::I64], &[Type::I64]);
    let mut fb = pb.define(f);
    let [p, len]: [Value; 2] = fb.params().try_into().unwrap();
    let z = fb.iconst(Type::I64, 0);
    let mut join = fb.create_block(&[Type::I64]);
    fb.br(join, &[z]);
    for k in 0..n {
        fb.switch_to(join);
        let acc0 = fb.block_params(join)[0];
        let header = fb.create_block(&[Type::I64, Type::I64]);
        let body = fb.create_block(&[]);
        let cold = fb.create_block(&[]);
        let latch = fb.create_block(&[]);
        let next = fb.create_block(&[Type::I64]);
        let z0 = fb.iconst(Type::I64, 0);
        fb.br(header, &[z0, acc0]);
        fb.switch_to(header);
        fb.mark_loop_header(header);
        let [i, acc]: [Value; 2] = fb.block_params(header).try_into().unwrap();
        let more = fb.icmp(IntCond::Slt, i, len);
        fb.cond_br(more, (body, &[]), (next, &[acc]));
        fb.set_likely(header, true);
        fb.switch_to(body);
        let x = fb.load(Type::I64, p, (8 * (k % 64)) as i32);
        let zero = fb.iconst(Type::I64, 0);
        let is_zero = fb.icmp(IntCond::Eq, x, zero);
        fb.cond_br(is_zero, (cold, &[]), (latch, &[]));
        fb.set_likely(body, false);
        fb.mark_cold(cold);
        fb.switch_to(cold);
        fb.store(p, 0, acc);
        fb.br(latch, &[]);
        fb.switch_to(latch);
        let one = fb.iconst(Type::I64, 1);
        let i1 = fb.int_bin(IntBinOp::Add, i, one);
        let acc1 = fb.int_bin(IntBinOp::Add, acc, x);
        fb.br(header, &[i1, acc1]);
        join = next;
    }
    fb.switch_to(join);
    let r = fb.block_params(join)[0];
    fb.ret(&[r]);
    pb.finish()
}

/// The fastest of three view builds of `p`'s function, and its loop count.
fn build(p: &Program) -> (Duration, usize) {
    gravity_ir::verify::verify(p).unwrap_or_else(|e| panic!("{} {}", e.func, e.message));
    let mut best = Duration::MAX;
    let mut loops = 0;
    let ctx = mcx::MemoryContext::new("view-build-linear");
    let mut view = FnView::new_in(ctx.mcx());
    for _ in 0..3 {
        let t = Instant::now();
        view.rebuild(&p.funcs[0], &NoImm);
        best = best.min(t.elapsed());
        loops = view.loops.len();
    }
    (best, loops)
}

#[test]
fn a_row_loop_of_many_cold_detours_builds_in_linear_time() {
    let n = size(48_000);
    let p = detour_loop(n);
    let (t, loops) = build(&p);
    eprintln!("detour_loop n {n}: {} blocks, {loops} loop(s), view build {t:?}", p.funcs[0].blocks.len());
    assert_eq!(loops, 1);
    assert!(t < BOUND, "the view build of {n} cold detours took {t:?} (bound {BOUND:?}): a hint lookup scans its list");
}

#[test]
fn a_chain_of_many_sibling_loops_builds_in_linear_time() {
    let n = size(16_000);
    let p = sibling_loops(n);
    let (t, loops) = build(&p);
    eprintln!("sibling_loops n {n}: {} blocks, {loops} loops, view build {t:?}", p.funcs[0].blocks.len());
    assert_eq!(loops, n);
    assert!(t < BOUND, "the view build of {n} sibling loops took {t:?} (bound {BOUND:?}): a test scans every loop");
}

#[test]
fn phi_last_reader_distinguishes_definition_late_operand_and_parallel_copy() {
    let ctx = mcx::MemoryContext::new("last use in phi block");
    let mut view = FnView::new_in(ctx.mcx());
    for case in 0..3 {
        let mut pb = ProgramBuilder::new();
        let f = pb.declare_func("f", &[Type::I64, Type::I64], &[Type::I64]);
        let mut fb = pb.define(f);
        let [start, n]: [Value; 2] = fb.params().try_into().unwrap();
        let head = fb.create_block(&[Type::I64, Type::I64, Type::I64]);
        let body = fb.create_block(&[]);
        let done = fb.create_block(&[]);
        let zero = fb.iconst(Type::I64, 0);
        let one = fb.iconst(Type::I64, 1);
        fb.br(head, &[start, n, zero]);
        fb.switch_to(head);
        fb.mark_loop_header(head);
        let [p, i, acc]: [Value; 3] = fb.block_params(head).try_into().unwrap();
        let more = fb.icmp(IntCond::Sgt, i, zero);
        fb.cond_br(more, (body, &[]), (done, &[]));
        fb.switch_to(body);
        let dec = fb.int_bin(IntBinOp::Sub, i, one);
        let before = (case == 0).then(|| fb.int_bin(IntBinOp::Xor, acc, p));
        let candidate = fb.int_bin(IntBinOp::Add, p, one);
        let out = match case {
            0 => before.unwrap(),
            1 => fb.int_bin(IntBinOp::Xor, acc, p),
            _ => p,
        };
        fb.br(head, &[candidate, dec, out]);
        fb.switch_to(done);
        fb.ret(&[acc]);
        let prog = pb.finish();
        view.rebuild(&prog.funcs[0], &NoImm);
        let expected = if case == 0 { p.0 } else { u32::MAX };
        assert_eq!(view.phi_reuse[candidate.index()], expected, "case {case}");
    }
}


#[test]
fn branch_constants_and_use_counts_survive_rebuilds() {
    let ctx = mcx::MemoryContext::new("branch constants and uses");
    let mut view = FnView::new_in(ctx.mcx());
    for case in [0, 1, 2, 3, 4, 0] {
        let mut pb = ProgramBuilder::new();
        let f = pb.declare_func("branch", &[Type::Bool, Type::I8], &[Type::Bool]);
        let mut fb = pb.define(f);
        let [flag, input]: [Value; 2] = fb.params().try_into().unwrap();
        let join = fb.create_block(&[Type::Bool]);
        let literal = fb.const_raw(Type::I8, 255);
        let zero = fb.iconst(Type::I8, 0);
        let arg = if case == 4 { input } else { literal };
        let cmp = fb.icmp(if case == 1 { IntCond::Ult } else { IntCond::Slt }, arg, zero);
        // A second read on the otherwise dead edge prevents dropping
        // the comparison, even when the two targets are identical.
        let other = if case == 2 { cmp } else { flag };
        fb.cond_br(cmp, (join, &[flag]), (join, &[other]));
        fb.switch_to(join);
        let returned = fb.block_params(join)[0];
        fb.ret(&[returned]);
        let mut p = pb.finish();
        let func = &mut p.funcs[f.index()];
        if case == 3 {
            // Model the pre-folded IR, retaining its original terminator.
            let inst = func.blocks[0].insts.iter_mut().find(|i| i.result == Some(cmp)).unwrap();
            inst.op = Op::Const { ty: Type::Bool, bits: 0 };
        }
        view.rebuild(func, &NoImm);
        let taken = match case { 0 => Some(0), 1 | 3 => Some(1), _ => None };
        assert_eq!(view.term_const[0], taken, "case {case}");
        assert_eq!(view.const_of[cmp.index()], (case == 3).then_some((Type::Bool, 0)));
        let mut counted = vec![0u32; view.direct_uses.len()];
        for i in 0..view.insts.len() as u32 {
            for &v in view.inst_operands(i) { counted[v as usize] += 1; }
        }
        for b in &func.blocks {
            for e in b.term.edges() {
                for v in &e.args { counted[v.index()] += 1; }
            }
        }
        assert_eq!(&view.direct_uses[..], &counted[..], "case {case}");
    }
}

#[test]
fn local_reuse_respects_stores_calls_and_block_size_boundaries() {
    let ctx = mcx::MemoryContext::new("block-local reuse");
    let mut view = FnView::new_in(ctx.mcx());
    for call in [false, true] {
        for extra in [0u32, 1, 8, 9] {
            let mut pb = ProgramBuilder::new();
            let f = pb.declare_func("uses", &[Type::Ptr, Type::I64, Type::I64], &[Type::I64]);
            let helper = pb.declare_func("helper", &[Type::I64; 9], &[]);
            pb.define(helper).ret(&[]);
            let mut fb = pb.define(f);
            let [p, x, y]: [Value; 3] = fb.params().try_into().unwrap();
            for i in 0..extra {
                fb.iconst(Type::I64, i as i64);
            }
            let first = fb.load(Type::I64, p, 0);
            let same = fb.load(Type::I64, p, 0);
            let before = fb.int_bin(IntBinOp::Add, x, y);
            if call {
                let _ = fb.call(helper, &[before; 9], None);
            } else {
                fb.store(p, 0, before);
            }
            let after = fb.load(Type::I64, p, 0);
            let add = fb.int_bin(IntBinOp::Add, x, y);
            let result = fb.int_bin(IntBinOp::Xor, same, after);
            fb.ret(&[result]);
            let prog = pb.finish();
            view.rebuild(&prog.funcs[f.index()], &NoImm);
            assert_eq!(view.blocks[0].inst_end, 8 + extra);
            assert_eq!(view.rename[same.index()], first.0);
            assert_eq!(view.rename[after.index()], after.0);
            assert_eq!(view.rename[add.index()], if call { add.0 } else { before.0 });
            if call {
                assert_eq!(view.inst_operands(3 + extra), &[before.0; 9]);
                assert_eq!(view.direct_uses[before.index()], 9);
            }
        }
    }
}

#[test]
fn cross_block_copy_chains_keep_their_sources_across_rebuilds() {
    let ctx = mcx::MemoryContext::new("cross-block copies");
    let mut view = FnView::new_in(ctx.mcx());
    for inverse in [true, false, true] {
        let mut pb = ProgramBuilder::new();
        let f = pb.declare_func("copies", &[Type::Bool, Type::Ptr], &[Type::I64, Type::Ptr]);
        let mut fb = pb.define(f);
        let [flag, ptr]: [Value; 2] = fb.params().try_into().unwrap();
        // Definition order and block number intentionally disagree.
        let last = fb.create_block(&[]);
        let producer = fb.create_block(&[]);
        let one = fb.const_raw(Type::Bool, 1);
        let zero = fb.iconst(Type::I64, 0);
        fb.br(producer, &[]);
        fb.switch_to(producer);
        let neg = fb.int_bin(IntBinOp::Xor, one, flag);
        let raw = fb.conv(ConvOp::PtrToInt, Type::I64, ptr);
        fb.br(last, &[]);
        fb.switch_to(last);
        let bit = fb.int_bin(IntBinOp::Xor, if inverse { neg } else { flag }, one);
        let extended = fb.conv(ConvOp::Zext, Type::I64, bit);
        let result = fb.int_bin(IntBinOp::Add, extended, zero);
        let back = fb.conv(ConvOp::IntToPtr, Type::Ptr, raw);
        let index = fb.iconst(Type::I64, 2);
        let addr = fb.ptr_add(back, index, 4, -8);
        fb.ret(&[result, addr]);
        let prog = pb.finish();
        view.rebuild(&prog.funcs[0], &NoImm);
        assert_eq!(view.rename[addr.index()], ptr.0);
        assert_eq!(view.rename[result.index()], if inverse { flag.0 } else { bit.0 });
    }
}
