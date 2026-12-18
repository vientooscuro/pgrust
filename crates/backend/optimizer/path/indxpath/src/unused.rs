//! Skip only plain B-trees for which both build_index_paths and the
//! parameterized clause search must return empty.
use super::{IndexOptInfo, Node, PgResult, PlannerRun, RelId};
use types_core::catalog::{FirstUnpinnedObjectId, BOOLOID};
use types_pathnodes::{relids, EcId, RELOPT_BASEREL};

// Collisions retain extra indexes. They can never hide a needed column.
fn bit(att: i32) -> u64 {
    1u64 << (att as u32 & 63)
}

// The full matcher can also strip PlaceHolderVars and nested relabels.
// Leave those (and all nontrivial EC members) to the full matcher.
fn operand(node: Node<'_>, relid: i32) -> Option<u64> {
    let arg = node.as_relabel_type().map_or(node, |cast| cast.arg);
    if let Some(v) = arg.as_var() {
        Some(if v.varno == relid { bit(v.varattno as i32) } else { 0 })
    } else if arg.as_const().is_some() || arg.as_param().is_some() {
        Some(0)
    } else {
        None
    }
}

pub(super) struct Columns {
    keys: u64,
    target: u64,
    ordered: bool,
    ec_count: usize,
}

impl Columns {
    pub(super) fn for_rel(run: &PlannerRun<'_>, rel: RelId) -> Option<Self> {
        let r = run.root.rel(rel);
        if r.indexlist.len() < 4 || r.reloptkind != RELOPT_BASEREL || !run.root.ec_merging_done
            || !relids::relids_is_empty(&r.lateral_relids)
            || relids::relids_singleton_member(&r.relids) != Some(r.relid as i32)
        {
            return None;
        }
        let mut target = 0;
        for &id in run.root.pathtarget(r.pathtarget_id?).exprs.iter() {
            let v = run.root.expr_node(id).as_var()?;
            if v.varlevelsup == 0 && v.varno == r.relid as i32 && v.varattno > 0 {
                target |= bit(v.varattno as i32);
            }
        }
        if target == 0 {
            return None;
        }
        let mut keys = 0;
        for &id in r.baserestrictinfo.iter().chain(r.joininfo.iter()) {
            let op = run.root.expr_node(run.root.rinfo(id).clause).as_op_expr()?;
            if op.args.len() != 2 {
                return None;
            }
            for arg in op.args.iter() {
                keys |= operand(arg, r.relid as i32)?;
            }
        }
        let ordered = !r.joininfo.is_empty() || r.has_eclass_joins
            || !run.root.group_pathkeys.is_empty() || !run.root.query_pathkeys.is_empty();
        let ec_count = run.root.eq_classes.len();
        if ordered {
            // Include constant ECs too. They can suppress a leading sort key
            // and expose the next one, in either scan direction.
            for i in 0..ec_count {
                let ec = run.root.ec(EcId(i as u32));
                if !ec.ec_childmembers.is_empty() {
                    return None;
                }
                for &id in ec.ec_members.iter() {
                    let expr = *run.root.expr_node(run.root.em(id).em_expr);
                    keys |= operand(expr, r.relid as i32)?;
                }
            }
        }
        Some(Self { keys, target, ordered, ec_count })
    }

    pub(super) fn unused(&self, run: &PlannerRun<'_>, rel: RelId, ix: &IndexOptInfo<'_>) -> PgResult<bool> {
        if ix.relam != types_core::BTREE_AM_OID || ix.rel != Some(rel)
            || ix.hypothetical || ix.predOK.get() || ix.nkeycolumns <= 0
            || !ix.indpred.is_empty() || !ix.indexprs.is_empty() || ix.sortopfamily.is_empty()
            || ix.opcintype[0] >= FirstUnpinnedObjectId || ix.opcintype[0] == BOOLOID
            || ix.sortopfamily[0] >= FirstUnpinnedObjectId
            || run.root.eq_classes.len() != self.ec_count
            || ix.indrestrictinfo.borrow().as_slice() != run.root.rel(rel).baserestrictinfo.as_slice()
        {
            return Ok(false);
        }
        let mut offered = 0;
        for (i, &att) in ix.indexkeys.iter().enumerate() {
            if att <= 0 {
                return Ok(false);
            }
            let mask = bit(att);
            if i < ix.nkeycolumns as usize && (self.keys & mask != 0
                || ix.opfamily[i] >= FirstUnpinnedObjectId
                || ix.opfamily[i] == super::BOOL_BTREE_FAM_OID
                || ix.opfamily[i] == super::BOOL_HASH_FAM_OID)
            {
                return Ok(false);
            }
            offered |= mask;
        }
        // INCLUDE columns can make a scan worthwhile even without quals.
        if self.target & !offered == 0 {
            return Ok(false);
        }
        if self.ordered {
            let Some(key) = run.root.expr_node(ix.indextlist[0]).as_target_entry()
                .and_then(|te| te.expr.as_var()) else {
                return Ok(false);
            };
            if key.varlevelsup != 0 || key.varno != run.root.rel(rel).relid as i32
                || key.varattno as i32 != ix.indexkeys[0] || key.vartype != ix.opcintype[0]
                || key.varcollid != ix.indexcollations[0]
            {
                return Ok(false);
            }
            // Keep the normal leading-key catalog lookups, including errors.
            let family = ix.sortopfamily[0];
            let ty = ix.opcintype[0];
            let eq = lsyscache::run_memo::sort_equality_op(run, family, ty)?;
            if eq == 0 || lsyscache::run_memo::get_mergejoin_opfamilies(run, eq)?.is_empty() {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
