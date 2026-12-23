//! The statement replay's SQL-language bodies (`sql_functions_seams::warm_calls`): the SQL-language functions a replayed
//! plan calls are prepared as their first call in a session would (`fmgr_sql`), their statements planned without
//! arguments, and for a call whose arguments the plan already holds, with them too. Each plan is admitted by Gravity as
//! a nested start admits it and offered to the other backends, so the first client call after a restart finds the
//! body's analysis, its plans and their programs. A PL/pgSQL function is prepared by its own crate (`warm_plpgsql`), its
//! statements planned without arguments and admitted here. Nothing is executed: no user function runs
//! (`fmgr_core::UserCallsBarred`: the planner folds none, a handler entered for one raises), and a plan that lacks what
//! a folded user function would give is not published (plancache, by `fmgr_core::withheld_folds`).

use datum::Datum;
use nodes_core::NodeWalker;
use types_core::catalog::{FirstNormalObjectId, RECORDARRAYOID, RECORDOID};
use types_core::Oid;
use types_error::{PgResult, ERRCODE_QUERY_CANCELED, ERROR};
use types_nodes::plannodes::PlannedStmt;
use types_nodes::primnodes::ParamKind;
use types_nodes::Node;
use types_portal::params::{ParamExternData, PARAM_FLAG_CONST};
use types_portal::{ParamListHandle, QueryEnvHandle};

use cache_syscache::{ReleaseSysCache, SearchSysCache1, SysCacheGetAttr, SysCacheKey, PROCOID};

/// Bodies reached from one replayed statement by calls with known arguments, by other calls as many again, at most, and
/// how deep calls nest.
const CALLS_MAX: u32 = 8;
const DEPTH_MAX: u32 = 3;

/// What is left of `CALLS_MAX` for each kind, so that neither crowds the other out.
struct Left {
    known: u32,
    unknown: u32,
}

impl Left {
    fn take(&mut self, call: &Call) -> bool {
        let left = if call.args.is_some() { &mut self.known } else { &mut self.unknown };
        let any = *left > 0;
        *left = left.saturating_sub(1);
        any
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Body {
    Sql,
    PlPgSql,
}

/// One call to prepare: the function, its input collation and its arguments, if the plan holds every one.
struct Call {
    fn_oid: Oid,
    body: Body,
    collation: Oid,
    args: Option<Vec<(Datum, bool)>>,
}

pub(crate) fn warm_calls(pstmt: &PlannedStmt<'_>, params: ParamListHandle) -> PgResult<u32> {
    let _barred = fmgr_core::UserCallsBarred::enter();
    let (mut left, mut admitted) = (Left { known: CALLS_MAX, unknown: CALLS_MAX }, 0u32);
    isolated(|| {
        let snap = snapmgr::GetTransactionSnapshot()?;
        snapmgr::PushActiveSnapshot(&snap)?;
        warm_plan(pstmt, params, 0, &mut left, &mut admitted)?;
        snapmgr::PopActiveSnapshot()
    })?;
    Ok(admitted)
}

/// `f` in a subtransaction: a body that does not prepare or plan costs only its own warm. A cancel or worse goes on.
fn isolated(f: impl FnOnce() -> PgResult<()>) -> PgResult<()> {
    use init_small::globals as g;
    let held = (g::InterruptHoldoffCount(), g::QueryCancelHoldoffCount(), g::CritSectionCount());
    xact::BeginInternalSubTransaction(None)?;
    let Err(e) = f() else { return xact::ReleaseCurrentSubTransaction() };
    if e.level <= ERROR {
        elog::panic_on_crit_section_escape(&e);
        g::SetInterruptHoldoffCount(held.0);
        g::SetQueryCancelHoldoffCount(held.1);
        g::SetCritSectionCount(held.2);
    }
    xact::RollbackAndReleaseCurrentSubTransaction()?;
    if e.level > ERROR || e.sqlstate == ERRCODE_QUERY_CANCELED { Err(e) } else { Ok(()) }
}

fn warm_plan(pstmt: &PlannedStmt<'_>, params: ParamListHandle, depth: u32, left: &mut Left, admitted: &mut u32) -> PgResult<()> {
    for call in calls(pstmt, params, &mut plain_function)? {
        if left.take(&call) {
            isolated(|| match call.body {
                Body::Sql => warm_call(&call, depth, left, admitted),
                Body::PlPgSql => warm_plpgsql(&call, depth, left, admitted),
            })?;
        }
    }
    Ok(())
}

/// The function's statements are planned as `GetCachedPlan` plans them without arguments: a call's own are never known
/// to its plans. Of a function warmed before in this session nothing is left to offer, and nothing is planned.
fn warm_plpgsql(call: &Call, depth: u32, left: &mut Left, admitted: &mut u32) -> PgResult<()> {
    if !sql_functions_seams::warm_plpgsql::is_installed() {
        return Ok(());
    }
    sql_functions_seams::warm_plpgsql::call(call.fn_oid, call.collation, &mut |psrc, expression| {
        let psrc = plancache::CachedPlanSourceHandle(psrc);
        let mut cplan = Released(plancache::GetCachedPlan(psrc, ParamListHandle::NULL, None, QueryEnvHandle::NULL)?);
        // NULLs of the parameters' types: a list for the admission to resolve parameters in, never values.
        let nulls: Vec<ParamExternData> = plancache::CachedPlanParamTypes(psrc)
            .iter()
            .map(|&ptype| ParamExternData { value: Datum::null(), isnull: true, pflags: PARAM_FLAG_CONST, ptype })
            .collect();
        let params = Registered(if nulls.is_empty() { ParamListHandle::NULL } else {
            // SAFETY: `nulls` outlives the handle, freed by `Registered`'s drop first.
            unsafe { types_portal::params::register_pl_owned(&nulls) }
        });
        let taken = expression || admit(psrc, &mut cplan, params.0, false)?;
        *admitted += u32::from(taken && !expression);
        if depth + 1 < DEPTH_MAX {
            for stmt in plancache::CachedPlanStmtList(cplan.0).iter().filter(|s| s.utilityStmt.is_none()) {
                warm_plan(stmt, ParamListHandle::NULL, depth + 1, left, admitted)?;
            }
        }
        Ok(taken)
    })
}

/// A function of one of the two languages a plain call reaches through its handler with nothing resolved from the call
/// site: no set result, no polymorphic or record argument or result, in SQL not volatile (its statements read only and
/// are planned together), and neither SECURITY DEFINER nor with settings of its own: such a call plans as another user
/// or under other settings.
fn plain_function(fn_oid: Oid) -> PgResult<Option<Body>> {
    let Some(tup) = SearchSysCache1(PROCOID, SysCacheKey::Value(Datum::from_oid(fn_oid)))? else { return Ok(None) };
    let attr = |n| SysCacheGetAttr(PROCOID, &tup, n).map(|(d, _)| d);
    let r = (|| -> PgResult<Option<Body>> {
        let scratch = mcx::MemoryContext::new("sqlfn warm");
        let language = attr(crate::ANUM_PG_PROC_PROLANG)?.as_oid();
        let body = if language == fmgr_core::SQL_LANGUAGE_ID {
            Body::Sql
        } else if fn_oid >= FirstNormalObjectId
            && lsyscache::get_language_name(scratch.mcx(), language, true)?.is_some_and(|n| n.as_str() == "plpgsql")
        {
            Body::PlPgSql
        } else {
            return Ok(None);
        };
        let resolved = |t: Oid| crate::is_polymorphic(t) || (body == Body::PlPgSql && matches!(t, RECORDOID | RECORDARRAYOID));
        if attr(crate::ANUM_PG_PROC_PROKIND)?.as_i8() != b'f' as i8
            || attr(crate::ANUM_PG_PROC_PRORETSET)?.as_bool()
            || attr(crate::ANUM_PG_PROC_PROSECDEF)?.as_bool()
            || !SysCacheGetAttr(PROCOID, &tup, crate::ANUM_PG_PROC_PROCONFIG)?.1
            || (body == Body::Sql && attr(crate::ANUM_PG_PROC_PROVOLATILE)?.as_i8() == b'v' as i8)
            || resolved(attr(crate::ANUM_PG_PROC_PRORETTYPE)?.as_oid())
        {
            return Ok(None);
        }
        let argtypes = crate::read_oidvector_attr(scratch.mcx(), attr(crate::ANUM_PG_PROC_PROARGTYPES)?)?;
        Ok((argtypes.len() <= crate::cache::MAX_SQL_FN_ARGS && !argtypes.iter().any(|&t| resolved(t))).then_some(body))
    })();
    ReleaseSysCache(tup);
    r
}

/// The plan's calls (`FuncExpr`, one per function, one with known arguments if there is any) of the functions `body`
/// accepts, in plan order: the targets, quals, function scans and VALUES lists of every plan node and subplan.
fn calls(pstmt: &PlannedStmt<'_>, params: ParamListHandle, body: &mut dyn FnMut(Oid) -> PgResult<Option<Body>>) -> PgResult<Vec<Call>> {
    let mut w = Calls { params, body, out: Vec::new() };
    if let Some(n) = pstmt.planTree {
        plan_node(n, &mut w)?;
    }
    for n in pstmt.subplans.iter().flatten() {
        plan_node(n, &mut w)?;
    }
    Ok(w.out)
}

fn plan_node<'mcx>(n: Node<'mcx>, w: &mut Calls<'_>) -> PgResult<()> {
    stack_depth::check_stack_depth()?;
    let Some(p) = n.as_plan() else { return Ok(()) };
    let mut exprs: Vec<Node<'mcx>> = p.targetlist.iter().chain(p.qual.iter()).collect();
    let join = n.as_nest_loop().map(|j| &j.join).or(n.as_hash_join().map(|j| &j.join)).or(n.as_merge_join().map(|j| &j.join));
    exprs.extend(join.into_iter().flat_map(|j| j.joinqual.iter()));
    exprs.extend(n.as_result().and_then(|r| r.resconstantqual));
    exprs.extend(n.as_values_scan().into_iter().flat_map(|v| v.values_lists.iter()));
    exprs.extend(n.as_function_scan().into_iter().flat_map(|f| f.functions.iter()).filter_map(|f| f.as_range_tbl_function().and_then(|f| f.funcexpr)));
    for e in exprs {
        w.visit(e)?;
    }
    let arms = n.as_append().map(|a| &a.appendplans).or(n.as_merge_append().map(|a| &a.mergeplans));
    for c in [p.lefttree, p.righttree].into_iter().flatten().chain(arms.into_iter().flat_map(|l| l.iter())).chain(n.as_subquery_scan().and_then(|s| s.subplan)) {
        plan_node(c, w)?;
    }
    Ok(())
}

struct Calls<'a> {
    params: ParamListHandle,
    body: &'a mut dyn FnMut(Oid) -> PgResult<Option<Body>>,
    out: Vec<Call>,
}

impl<'mcx> NodeWalker<'mcx> for Calls<'_> {
    fn visit(&mut self, node: Node<'mcx>) -> PgResult<bool> {
        if let Some(f) = node.as_func_expr() {
            if !f.funcretset && !f.funcvariadic {
                let taken = self.out.iter().position(|c| c.fn_oid == f.funcid);
                if taken.is_none_or(|i| self.out[i].args.is_none()) {
                    let args = known_args(f.args.iter(), self.params);
                    match taken {
                        Some(i) if args.is_some() => self.out[i] = Call { collation: f.inputcollid, args, ..self.out[i] },
                        Some(_) => {}
                        None => {
                            if let Some(body) = (self.body)(f.funcid)? {
                                self.out.push(Call { fn_oid: f.funcid, body, collation: f.inputcollid, args });
                            }
                        }
                    }
                }
            }
        }
        nodes_core::expression_tree_walker(node, self)
    }
}

/// Every argument's value when each is a constant or a value of `params` (a custom plan's are constants).
fn known_args<'mcx>(args: impl Iterator<Item = Node<'mcx>>, params: ParamListHandle) -> Option<Vec<(Datum, bool)>> {
    args.map(|a| match (a.as_const(), a.as_param()) {
        (Some(c), _) => Some((c.constvalue, c.constisnull)),
        (_, Some(p)) if p.paramkind == ParamKind::PARAM_EXTERN => {
            types_portal::params::slot(params, p.paramid).filter(|x| x.ptype == p.paramtype).map(|x| (x.value, x.isnull))
        }
        _ => None,
    })
    .collect()
}

/// `fmgr_sql`'s first call of `call` up to each statement's start: the cached function, its parameters, each statement's
/// plan for them, the admission in place of the start, then the calls that plan holds. The plan without arguments is
/// what later calls settle on (plancache `choose_custom_plan`): built once per function, admitted the same way.
fn warm_call(call: &Call, depth: u32, left: &mut Left, admitted: &mut u32) -> PgResult<()> {
    let flinfo = fmgr_core::fmgr_info(call.fn_oid)?;
    let entry = crate::cache::cached_sql_function(&flinfo, call.collation, None)?;
    let (readonly, returns_set, num_queries, buf) = entry.owned.with(|s| {
        // Unknown arguments are NULLs of their types: a list for the admission to resolve parameters in, never values.
        let buf: Vec<ParamExternData> = (0..call.args.as_ref().map_or(s.argtypes.len(), Vec::len)).map(|i| {
            let (value, isnull) = call.args.as_ref().map_or((Datum::null(), true), |args| args[i]);
            let (ptype, typlen) = s.argtypes.get(i).map_or((types_core::InvalidOid, 0), |&t| (t, s.argtyplen[i]));
            ParamExternData { value: crate::sql_fn_param_value(value, isnull, typlen), isnull, pflags: PARAM_FLAG_CONST, ptype }
        }).collect();
        (s.readonly_func, s.returns_set, s.num_queries, buf)
    });
    if !readonly {
        return Ok(());
    }
    let params = Registered(if buf.is_empty() { ParamListHandle::NULL } else {
        // SAFETY: `buf` outlives the handle, freed by `Registered`'s drop first.
        unsafe { types_portal::params::register_pl_owned(&buf) }
    });
    let bound = call.args.is_some() && !buf.is_empty();
    let generic = !entry.warmed.get();
    for qindex in 0..num_queries {
        if qindex >= entry.owned.with(|s| s.plansources.borrow().len()) {
            crate::cache::prepare_next_query(&entry)?;
        }
        let psrc = crate::cache::query_plansource(&entry, qindex);
        for with_args in [true, false] {
            if !(if with_args { bound } else { generic }) {
                continue;
            }
            let mut cplan = Released(match with_args {
                true if !returns_set && num_queries == 1 => plancache::GetFunctionPlan(psrc, params.0)?,
                true => plancache::GetCachedPlan(psrc, params.0, None, QueryEnvHandle::NULL)?,
                false => plancache::GetCachedPlan(psrc, ParamListHandle::NULL, None, QueryEnvHandle::NULL)?,
            });
            if admit(psrc, &mut cplan, params.0, call.args.is_some())? {
                *admitted += 1;
                crate::cache::offer_plan(&entry, qindex, cplan.0);
            }
            for stmt in plancache::CachedPlanStmtList(cplan.0) {
                if stmt.utilityStmt.is_some() || !utility::CommandIsReadOnly(stmt) {
                    continue;
                }
                if depth + 1 < DEPTH_MAX && (with_args || !bound) {
                    let known = if with_args { params.0 } else { ParamListHandle::NULL };
                    warm_plan(stmt, known, depth + 1, left, admitted)?;
                }
            }
        }
    }
    entry.warmed.set(true);
    Ok(())
}

/// The admission in place of the start of `cplan`, the source's plan of one read-only statement. A plan no program takes
/// gives way to the one the call's start would run instead (`start_alternative`). `known`: `params` are a call's values,
/// not the NULLs that stand for unknown ones, whose refusal says nothing of the plan.
fn admit(psrc: plancache::CachedPlanSourceHandle, cplan: &mut Released, params: ParamListHandle, known: bool) -> PgResult<bool> {
    use gravity_entry_seams::{admit_nested, BindOutcome, Replan};
    let only = |h| match plancache::CachedPlanStmtList(h) {
        [s] if plancache::plain_read(s) => Some(s),
        _ => None,
    };
    let Some(stmt) = only(cplan.0).filter(|_| admit_nested::is_installed()) else { return Ok(false) };
    let generic = plancache::CachedPlanIsSourceGeneric(cplan.0).then_some(cplan.0);
    let methods = match admit_nested::call(cplan.0, stmt, params)? {
        BindOutcome::Bound(admitted) => return Ok(admitted),
        BindOutcome::Alternative { strategy: Replan::Avoid(methods), .. } => methods,
        BindOutcome::Alternative { strategy: Replan::BindParameters, .. } => {
            if known && generic.is_some() {
                plancache::RefuseGenericPlan(psrc);
            }
            return Ok(false);
        }
    };
    let Some(candidate) = plancache::GetAlternativePlan(psrc, cplan.0, params, generic, methods)? else { return Ok(false) };
    *cplan = Released(candidate.handle);
    let admitted = match only(cplan.0) {
        Some(stmt) => matches!(admit_nested::call(cplan.0, stmt, params)?, BindOutcome::Bound(true)),
        None => false,
    };
    if admitted {
        candidate.admitted();
    }
    Ok(admitted)
}

struct Registered(ParamListHandle);

impl Drop for Registered {
    fn drop(&mut self) {
        if !self.0.is_null() {
            types_portal::params::free(self.0);
        }
    }
}

struct Released(types_portal::CachedPlanHandle);

impl Drop for Released {
    fn drop(&mut self) {
        plancache::ReleaseCachedPlan(self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use types_nodes::plannodes::{Plan, Result as ResultNode};
    use types_nodes::primnodes::{Const, FuncExpr, Param};

    fn konst(m: mcx::Mcx<'_>, v: usize) -> Node<'_> {
        Node::mk(m, Const { consttype: 23, consttypmod: -1, constcollid: 0, constlen: 4, constvalue: Datum::from_usize(v), constisnull: false, constbyval: true, location: -1 }).unwrap()
    }

    fn call<'m>(m: mcx::Mcx<'m>, f: Oid, args: &[Node<'m>]) -> Node<'m> {
        let mut e = FuncExpr { funcid: f, ..Default::default() };
        for &a in args {
            e.args.lappend(m, a).unwrap();
        }
        Node::mk(m, e).unwrap()
    }

    /// The calls of accepted functions are taken once per function, with their arguments when every one is known, a call
    /// nested in another's arguments too.
    #[test]
    fn calls_are_taken_once_with_known_arguments_first() {
        let ctx = mcx::MemoryContext::new("warm calls");
        let m = ctx.mcx();
        let exec = Node::mk(m, Param { paramkind: ParamKind::PARAM_EXEC, paramid: 1, paramtype: 23, ..Default::default() }).unwrap();
        let inner = call(m, 20_001, &[konst(m, 7)]);
        let mut plan = Plan::default();
        for e in [
            call(m, 20_000, &[konst(m, 1), inner]),
            call(m, 20_000, &[konst(m, 2)]),
            call(m, 20_002, &[exec]),
            call(m, 20_003, &[konst(m, 3)]),
        ] {
            plan.targetlist.lappend(m, e).unwrap();
        }
        let root = Node::mk(m, ResultNode { plan, resconstantqual: None }).unwrap();
        let pstmt = PlannedStmt { planTree: Some(root), ..Default::default() };
        let mut asked = Vec::new();
        let got = calls(&pstmt, ParamListHandle::NULL, &mut |f| {
            asked.push(f);
            Ok((f != 20_003).then_some(Body::Sql))
        })
        .unwrap();
        let taken: Vec<(Oid, Option<Vec<usize>>)> = got.iter().map(|c| (c.fn_oid, c.args.as_ref().map(|v| v.iter().map(|a| a.0.as_usize()).collect()))).collect();
        assert_eq!(
            taken,
            vec![(20_000, Some(vec![2])), (20_001, Some(vec![7])), (20_002, None)],
            "a call over another call's result or a PARAM_EXEC has no arguments, unless a later one does; a refused function is skipped"
        );
        assert_eq!(asked.iter().filter(|&&f| f == 20_000).count(), 1, "a function taken once is not looked up again");
    }

    /// Calls with unknown arguments ahead of the known ones in plan order leave those their share, and the reverse.
    #[test]
    fn each_kind_of_call_has_its_own_budget() {
        let call = |known: bool| Call { fn_oid: 20_000, body: Body::Sql, collation: 0, args: known.then(Vec::new) };
        let mut left = Left { known: 2, unknown: 1 };
        let taken: Vec<bool> = [false, false, true, false, true, true].iter().map(|&k| left.take(&call(k))).collect();
        assert_eq!(taken, [true, false, true, false, true, false]);
    }
}
