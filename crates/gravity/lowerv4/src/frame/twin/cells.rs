//! Share identical scalar-reader programs over a materialized CTE. The
//! consumer, frame, lifetime and scheduling of each pipeline stay separate.
//! Only its machine code is shared. A change to an opcode, predicate or
//! branch that cannot be explained by a typed argument keeps it separate.
use super::*;

/// The field that may change at (block, instruction). A parameter is
/// reused only for the same typed pair of values across every group member.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Edit {
    block: u32,
    inst: u32,
    arg: u8,
}

struct Match<'m> {
    edits: PgVec<'m, Edit>,
    fields: PgVec<'m, (Type, u64, u64)>,
}

// Keep this pass linear in IR size after sorting by function shape. In
// particular, cap operand substitution and the number of extra arguments.
const MAX_ARGS: usize = 12;

fn compare<'m>(ir: &Program, t: &Function, a: &Function, mcx: Mcx<'m>) -> Result<Match<'m>, u8> {
    if t.params != a.params || t.returns != a.returns || t.values != a.values || t.stack_slots != a.stack_slots
        || t.entry != a.entry || t.blocks.len() != a.blocks.len()
        || t.hints.cold_blocks != a.hints.cold_blocks || t.hints.loop_headers != a.hints.loop_headers
        || t.hints.remat != a.hints.remat || t.hints.nowrap != a.hints.nowrap
    {
        return Err(1);
    }
    let mut found = Match { edits: PgVec::new_in(mcx), fields: PgVec::new_in(mcx) };
    for (b, (left, right)) in t.blocks.iter().zip(a.blocks.iter()).enumerate() {
        if left.params != right.params || left.term != right.term || left.insts.len() != right.insts.len() {
            return Err(3);
        }
        for (i, (l, r)) in left.insts.iter().zip(right.insts.iter()).enumerate() {
            if l == r { continue; }
            if l.result != r.result { return Err(4); }
            let field = match (&l.op, &r.op) {
                (Op::Const { ty: x, bits: p }, Op::Const { ty: y, bits: q }) if x == y
                    && matches!(x, Type::Bool | Type::I8 | Type::I16 | Type::I32 | Type::I64) => (*x, *p, *q),
                (Op::CallHost { callee: x, args: p }, Op::CallHost { callee: y, args: q })
                    if p == q && ir.host_fn(*x) == ir.host_fn(*y) => continue,
                (x, y) => {
                    let (p, off) = addr(x).ok_or(5u8)?;
                    let (q, to) = addr(y).ok_or(6u8)?;
                    if p != q || !same_but_offset(x, y) { return Err(7); }
                    // addr sign-extends the original i32. PtrAdd is
                    // wrapping address arithmetic, so moving that exact
                    // term to a separate PtrAdd preserves the address.
                    (Type::I64, off as u64, to as u64)
                }
            };
            let index = found.fields.iter().position(|&p| p == field);
            let arg = match index {
                Some(k) => k,
                None if found.fields.len() < MAX_ARGS => {
                    let k = found.fields.len();
                    found.fields.push_in(field);
                    k
                }
                None => return Err(8),
            };
            if found.edits.len() >= 64 { return Err(9); }
            found.edits.push_in(Edit { block: b as u32, inst: i as u32, arg: arg as u8 });
        }
    }
    Ok(found)
}

/// The stub uses the existing twin ABI. Pass signed displacements, so
/// individual state words need not move in lockstep with literal words.
/// Derive each pointer immediately before its use, inside the same guard.
fn body(t: &Function, site: usize, edits: &[Edit], tys: &[Type], m: &Mint, mcx: Mcx<'_>) -> Function {
    let mut f = template(t, &PgVec::new_in(mcx), site as i64, m, mcx);
    let base = f.values.len() as u32;
    let entry = f.entry.index();
    for &ty in tys {
        let v = Value(f.values.len() as u32);
        f.values.push(ty);
        f.params.push(ty);
        f.blocks[entry].params = m.appended(&f.blocks[entry].params, v);
    }
    let mut replaced: PgVec<'_, (Value, Value)> = PgVec::new_in(mcx);
    for &Edit { block, inst, arg } in edits.iter().rev() {
        let arg = Value(base + u32::from(arg));
        let list = &mut f.blocks[block as usize].insts;
        let i = inst as usize;
        if matches!(list[i].op, Op::Const { .. }) {
            replaced.extend_in(list[i].result.map(|v| (v, arg)));
        } else {
            let (ptr, _) = addr(&list[i].op).expect("an address verified by compare");
            let adjusted = Value(f.values.len() as u32);
            f.values.push(Type::Ptr);
            set_addr(&mut list[i].op, adjusted, 0);
            list.insert(i, Instruction {
                result: Some(adjusted),
                op: Op::PtrAdd { base: ptr, index: arg, scale: 1, offset: 0 },
            });
        }
    }
    if !replaced.is_empty() {
        let mut swap = |v: &mut Value| {
            if let Some(&(_, arg)) = replaced.iter().find(|p| p.0 == *v) { *v = arg; }
        };
        for b in f.blocks.iter_mut() {
            b.insts.iter_mut().for_each(|i| operands_mut(&mut i.op, &mut swap));
            terminator_mut(&mut b.term, &mut swap);
        }
    }
    f
}

/// Sort indices, never pipelines. Alternating producer/consumer entries
/// with the same serial shape can share without reordering any execution.
pub(crate) fn fold<'m>(
    ir: &mut Program, fs: &[Func], bounded: &mut [PgVec<'m, Block>], members: &mut [usize],
    site: usize, node: i32, mcx: Mcx<'m>,
) -> PgVec<'m, (Func, PgVec<'m, Block>)> {
    let mut out = PgVec::new_in(mcx);
    members.sort_unstable_by_key(|&k| {
        let f = ir.func(fs[k]);
        (f.blocks.len(), f.values.len(), k)
    });
    let mint = ir.mint();
    let mut i = 0;
    while i + 1 < members.len() {
        let k = members[i];
        let t = ir.func(fs[k]);
        if t.params != [Type::Ptr] || t.returns.len() > 1 {
            i += 1;
            continue;
        }
        let mut group: PgVec<'m, Arm<'m>> = PgVec::new_in(mcx);
        let mut edits = PgVec::new_in(mcx);
        let mut tys = PgVec::new_in(mcx);
        let mut j = i + 1;
        while j < members.len() {
            check_interrupts(node);
            let next = members[j];
            let a = ir.func(fs[next]);
            let result = if bounded[k] == bounded[next] {
                compare(ir, t, a, mcx)
            } else {
                Err(10)
            };
            let Ok(shape) = result else { break };
            if group.is_empty() {
                edits = shape.edits;
                tys = shape.fields.iter().map(|p| p.0).collect_in(mcx);
                let consts = shape.fields.iter().map(|p| p.1).collect_in(mcx);
                group.push_in(Arm { k, site: site as i64, shift: 0, consts });
            } else if shape.edits != edits || shape.fields.len() != tys.len() {
                break;
            }
            let consts = shape.fields.iter().map(|p| p.2).collect_in(mcx);
            group.push_in(Arm { k: next, site: site as i64, shift: 0, consts });
            j += 1;
        }
        i = j;
        if group.is_empty() { continue; }
        let returns = mcx::to_vec_in(&t.returns[..], mcx);
        let shared = body(t, site, &edits, &tys, &mint, mcx);
        let id = Func(ir.funcs.len() as u32);
        ir.funcs.push(shared);
        out.push_in((id, core::mem::replace(&mut bounded[k], PgVec::new_in(mcx))));
        for a in group.iter() {
            let f = &mut ir.funcs[fs[a.k].index()];
            *f = stub(core::mem::replace(&mut f.name, mint.str("")), &returns, id, a, &tys, &mint);
            bounded[a.k].clear();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use gravity_ir::builder::ProgramBuilder;
    use gravity_ir::IntBinOp;

    #[test]
    fn shared_readers_retain_independent_state_and_parameter_words() {
        let mut pb = ProgramBuilder::new();
        let fs: Vec<Func> = (0..4).map(|i| pb.declare_func(&format!("cell{i}"), &[Type::Ptr], &[Type::I64])).collect(); // alloc: Program
        let frame = site_off(1) + gravity_abi::site::site::KEYS;
        for (i, &f) in fs.iter().enumerate() {
            let mut b = pb.define(f);
            let ctx = b.params()[0];
            let params = b.load(Type::Ptr, ctx, hdr::PARAMS as i32);
            let nulls = b.load(Type::Ptr, ctx, hdr::PARAMS_NULL as i32);
            let state = b.load(Type::Ptr, ctx, frame as i32);
            let w = i as i32 * 2 + 1;
            let lit = b.load(Type::I64, params, 8 * w);
            let null = b.load_zext(Type::I8, nulls, w);
            let n = 3 * i as i32 + 4;
            // Distinct signed offsets relative to an interior pointer.
            let high = b.iconst(Type::I64, 14);
            let top = b.ptr_add(state, high, 8, 0);
            let prev = b.load(Type::I64, top, (n - 14) * 8);
            let step = b.iconst(Type::I64, 11 + i as i64);
            let val = b.int_bin(IntBinOp::Add, prev, lit);
            let val = b.int_bin(if i == 3 { IntBinOp::Sub } else { IntBinOp::Add }, val, step);
            b.store(state, (n + 1) * 8, val);
            let ret = b.int_bin(IntBinOp::Add, val, null);
            b.ret(&[ret]);
        }
        let mut ir = pb.finish();
        let execute = |p: &Program| {
            let words = [11u64, 19, 8, 45, 0, 57, 99, 88];
            let nulls = [0u8, 1, 0, 0, 1, 1, 0, 0];
            let mut state = [17u64; 16];
            let mut ctx = vec![0u64; site_off(2) / 8]; // alloc: Program
            ctx[hdr::PARAMS / 8] = words.as_ptr() as u64;
            ctx[hdr::PARAMS_NULL / 8] = nulls.as_ptr() as u64;
            ctx[frame / 8] = state.as_mut_ptr() as u64;
            let out: [u64; 4] = core::array::from_fn(|k| {
                gravity_interp::Interp::new(p).run(fs[k], &[ctx.as_mut_ptr() as u64]).expect("reader runs")[0]
            });
            (out, state)
        };
        let before = execute(&ir);
        let last = ir.clone();
        let rig = mcx::MemoryContext::new("test");
        let mut bounded: [PgVec<'_, Block>; 4] = core::array::from_fn(|_| PgVec::new_in(rig.mcx()));
        let twins = fold(&mut ir, &fs, &mut bounded, &mut [2, 3, 0, 1], 1, 0, rig.mcx());
        assert_eq!(twins.len(), 1);
        assert_eq!(ir.func(fs[3]), last.func(fs[3]), "the subtraction has a different opcode");
        assert!(gravity_ir::verify::verify(&ir).is_ok());
        assert_eq!(execute(&ir), before);
    }
}
