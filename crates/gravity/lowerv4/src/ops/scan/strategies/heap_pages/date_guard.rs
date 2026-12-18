//! An absent preferred timestamp in a complete tuple can expose a
//! rejected fallback before walking a long run of variable-width cells.
//! The usual filter still checks the actual fallback and the NULL.
//! Only simple predicates that cannot raise or dereference skipped
//! values can see placeholder cells on this already rejected row.
use super::*;
use crate::frame::px::ExId;
use gravity_expr::emit::ParamNeed;
use types_core::catalog::{BOOLOID, TIMESTAMPOID, TIMESTAMPTZOID};
use types_nodes::{Node, NodeTag as T};

#[derive(Clone, Copy)]
pub(super) struct Gate {
    first: usize,
    later: usize,
    bound: ExId,
    cmp: IntCond,
}

pub(super) fn plain(n: Node<'_>, rt: i32) -> bool {
    let mut simple = true;
    let known = gravity_decompose::expr::walk(n, &mut |x| {
        simple &= match x.node_tag() {
            T::T_Var => x.as_var().is_some_and(|v| v.varno == rt && v.varlevelsup == 0
                && v.varattno > 0 && v.varnullingrels.is_empty() && v.vartype == BOOLOID),
            T::T_Const => x.as_const().is_some_and(|v| v.consttype == BOOLOID),
            T::T_BoolExpr | T::T_BooleanTest | T::T_CoalesceExpr => true,
            _ => false,
        };
        true
    });
    known && simple
}

pub(super) fn plan(px: &mut Px<'_, '_>, k: usize, walk: &[Att], cols: &[PageCol]) -> Option<Gate> {
    let last = cols.last()?;
    if walk.len() < 9 || last.notnull || !matches!(last.cell.typid, TIMESTAMPOID | TIMESTAMPTZOID) {
        return None;
    }
    let gx = px.gx;
    let p = &gx.pipelines()[k];
    let Source::Range { scanrelid, .. } = &p.source else { return None };
    let rt = *scanrelid as i32;
    let mut gate = None;
    for (j, op) in p.ops.iter().enumerate() {
        let Op::Filter(q) = op else { break };
        let n = q.as_list().map_or(1, |l| l.len());
        for i in 0..n {
            let term = q.as_list().map_or(*q, |l| l.nth(i));
            if plain(term, rt) { continue; }
            if term.as_null_test().is_some_and(|t| !t.argisrow && t.arg.and_then(|a| a.as_var()).is_some_and(|v|
                v.varno == rt && v.varlevelsup == 0 && v.varattno > 0 && v.varnullingrels.is_empty())) {
                continue;
            }
            let cmp = term.as_op_expr()?;
            if cmp.args.len() != 2 || cmp.opretset || cmp.opresulttype != BOOLOID { return None; }
            let (_, ty, right, strategy) = gravity_decompose::effects::builtin_btree_member(cmp.opno)?;
            if !matches!(ty, TIMESTAMPOID | TIMESTAMPTZOID) || ty != right
                || gravity_decompose::effects::builtin_oper(cmp.opno)?.code != cmp.opfuncid { return None; }
            let cond = match strategy {
                1 => IntCond::Slt,
                2 => IntCond::Sle,
                4 => IntCond::Sge,
                5 => IntCond::Sgt,
                _ => return None,
            };
            let expr = cmp.args.nth(0).as_coalesce_expr()?;
            let c = cmp.args.nth(1).as_const()?;
            if c.consttype != ty || !c.constbyval || c.constlen != 8 || c.constisnull
                || expr.coalescetype != ty || expr.args.len() != 2 { return None; }
            let valid = |x: Node<'_>| {
                let v = x.as_var()?;
                (v.varno == rt && v.varlevelsup == 0 && v.varattno > 0 && v.varnullingrels.is_empty()
                    && v.vartype == ty).then_some(v.varattno as usize)
            };
            let later = valid(expr.args.nth(0))?;
            let first = valid(expr.args.nth(1))?;
            if later != walk.len() || first + 6 >= later
                || !matches!(walk[first-1], Att::Fixed(8)) || !matches!(walk[later-1], Att::Fixed(8))
                || !cols.iter().any(|c| c.attno as usize == first && c.cell.typid == ty)
                || !cols.iter().any(|c| c.attno as usize == later && c.cell.typid == ty && !c.notnull)
                || cols.iter().any(|c| c.attno as usize > first && c.notnull && !matches!(walk[c.attno as usize - 1], Att::Fixed(_)))
                || walk[first..later-1].iter().filter(|a| matches!(a, Att::Varlena(_))).take(5).count() < 5
            { return None; }
            let bound = *crate::step::expr::quals(px, k, j).get(i)?;
            let e = px.placed(bound);
            if e.places.len() != 1 || !matches!(e.needs.as_slice(), [ParamNeed::Const(_)]) { return None; }
            if gate.is_none() {
                gate = Some(Gate { first, later, bound, cmp: cond });
            }
        }
    }
    gate
}

impl Gate {
    pub(super) fn at(self, a: usize) -> bool {
        a == self.first
    }

    pub(super) fn emit(self, b: &mut FunctionBuilder<'_>, env: &Env, tup: Value, done: Block,
        prefix: &[(Value, Value)], cols: &[PageCol], walk: &[Att]) {
        let Some(&(t, null)) = prefix.last() else { return };
        let i = self.later - 1;
        let bits = b.load_zext(Type::I8, tup, T_BITS + (i / 8) as i32);
        let mask = b.iconst(Type::I64, 1 << (i % 8));
        let bit = b.int_bin(IntBinOp::And, bits, mask);
        let missing = b.icmp(IntCond::Eq, bit, env.zero);
        let (values, nulls) = crate::frame::hoist::words(b, env, env.node, self.bound);
        let ok = b.icmp(self.cmp, t, values[0]);
        let yes = b.bconst(true);
        let reject = b.int_bin(IntBinOp::Xor, ok, yes);
        let reject = b.int_bin(IntBinOp::Or, reject, null);
        let reject = b.int_bin(IntBinOp::Or, reject, nulls[0]);
        let skip = b.int_bin(IntBinOp::And, missing, reject);
        let mut args = prefix.iter().flat_map(|&(v, n)| [v, n]).collect_in(env.mcx);
        let absent = b.bconst(true);
        let ptr = b.conv(ConvOp::PtrToInt, Type::I64, tup);
        for c in &cols[prefix.len()..] {
            let word = if matches!(walk[c.attno as usize - 1], Att::Fixed(_)) { env.zero } else { ptr };
            args.push_in(word);
            args.push_in(absent);
        }
        let next = b.create_block(&[]);
        b.cond_br(skip, (done, &args[..]), (next, &[]));
        b.switch_to(next);
    }
}
