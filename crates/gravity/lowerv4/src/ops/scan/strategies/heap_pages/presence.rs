//! A top-level IS NOT NULL on a late field is already false when its
//! bit is clear. Read that bit only after the header proved this is a
//! complete tuple with a bitmap. Neither short rows (missing defaults)
//! nor the host's fallback lanes are interpreted as physical tuples.
use super::*;
use types_nodes::primnodes::NullTestType;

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
            let test = term.as_null_test()?;
            let v = test.arg?.as_var()?;
            if test.argisrow || v.varno != rt || v.varlevelsup != 0 || v.varattno <= 0
                || !v.varnullingrels.is_empty() || v.vartype == 0
            { return None; }
            if test.nulltesttype != NullTestType::IS_NOT_NULL { continue; }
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
