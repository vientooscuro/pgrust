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
use types_nodes::primnodes::TargetEntry;
use types_tuple::TupleDescData;

use super::{Mcx, NoLock, Node, PlannedStmt};

/// The function PostgreSQL names in the first of the errors, on each of them here (`raised`).
const ROUTINE: &str = "CheckVarSlotCompatibility";

pub(super) fn check(pstmt: &PlannedStmt<'_>, nodes: &[Node<'_>], mcx: Mcx<'_>) -> PgResult<()> {
    checked(pstmt, nodes, mcx).map_err(|e| Box::new((*e).with_funcname(ROUTINE)))
}

/// `e` is `check`'s: PostgreSQL's EXPLAIN evaluates no Var and forms no row, and prints the plan.
pub(crate) fn raised(e: &PgError) -> bool {
    e.location().and_then(|l| l.funcname.as_deref()) == Some(ROUTINE)
}

fn checked(pstmt: &PlannedStmt<'_>, nodes: &[Node<'_>], mcx: Mcx<'_>) -> PgResult<()> {
    let mut open: Option<(Oid, _)> = None;
    // bounded("other: the plan's own expression nodes, walked once a lowering")
    for v in nodes.iter().filter_map(|n| n.as_var()).filter(|v| v.varno > 0 && v.varattno > 0 && v.varlevelsup == 0) {
        let Some(rte) = relation(pstmt, v.varno as u32) else { continue };
        if open.as_ref().is_none_or(|o| o.0 != rte.relid) {
            if let Some((_, rel)) = open.replace((rte.relid, table::table_open(mcx, rte.relid, NoLock)?)) {
                rel.close(NoLock)?;
            }
        }
        if let Some((_, rel)) = &open {
            check_column(v.varattno, v.vartype, &rel.rd_att)?;
        }
    }
    if let Some((_, rel)) = open {
        rel.close(NoLock)?;
    }
    pstmt.subplans.iter().flatten().chain(pstmt.planTree).filter_map(|n| n.as_modify_table()).try_for_each(|m| written(pstmt, m, mcx))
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
