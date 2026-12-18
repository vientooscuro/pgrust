//! A top-level IS NOT NULL or strict text equality cannot pass when its
//! bit is clear. Read that bit only after the header proved this is a
//! complete tuple with a bitmap. Neither short rows (missing defaults)
//! nor the host's fallback lanes are interpreted as physical tuples.
use super::*;
use types_core::catalog::{BOOLOID, DEFAULT_COLLATION_OID, TEXTOID};
use types_nodes::primnodes::NullTestType;
use types_nodes::{Node, NodeTag};

// Only a literal can be skipped with the NULL field. An expression on
// the other side may still throw or have side effects before the strict
// call. DistinctExpr also uses text equality but must read NULL rows.
fn strict_text(term: Node<'_>) -> Option<Node<'_>> {
    let op = term.as_op_expr()?;
    if term.node_tag() != NodeTag::T_OpExpr || op.opno != 98 || op.opretset
        || op.opresulttype != BOOLOID || op.inputcollid != DEFAULT_COLLATION_OID
        || op.args.len() != 2 || gravity_decompose::effects::builtin_oper(op.opno)?.code != op.opfuncid
    { return None; }
    let f = gravity_decompose::effects::builtin_func(op.opfuncid)?;
    if !f.strict || !f.leakproof || f.volatility != gravity_decompose::effects::Volatility::Immutable {
        return None;
    }
    let left = op.args.nth(0);
    let v = left.as_var()?;
    let c = op.args.nth(1).as_const()?;
    (v.vartype == TEXTOID && v.varcollid == DEFAULT_COLLATION_OID
        && c.consttype == TEXTOID && c.constcollid == DEFAULT_COLLATION_OID && !c.constisnull && !c.constbyval && c.constlen == -1).then_some(left)
}

pub(super) fn plan(px: &Px<'_, '_>, k: usize, walk: &[Att], cols: &[PageCol]) -> Option<usize> {
    if walk.len() < 8 {
        return None;
    }
    let p = &px.gx.pipelines()[k];
    let Source::Range { scanrelid, .. } = &p.source else { return None };
    let rt = *scanrelid as i32;
    for op in p.ops.iter() {
        let Op::Filter(q) = op else { break };
        for i in 0..q.as_list().map_or(1, |l| l.len()) {
            let term = q.as_list().map_or(*q, |l| l.nth(i));
            // Only column reads and boolean connectives may precede
            // the test. Do not bypass an error, a subplan or a function.
            if date_guard::plain(term, rt) { continue; }
            let (field, required) = if let Some(test) = term.as_null_test() {
                if test.argisrow { return None; }
                (test.arg?, test.nulltesttype == NullTestType::IS_NOT_NULL)
            } else {
                (strict_text(term)?, true)
            };
            let v = field.as_var()?;
            if v.varno != rt || v.varlevelsup != 0 || v.varattno <= 0
                || !v.varnullingrels.is_empty() || v.vartype == 0
            { return None; }
            if !required { continue; }
            let attr = v.varattno as usize - 1;
            if matches!(walk.get(attr), Some(Att::Varlena(_)))
                && cols.iter().any(|c| c.attno == v.varattno && c.cell.typid == v.vartype && !c.notnull)
                && walk[..attr].iter().filter(|x| matches!(x, Att::Varlena(_))).take(6).count() == 6
            {
                return Some(attr);
            }
        }
    }
    None
}

pub(super) fn reject(b: &mut FunctionBuilder<'_>, env: &Env, tup: Value, attr: usize, fail: Block) {
    let bits = b.load_zext(Type::I8, tup, T_BITS + (attr / 8) as i32);
    let mask = b.iconst(Type::I64, 1 << (attr % 8));
    let bit = b.int_bin(IntBinOp::And, bits, mask);
    let missing = b.icmp(IntCond::Eq, bit, env.zero);
    let present = b.create_block(&[]);
    b.cond_br(missing, (fail, &[]), (present, &[]));
    b.switch_to(present);
}
