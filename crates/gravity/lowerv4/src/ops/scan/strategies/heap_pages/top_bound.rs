//! A bounded sort over bare heap columns can check its first key while
//! walking a complete tuple. The sort owns and resets its per-worker bound.
//! Equal keys still need the remaining columns, including tie breakers.
use super::*;
use crate::face::end::FetchBound;
use crate::ops::sort::strategies::bound_first::Bound;
use crate::rep::word::order::{fold, int_order, Folded};
use types_core::catalog::{DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID};

#[derive(Clone, Copy)]
pub(super) struct Key {
    pub attr: usize,
    cut: FetchBound,
}

pub(super) fn plan(px: &Px<'_, '_>, k: usize, cut: FetchBound, page: &PagesMech<'_>) -> Option<Key> {
    if page.ctid || page.set || page.tableoid || page.late_at != 0 || page.day_gate.is_some() {
        return None;
    }
    let p = &px.gx.pipelines()[k];
    let Source::Range { scanrelid, .. } = &p.source else { return None };
    let rt = *scanrelid as i32;
    let [before @ .., Op::Project(input), Op::Sort(sort)] = &p.ops[..] else { return None };
    if sort.presorted != 0 { return None; }
    // Skipping the row must not suppress an error or an observable call.
    // The fetch end already requires a projection of plain column references.
    for op in before {
        let Op::Filter(q) = op else { return None };
        for i in 0..q.as_list().map_or(1, |l| l.len()) {
            let term = q.as_list().map_or(*q, |l| l.nth(i));
            if !date_guard::plain(term, rt) { return None; }
        }
    }
    let v = input.iter().filter_map(|n| n.as_target_entry()).nth(cut.column)?.expr.as_var()?;
    if v.varno != rt || v.varlevelsup != 0 || v.varattno <= 0 || !v.varnullingrels.is_empty()
        || !matches!(v.vartype, INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID)
    { return None; }
    let attr = v.varattno as usize - 1;
    if page.walk.len() <= attr + 5 || !matches!(page.walk.get(attr), Some(Att::Fixed(2 | 4 | 8)))
        || !page.cols.iter().any(|c| c.attno == v.varattno && c.cell.typid == v.vartype)
    { return None; }
    Some(Key { attr, cut })
}

impl Key {
    pub(super) fn check(self, b: &mut FunctionBuilder<'_>, env: &Env, v: Value, null: Value, len: u8, fail: Block) {
        let image = int_order(b, v, len as i16, true);
        let Folded::Pair(pair) = fold(b, image, Some(null), false, self.cut.desc, self.cut.nulls_first)
            else { unreachable!() };
        let bound = Bound { slot: self.cut.slot, word: self.cut.word };
        let keep = bound.passes(b, env, pair);
        let rest = b.create_block(&[]);
        b.cond_br(keep, (rest, &[]), (fail, &[]));
        b.switch_to(rest);
    }
}
