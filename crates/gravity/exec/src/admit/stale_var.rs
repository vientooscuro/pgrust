//! A plan's columns against the tables it reads. PostgreSQL's CheckVarSlotCompatibility asks at an expression's first row
//! whether the column is there and of the type the plan was made for; a program reads the table's bytes by the table's own
//! layout and hands them to the plan's operators, so of another type they are a wrong answer or a wild pointer. A plan is
//! made anew when its tables change: this is for one that was not, and for a view's or a function body's stored expression
//! over a column whose catalog row was edited. Asked where a program is lowered: it is filed under the plan's types and
//! retired by any change of the table (`GraphTpl::deps`), so a program found has passed.
use gravity_expr::nodes::var::check_column;
use types_error::PgResult;
use types_nodes::parsenodes::RTEKind;

use super::{Mcx, NoLock, Node, PlannedStmt};

pub(super) fn check(pstmt: &PlannedStmt<'_>, nodes: &[Node<'_>], mcx: Mcx<'_>) -> PgResult<()> {
    let mut open: Option<(types_core::Oid, _)> = None;
    // bounded("other: the plan's own expression nodes, walked once a lowering")
    for v in nodes.iter().filter_map(|n| n.as_var()).filter(|v| v.varno > 0 && v.varattno > 0 && v.varlevelsup == 0) {
        let at = v.varno as usize - 1;
        let rte = (at < pstmt.rtable.len()).then(|| pstmt.rtable.nth(at).as_range_tbl_entry()).flatten();
        let Some(rte) = rte.filter(|r| r.rtekind == RTEKind::RTE_RELATION) else { continue };
        if open.as_ref().is_none_or(|o| o.0 != rte.relid) {
            if let Some((_, rel)) = open.replace((rte.relid, table::table_open(mcx, rte.relid, NoLock)?)) {
                rel.close(NoLock)?;
            }
        }
        if let Some((_, rel)) = &open {
            check_column(v.varattno, v.vartype, &rel.rd_att)?;
        }
    }
    match open {
        Some((_, rel)) => rel.close(NoLock),
        None => Ok(()),
    }
}
