//! A plan's columns against the tables it reads and writes: PostgreSQL's CheckVarSlotCompatibility (at an expression's
//! first row) and ExecCheckPlanOutput (at a write's start). A program reads and forms a table's rows by the table's own
//! layout and takes the values as the plan's types: of another type they are a wrong answer, a corrupt row or a wild
//! pointer. A plan is made anew when its tables change; this is for one that was not, and for the stored expressions of a
//! view, a rule or a function's body over a column whose catalog row was edited. Asked before any program is made, whoever
//! asks for one: a program is filed under the plan's types, by an EXPLAIN too, and retired by any change of the table
//! (`GraphTpl::deps`), so a program found has passed.
use gravity_expr::nodes::func::expr_type;
use gravity_expr::nodes::tuple::{column_type_mismatch, row_type_mismatch as mismatch};
use gravity_expr::nodes::var::check_column;
use types_core::Oid;
use types_error::{PgError, PgResult};
use types_nodes::list::{IntList, NodeList};
use types_nodes::nodes_enums::CmdType;
use types_nodes::parsenodes::{RTEKind, RangeTblEntry};
use types_nodes::plannodes::ModifyTable;
use types_nodes::primnodes::{TargetEntry, Var, INDEX_VAR};
use types_rel::Relation;
use types_tuple::TupleDescData;

use super::{Mcx, NoLock, Node, PlannedStmt};
use crate::inputs::knobs::tier0::plan_nodes;

/// The function PostgreSQL names in the first of the errors, on each of them here (`raised`).
const ROUTINE: &str = "CheckVarSlotCompatibility";

pub(super) fn check(pstmt: &PlannedStmt<'_>, nodes: &[Node<'_>], mcx: Mcx<'_>) -> PgResult<()> {
    checked(pstmt, nodes, mcx).map_err(|e| Box::new((*e).with_funcname(ROUTINE))) // alloc: Cold
}

/// `e` is `check`'s: PostgreSQL's EXPLAIN evaluates no Var and forms no row, and prints the plan.
pub(crate) fn raised(e: &PgError) -> bool {
    e.location().and_then(|l| l.funcname.as_deref()) == Some(ROUTINE)
}

fn checked(pstmt: &PlannedStmt<'_>, nodes: &[Node<'_>], mcx: Mcx<'_>) -> PgResult<()> {
    let mut tables = Tables { pstmt, mcx, open: None };
    // bounded("other: the plan's own expression nodes, walked once a lowering")
    for v in nodes.iter().filter_map(|n| n.as_var()).filter(|v| v.varlevelsup == 0) {
        tables.column(v.varno, v.varattno, v.vartype)?;
    }
    // the keys an index is searched by: PostgreSQL compares them unchecked
    let mut plans = Vec::new(); // alloc: Cold
    pstmt.subplans.iter().flatten().chain(pstmt.planTree).for_each(|root| plan_nodes(root, &mut plans));
    for (_, n) in &plans {
        if let Some(keys) = n.as_index_scan().map(|s| &s.indexqualorig).or_else(|| n.as_bitmap_index_scan().map(|s| &s.indexqualorig)) {
            each_var(keys, &mut |v| tables.column(v.varno, v.varattno, v.vartype))?;
            if let Some(s) = n.as_index_scan() {
                each_var(&s.indexorderbyorig, &mut |v| tables.column(v.varno, v.varattno, v.vartype))?;
            }
        } else if let Some(s) = n.as_index_only_scan() {
            // its columns are the index's, each a table's column or an expression over them
            let p = &s.scan.plan;
            for list in [&p.targetlist, &p.qual, &s.indexqual, &s.recheckqual, &s.indexorderby] {
                each_var(list, &mut |v| {
                    let at = v.varattno as usize;
                    let of = (v.varno == INDEX_VAR && v.varattno > 0 && at <= s.indextlist.len()).then(|| s.indextlist.nth(at - 1).as_target_entry()).flatten();
                    match of.map(|te| (te.expr, te.expr.as_var())) {
                        Some((_, Some(col))) => tables.column(col.varno, col.varattno, v.vartype),
                        Some((e, None)) if expr_type(e) != v.vartype => Err(column_type_mismatch(expr_type(e), at, v.vartype)),
                        _ => Ok(()),
                    }
                })?;
            }
        }
    }
    drop(tables);
    pstmt.planTree.into_iter().chain(pstmt.subplans.iter().flatten()).filter_map(|n| n.as_modify_table()).try_for_each(|m| written(pstmt, m, mcx))
}

/// The tables a plan names, the last one asked about open.
struct Tables<'a, 'p, 'm> {
    pstmt: &'a PlannedStmt<'p>,
    mcx: Mcx<'m>,
    open: Option<(Oid, Relation<'m>)>,
}

impl Tables<'_, '_, '_> {
    /// Column `attno` of range table entry `varno`, when that is a table, is of type `typ`.
    fn column(&mut self, varno: i32, attno: i16, typ: Oid) -> PgResult<()> {
        let Some(rte) = u32::try_from(varno).ok().filter(|_| attno > 0).and_then(|rti| relation(self.pstmt, rti)) else { return Ok(()) };
        if self.open.as_ref().is_none_or(|o| o.0 != rte.relid) {
            self.open = Some((rte.relid, table::table_open(self.mcx, rte.relid, NoLock)?));
        }
        self.open.as_ref().map_or(Ok(()), |(_, rel)| check_column(attno, typ, &rel.rd_att))
    }
}

/// `f` over the columns `list`'s expressions read, to its first error.
fn each_var<'p>(list: &NodeList<'p>, f: &mut dyn FnMut(&Var<'p>) -> PgResult<()>) -> PgResult<()> {
    let mut found = Ok(());
    for e in list.iter() {
        gravity_decompose::expr::walk(e.as_target_entry().map_or(e, |t| t.expr), &mut |x| {
            if let (Ok(()), Some(v)) = (&found, x.as_var().filter(|v| v.varlevelsup == 0)) {
                found = f(v);
            }
            found.is_ok()
        });
    }
    found
}

fn relation<'p>(pstmt: &PlannedStmt<'p>, rti: u32) -> Option<&'p RangeTblEntry<'p>> {
    let at = (rti as usize).checked_sub(1).filter(|&at| at < pstmt.rtable.len())?;
    pstmt.rtable.nth(at).as_range_tbl_entry().filter(|r| r.rtekind == RTEKind::RTE_RELATION)
}

fn nth<'p>(l: &NodeList<'p>, i: usize) -> Option<Node<'p>> {
    (i < l.len()).then(|| l.nth(i))
}

fn written(pstmt: &PlannedStmt<'_>, m: &ModifyTable<'_>, mcx: Mcx<'_>) -> PgResult<()> {
    let Some(rows) = m.plan.lefttree.and_then(|n| n.as_plan()) else { return Ok(()) };
    // bounded("other: the statement's result relations, once a lowering, as ExecInitModifyTable opens each")
    for (i, rti) in m.resultRelations.iter().enumerate() {
        let Some(rte) = relation(pstmt, rti as u32) else { continue };
        let rel = table::table_open(mcx, rte.relid, NoLock)?;
        let desc = &rel.rd_att;
        match m.operation {
            CmdType::CMD_INSERT => {
                whole_row(&rows.targetlist, desc)?;
                if !m.onConflictSet.is_nil() {
                    set_columns(&m.onConflictSet, &m.onConflictCols, desc)?;
                }
            }
            CmdType::CMD_UPDATE => {
                if let Some(cols) = nth(&m.updateColnosLists, i).and_then(|l| l.as_int_list()) {
                    set_columns(&rows.targetlist, cols, desc)?;
                }
            }
            CmdType::CMD_MERGE => {
                let actions = nth(&m.mergeActionLists, i).and_then(|l| l.as_list());
                for a in actions.into_iter().flat_map(|l| l.iter()).filter_map(|a| a.as_merge_action()) {
                    match a.commandType {
                        // the root's row, which its routing lays out for the leaf
                        CmdType::CMD_INSERT if m.rootRelation == 0 => whole_row(&a.targetList, desc)?,
                        CmdType::CMD_INSERT => {
                            if let Some(root) = relation(pstmt, m.rootRelation).filter(|_| i == 0) {
                                let root = table::table_open(mcx, root.relid, NoLock)?;
                                whole_row(&a.targetList, &root.rd_att)?;
                                root.close(NoLock)?;
                            }
                        }
                        CmdType::CMD_UPDATE => set_columns(&a.targetList, &a.updateColnos, desc)?,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        rel.close(NoLock)?;
    }
    Ok(())
}

fn values<'a, 'p>(tlist: &'a NodeList<'p>) -> impl Iterator<Item = &'p TargetEntry<'p>> + 'a {
    tlist.iter().filter_map(|t| t.as_target_entry()).filter(|t| !t.resjunk)
}

/// ExecCheckPlanOutput: a value of the column's type for each column, a NULL for a dropped or a generated one.
fn whole_row(tlist: &NodeList<'_>, desc: &TupleDescData<'_>) -> PgResult<()> {
    let natts = desc.natts.max(0) as usize;
    let mut n = 0;
    for te in values(tlist) {
        let Some(a) = desc.attrs.get(n).filter(|_| n < natts) else { return Err(mismatch("Query has too many columns.".to_string())) }; // alloc: Cold
        n += 1;
        if a.attisdropped || a.attgenerated != 0 {
            if !te.expr.as_const().is_some_and(|c| c.constisnull) {
                let what = if a.attisdropped { "dropped" } else { "generated" };
                return Err(mismatch(format!("Query provides a value for a {what} column at ordinal position {n}."))); // alloc: Cold
            }
        } else {
            typed(te, a.atttypid, n)?;
        }
    }
    if n != natts {
        return Err(mismatch("Query has too few columns.".to_string())); // alloc: Cold
    }
    Ok(())
}

/// ExecBuildUpdateProjection's checks of the SET values, each for its column of `cols`.
fn set_columns(tlist: &NodeList<'_>, cols: &IntList<'_>, desc: &TupleDescData<'_>) -> PgResult<()> {
    for (te, col) in values(tlist).zip(cols.iter()) {
        let a = usize::try_from(col).ok().and_then(|c| c.checked_sub(1)).filter(|&c| c < desc.natts.max(0) as usize).and_then(|c| desc.attrs.get(c));
        let Some(a) = a else { return Err(mismatch("Query has too many columns.".to_string())) }; // alloc: Cold
        if a.attisdropped {
            return Err(mismatch(format!("Query provides a value for a dropped column at ordinal position {col}."))); // alloc: Cold
        }
        typed(te, a.atttypid, col as usize)?;
    }
    Ok(())
}

fn typed(te: &TargetEntry<'_>, column: Oid, at: usize) -> PgResult<()> {
    let value = expr_type(te.expr);
    if value == column {
        return Ok(());
    }
    Err(column_type_mismatch(column, at, value))
}
