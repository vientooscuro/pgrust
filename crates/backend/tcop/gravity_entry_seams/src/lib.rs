use mcx::{Mcx, PgVec};
use tcop_dest::DestReceiver;
use types_dest::CommandDest;
use types_error::PgResult;
use types_nodes::parsenodes::Query;
use types_nodes::plannodes::PlannedStmt;
use types_portal::{CachedPlanHandle, ParamListHandle, Portal, QueryCompletion};

#[derive(Clone, Copy)]
pub enum Replan {
    Avoid(&'static [&'static str]),
    BindParameters,
}

/// Only a refusal at plan admission can request a different plan.
/// All errors after admission propagate through PgResult.
pub enum BindOutcome {
    Bound(bool),
    Alternative {
        strategy: Replan,
        error: Box<types_error::PgError>,
    },
}

seam_core::seam!(
    pub fn bind<'p>(portal: &'p Portal<'static>, cplan: CachedPlanHandle, params: ParamListHandle) -> PgResult<BindOutcome>
);

seam_core::seam!(
    /// `bind`'s admission alone (the statement replay): nothing of the statement is evaluated and the portal is left
    /// unstarted. `Bound(true)`: the plan is admitted.
    pub fn admit<'p>(portal: &'p Portal<'static>, cplan: CachedPlanHandle, params: ParamListHandle) -> PgResult<BindOutcome>
);

seam_core::seam!(
    /// The statement replay: `pstmt` of `cplan`, a SQL-language body's statement bound to the call's `params`, admitted
    /// as that call's start inside a served statement admits it, and nothing more. `Bound(true)`: admitted.
    pub fn admit_nested<'s>(cplan: CachedPlanHandle, pstmt: &'s PlannedStmt<'s>, params: ParamListHandle) -> PgResult<BindOutcome>
);

seam_core::seam!(
    /// `admit_nested` of the client's own statement: its reader takes every row, where a nested one's may count them.
    pub fn admit_whole<'s>(cplan: CachedPlanHandle, pstmt: &'s PlannedStmt<'s>, params: ParamListHandle) -> PgResult<BindOutcome>
);

/// Whether Gravity admits `pstmt` as it stands, a statement of a function's (`nested`) or the client's own. A refusal is the
/// answer no, with or without a plan to try instead.
pub fn admits<'s>(cplan: CachedPlanHandle, pstmt: &'s PlannedStmt<'s>, params: ParamListHandle, nested: bool) -> PgResult<bool> {
    let answer = if nested { admit_nested::call(cplan, pstmt, params) } else { admit_whole::call(cplan, pstmt, params) };
    match answer {
        Ok(BindOutcome::Bound(admitted)) => Ok(admitted),
        Ok(BindOutcome::Alternative { .. }) => Ok(false),
        Err(e) if e.message().starts_with("gravity: refused (") => Ok(false),
        Err(e) => Err(e),
    }
}

seam_core::seam!(
    pub fn start_bound(h: types_portal::QueryDescHandle, eflags: i32) -> PgResult<BindOutcome>
);

seam_core::seam!(
    pub fn describe<'p>(portal: &'p Portal<'static>) -> PgResult<bool>
);

seam_core::seam!(
    pub fn execute<'p, 'd, 'mcx>(portal: &'p Portal<'static>, max_rows: i64, receiver: &'d mut DestReceiver<'mcx>) -> PgResult<Option<Option<QueryCompletion>>>
);

seam_core::seam!(
    pub fn fetch<'p, 'd, 'mcx>(portal: &'p Portal<'static>, count: i64, receiver: &'d mut DestReceiver<'mcx>) -> PgResult<u64>
);

seam_core::seam!(
    pub fn feedback_flush()
);

seam_core::seam!(
    pub fn simple<'s, 'a, 'd, 'mcx>(pstmt: &'s PlannedStmt<'a>, dest: &'d mut DestReceiver<'mcx>) -> PgResult<Option<QueryCompletion>>
);

seam_core::seam!(
    pub fn alternative_for<'e>(error: &'e types_error::PgError) -> Option<Replan>
);

seam_core::seam!(
    /// Re-plan and retry: whether the last `simple` call refused its statement at the admission, before anything ran or
    /// reached the client (read once).
    pub fn simple_refused_at_admission() -> bool
);

seam_core::seam!(
    /// Re-plan and retry: tcop may plan the next `simple` statement again if its admission refuses, so the refusal's
    /// verdict line waits for `replan_end`.
    pub fn replan_arm()
);

seam_core::seam!(
    /// Re-plan and retry: the armed statement's road ends; `served` false logs the first plan's refusal line.
    pub fn replan_end(served: bool)
);

seam_core::seam!(
    /// Re-plan and retry: a statement was served by a plan made under `settings` after its first plan was refused.
    pub fn note_replanned<'s>(settings: &'s str)
);

seam_core::seam!(
    /// The statement's plans built without the planner (`Ok`), or its queries handed back for `pg_plan_queries` (`Err`).
    pub fn plan_skip<'mcx>(mcx: Mcx<'mcx>, querytrees: PgVec<'mcx, Query<'mcx>>, dest: CommandDest) -> PgResult<Result<PgVec<'mcx, PlannedStmt<'mcx>>, PgVec<'mcx, Query<'mcx>>>>
);

seam_core::seam!(
    /// Another plan for a refused write: the statement at `location`, `len` bytes long (0: to the end), of a simple Query
    /// message's text as a plan source of its own, not saved (plancache's `CachedPlanSourceHandle` word); 0 when it may be another query by now.
    pub fn replan_source<'s>(text: &'s str, location: i32, len: i32) -> PgResult<u64>
);
