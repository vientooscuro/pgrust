//! What a table runs over a new row outside the statement's plan: its CHECKs, generated columns, index expressions and
//! predicates, the WHEN of its triggers (`Facts::row_exprs`), the comparisons of its indexes and partition key
//! (`Facts::keys_compiled`).
use gravity_program::ArenaRef;
use types_nodes::Node;

use crate::catalog::Facts;

/// One of a table's own expressions, or of its partition key's, may read no table and nothing an INSERT moves: no VOLATILE
/// call but a call-local one (`Found::acts_past_call`), no user code, whose own calls the walk does not see
/// (`Found::may_write`), no `Found::insert_moves` call.
pub fn expr_apart(facts: &dyn Facts, arena: ArenaRef, n: Node<'_>) -> bool {
    let f = crate::rerun::of_expr_alone(facts, arena, n);
    !f.acts_past_call && !f.may_write && !f.insert_moves
}

/// Every expression and comparison `relid` runs over a new row is `expr_apart` and compiled code; `steady`: moreover none
/// that runs only after the row is in the heap (an index's, a trigger's WHEN) can raise. False when the facts cannot read
/// them all.
pub fn own_exprs_apart(facts: &dyn Facts, arena: ArenaRef, relid: u32, steady: bool) -> bool {
    let mut apart = true;
    let read = facts.row_exprs(relid, &mut |n, after| {
        apart &= expr_apart(facts, arena, n) && !(steady && after && !crate::rerun::of_expr_alone(facts, arena, n).raise_free);
    });
    read && apart && facts.keys_compiled(relid)
}
