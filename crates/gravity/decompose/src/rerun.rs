//! FACTS-1b (M8-plan §7.1): F5 (volatility / stability / raise-free) over a plan subtree or an expression, and F1 (rescan
//! invariance) over a nest's inner or a nested SubPlan's plan. Both are read from PostgreSQL's plan tree and the catalog
//! (`Facts::func` / `Facts::oper`), never from a query shape. Every unknown answers the safe way: volatile, may raise, rows
//! that may differ on a rescan. A road that caches on F1 or runs early on F5 changes what PostgreSQL computes when a fact is
//! wrongly true, so each rule below errs towards false.
//!
//! The walk covers everything the subtree evaluates: every plan node's target list and quals, its node-specific
//! expressions (index quals and order-bys, a nest's params, hash / merge clauses and keys, LIMIT counts, window frame
//! offsets, function / VALUES scans, a Memoize's keys), the operators its sorts / groups / hashes compare with, the
//! InitPlans attached inside it, the plans of the SubPlans it calls and the CTE plans its CteScans read.
use gravity_program::{ArenaRef, ArenaVec};
use types_nodes::list::NodeList;
use types_nodes::plannodes::PlannedStmt;
use types_nodes::primnodes::{SubLinkType, SubPlan};
use types_nodes::{Node, NodeTag};

use crate::admit::Refusal;
use crate::catalog::typefacts::FIRST_NORMAL_OID;
use crate::catalog::Facts;
use crate::effects::sight::Sight;
use crate::effects::Parallel;
pub use crate::effects::found::{dump_f5, Found};
use crate::graph::{slot_has, slot_set, Bound, Rerun, SlotSet};
use crate::lifetime;
use crate::ledger::Kind;
use crate::walk::Builder;


/// D3796 (`Walk::domain`): how many domains' CHECK expressions a walk reads inside one another before it fails closed.
const DOMAIN_DEPTH: usize = 8;

/// pg_proc: every domain's typinput, every enum's.
const DOMAIN_IN: u32 = 2597;
const ENUM_IN: u32 = 3504;

/// clock_timestamp, timeofday: VOLATILE, and no write moves them.
const CLOCKS: [u32; 2] = [2649, 274];
/// The types whose values are read and printed alike under any setting: bool, "char", name, int8, int2, int4, text, oid, json, cidr, unknown,
/// inet, bpchar, varchar, numeric, uuid, jsonb.
const PRINTED_ALIKE: [u32; 17] = [16, 18, 19, 20, 21, 23, 25, 26, 114, 650, 705, 869, 1042, 1043, 1700, 2950, 3802];
/// nextval(regclass).
const NEXTVAL: u32 = 1574;

/// pg_proc: pg_notify; pg_advisory_lock(bigint), for every advisory lock function; uuidv7() and uuidv7(interval).
const PG_NOTIFY: u32 = 3036;
const ADVISORY: u32 = 2880;
const SET_CONFIG: u32 = 2078;
const RECORD: u32 = 2249;
/// `Part::numbers`: random() and its relatives draw from one generator.
const DRAW: u32 = 1598;
/// gen_random_uuid, uuidv4: from the system's.
const FRESH_DRAWS: [u32; 2] = [3432, 6428];

struct Walk<'a, 'p> {
    /// None: a reader with no statement (lowering's): every SubPlan and scanned relation is then unknown.
    stmt: Option<&'p PlannedStmt<'p>>,
    facts: &'a dyn Facts,
    found: Found,
    /// The `wtParam` of each RecursiveUnion inside the subtree: a WorkTableScan of one reads rows the subtree makes itself.
    wt: ArenaVec<i32>,
    /// The subplan ids already walked (a CTE read by several scans, a SubPlan met twice): each is walked once.
    seen: ArenaVec<i32>,
    /// What the walk leaves out of the subtree (`Cut`).
    cut: Option<Cut<'a, 'p>>,
    /// D1920 (`of_rescan`): a rescan changing these params walks only what PostgreSQL runs again: a FunctionScan's call whose
    /// funcparams it does not change (its tuplestore kept), a CTE's plan (filled once), an InitPlan or a hashed SubPlan whose
    /// plan reads none of them (its cell or table kept) and a BERNOULLI / SYSTEM sample's seed (drawn once per PlanState)
    /// are not run again.
    kept: Option<&'a [i32]>,
    /// D3615 (a): the last function `call` read, its `Facts::func` row, `effects::quiet_call` and `effects::call_acts` (an
    /// Append's arms call one comparison each).
    last_call: Option<(u32, Option<crate::effects::FuncProps>, bool, bool)>,
    arena: ArenaRef,
    /// D3796 (`domain`): the domains whose CHECK expressions this walk is inside, outermost first.
    domains: &'a [u32],
    /// `of_source`: a NextValueExpr is its sequence's nextval, not an unknown node.
    identity: bool,
    /// `source_moves`: a ModifyTable below (a CTE's) is its child and its own expressions, its write apart.
    through: bool,
    /// `source_moves`: the walk is in an arm of a union (`union`: its arms and which; none inside an InitPlan of one).
    arm: bool,
    union: Option<(&'p NodeList<'p>, usize)>,
    /// `source_moves`: the parameters whose values stay for the statement (`fixed_params`): asked once, asked for good.
    fixed: ArenaVec<i32>,
    /// `still`, once asked.
    stills: Option<bool>,
    /// `source_moves`: every InitPlan of the statement, by the parameter it sets.
    inits: ArenaVec<(i32, Node<'p>)>,
    /// `source_moves`: whether InitPlan `.0` shows the write (`arm_init`).
    verdicts: ArenaVec<(i32, bool)>,
    /// `source_moves`: a call met since `arm_init` began may see the write.
    shows: bool,
    /// `source_moves`: how many of the union's first arms ask InitPlan parameter `.0` for each row, and whether all so far.
    asked: ArenaVec<(i32, usize, bool)>,
    /// `hands_on`: its answer for CTE `.0` and parameter `.1`: a chain of CTEs each read twice is walked once.
    ctes_asked: ArenaVec<(i32, i32, bool)>,
    poll: Option<&'a dyn Fn()>,
    /// `of_all_plans_typed`: whether an expression of a user type was met; none: not looked for.
    user_type: Option<bool>,
    /// `each_part`: the sequences its nextval calls take a number of (0: one the call does not name).
    numbers: ArenaVec<u32>,
    /// `each_part`: what the walked nodes may show of the order the writes run in; none: not asked.
    order: Option<Order>,
}

/// `each_part`'s marks (`Part`).
struct Order {
    /// A user function declared IMMUTABLE is taken at its word (a CHECK's, `expr_sight`).
    word: bool,
    sight: Sight,
    sets: bool,
    cells: ArenaVec<u32>,
    /// The PARAM_EXEC parameters read.
    params: ArenaVec<i32>,
}

/// What a walk leaves out of the subtree it reads.
#[derive(Clone, Copy)]
enum Cut<'a, 'p> {
    /// `of_rerun`'s stop: a child `cut(parent, child)` names is not walked.
    Kids(&'a dyn Fn(Node<'p>, Node<'p>) -> bool),
    /// D3749 (`of_inner_after`): the CTEs whose plans a nest's outer row has run to their end (`whole`) or up to their
    /// first row (`started`, `first_row`), and whether the walk is inside a started CTE's plan above its first Sort (`top`).
    After { whole: &'a [i32], started: &'a [i32], top: bool },
}

/// The facts of plan subtree `root`.
pub fn of_plan<'p>(stmt: &'p PlannedStmt<'p>, facts: &dyn Facts, arena: ArenaRef, root: Node<'p>) -> Found {
    let mut w = Walk::new(Some(stmt), facts, arena);
    w.plan(root);
    w.found
}

/// The facts of an INSERT's source `root`, where an identity column's NextValueExpr is the nextval it runs.
pub fn of_source<'p>(stmt: &'p PlannedStmt<'p>, facts: &dyn Facts, arena: ArenaRef, root: Node<'p>) -> Found {
    let mut w = Walk::new(Some(stmt), facts, arena);
    w.identity = true;
    w.plan(root);
    w.found
}

/// Whether the source of write `m`, a union's arms filled ahead of its rows, answers another way than behind them: it calls
/// a function whose answer the rows of a write move (`Found::insert_moves`; a data-modifying CTE's plan is read for its
/// calls), or an arm reads an InitPlan that may see the write (`Walk::arm_init`), which PostgreSQL runs at that arm. One
/// read above the union runs before the first write either way, and so does one every arm up to its reader asks for each
/// row it hands on (`hands_on`), its value then fixed (`fixed_params`): the first row written, whichever arm's, has asked it.
/// `poll`: called at each plan node walked (a pending interrupt).
pub fn source_moves<'p>(stmt: &'p PlannedStmt<'p>, facts: &dyn Facts, arena: ArenaRef, m: &'p types_nodes::plannodes::ModifyTable<'p>, poll: &dyn Fn()) -> bool {
    let Some(root) = m.plan.lefttree else { return false };
    let mut w = Walk::of_source(stmt, facts, arena, poll);
    w.plan(root);
    w.found.insert_moves
}

/// Whether the arms of the union `m` writes from may carry the write. An arm's pipelines past its last run before the arms
/// before it have written, so each arm after the first must be of a form known to have none (`Walk::carries`): any other
/// keeps the union in its Materialize form, which `source_moves` then refuses. The first arm may be of any form when
/// nothing in it sees the write.
pub fn arms_carry<'p>(stmt: &'p PlannedStmt<'p>, facts: &dyn Facts, arena: ArenaRef, m: &'p types_nodes::plannodes::ModifyTable<'p>, poll: &dyn Fn()) -> bool {
    let mut w = Walk::of_source(stmt, facts, arena, poll);
    let Some(root) = m.plan.lefttree.filter(|_| !stmt.hasModifyingCTE) else { return false };
    let mut n = root;
    let arms = loop {
        if let Some(a) = n.as_append() {
            if !plain_append(n) {
                return false;
            }
            break &a.appendplans;
        }
        match passes_on(n) {
            Some(c) if w.rows_alone(n, root) => n = c,
            _ => return false,
        }
    };
    arms.iter().enumerate().all(|(at, k)| w.carries(k, k) || at == 0 && w.blind(arms, k))
}

/// Every node from `n` down to a union's is one whose expressions and children `Walk::plan` reads; `nest`: the parameters its
/// nest loops set. A node not named here (a CTE's scan, a function's, a row lock) may run something else.
fn read_whole(n: Node<'_>, nest: &mut ArenaVec<i32>) -> bool {
    crate::walk::stack_check();
    let known = matches!(n.node_tag(), NodeTag::T_Result | NodeTag::T_SubqueryScan | NodeTag::T_HashJoin | NodeTag::T_Hash | NodeTag::T_MergeJoin | NodeTag::T_NestLoop | NodeTag::T_Sort
        | NodeTag::T_IncrementalSort | NodeTag::T_Agg | NodeTag::T_Unique | NodeTag::T_Limit | NodeTag::T_Material | NodeTag::T_SeqScan | NodeTag::T_IndexScan | NodeTag::T_IndexOnlyScan
        | NodeTag::T_BitmapHeapScan | NodeTag::T_BitmapIndexScan);
    if let Some(j) = n.as_nest_loop() {
        nest.extend(j.nestParams.iter().filter_map(|p| p.as_nest_loop_param()).map(|p| p.paramno)); // alloc: Cold
    }
    let mut whole = known;
    plan_kids(n, &mut |k| whole = whole && (k.as_append().is_some() || read_whole(k, nest)));
    whole
}

/// The child of a node that hands its child's rows on one by one and asks nothing else: a projection, a subquery's scan.
fn passes_on<'p>(n: Node<'p>) -> Option<Node<'p>> {
    match n.node_tag() {
        NodeTag::T_SubqueryScan => n.as_subquery_scan()?.subplan,
        NodeTag::T_Result => n.as_result().filter(|r| r.resconstantqual.is_none())?.plan.lefttree,
        _ => None,
    }
}

/// An Append of all its arms, one after another: none pruned (a pruning step may read an InitPlan at start-up).
fn plain_append(n: Node<'_>) -> bool {
    n.as_append().is_some_and(|a| a.part_prune_index < 0 && a.nasyncplans == 0 && !a.plan.parallel_aware)
}

/// Every row plan `n` hands on asked for parameter `id` before: a condition it passed or an expression made for it did
/// (`asks`), or a child's row it needs.
fn hands_on<'p>(stmt: &'p PlannedStmt<'p>, n: Node<'p>, id: i32, ctes: &mut ArenaVec<(i32, i32, bool)>, poll: Option<&dyn Fn()>) -> bool {
    use types_nodes::jointype::JoinType::{JOIN_ANTI, JOIN_INNER, JOIN_LEFT, JOIN_SEMI};
    crate::walk::stack_check();
    if let Some(poll) = poll {
        poll();
    }
    let Some(p) = n.as_plan() else { return false };
    let holds = |l: &NodeList<'_>| l.iter().any(|e| asks(e, id, true));
    let mut child = |c: Option<Node<'p>>| c.is_some_and(|c| hands_on(stmt, c, id, ctes, poll));
    if holds(&p.qual) || p.targetlist.iter().any(|e| asks(e, id, false)) {
        return true;
    }
    let join = n.as_hash_join().map(|j| (&j.join, Some(&j.hashclauses))).or_else(|| n.as_merge_join().map(|j| (&j.join, Some(&j.mergeclauses)))).or_else(|| n.as_nest_loop().map(|j| (&j.join, None)));
    if let Some((j, keys)) = join {
        return match j.jointype {
            JOIN_INNER | JOIN_SEMI => holds(&j.joinqual) || keys.is_some_and(holds) || child(p.lefttree) || child(p.righttree),
            JOIN_LEFT | JOIN_ANTI => child(p.lefttree),
            _ => false,
        };
    }
    match n.node_tag() {
        NodeTag::T_IndexScan => n.as_index_scan().is_some_and(|s| holds(&s.indexqual)),
        NodeTag::T_IndexOnlyScan => n.as_index_only_scan().is_some_and(|s| holds(&s.indexqual)),
        NodeTag::T_BitmapIndexScan => n.as_bitmap_index_scan().is_some_and(|s| holds(&s.indexqual)),
        NodeTag::T_Result => n.as_result().and_then(|r| r.resconstantqual).is_some_and(|q| asks(q, id, true)) || child(p.lefttree),
        NodeTag::T_Agg => n.as_agg().is_some_and(|a| a.numCols > 0 && a.groupingSets.is_nil() && a.chain.is_nil()) && child(p.lefttree),
        NodeTag::T_SubqueryScan => child(n.as_subquery_scan().and_then(|s| s.subplan)),
        NodeTag::T_CteScan => {
            let Some(cte) = n.as_cte_scan().map(|s| s.ctePlanId) else { return false };
            if let Some(c) = ctes.iter().find(|c| (c.0, c.1) == (cte, id)) {
                return c.2;
            }
            let at = ctes.len();
            ctes.push((cte, id, false)); // alloc: Cold
            let asks = subplan_root(stmt, cte).filter(|r| r.as_modify_table().is_none()).is_some_and(|r| hands_on(stmt, r, id, ctes, poll));
            ctes[at].2 = asks;
            asks
        }
        NodeTag::T_Append => n.as_append().is_some_and(|a| !a.appendplans.is_nil() && a.appendplans.iter().all(|k| child(Some(k)))),
        NodeTag::T_MergeAppend => n.as_merge_append().is_some_and(|a| !a.mergeplans.is_nil() && a.mergeplans.iter().all(|k| child(Some(k)))),
        NodeTag::T_BitmapHeapScan | NodeTag::T_Sort | NodeTag::T_IncrementalSort | NodeTag::T_Limit | NodeTag::T_Material | NodeTag::T_Unique | NodeTag::T_Group | NodeTag::T_Hash | NodeTag::T_WindowAgg => child(p.lefttree),
        _ => false,
    }
}

/// Expression `e`, evaluated (`holds`: to true), asked for parameter `id`: not one only behind another arm of OR, CASE or
/// COALESCE. A call evaluates each of its arguments first, strict or not (ExecInitFunc).
fn asks(e: Node<'_>, id: i32, holds: bool) -> bool {
    use types_nodes::primnodes::{BoolExprType, ParamKind};
    crate::walk::stack_check();
    if let Some(l) = e.as_list() {
        return holds && l.iter().any(|x| asks(x, id, true));
    }
    match e.node_tag() {
        NodeTag::T_Param => e.as_param().is_some_and(|q| q.paramkind == ParamKind::PARAM_EXEC && q.paramid == id),
        NodeTag::T_BoolExpr => e.as_bool_expr().is_some_and(|b| match b.boolop {
            BoolExprType::AND_EXPR if holds => b.args.iter().any(|x| asks(x, id, true)),
            BoolExprType::NOT_EXPR => b.args.iter().any(|x| asks(x, id, false)),
            _ => b.args.iter().next().is_some_and(|x| asks(x, id, false)),
        }),
        NodeTag::T_CaseExpr => e.as_case_expr().is_some_and(|c| match c.arg {
            Some(a) => asks(a, id, false),
            None => c.args.iter().next().and_then(|w| w.as_case_when()).and_then(|w| w.expr).is_some_and(|w| asks(w, id, false)),
        }),
        NodeTag::T_CoalesceExpr => e.as_coalesce_expr().is_some_and(|c| c.args.iter().next().is_some_and(|x| asks(x, id, false))),
        NodeTag::T_TargetEntry => e.as_target_entry().is_some_and(|t| asks(t.expr, id, holds)),
        NodeTag::T_FuncExpr | NodeTag::T_OpExpr | NodeTag::T_DistinctExpr | NodeTag::T_NullIfExpr | NodeTag::T_ScalarArrayOpExpr | NodeTag::T_RelabelType | NodeTag::T_CoerceViaIO
        | NodeTag::T_NullTest | NodeTag::T_BooleanTest | NodeTag::T_ArrayExpr | NodeTag::T_RowExpr | NodeTag::T_MinMaxExpr => {
            let mut hit = false;
            crate::expr::kids(e, &mut |x| hit |= asks(x, id, false)) && hit
        }
        _ => false,
    }
}

/// Each part of the statement alone, by its plan id (0: its own tree; a CTE's, an InitPlan's or a SubPlan's plan), with
/// whether its code may read or write outside the statement's snapshot (user code, a builtin that runs a query, reads or
/// sets a sequence's state or acts otherwise) and the sequences it takes numbers of. A CTE Scan or a SubPlan's call reads another part. A ModifyTable
/// is read by its child and its own expressions (SET, VALUES, RETURNING, ON CONFLICT, MERGE actions, check options), its
/// write apart.
pub fn each_part<'p>(stmt: &'p PlannedStmt<'p>, facts: &dyn Facts, arena: ArenaRef, f: &mut dyn FnMut(Part<'_>)) {
    let n = stmt.subplans.len() as i32;
    for id in 0..=n {
        let Some(root) = (if id == 0 { stmt.planTree } else { subplan_root(stmt, id) }) else { continue };
        let mut w = Walk::ordered(Some(stmt), facts, arena);
        w.seen.extend(1..=n); // alloc: Cold
        match root.as_modify_table() {
            Some(m) => w.written(m),
            None => w.plan(root),
        }
        let (raises, Some(o)) = (!w.found.raise_free, w.order) else { continue };
        f(Part { id, sight: o.sight, sets: o.sets, raises, cells: &o.cells, numbers: &w.numbers });
    }
}

/// What part `id` of a statement (0: its own tree, else that subplan's) may show of the order the others run in.
pub struct Part<'a> {
    pub id: i32,
    pub sight: Sight,
    /// It calls set_config.
    pub sets: bool,
    pub raises: bool,
    /// The relations whose rows' cmin, xmax or cmax it reads (0: one it does not name).
    pub cells: &'a [u32],
    /// The sequences it takes numbers of (0: one it does not name; `PG_NOTIFY`, `ADVISORY`).
    pub numbers: &'a [u32],
}

/// The sight of a call of `oid`: a builtin's by its pg_proc row, a user function's by the proof of its body.
fn sight(facts: &dyn Facts, arena: ArenaRef, oid: u32) -> Sight {
    if oid >= FIRST_NORMAL_OID {
        return facts.order_sight(oid, &|e| expr_sight(e, facts, arena));
    }
    facts.func(oid).map_or(Sight::Open, |p| crate::effects::sight::builtin(oid, p.volatility))
}

/// The sight of expression `e` of no statement (a domain's CHECK, an expression of a function's body).
pub fn expr_sight<'p>(e: Node<'p>, facts: &dyn Facts, arena: ArenaRef) -> Sight {
    let mut w = Walk::ordered(None, facts, arena);
    w.expr(e);
    w.alone()
}

/// `expr_sight` of a table's CHECK, generated column or trigger WHEN, whose functions declared IMMUTABLE are taken at their
/// word, as an index's are (PostgreSQL requires that of a generated column's functions and asks it of a CHECK's; a WHEN may
/// call any: one it declares otherwise is judged by its body).
pub fn check_sight<'p>(e: Node<'p>, facts: &dyn Facts, arena: ArenaRef) -> Sight {
    let mut w = Walk::ordered(None, facts, arena);
    if let Some(o) = w.order.as_mut() {
        o.word = true;
    }
    w.expr(e);
    w.alone()
}

/// Join `root` hands on its rows without code that may read or write outside the statement's snapshot, or a number of a
/// sequence (`each_part`): its inputs, clauses and join quals. Its target list and filter run on the rows it hands on.
pub fn quiet_join<'p>(stmt: &'p PlannedStmt<'p>, facts: &dyn Facts, arena: ArenaRef, root: Node<'p>) -> bool {
    let mut w = Walk::ordered(Some(stmt), facts, arena);
    w.seen.extend(1..=stmt.subplans.len() as i32); // alloc: Cold
    let (Some(p), Some(kids)) = (root.as_plan(), root.as_plan().and_then(|p| p.lefttree.zip(p.righttree))) else { return false };
    if !p.initPlan.is_nil() {
        return false;
    }
    if let Some(j) = root.as_hash_join() {
        [&j.join.joinqual, &j.hashclauses, &j.hashkeys].into_iter().for_each(|l| w.list(l));
    } else if let Some(j) = root.as_merge_join() {
        [&j.join.joinqual, &j.mergeclauses].into_iter().for_each(|l| w.list(l));
    } else if let Some(j) = root.as_nest_loop() {
        w.list(&j.join.joinqual);
        for np in j.nestParams.iter() {
            match np.as_nest_loop_param() {
                Some(np) => w.expr(np.paramval),
                None => w.unknown(),
            }
        }
    } else {
        return false;
    }
    w.plan(kids.0);
    w.plan(kids.1);
    w.alone() <= Sight::Stable
}

/// The facts of the whole statement in one walk: its tree, then each subplan the tree did not reach. A SubPlan's or a
/// CTE's plan is walked once, through its call or alone.
pub fn of_all_plans<'p>(stmt: &'p PlannedStmt<'p>, facts: &dyn Facts, arena: ArenaRef) -> Found {
    let mut w = Walk::new(Some(stmt), facts, arena);
    w.whole();
    w.found
}

/// The whole statement (`of_all_plans`), and whether a value of a user type is in it: a builtin may call that type's own
/// functions (an array's or a row's comparison, concat, to_json, a sort), which `Found::user_call` does not tell.
pub fn of_all_plans_typed<'p>(stmt: &'p PlannedStmt<'p>, facts: &dyn Facts, arena: ArenaRef) -> (Found, bool) {
    let mut w = Walk::new(Some(stmt), facts, arena);
    w.user_type = Some(false);
    w.whole();
    (w.found, w.user_type == Some(true))
}

/// D3749 (River's JobSchedule with few due jobs: a Nested Loop Left Join whose inner is a Materialize of a join that
/// reads the CTE jobs_with_rownum, its outer the CTE Scan of that CTE or a Hash Join that hashes it): the facts of a nest's
/// inner `root` read after its outer handed its first row, the CTEs that row ran (`first_row` of the outer) apart.
/// PostgreSQL runs the inner only once the outer handed a row (ExecNestLoop), so by then a `whole` CTE's store holds every
/// row (the inner's scan of it runs nothing of its plan), and a `started` one's plan ran below its first Sort (the inner's
/// scan runs only the nodes above it). Their stores stay for the statement, so the rows are the same at every rescan. A
/// LockRows in those plans (River's FOR UPDATE claim) is then no part of the inner.
pub fn of_inner_after<'p>(stmt: &'p PlannedStmt<'p>, facts: &dyn Facts, arena: ArenaRef, root: Node<'p>, (whole, started): (&[i32], &[i32])) -> Found {
    let mut w = Walk::new(Some(stmt), facts, arena);
    w.cut = Some(Cut::After { whole, started, top: false });
    w.plan(root);
    w.found
}

/// D3749: the CTEs plan subtree `n` has run once it handed its first row, into `whole` (its plan read to its end) and
/// `started` (its plan ran until it made its first row). A CTE Scan starts its CTE; a Sort, a Hash, a plain or hashed
/// Agg reads its child to the end before its first row (`drained`); a filter, projection, limit, lock or window node hands
/// on its child's row; a Hash Join's row comes after its Hash read its child whole, and an INNER / LEFT / SEMI / ANTI one's
/// after its outer handed a row; a Nested Loop's or a Merge Join's of those types after its outer handed a row. Anything
/// else adds nothing (an Append's arm, a Gather's worker: not known to have run).
pub fn first_row<'p>(stmt: &'p PlannedStmt<'p>, n: Node<'p>, whole: &mut ArenaVec<i32>, started: &mut ArenaVec<i32>) {
    crate::walk::stack_check();
    use types_nodes::jointype::JoinType;
    let Some(p) = n.as_plan() else { return };
    let outer = |t: JoinType| matches!(t, JoinType::JOIN_INNER | JoinType::JOIN_LEFT | JoinType::JOIN_SEMI | JoinType::JOIN_ANTI);
    match n.node_tag() {
        NodeTag::T_CteScan => {
            let id = n.as_cte_scan().unwrap().ctePlanId;
            if !started.contains(&id) {
                started.push(id); // alloc: Cold
                if let Some(r) = subplan_root(stmt, id) {
                    first_row(stmt, r, whole, started);
                }
            }
        }
        NodeTag::T_Sort | NodeTag::T_Hash => p.lefttree.into_iter().for_each(|c| drained(stmt, c, whole)),
        NodeTag::T_Agg if n.as_agg().is_some_and(|a| a.groupingSets.is_nil() && matches!(a.aggstrategy, crate::ops::shared::agg::AGG_PLAIN | crate::ops::shared::agg::AGG_HASHED)) => {
            p.lefttree.into_iter().for_each(|c| drained(stmt, c, whole))
        }
        NodeTag::T_Result if n.as_result().is_some_and(|r| r.resconstantqual.is_none()) => p.lefttree.into_iter().for_each(|c| first_row(stmt, c, whole, started)),
        NodeTag::T_Agg | NodeTag::T_Limit | NodeTag::T_LockRows | NodeTag::T_Unique | NodeTag::T_WindowAgg | NodeTag::T_Material | NodeTag::T_Group | NodeTag::T_IncrementalSort => {
            p.lefttree.into_iter().for_each(|c| first_row(stmt, c, whole, started))
        }
        NodeTag::T_SubqueryScan => n.as_subquery_scan().and_then(|s| s.subplan).into_iter().for_each(|c| first_row(stmt, c, whole, started)),
        NodeTag::T_HashJoin => {
            p.righttree.and_then(|h| h.as_plan()).and_then(|h| h.lefttree).into_iter().for_each(|c| drained(stmt, c, whole));
            if outer(n.as_hash_join().unwrap().join.jointype) {
                p.lefttree.into_iter().for_each(|c| first_row(stmt, c, whole, started));
            }
        }
        NodeTag::T_NestLoop | NodeTag::T_MergeJoin => {
            let t = n.as_nest_loop().map(|j| j.join.jointype).or(n.as_merge_join().map(|j| j.join.jointype));
            if t.is_some_and(outer) {
                p.lefttree.into_iter().for_each(|c| first_row(stmt, c, whole, started));
            }
        }
        _ => {}
    }
}

/// D3749 (`first_row`): the CTEs plan subtree `n` has run to their end once it was read to its end: a CTE Scan's (and
/// what its plan read whole); through nodes that read their child to its end (a filter or projection with no one-time
/// qual, a sort, a hash, an aggregate, a lock, a window node with no run condition, which stops early), a Nested Loop's
/// outer and every Append arm. Anything else adds nothing (a Limit, a Hash or Merge Join may stop before an input's end).
fn drained<'p>(stmt: &'p PlannedStmt<'p>, n: Node<'p>, whole: &mut ArenaVec<i32>) {
    crate::walk::stack_check();
    let Some(p) = n.as_plan() else { return };
    match n.node_tag() {
        NodeTag::T_CteScan => {
            let id = n.as_cte_scan().unwrap().ctePlanId;
            if !whole.contains(&id) {
                whole.push(id); // alloc: Cold
                if let Some(r) = subplan_root(stmt, id) {
                    drained(stmt, r, whole);
                }
            }
        }
        NodeTag::T_Result if n.as_result().is_some_and(|r| r.resconstantqual.is_none()) => p.lefttree.into_iter().for_each(|c| drained(stmt, c, whole)),
        NodeTag::T_WindowAgg if n.as_window_agg().is_some_and(|w| w.runCondition.is_nil()) => p.lefttree.into_iter().for_each(|c| drained(stmt, c, whole)),
        NodeTag::T_Sort | NodeTag::T_Hash | NodeTag::T_Agg | NodeTag::T_LockRows | NodeTag::T_Unique | NodeTag::T_Material | NodeTag::T_Group | NodeTag::T_IncrementalSort | NodeTag::T_NestLoop => {
            p.lefttree.into_iter().for_each(|c| drained(stmt, c, whole))
        }
        NodeTag::T_SubqueryScan => n.as_subquery_scan().and_then(|s| s.subplan).into_iter().for_each(|c| drained(stmt, c, whole)),
        NodeTag::T_Append => n.as_append().unwrap().appendplans.iter().for_each(|c| drained(stmt, c, whole)),
        _ => {}
    }
}

/// D4051 (join.rs `map_hash_join`, lowerv4 hashjoin build_class.rs `nonbuiltin_build`): the facts of a Hash's build,
/// `of_plan` over its subtree and hash keys, with a data-modifying CTE it reads taken as its store: PostgreSQL runs such a
/// CTE to its end whether or not the build runs (ExecPostprocessPlan), so its write is no code of the build's.
pub fn of_build<'p>(stmt: &'p PlannedStmt<'p>, facts: &dyn Facts, arena: ArenaRef, root: Node<'p>) -> Found {
    let mut w = Walk::new(Some(stmt), facts, arena);
    w.seen.extend(writes(stmt)); // alloc: Cold
    w.plan(root);
    w.found
}

/// The plan ids of the statement's data-modifying CTEs (a subplan whose root is a ModifyTable).
fn writes<'p>(stmt: &'p PlannedStmt<'p>) -> impl Iterator<Item = i32> + 'p {
    (1..=stmt.subplans.len() as i32).filter(move |&id| subplan_root(stmt, id).is_some_and(|r| r.node_tag() == NodeTag::T_ModifyTable))
}

/// The facts of the part of subtree `root` a rescan runs again: the walk stops at a child `cut(parent, child)` names (a
/// node that keeps its state and does not rescan its children, the lifetime home's `shields_in`).
pub fn of_rerun<'p>(stmt: &'p PlannedStmt<'p>, facts: &dyn Facts, arena: ArenaRef, root: Node<'p>, cut: &dyn Fn(Node<'p>, Node<'p>) -> bool) -> Found {
    let mut w = Walk::new(Some(stmt), facts, arena);
    w.cut = Some(Cut::Kids(cut));
    w.plan(root);
    w.found
}

/// D1920: the facts of what a rescan of plan subtree `root` changing `changed` runs again (ExecReScan, a hashed SubPlan's
/// rebuild for another calling node: buildSubPlanHash): `of_rerun`'s walk stopped where PostgreSQL surely keeps state
/// (`lifetime::keeps_in`), less the stores its nodes keep (`Walk::kept`). `same_rows` then says the rescan makes the rows
/// the first run made, and `acts` whether it calls a VOLATILE function again.
pub fn of_rescan<'p>(stmt: &'p PlannedStmt<'p>, facts: &dyn Facts, arena: ArenaRef, root: Node<'p>, changed: &[i32]) -> Found {
    let cut = |up: Node<'p>, k: Node<'p>| lifetime::keeps_in(stmt, changed, up, k);
    let mut w = Walk::new(Some(stmt), facts, arena);
    w.cut = Some(Cut::Kids(&cut));
    w.kept = Some(changed);
    w.plan(root);
    w.found
}

/// The facts of expression `n` (a SubPlan in it counts its plan).
pub fn of_expr<'p>(stmt: &'p PlannedStmt<'p>, facts: &dyn Facts, arena: ArenaRef, n: Node<'p>) -> Found {
    let mut w = Walk::new(Some(stmt), facts, arena);
    w.expr(n);
    w.found
}

/// The facts of expression `n` in the lowering's per-expression scope: a SubPlan in it counts its own parts (its
/// arguments and test, and the raise of a sublink that may return more than one row), not its plan, which runs as the
/// plan's own pipelines and is read there (C1's lowering-end agreement check, lowerv4 effects/end_check.rs).
pub fn of_expr_own<'p>(stmt: &'p PlannedStmt<'p>, facts: &dyn Facts, arena: ArenaRef, n: Node<'p>) -> Found {
    let mut w = Walk::new(Some(stmt), facts, arena);
    crate::expr::walk(n, &mut |x| {
        if let Some(s) = x.as_sub_plan() {
            w.seen.push(s.plan_id); // alloc: Cold
        }
        true
    });
    w.expr(n);
    w.found
}

/// The facts of expression `n` read with no statement (lowering's readers): a SubPlan in it, and a scan, are unknown.
pub fn of_expr_alone<'p>(facts: &dyn Facts, arena: ArenaRef, n: Node<'p>) -> Found {
    let mut w = Walk::new(None, facts, arena);
    w.expr(n);
    w.found
}

/// The facts of node `n` alone, its children apart (the walk's per-node rules: its call or operator, an aggregate's
/// support functions, an I/O coercion's functions, a node that raises by itself; a SubPlan's sublink raise and plan, unknown
/// with no statement). A list's members are its children. A node the walk does not know is unknown: volatile, raising,
/// unstable. For a reader that visits the children itself, in PostgreSQL's evaluation order.
pub fn of_node<'p>(stmt: Option<&'p PlannedStmt<'p>>, facts: &dyn Facts, arena: ArenaRef, n: Node<'p>) -> Found {
    let mut w = Walk::new(stmt, facts, arena);
    if n.as_list().is_none() && matches!(w.node(n), Children::Kids) && !crate::expr::kids(n, &mut |_| {}) {
        w.unknown();
    }
    w.found
}

/// How the walk reaches a node's children once the node itself is judged.
#[derive(Clone, Copy)]
enum Children<'p> {
    /// Every child `expr::kids` names; a tag it does not know is unknown.
    Kids,
    /// This one expression (a ReturningExpr's, a run condition's argument).
    One(Node<'p>),
    /// None: a sort / group clause names operators only.
    Done,
}

/// The facts of a SubPlan's call: its test, its args and its plan (with the sublink's own raise: a second row).
pub fn of_subplan<'p>(stmt: &'p PlannedStmt<'p>, facts: &dyn Facts, arena: ArenaRef, s: &'p SubPlan<'p>) -> Found {
    let mut w = Walk::new(Some(stmt), facts, arena);
    w.opt(s.testexpr);
    w.list(&s.args);
    w.subplan(s);
    w.found
}

/// D4137 (`of_build`'s reading for a SubPlan's call): `of_subplan` with a data-modifying CTE its plan reads taken as its
/// store. PostgreSQL runs such a CTE to its end whether or not the call runs (ExecPostprocessPlan), so its write is no act
/// of the call's.
pub fn of_subplan_stored<'p>(stmt: &'p PlannedStmt<'p>, facts: &dyn Facts, arena: ArenaRef, s: &'p SubPlan<'p>) -> Found {
    let mut w = Walk::new(Some(stmt), facts, arena);
    w.seen.extend(writes(stmt).filter(|&id| id != s.plan_id)); // alloc: Cold
    w.opt(s.testexpr);
    w.list(&s.args);
    w.subplan(s);
    w.found
}

/// F1: PostgreSQL re-running subtree `root` with the same params returns the same rows. Its `allParam` holds only params
/// that stay fixed for the statement (`fixed_params`: so none of a nest's, a SubPlan's, a recursion's or an enclosing
/// query level's), and the effects home reads the walk's facts as returning the same rows (`Effects::same_rows`: nothing
/// in it acts, nothing in it makes different rows per run).
pub fn invariant<'p>(stmt: &'p PlannedStmt<'p>, arena: ArenaRef, root: Node<'p>, found: Found) -> bool {
    let Some(p) = root.as_plan() else { return false };
    if !crate::effects::Effects::of_found(found).same_rows {
        return false;
    }
    let fixed = fixed_params(stmt, arena);
    let mut epq: ArenaVec<i32> = ArenaVec::new_in(arena); // alloc: Cold
    each_plan_node(stmt, &mut |n| {
        if let Some(m) = n.as_modify_table() {
            epq.push(m.epqParam);
        }
        if let Some(l) = n.as_lock_rows() {
            epq.push(l.epqParam);
        }
    });
    p.allParam.iter().all(|x| fixed.contains(&x) || epq.contains(&x))
}

/// The statement's params that never change once set: those an InitPlan binds whose plan reads no param but such ones.
/// PostgreSQL re-runs an InitPlan only when a param its plan reads changed (`ExecReScan`: `ExecReScanSetParamPlan` under an
/// initPlan whose `extParam` meets `chgParam`), so its values stay the first ones for the statement.
pub fn fixed_params<'p>(stmt: &'p PlannedStmt<'p>, arena: ArenaRef) -> ArenaVec<i32> {
    let mut inits: ArenaVec<&'p SubPlan<'p>> = ArenaVec::new_in(arena); // alloc: Cold
    let mut take = |n: Node<'p>| {
        if let Some(p) = n.as_plan() {
            inits.extend(p.initPlan.iter().filter_map(|s| s.as_sub_plan()));
        }
    };
    if let Some(t) = stmt.planTree {
        each_node(t, &mut take);
    }
    for r in stmt.subplans.iter().flatten() {
        each_node(r, &mut take);
    }
    let mut fixed: ArenaVec<i32> = ArenaVec::new_in(arena); // alloc: Cold
    loop {
        let mut grew = false;
        for s in inits.iter() {
            if s.setParam.iter().all(|x| fixed.contains(&x)) {
                continue;
            }
            if subplan_root(stmt, s.plan_id).and_then(|r| r.as_plan()).is_some_and(|p| p.extParam.iter().all(|x| fixed.contains(&x))) {
                fixed.extend(s.setParam.iter());
                grew = true;
            }
        }
        if !grew {
            return fixed;
        }
    }
}

/// D4236 / D4249 / D3736: whether plan node `plan` may run after a row left the statement, as mapping sees it from the plan,
/// where a recheck licence's plan-order run cannot answer its error (exec admit `recheck`: `sent == 0`):
/// - it reads a parameter that changes per outer row (`allParam` past `fixed_params`: a correlated SubPlan, a LATERAL or
///   parameterised nest inner): every run after the first comes after the outer's earlier rows may have left;
/// - it sits in the plan of a SubPlan that is no CTE's (an InitPlan or a SubPlan, run on demand at its first read, which
///   may come after a UNION ALL arm sent its row).
/// A node in a CTE's plan is lowerv4's to answer (D4203: ops/ctescan/lower.rs runs the producers first or refuses).
pub(crate) fn runs_late<'p>(stmt: &'p PlannedStmt<'p>, arena: ArenaRef, plan: &types_nodes::plannodes::Plan<'p>) -> bool {
    let me = plan.plan_node_id;
    let mut ctes: ArenaVec<i32> = ArenaVec::new_in(arena); // alloc: Cold
    each_plan_node(stmt, &mut |n| {
        if let Some(c) = n.as_cte_scan() {
            ctes.push(c.ctePlanId);
        }
    });
    let holds = |r: Node<'p>| {
        let mut found = false;
        each_node(r, &mut |n| found |= n.as_plan().is_some_and(|p| p.plan_node_id == me));
        found
    };
    let sub = stmt.subplans.iter().enumerate().find(|(_, r)| r.is_some_and(holds)).map(|(i, _)| i as i32 + 1);
    if sub.is_some_and(|id| ctes.contains(&id)) {
        return false;
    }
    let fixed = fixed_params(stmt, arena);
    sub.is_some() || plan.allParam.iter().any(|x| !fixed.contains(&x))
}

pub fn subplan_root<'p>(stmt: &'p PlannedStmt<'p>, plan_id: i32) -> Option<Node<'p>> {
    let n = usize::try_from(plan_id).ok()?.checked_sub(1)?;
    (n < stmt.subplans.len()).then(|| stmt.subplans.nth(n)).flatten().filter(|r| r.as_plan().is_some())
}

/// Every plan node of the tree under `n` (its plan children; the SubPlans its expressions call are separate trees).
/// Every plan node of the statement: its tree and each subplan's, parents first.
pub fn each_plan_node<'p>(stmt: &'p PlannedStmt<'p>, f: &mut dyn FnMut(Node<'p>)) {
    for r in stmt.planTree.into_iter().chain(stmt.subplans.iter().flatten()) {
        each_node(r, f);
    }
}

pub(crate) fn each_node<'p>(n: Node<'p>, f: &mut dyn FnMut(Node<'p>)) {
    crate::walk::stack_check(); // D3748
    f(n);
    plan_kids(n, &mut |k| each_node(k, f));
}

/// D3271: the first LockRows in the tree under `n` (parents first).
pub(crate) fn find_lock<'p>(n: Node<'p>) -> Option<Node<'p>> {
    crate::walk::stack_check(); // D3748
    if n.node_tag() == NodeTag::T_LockRows {
        return Some(n);
    }
    let mut found = None;
    plan_kids(n, &mut |k| {
        if found.is_none() {
            found = find_lock(k);
        }
    });
    found
}

/// D3271: whether plan node `lock` is in the tree under `n`, and then whether plan node `id` is on the path from `n` down
/// to it (both ends included): None when `lock` is not there.
pub(crate) fn path_has(n: Node<'_>, lock: i32, id: i32) -> Option<bool> {
    crate::walk::stack_check(); // D3748
    let p = n.as_plan()?;
    if p.plan_node_id == lock {
        return Some(p.plan_node_id == id);
    }
    let mut found = None;
    plan_kids(n, &mut |k| {
        if found.is_none() {
            found = path_has(k, lock, id);
        }
    });
    found.map(|below| below || p.plan_node_id == id)
}

/// D3271: whether plan node `id` is in the tree under `n`.
pub(crate) fn holds_node(n: Node<'_>, id: i32) -> bool {
    let mut hit = false;
    each_node(n, &mut |x| hit |= x.as_plan().is_some_and(|p| p.plan_node_id == id));
    hit
}

fn plan_kids<'p>(n: Node<'p>, f: &mut dyn FnMut(Node<'p>)) {
    let Some(p) = n.as_plan() else { return };
    p.lefttree.into_iter().chain(p.righttree).for_each(&mut *f);
    let lists: [Option<&'p NodeList<'p>>; 5] = [
        n.as_append().map(|a| &a.appendplans),
        n.as_merge_append().map(|a| &a.mergeplans),
        n.as_bitmap_and().map(|a| &a.bitmapplans),
        n.as_bitmap_or().map(|a| &a.bitmapplans),
        n.as_agg().map(|a| &a.chain),
    ];
    for l in lists.into_iter().flatten() {
        l.iter().for_each(&mut *f);
    }
    if let Some(s) = n.as_subquery_scan().and_then(|s| s.subplan) {
        f(s);
    }
}

impl<'a, 'p> Walk<'a, 'p> {
    fn new(stmt: Option<&'p PlannedStmt<'p>>, facts: &'a dyn Facts, arena: ArenaRef) -> Walk<'a, 'p> {
        Walk { stmt, facts, found: Found::CLEAN, wt: ArenaVec::new_in(arena), seen: ArenaVec::new_in(arena), cut: None, kept: None, last_call: None, arena, domains: &[], identity: false, fixed: ArenaVec::new_in(arena), stills: None, through: false, arm: false, inits: ArenaVec::new_in(arena), poll: None, ctes_asked: ArenaVec::new_in(arena), asked: ArenaVec::new_in(arena), shows: false, union: None, verdicts: ArenaVec::new_in(arena), user_type: None, numbers: ArenaVec::new_in(arena), order: None } // alloc: Cold
    }

    fn of_source(stmt: &'p PlannedStmt<'p>, facts: &'a dyn Facts, arena: ArenaRef, poll: &'a dyn Fn()) -> Walk<'a, 'p> {
        let mut w = Walk::new(Some(stmt), facts, arena);
        (w.identity, w.through, w.poll) = (true, true, Some(poll));
        w.fixed = fixed_params(stmt, arena);
        // by parameter, wherever each hangs
        each_plan_node(stmt, &mut |n| {
            for i in n.as_plan().into_iter().flat_map(|p| p.initPlan.iter()) {
                i.as_sub_plan().into_iter().flat_map(|s| s.setParam.iter()).for_each(|id| w.inits.push((id, i))); // alloc: Cold
            }
        });
        w
    }

    /// `arms_carry`: all of arm `arm` from node `n` down runs in the arm's one pipeline. A node not named here does not.
    fn carries(&mut self, n: Node<'p>, arm: Node<'p>) -> bool {
        crate::walk::stack_check();
        if let Some(poll) = self.poll {
            poll();
        }
        if !self.rows_alone(n, arm) {
            return false;
        }
        match n.node_tag() {
            NodeTag::T_SeqScan => true,
            NodeTag::T_IndexScan => n.as_index_scan().is_some_and(|s| s.indexorderby.is_nil() && s.indexqual.iter().all(|e| self.row_alone(e, Some(arm)))),
            NodeTag::T_IndexOnlyScan => n.as_index_only_scan().is_some_and(|s| s.indexorderby.is_nil() && s.indexqual.iter().all(|e| self.row_alone(e, Some(arm)))),
            NodeTag::T_Append => plain_append(n) && n.as_append().is_some_and(|a| a.appendplans.iter().all(|k| self.carries(k, arm))),
            _ => passes_on(n).is_some_and(|c| self.carries(c, arm)),
        }
    }

    /// `arms_carry`: the condition and target list of `n` in arm `arm` (`row_alone`).
    fn rows_alone(&mut self, n: Node<'p>, arm: Node<'p>) -> bool {
        n.as_plan().is_some_and(|p| !p.parallel_aware && p.qual.iter().chain(p.targetlist.iter()).all(|e| self.row_alone(e, Some(arm))))
    }

    /// `arms_carry`: expression `e` runs for each row alone and calls nothing the write moves, but for a sequence's next
    /// value, drawn in the rows' order either way. An InitPlan it reads is one row of calls (`bare`) and asked for by each
    /// row of `arm`, so at the arm's first row whether it runs then or at the arm's start. `arm` None: `e` is such an
    /// InitPlan's, whose calls are what the order is kept for. An expression not named here is refused.
    fn row_alone(&mut self, e: Node<'p>, arm: Option<Node<'p>>) -> bool {
        use types_nodes::primnodes::ParamKind;
        crate::walk::stack_check();
        let next = match e.node_tag() {
            NodeTag::T_Param => {
                let Some(q) = e.as_param() else { return false };
                return match (q.paramkind, arm, self.stmt) {
                    (ParamKind::PARAM_EXTERN, ..) => true,
                    (ParamKind::PARAM_EXEC, Some(arm), Some(stmt)) => self.fixed.contains(&q.paramid) && self.bare(q.paramid) && hands_on(stmt, arm, q.paramid, &mut self.ctes_asked, self.poll),
                    _ => false,
                };
            }
            NodeTag::T_NextValueExpr => return true,
            NodeTag::T_FuncExpr => {
                let Some(f) = e.as_func_expr().filter(|f| !f.funcretset) else { return false };
                f.funcid == NEXTVAL
            }
            NodeTag::T_TargetEntry | NodeTag::T_Var | NodeTag::T_Const | NodeTag::T_OpExpr | NodeTag::T_DistinctExpr | NodeTag::T_NullIfExpr | NodeTag::T_BoolExpr
            | NodeTag::T_ScalarArrayOpExpr | NodeTag::T_CoalesceExpr | NodeTag::T_MinMaxExpr | NodeTag::T_ArrayExpr | NodeTag::T_RowExpr | NodeTag::T_RelabelType
            | NodeTag::T_CoerceViaIO | NodeTag::T_CollateExpr | NodeTag::T_CoerceToDomain | NodeTag::T_ArrayCoerceExpr | NodeTag::T_CaseExpr | NodeTag::T_CaseWhen
            | NodeTag::T_CaseTestExpr | NodeTag::T_NullTest | NodeTag::T_BooleanTest | NodeTag::T_SQLValueFunction => false,
            _ => return false,
        };
        if arm.is_some() && !next && self.may_see(|w| {
            w.node(e);
        }) {
            return false;
        }
        let mut all = true;
        crate::expr::kids(e, &mut |k| all = all && self.row_alone(k, arm)) && all
    }

    /// `arms_carry`: parameter `id` is one InitPlan's `SELECT <calls>`: a Result of one row over nothing.
    fn bare(&mut self, id: i32) -> bool {
        let mut of = self.inits.iter().filter(|i| i.0 == id);
        let (Some(i), None) = (of.next(), of.next()) else { return false };
        let root = i.1.as_sub_plan().filter(|s| s.subLinkType == SubLinkType::EXPR_SUBLINK).zip(self.stmt).and_then(|(s, st)| subplan_root(st, s.plan_id));
        let Some(r) = root.and_then(|r| r.as_result()) else { return false };
        r.resconstantqual.is_none() && r.plan.lefttree.is_none() && r.plan.righttree.is_none() && r.plan.qual.is_nil() && r.plan.initPlan.is_nil() && r.plan.targetlist.iter().all(|e| self.row_alone(e, None))
    }

    /// `arms_carry`: nothing in `k`, the first of `arms`, sees the write.
    fn blind(&mut self, arms: &'p NodeList<'p>, k: Node<'p>) -> bool {
        (self.arm, self.union) = (true, Some((arms, 0)));
        self.seen.clear();
        let sees = self.may_see(|w| w.plan(k));
        (self.arm, self.union) = (false, None);
        !sees
    }

    /// Whether a call `f` walks may see the write.
    fn may_see(&mut self, f: impl FnOnce(&mut Self)) -> bool {
        let found = core::mem::replace(&mut self.found, Found::CLEAN);
        let shows = core::mem::replace(&mut self.shows, false);
        f(self);
        let f = core::mem::replace(&mut self.found, found);
        // a sequence read as a relation, currval: a default of the row written moves them
        let sees = f.insert_moves || f.local_state || self.shows;
        self.shows = shows;
        sees
    }

    /// The marks of a walk whose numbers and row marks count as state.
    fn alone(&self) -> Sight {
        match &self.order {
            Some(o) if self.numbers.is_empty() && o.cells.is_empty() => o.sight,
            _ => Sight::Open,
        }
    }

    /// `new`, asked for the order's marks.
    fn ordered(stmt: Option<&'p PlannedStmt<'p>>, facts: &'a dyn Facts, arena: ArenaRef) -> Walk<'a, 'p> {
        let order = Some(Order { word: false, sight: Sight::Blind, sets: false, cells: ArenaVec::new_in(arena), params: ArenaVec::new_in(arena) }); // alloc: Cold
        Walk { identity: true, order, ..Walk::new(stmt, facts, arena) }
    }

    /// Something of sight `s` runs here.
    fn sees(&mut self, s: Sight) {
        if self.through && s != Sight::Blind {
            self.setting();
        }
        if let Some(o) = self.order.as_mut() {
            o.sight = o.sight.max(s);
        }
    }

    /// `each_part`: a call of `oid`. A builtin that acts on nothing a table holds shows its place beside another of its kind
    /// alone, as a sequence's numbers do (pg_notify; the advisory locks).
    fn ordered_call(&mut self, oid: u32, args: Option<(&NodeList<'_>, u32)>) {
        use types_core::quiet::{call_local_draw, NEXTVAL};
        match oid {
            PG_NOTIFY => self.numbers.push(PG_NOTIFY), // alloc: Cold
            2880..=2892 | 3089..=3096 => self.numbers.push(ADVISORY), // alloc: Cold
            NEXTVAL => {
                if let Some((l, _)) = args {
                    let seq = if l.len() == 1 { l.nth(0).as_const().filter(|c| !c.constisnull) } else { None };
                    self.numbers.push(seq.map_or(0, |c| c.constvalue.as_u32())); // alloc: Cold
                }
            }
            // the session's generator: a setseed makes its draws a sequence
            _ if call_local_draw(oid) && !FRESH_DRAWS.contains(&oid) => self.numbers.push(DRAW), // alloc: Cold
            _ => {
                let word = self.order.as_ref().is_some_and(|o| o.word);
                if let Some(o) = self.order.as_mut() {
                    o.sets |= oid == SET_CONFIG;
                }
                let s = if word && oid >= FIRST_NORMAL_OID && self.facts.func(oid).is_some_and(|p| p.volatility == crate::effects::Volatility::Immutable) { Sight::Blind } else { sight(self.facts, self.arena, oid) };
                self.sees(s);
                // a builtin that runs its arguments' types' own functions (their I/O, a cast to json, a domain's CHECK)
                match args {
                    _ if types_core::quiet::dispatch(oid).is_none() => {}
                    Some((l, _)) => l.iter().for_each(|n| self.sees_value(n)),
                    // a sort's, a group's or a join's
                    None => self.sees_columns(),
                }
            }
        }
    }

    /// `each_part`: the functions of expression `n`'s type run over its value.
    fn sees_value(&mut self, n: Node<'_>) {
        if self.order.is_none() {
            return;
        }
        let n = n.as_target_entry().map_or(n, |t| t.expr);
        match crate::catalog::expr_type::type_of(n) {
            Some(RECORD) => self.sees_record(n),
            Some(t) => self.sees_type(t),
            None => self.sees(Sight::Open),
        }
    }

    fn sees_type(&mut self, t: u32) {
        if self.order.is_some() && t >= FIRST_NORMAL_OID {
            let (facts, arena) = (self.facts, self.arena);
            self.sees(facts.type_sight(t, &|e| expr_sight(e, facts, arena)));
        }
    }

    /// A row of no named type: a ROW()'s own columns, a trigger's row (the proof reads its columns itself), else any column
    /// some node of the statement makes.
    fn sees_record(&mut self, n: Node<'_>) {
        if let Some(r) = n.as_row_expr() {
            return r.args.iter().for_each(|a| self.sees_value(a));
        }
        if n.as_param().is_some_and(|p| p.paramkind == types_nodes::primnodes::ParamKind::PARAM_EXTERN) {
            return;
        }
        self.sees_columns()
    }

    /// The type of any column some node of the statement makes.
    fn sees_columns(&mut self) {
        let Some(stmt) = self.stmt else { return self.sees(Sight::Open) };
        let mut types: ArenaVec<u32> = ArenaVec::new_in(self.arena); // alloc: Cold
        each_plan_node(stmt, &mut |p| {
            for e in p.as_plan().into_iter().flat_map(|p| p.targetlist.iter()).filter_map(|t| t.as_target_entry()) {
                let t = crate::catalog::expr_type::type_of(e.expr).unwrap_or(FIRST_NORMAL_OID);
                if t >= FIRST_NORMAL_OID && !types.contains(&t) {
                    types.push(t);
                }
            }
        });
        types.iter().for_each(|&t| self.sees_type(t));
    }

    /// `each_part`: a ModifyTable's child and expressions.
    fn written(&mut self, m: &'p types_nodes::plannodes::ModifyTable<'p>) {
        match m.plan.lefttree {
            Some(c) => self.plan(c),
            None => self.unknown(),
        }
        self.list(&m.plan.qual);
        self.list(&m.plan.initPlan);
        self.own(m);
    }

    /// `source_moves`: the session is read here (a setting, the role, the catalog), which code a write runs for a row may
    /// change (`still`).
    fn setting(&mut self) {
        if !self.still() {
            self.shows = true;
            self.found.insert_moves |= self.arm;
        }
    }

    /// `source_moves`: nothing the statement's writes run as a row goes may write a table or change a setting: a BEFORE or
    /// INSTEAD OF ROW trigger's function, a CHECK or a generated column of a target or a leaf of it, an expression of the
    /// write (RETURNING, ON CONFLICT, MERGE, WITH CHECK) or of the nodes between it and its union.
    fn still(&mut self) -> bool {
        if let Some(s) = self.stills {
            return s;
        }
        let Some(stmt) = self.stmt else { return false };
        let (facts, arena) = (self.facts, self.arena);
        let inits = &self.inits;
        let mut still = true;
        each_plan_node(stmt, &mut |n| {
            let Some(m) = n.as_modify_table().filter(|_| still) else { return };
            let mut rels: ArenaVec<u32> = ArenaVec::new_in(arena); // alloc: Cold
            for rti in m.resultRelations.iter().chain([m.rootRelation as i32]).filter(|&r| r > 0) {
                let Some(r) = stmt.rtable.iter().nth(rti as usize - 1).and_then(|r| r.as_range_tbl_entry()).map(|r| r.relid) else { return still = false };
                rels.push(r); // alloc: Cold
                if facts.rel(r).is_none_or(|x| x.relkind == b'p') {
                    still &= facts.partition_leaves(r, &mut |l| rels.push(l.relid)); // alloc: Cold
                }
            }
            for &r in rels.iter() {
                let t = facts.trig_shown(r, &|e| expr_sight(e, facts, arena));
                still &= t.known && t.before_row | t.instead_row == 0 && facts.check_sight(r, &|e| check_sight(e, facts, arena)) < Sight::Open;
            }
            let mut w = Walk::ordered(Some(stmt), facts, arena);
            w.own(m);
            // what runs between the write and its union, down to it: nodes known by name, read whole
            let mut nest: ArenaVec<i32> = ArenaVec::new_in(arena); // alloc: Cold
            let cut = |_: Node<'p>, c: Node<'p>| c.as_append().is_some();
            if let Some(root) = m.plan.lefttree.filter(|r| r.as_append().is_none()) {
                if !read_whole(root, &mut nest) {
                    return still = false;
                }
                w.cut = Some(Cut::Kids(&cut));
                w.plan(root);
            }
            // (a sequence's numbers, which `alone` counts too, change no setting)
            let Some(o) = w.order.as_ref().filter(|o| o.sight < Sight::Open) else { return still = false };
            // an InitPlan one of them reads runs as the first row that asks goes
            still &= o.params.iter().filter(|id| !nest.contains(id)).all(|&id| {
                let mut of = inits.iter().filter(|i| i.0 == id);
                let (Some(i), None) = (of.next(), of.next()) else { return false };
                let mut v = Walk::new(Some(stmt), facts, arena);
                (v.through, v.stills) = (true, Some(true));
                v.expr(i.1);
                !v.shows && !v.found.insert_moves
            });
        });
        self.stills = Some(still);
        still
    }

    /// `source_moves`: InitPlan `i` an arm reads: whether a call of its plan may see the write (`shows`), or it is one the walk
    /// cannot name. Its verdict is its own, whoever walked its plan before (`seen`), and every reader's; one met again inside
    /// its own plan counts as moving.
    fn arm_init(&mut self, i: Node<'p>) {
        let Some(id) = i.as_sub_plan().map(|p| p.plan_id) else { return self.unknown() };
        if let Some(v) = self.verdicts.iter().find(|v| v.0 == id) {
            self.found.insert_moves |= v.1;
            return;
        }
        let at = self.verdicts.len();
        self.verdicts.push((id, true)); // alloc: Cold
        let found = core::mem::replace(&mut self.found, Found::CLEAN);
        let seen = core::mem::replace(&mut self.seen, ArenaVec::new_in(self.arena));
        let (shows, union) = (core::mem::replace(&mut self.shows, false), self.union.take());
        self.expr(i);
        let moves = self.shows || self.found.insert_moves;
        (self.found, self.seen, self.shows, self.union) = (found, seen, shows, union);
        self.verdicts[at].1 = moves;
        self.found.insert_moves |= moves;
    }

    /// `source_moves`: PostgreSQL has run the InitPlan of parameter `id`, read in the arm walked, before the first row is
    /// written: this arm and each before it asks it for every row it hands on.
    fn before_writes(&mut self, id: i32) -> bool {
        let (Some((arms, at)), Some(stmt)) = (self.union, self.stmt) else { return false };
        if !self.fixed.contains(&id) {
            return false;
        }
        let k = match self.asked.iter().position(|a| a.0 == id) {
            Some(k) => k,
            None => {
                self.asked.push((id, 0, true)); // alloc: Cold
                self.asked.len() - 1
            }
        };
        let (_, mut n, mut all) = self.asked[k];
        while all && n <= at {
            (all, n) = (hands_on(stmt, arms.nth(n), id, &mut self.ctes_asked, self.poll), n + 1);
        }
        self.asked[k] = (id, n, all);
        all
    }

    /// `source_moves`: a ModifyTable's own expressions (its child, qual and InitPlans are `plan`'s).
    fn own(&mut self, m: &'p types_nodes::plannodes::ModifyTable<'p>) {
        for l in [&m.returningLists, &m.onConflictSet, &m.mergeJoinConditions] {
            self.list(l);
        }
        self.opt(m.onConflictWhere);
        for c in m.withCheckOptionLists.iter() {
            match c.as_list() {
                Some(l) => l.iter().for_each(|c| match c.as_with_check_option() {
                    Some(c) => self.opt(c.qual),
                    None => self.unknown(),
                }),
                None => self.unknown(),
            }
        }
        for a in m.mergeActionLists.iter() {
            let Some(l) = a.as_list() else { return self.unknown() };
            for a in l.iter() {
                let Some(a) = a.as_merge_action() else { return self.unknown() };
                self.opt(a.qual);
                self.list(&a.targetList);
            }
        }
    }

    /// `of_all_plans`: the tree, then each subplan it did not reach.
    fn whole(&mut self) {
        let Some(stmt) = self.stmt else { return self.unknown() };
        if let Some(r) = stmt.planTree {
            self.plan(r);
        }
        for id in 1..=stmt.subplans.len() as i32 {
            if self.seen.contains(&id) {
                continue;
            }
            self.seen.push(id); // alloc: Cold
            if let Some(r) = subplan_root(stmt, id) {
                self.plan(r);
            }
        }
    }

    fn unknown(&mut self) {
        self.shows = true;
        self.sees(Sight::Open);
        self.found.add(Found::UNKNOWN);
    }

    fn raises(&mut self) {
        self.found.raise_free = false;
    }

    /// D3749 (`Cut::After`): whether the walk is inside a started CTE's plan above its first Sort.
    fn at_top(&self) -> bool {
        matches!(self.cut, Some(Cut::After { top: true, .. }))
    }

    /// D3749: sets `at_top` to `now` (under `Cut::After` only) and returns what it was.
    fn top(&mut self, now: bool) -> bool {
        match &mut self.cut {
            Some(Cut::After { top, .. }) => core::mem::replace(top, now),
            _ => false,
        }
    }

    fn func(&mut self, oid: u32) {
        self.call(oid, None);
    }

    /// A call of `oid`, over `args` and the node's input collation where the node has them (a FuncExpr's, an OpExpr's).
    fn call(&mut self, oid: u32, args: Option<(&NodeList<'_>, u32)>) {
        if self.order.is_some() {
            self.ordered_call(oid, args);
        }
        self.call_in(oid, args, false);
    }

    /// `call`; D3788: `list`, `args` are a ScalarArrayOpExpr's (`effects::found::call_raise_free`).
    fn call_in(&mut self, oid: u32, args: Option<(&NodeList<'_>, u32)>, list: bool) {
        self.found.user_call |= crate::effects::runs_user_code(self.facts, oid);
        self.found.may_write |= crate::effects::user_code_may_write(self.facts, oid);
        let (row, quiet, acts) = match self.last_call {
            Some((o, row, quiet, acts)) if o == oid => (row, quiet, acts),
            _ => {
                let row = self.facts.func(oid);
                let quiet = row.is_some() && crate::effects::quiet_call(self.facts, oid);
                let acts = row.is_some() && crate::effects::call_acts(self.facts, oid);
                self.last_call = Some((oid, row, quiet, acts));
                (row, quiet, acts)
            }
        };
        if self.through {
            use crate::effects::Volatility::{Immutable, Volatile};
            // a user function not IMMUTABLE may read the written rows, a VOLATILE builtin act; a draw or the clock does not
            let user = crate::effects::runs_user_code(self.facts, oid);
            self.shows |= row.is_none_or(|p| match oid >= FIRST_NORMAL_OID {
                true => p.volatility != Immutable,
                false => user || p.volatility == Volatile && !types_core::quiet::call_local_draw(oid) && !CLOCKS.contains(&oid),
            });
            // a STABLE builtin reads the session (a setting, the role, a time zone, a date's style, the catalog), some an
            // IMMUTABLE one too (quote_ident, age)
            let reads = |p: crate::effects::Volatility| types_core::quiet::reads_session(oid) || p != Volatile && crate::effects::sight::builtin(oid, p) != Sight::Blind;
            if oid < FIRST_NORMAL_OID && row.is_some_and(|p| reads(p.volatility)) {
                self.setting();
            }
        }
        match row {
            Some(p) => {
                self.found.volatility = self.found.volatility.max(p.volatility);
                self.found.local_marks(oid, &p);
                self.found.acts |= acts;
                self.found.parallel = self.found.parallel.max(p.pool(oid));
                // F5 reads the effects home's raise-free answer (effects/found.rs `call_raise_free`)
                self.found.raise_free &= crate::effects::found::call_raise_free(self.facts, quiet, &p, oid, args, list);
            }
            None => self.unknown(),
        }
    }

    /// An aggregate (or window function) call: its own pg_proc row, and for a user aggregate its pg_aggregate support
    /// functions, since CREATE AGGREGATE stores the aggregate itself as IMMUTABLE whatever they are. A user aggregate the
    /// catalog has no pg_aggregate row for is unknown; a window function with none is not an aggregate.
    fn agg(&mut self, oid: u32, aggref: bool) {
        self.func(oid);
        match crate::effects::agg_calls(self.facts, oid) {
            crate::effects::AggCalls::Support(s) => s.each().for_each(|f| self.func(f)),
            crate::effects::AggCalls::NoRow if aggref => self.unknown(),
            _ => {}
        }
    }

    /// D3796: a coercion to domain `typid` checks each constraint of its chain (ExecEvalConstraintNotNull /
    /// ExecEvalConstraintCheck), any of which may raise (23502 / 23514), and a CHECK calls what its expression calls: each
    /// is walked as an expression of no statement (a CHECK holds no SubPlan; its CoerceToDomainValue is the coerced value),
    /// inside the callback, while the facts hold the list. A domain the facts cannot read, or one met again inside its own
    /// CHECK (PostgreSQL recurses until its stack-depth error), fails closed (`Found::DOMAIN_CHECK`).
    fn domain(&mut self, typid: u32) {
        let (facts, arena) = (self.facts, self.arena);
        if self.domains.contains(&typid) || self.domains.len() >= DOMAIN_DEPTH {
            self.shows = true;
            self.sees(Sight::Open);
            return self.found.add(Found::DOMAIN_CHECK);
        }
        let mut inside: ArenaVec<u32> = ArenaVec::new_in(arena); // alloc: Cold
        inside.extend(self.domains.iter().copied().chain([typid]));
        let mut found = Found::CLEAN;
        let (ordered, mut below) = (self.order.is_some() || self.through, Sight::Blind);
        let read = facts.domain_checks(typid, &mut |c| {
            found.raise_free = false;
            if let Some(e) = c {
                let mut w = if ordered { Walk::ordered(None, facts, arena) } else { Walk::new(None, facts, arena) };
                w.domains = &inside;
                w.expr(e);
                found.add(w.found);
                below = below.max(w.alone());
            }
        });
        self.shows |= !read || found.user_call || found.insert_moves || found.volatility == crate::effects::Volatility::Volatile;
        self.sees(if read { below } else { Sight::Open });
        self.found.add(if read { found } else { Found::DOMAIN_CHECK });
    }

    /// A column of type `ty` a function fills by its column definition list (json_to_recordset .. AS x(n int, d t)): the
    /// type's input function runs for every row, whether or not the plan reads the column. A domain's runs its CHECKs over
    /// its base type's; an enum's is PostgreSQL's own; any other user type's may run user code.
    fn filled(&mut self, ty: u32) {
        if ty < FIRST_NORMAL_OID {
            // (a date's input follows DateStyle, a timestamptz's TimeZone)
            if self.through && !PRINTED_ALIKE.contains(&ty) {
                self.setting();
            }
            return;
        }
        if let Some(user) = self.user_type.as_mut() {
            *user = true;
        }
        let builtin = |out: u32| out < FIRST_NORMAL_OID && types_core::quiet::dispatch(out).is_none();
        match self.facts.type_io(ty) {
            Some((DOMAIN_IN, out)) if builtin(out) => {
                self.raises();
                self.domain(ty);
            }
            Some((ENUM_IN, _)) => self.func(ENUM_IN),
            _ => {
                self.shows = true;
                self.sees(Sight::Open);
                self.found.add(Found::DOMAIN_CHECK)
            }
        }
    }

    /// An operator call: its function as the node names it, else the operator's `oprcode`.
    fn oper(&mut self, opno: u32, funcid: u32) {
        self.oper_over(opno, funcid, None);
    }

    /// `oper` over the OpExpr's `args` and input collation (`call`).
    fn oper_over(&mut self, opno: u32, funcid: u32, args: Option<(&NodeList<'_>, u32)>) {
        match if funcid != 0 { Some(funcid) } else { self.facts.oper(opno).map(|o| o.code).filter(|&c| c != 0) } {
            Some(f) => self.call(f, args),
            None => self.op_alone(opno),
        }
    }

    /// KeySem (LANGUAGE internal; equivclass#53): an operator a node names alone (a Sort's `USING <`, a Group's `=`) that
    /// the builtin facts do not hold: the support functions the node runs for it (`Facts::op_calls`: its `oprcode`, an
    /// ordering operator's sortsupport and comparator, a hashable one's hash procs), each a call, when every one runs a
    /// builtin (`effects::body`: a builtin, or a user function `LANGUAGE internal` over one); an ordering operator whose
    /// family has neither proc for its type raises at the sort's first call ("missing support function"). Any other
    /// operator (a SQL or PL procedure, a C function, an unknown one) stays unknown.
    fn op_alone(&mut self, opno: u32) {
        match self.facts.op_calls(opno) {
            Some(c) if c.each().all(|p| crate::effects::body(self.facts, p).is_some()) => {
                c.each().for_each(|p| self.call(p, None));
                if c.no_order() {
                    self.raises();
                }
            }
            _ => self.unknown(),
        }
    }

    fn opers(&mut self, ops: &[u32]) {
        for &o in ops {
            self.oper(o, 0);
        }
    }

    fn list(&mut self, l: &'p NodeList<'p>) {
        // D4449: a Const calls, raises and writes nothing and has no child (a literal table's cells: one test each)
        let consts = self.user_type.is_some();
        for n in l.iter().filter(|n| consts || n.as_const().is_none()) {
            self.expr(n);
        }
    }

    fn opt(&mut self, n: Option<Node<'p>>) {
        if let Some(n) = n {
            self.expr(n);
        }
    }

    /// A LIMIT / OFFSET bound: none, a null (no bound) or a non-negative constant never raises; anything else may.
    fn bound(&mut self, n: Option<Node<'p>>) {
        match crate::ops::bound(n) {
            Bound::All => {}
            Bound::Const(c) if c >= 0 => {}
            _ => self.raises(),
        }
        self.opt(n);
    }

    fn expr(&mut self, n: Node<'p>) {
        crate::walk::stack_check(); // D3748
        if let Some(l) = n.as_list() {
            return self.list(l); // a VALUES row
        }
        if let Some(user) = self.user_type.as_mut() {
            // a clause (its operators and children read below) has no type; any other node of no known type counts as a
            // user type's (an ARRAY sublink over one, `type_of`)
            let clause = matches!(n.node_tag(), NodeTag::T_SortGroupClause | NodeTag::T_WindowFuncRunCondition | NodeTag::T_CaseWhen);
            *user |= crate::catalog::expr_type::type_of(n).map_or(!clause, |ty| ty >= FIRST_NORMAL_OID);
        }
        if self.identity && n.node_tag() == NodeTag::T_NextValueExpr {
            self.numbers.push(n.as_variant::<types_nodes::primnodes::NextValueExpr>().map_or(0, |v| v.seqid)); // alloc: Cold
            return self.call(crate::catalog::casts::NEXTVAL, None);
        }
        match self.node(n) {
            // NextValueExpr, CurrentOfExpr and any tag the walk does not know: volatile, raising, unstable
            Children::Kids => {
                if !crate::expr::kids(n, &mut |k| self.expr(k)) {
                    self.unknown();
                }
            }
            Children::One(k) => self.expr(k),
            Children::Done => {}
        }
    }

    /// Node `n` itself, its children apart: its calls and raises (a SubPlan's also its plan's), and how `expr` reaches
    /// its children.
    fn node(&mut self, n: Node<'p>) -> Children<'p> {
        if let (Some(o), Some(q)) = (self.order.as_mut(), n.as_param().filter(|q| q.paramkind == types_nodes::primnodes::ParamKind::PARAM_EXEC)) {
            if !o.params.contains(&q.paramid) {
                o.params.push(q.paramid); // alloc: Cold
            }
        }
        if let Some(q) = n.as_param().filter(|q| self.arm && q.paramkind == types_nodes::primnodes::ParamKind::PARAM_EXEC) {
            if !self.before_writes(q.paramid) {
                for at in 0..self.inits.len() {
                    if self.inits[at].0 == q.paramid {
                        self.arm_init(self.inits[at].1);
                    }
                }
            }
        }
        self.found.may_write |= crate::effects::node_may_write(self.facts, n);
        let user = |o: u32| o >= FIRST_NORMAL_OID;
        if self.order.is_some() && (n.as_row_compare_expr().is_some_and(|r| r.opnos.iter().any(user))) {
            self.sees(Sight::Open);
        }
        // GREATEST and LEAST compare by the type's own function
        if let Some(m) = n.as_min_max_expr() {
            self.sees_type(m.minmaxtype);
        }
        match n.node_tag() {
            // cmin, xmax, cmax: a later command of the same transaction moves them in a row the snapshot still sees
            NodeTag::T_Var if n.as_var().is_some_and(|v| (-5..=-3).contains(&v.varattno)) => {
                self.found.reads_session = true;
                let at = n.as_var().and_then(|v| usize::try_from(v.varno).ok()?.checked_sub(1));
                let rel = self.stmt.zip(at).filter(|(s, i)| *i < s.rtable.len()).and_then(|(s, i)| s.rtable.nth(i).as_range_tbl_entry());
                if let Some(o) = self.order.as_mut() {
                    o.cells.push(rel.map_or(0, |r| r.relid)); // alloc: Cold
                }
            }
            NodeTag::T_FuncExpr => {
                let f = n.as_func_expr().unwrap();
                self.call(f.funcid, Some((&f.args, f.inputcollid)))
            }
            NodeTag::T_OpExpr => {
                let o = n.as_op_expr().unwrap();
                self.oper_over(o.opno, o.opfuncid, Some((&o.args, o.inputcollid)))
            }
            // over their arguments and input collation, as an OpExpr (the home's collation bound, `call_raise_free`)
            NodeTag::T_DistinctExpr => {
                let o = n.as_distinct_expr().unwrap();
                self.oper_over(o.opno, o.opfuncid, Some((&o.args, o.inputcollid)))
            }
            NodeTag::T_NullIfExpr => {
                let o = n.as_null_if_expr().unwrap();
                self.oper_over(o.opno, o.opfuncid, Some((&o.args, o.inputcollid)))
            }
            NodeTag::T_ScalarArrayOpExpr => {
                let o = n.as_scalar_array_op_expr().unwrap();
                // D3788: over its arguments, so a pattern match over a constant list of good patterns reads raise-free
                // (`effects::quiet_pattern_list`), as the effects home's `quiet_node` reads it
                match if o.opfuncid != 0 { Some(o.opfuncid) } else { self.facts.oper(o.opno).map(|x| x.code).filter(|&c| c != 0) } {
                    Some(f) => {
                        if self.order.is_some() {
                            self.ordered_call(f, None);
                        }
                        self.call_in(f, Some((&o.args, o.inputcollid)), true)
                    }
                    None => self.op_alone(o.opno),
                }
                for f in [o.hashfuncid, o.negfuncid].into_iter().filter(|&f| f != 0) {
                    self.func(f);
                }
            }
            NodeTag::T_RowCompareExpr => {
                let r = n.as_row_compare_expr().unwrap();
                for op in r.opnos.iter() {
                    self.oper(op, 0);
                }
                // the home's rule (`effects::row_compare_quiet`): each column's comparison is its family's FUNCTION 1
                // (a user family's is user code) under the column's collation (an indeterminate one raises 42P22)
                if !crate::effects::row_compare_quiet(self.facts, r) {
                    self.raises();
                }
            }
            // D1108 (material): an aggregate's pg_proc row is never strict, so `func` reads every one as raising; the
            // effects home's answer for a one-phase builtin aggregate whose transitions and final raise on no input
            // (`effects::agg_quiet`) keeps raise-free. Its volatility still counts; its arguments, FILTER and sorts are
            // walked as before
            NodeTag::T_Aggref => {
                let a = n.as_aggref().unwrap();
                a.args.iter().for_each(|x| self.sees_value(x));
                let before = self.found.raise_free;
                self.agg(a.aggfnoid, true);
                if a.aggsplit == types_nodes::primnodes::AGGSPLIT_SIMPLE && crate::effects::agg_quiet(a) {
                    self.found.raise_free = before;
                }
            }
            // D3749: a window function's pg_proc row may be not strict too (row_number's, which reads no argument): one
            // that raises on no input (`types_core::quiet::window_quiet`) keeps raise-free. Its volatility still counts;
            // its arguments and FILTER are walked as before
            NodeTag::T_WindowFunc => {
                let w = n.as_window_func().unwrap();
                w.args.iter().for_each(|x| self.sees_value(x));
                let before = self.found.raise_free;
                self.agg(w.winfnoid, false);
                if types_core::quiet::window_quiet(w.winfnoid, w.args.len()) {
                    self.found.raise_free = before;
                }
            }
            // the argument type's output function and the result type's input function (`check_functions_in_node`:
            // getTypeOutputInfo / getTypeInputInfo, then each function's provolatile; D1071: a user type's through the
            // source's `Facts::type_io`, unknown without one); an input function raises on text it cannot read
            NodeTag::T_CoerceViaIO => {
                let c = n.as_coerce_via_io().unwrap();
                self.sees_value(c.arg);
                self.sees_type(c.resulttype);
                // (float8out, point_out: IMMUTABLE, by extra_float_digits)
                if self.through && !crate::catalog::expr_type::type_of(c.arg).is_some_and(|t| PRINTED_ALIKE.contains(&t)) {
                    self.setting();
                }
                let out = crate::catalog::expr_type::type_of(c.arg).and_then(|t| self.facts.type_io(t)).map(|t| t.1);
                let input = self.facts.type_io(c.resulttype).map(|t| t.0);
                let before = self.found.raise_free;
                for f in [out, input] {
                    match f {
                        Some(f) => self.func(f),
                        None => self.unknown(),
                    }
                }
                // AGC-30: to a text-like type from a listed source neither function raises (the effects home's rule)
                match crate::catalog::expr_type::type_of(c.arg) {
                    Some(t) if types_core::quiet::io_quiet(t, c.resulttype) => self.found.raise_free = before,
                    _ => self.raises(),
                }
            }
            NodeTag::T_CoerceToDomain => self.domain(n.as_coerce_to_domain().unwrap().resulttype),
            NodeTag::T_ArrayCoerceExpr | NodeTag::T_MinMaxExpr | NodeTag::T_SubscriptingRef => {
                // GREATEST over a user type calls a comparison this walk does not name
                self.shows |= n.as_min_max_expr().is_some_and(|m| m.minmaxtype >= FIRST_NORMAL_OID);
                self.raises();
            }
            // AGC-31: IS JSON by the effects home's rule (`effects::json_is_quiet`)
            NodeTag::T_JsonIsPredicate if crate::effects::json_is_quiet(n.as_json_is_predicate().unwrap()) => {}
            // AGC-03: XMLCONCAT / XMLELEMENT / XMLFOREST by the effects home's rule (`effects::xml_quiet`)
            NodeTag::T_XmlExpr if crate::effects::xml_quiet(n.as_xml_expr().unwrap()) => self.found.reads_session = true,
            NodeTag::T_XmlExpr | NodeTag::T_JsonExpr | NodeTag::T_JsonConstructorExpr | NodeTag::T_JsonIsPredicate | NodeTag::T_JsonValueExpr | NodeTag::T_JsonBehavior => {
                self.found.reads_session = true;
                self.sees(Sight::Stable);
                if self.order.is_some() {
                    crate::expr::kids(n, &mut |k| if crate::catalog::expr_type::type_of(k).is_some() { self.sees_value(k) });
                    self.sees_type(crate::catalog::expr_type::type_of(n).unwrap_or(0));
                }
                self.raises();
            }
            NodeTag::T_ArrayExpr if n.as_array_expr().unwrap().multidims => self.raises(),
            // CURRENT_DATE, CURRENT_USER, ..: stable (`contain_mutable_functions`); the role ones may raise (D3920:
            // `quiet::svf_raise_free`, the expression reader's answer too)
            NodeTag::T_SQLValueFunction => {
                self.found.stable_node();
                self.sees(crate::effects::sight::value_function(n.as_sql_value_function().unwrap().op as u32));
                if !types_core::quiet::svf_raise_free(n.as_sql_value_function().unwrap().op as u32) {
                    self.raises();
                }
            }
            NodeTag::T_SubPlan => self.subplan(n.as_sub_plan().unwrap()),
            // D1112 (writesubplan): RETURNING's OLD / NEW image of a view column (PG 18's ReturningExpr) evaluates its
            // expression, or yields NULL with no such image (EEOP_RETURNINGEXPR): the expression's facts (a `(SELECT old)`
            // over a view passes that ROW(..) image as the SubPlan's argument)
            NodeTag::T_ReturningExpr => return Children::One(n.as_returning_expr().unwrap().retexpr),
            // an ordered / DISTINCT aggregate's clause: the operators it compares with, no expression under it
            NodeTag::T_SortGroupClause => {
                let c = n.as_sort_group_clause().unwrap();
                for o in [c.eqop, c.sortop].into_iter().filter(|&o| o != 0) {
                    self.oper(o, 0);
                }
                return Children::Done;
            }
            // a WindowAgg's run condition: `<op> arg` against the window function's value
            NodeTag::T_WindowFuncRunCondition => {
                let c = n.as_window_func_run_condition().unwrap();
                self.oper(c.opno, 0);
                return Children::One(c.arg);
            }
            _ => {}
        }
        Children::Kids
    }

    fn subplan(&mut self, s: &'p SubPlan<'p>) {
        let root = self.stmt.and_then(|st| subplan_root(st, s.plan_id));
        // `more than one row returned by a subquery used as an expression` (ExecScanSubPlan / ExecSetParamPlan): none
        // where the plan returns at most one row each run (the facts home's row bound)
        let one = root.zip(self.stmt).is_some_and(|(r, st)| crate::catalog::rows::max_rows(self.facts, st, r).is_some_and(|m| m <= 1));
        if matches!(s.subLinkType, SubLinkType::EXPR_SUBLINK | SubLinkType::ROWCOMPARE_SUBLINK | SubLinkType::MULTIEXPR_SUBLINK) && !one {
            self.raises();
        }
        if self.seen.contains(&s.plan_id) {
            return;
        }
        self.seen.push(s.plan_id);
        // a rescan keeps a hashed SubPlan's table, an InitPlan's cell and a CTE's rows while their plan reads no changed param
        let read = |r: Node<'p>| r.as_plan().is_some_and(|p| p.allParam.iter().any(|q| self.kept.is_some_and(|c| c.contains(&q))));
        let holds = s.useHashTable || !s.setParam.is_nil() || s.subLinkType == SubLinkType::CTE_SUBLINK;
        if self.kept.is_some() && holds && root.is_some_and(|r| !read(r) && s.parParam.iter().all(|q| !self.kept.is_some_and(|c| c.contains(&q)))) {
            return;
        }
        let top = self.top(false);
        match root {
            Some(r) => self.plan(r),
            None => self.unknown(),
        }
        self.top(top);
    }

    /// D1035 step 2: a scanned relation's hazard: a temporary relation is parallel-restricted (PostgreSQL's
    /// `set_rel_consider_parallel`: RELPERSISTENCE_TEMP), one the facts do not know unsafe.
    fn scanned(&mut self, scanrelid: u32) {
        let n = (scanrelid as usize).checked_sub(1);
        let rtable = self.stmt.map(|st| &st.rtable);
        let relid = rtable.and_then(|t| n.filter(|&n| n < t.len()).and_then(|n| t.nth(n).as_range_tbl_entry())).map(|r| r.relid);
        let hazard = match relid.map(|r| self.facts.rel_ext(r)) {
            Some(e) if e.known && !e.temp => Parallel::Safe,
            Some(e) if e.known => Parallel::Restricted,
            _ => Parallel::Unsafe,
        };
        self.found.parallel = self.found.parallel.max(hazard);
        // a sequence's row is the state nextval moves (SELECT last_value FROM s): a statement that reads one holds no
        // call-local proof; a relation the facts cannot name fails closed
        let state = relid.and_then(|r| self.facts.rel(r)).is_none_or(|r| r.relkind == b'S');
        self.found.local_state |= state;
        if state {
            self.sees(Sight::Open);
        }
    }

    /// Range-table entry `scanrelid` is a heap relation by the facts.
    fn heap(&self, scanrelid: u32) -> bool {
        let n = (scanrelid as usize).checked_sub(1);
        let rte = self.stmt.and_then(|st| n.filter(|&n| n < st.rtable.len()).and_then(|n| st.rtable.nth(n).as_range_tbl_entry()));
        rte.and_then(|r| self.facts.rel(r.relid)).is_some_and(|r| r.am == crate::catalog::Am::Heap)
    }

    fn plan(&mut self, n: Node<'p>) {
        crate::walk::stack_check(); // D3748: one level per plan node of the subtree
        if self.through && self.found.insert_moves {
            return;
        }
        if let Some(poll) = self.poll {
            poll();
        }
        let Some(p) = n.as_plan() else { return self.unknown() };
        if self.at_top() && n.node_tag() == NodeTag::T_Sort {
            return;
        }
        let scan = match n.node_tag() {
            NodeTag::T_SeqScan => n.as_seq_scan().map(|s| s.scan.scanrelid),
            NodeTag::T_IndexScan => n.as_index_scan().map(|s| s.scan.scanrelid),
            NodeTag::T_IndexOnlyScan => n.as_index_only_scan().map(|s| s.scan.scanrelid),
            NodeTag::T_BitmapHeapScan => n.as_bitmap_heap_scan().map(|s| s.scan.scanrelid),
            NodeTag::T_TidScan => n.as_tid_scan().map(|s| s.scan.scanrelid),
            NodeTag::T_TidRangeScan => n.as_tid_range_scan().map(|s| s.scan.scanrelid),
            NodeTag::T_SampleScan => n.as_sample_scan().map(|s| s.scan.scanrelid),
            _ => None,
        };
        if let Some(r) = scan {
            self.scanned(r);
        }
        self.list(&p.targetlist);
        self.list(&p.qual);
        // (`source_moves`: walked where a parameter reads it)
        if !self.through {
            self.list(&p.initPlan);
        }
        match n.node_tag() {
            NodeTag::T_SeqScan | NodeTag::T_Material | NodeTag::T_ProjectSet | NodeTag::T_BitmapAnd | NodeTag::T_BitmapOr | NodeTag::T_SubqueryScan => {}
            NodeTag::T_Result => self.opt(n.as_result().unwrap().resconstantqual),
            NodeTag::T_IndexScan => {
                let s = n.as_index_scan().unwrap();
                for l in [&s.indexqual, &s.indexqualorig, &s.indexorderby, &s.indexorderbyorig] {
                    self.list(l);
                }
            }
            NodeTag::T_IndexOnlyScan => {
                let s = n.as_index_only_scan().unwrap();
                for l in [&s.indexqual, &s.recheckqual, &s.indexorderby] {
                    self.list(l);
                }
            }
            NodeTag::T_BitmapIndexScan => {
                let s = n.as_bitmap_index_scan().unwrap();
                self.list(&s.indexqual);
                self.list(&s.indexqualorig);
            }
            NodeTag::T_BitmapHeapScan => self.list(&n.as_bitmap_heap_scan().unwrap().bitmapqualorig),
            NodeTag::T_TidScan => self.list(&n.as_tid_scan().unwrap().tidquals),
            NodeTag::T_TidRangeScan => self.list(&n.as_tid_range_scan().unwrap().tidrangequals),
            NodeTag::T_SampleScan => {
                // D1920 (`kept`): BERNOULLI and SYSTEM draw their seed once per PlanState (ExecInitSampleScan), so a rescan
                // over the same arguments samples the same rows; over a heap relation every run of the plan node in an
                // execution does too (D1920 / D1644: its sources share the node's one seed, hosts HostRegistry::sample_seed)
                let s = n.as_sample_scan().unwrap();
                let clause = s.tablesample.and_then(|t| t.as_table_sample_clause());
                let seeded = clause.is_some_and(|t| matches!(t.tsmhandler, crate::ops::shared::scan::TSM_BERNOULLI | crate::ops::shared::scan::TSM_SYSTEM));
                if !seeded || self.kept.is_none() && !self.heap(s.scan.scanrelid) {
                    self.found.rescan_stable = false;
                }
                // the clause's own raise at each scan's start (the effects home's `sample_class`; its arguments below)
                if !clause.is_some_and(|t| crate::effects::sample_class(t.tsmhandler, &t.args, t.repeatable, &crate::bake::read) == Some(true)) {
                    self.raises();
                }
                if let Some(t) = clause {
                    if let Some(user) = self.user_type.as_mut() {
                        *user |= t.tsmhandler >= FIRST_NORMAL_OID;
                    }
                    self.list(&t.args);
                    self.opt(t.repeatable);
                }
            }
            NodeTag::T_FunctionScan => {
                for f in n.as_function_scan().unwrap().functions.iter() {
                    match f.as_range_tbl_function() {
                        // `kept`: ExecReScanFunctionScan keeps the tuplestore while none of its funcparams changed
                        Some(r) if self.kept.is_some_and(|c| !r.funcparams.iter().any(|q| c.contains(&q))) => {}
                        Some(r) => {
                            self.opt(r.funcexpr);
                            r.funccoltypes.iter().for_each(|ty| self.filled(ty));
                        }
                        None => self.unknown(),
                    }
                }
            }
            NodeTag::T_ValuesScan => self.list(&n.as_values_scan().unwrap().values_lists),
            NodeTag::T_CteScan => {
                let id = n.as_cte_scan().unwrap().ctePlanId;
                // `kept`: the CTE's rows are filled once per statement (its InitPlan, `subplan`'s rule)
                if self.kept.is_none() && !self.seen.contains(&id) {
                    self.seen.push(id);
                    // D3749 (`of_inner_after`): a CTE the nest's outer row ran whole runs nothing here; one it started
                    // ran below its first Sort then
                    let (whole, now) = match self.cut {
                        Some(Cut::After { whole, started, .. }) => (whole.contains(&id), started.contains(&id)),
                        _ => (false, false),
                    };
                    let top = self.top(now);
                    match self.stmt.and_then(|st| subplan_root(st, id)) {
                        _ if whole => {}
                        Some(r) => self.plan(r),
                        None => self.unknown(),
                    }
                    self.top(top);
                }
            }
            NodeTag::T_WorkTableScan => {
                if !self.wt.contains(&n.as_work_table_scan().unwrap().wtParam) {
                    self.found.rescan_stable = false;
                }
            }
            NodeTag::T_NamedTuplestoreScan => self.found.rescan_stable = false,
            NodeTag::T_RecursiveUnion => {
                let r = n.as_recursive_union().unwrap();
                self.wt.push(r.wtParam);
                self.opers(r.dupOperators);
            }
            NodeTag::T_NestLoop => {
                let j = n.as_nest_loop().unwrap();
                self.list(&j.join.joinqual);
                for np in j.nestParams.iter() {
                    match np.as_nest_loop_param() {
                        Some(np) => self.expr(np.paramval),
                        None => self.unknown(),
                    }
                }
            }
            NodeTag::T_MergeJoin => {
                let j = n.as_merge_join().unwrap();
                self.list(&j.join.joinqual);
                self.list(&j.mergeclauses);
            }
            NodeTag::T_HashJoin => {
                let j = n.as_hash_join().unwrap();
                self.list(&j.join.joinqual);
                self.list(&j.hashclauses);
                self.list(&j.hashkeys);
            }
            NodeTag::T_Hash => self.list(&n.as_hash().unwrap().hashkeys),
            NodeTag::T_Sort => self.opers(n.as_sort().unwrap().sortOperators),
            NodeTag::T_IncrementalSort => self.opers(n.as_incremental_sort().unwrap().sort.sortOperators),
            NodeTag::T_Group => self.opers(n.as_group().unwrap().grpOperators),
            NodeTag::T_Unique => self.opers(n.as_unique().unwrap().uniqOperators),
            NodeTag::T_SetOp => self.opers(n.as_set_op().unwrap().cmpOperators),
            NodeTag::T_Agg => self.opers(n.as_agg().unwrap().grpOperators),
            NodeTag::T_WindowAgg => {
                let w = n.as_window_agg().unwrap();
                self.opers(w.partOperators);
                self.opers(w.ordOperators);
                // a frame offset raises when negative or null
                if w.startOffset.is_some() || w.endOffset.is_some() {
                    self.raises();
                }
                self.opt(w.startOffset);
                self.opt(w.endOffset);
                self.list(&w.runCondition);
                for f in [w.startInRangeFunc, w.endInRangeFunc].into_iter().filter(|&f| f != 0) {
                    self.func(f);
                }
            }
            NodeTag::T_Limit => {
                let l = n.as_limit().unwrap();
                // WITH TIES raises on a null count
                if l.limitOption == types_nodes::nodes_enums::LimitOption::LIMIT_OPTION_WITH_TIES && !matches!(crate::ops::limit_bounds(l).0, Bound::Const(_)) {
                    self.raises();
                }
                self.bound(l.limitCount);
                self.bound(l.limitOffset);
                self.opers(l.uniqOperators);
            }
            NodeTag::T_Memoize => {
                let m = n.as_memoize().unwrap();
                self.list(&m.param_exprs);
                self.opers(m.hashOperators);
            }
            NodeTag::T_Append => {
                let a = n.as_append().unwrap();
                self.opers(a.gravity_sort_operators);
                if a.part_prune_index >= 0 {
                    self.raises(); // the run-time pruning steps evaluate their comparisons
                }
            }
            NodeTag::T_MergeAppend => {
                let a = n.as_merge_append().unwrap();
                self.opers(a.sortOperators);
                if a.part_prune_index >= 0 {
                    self.raises();
                }
            }
            NodeTag::T_LockRows => {
                self.found.rescan_stable = false;
                self.raises();
            }
            NodeTag::T_ModifyTable if self.through => {
                if let Some(m) = n.as_modify_table() {
                    self.own(m);
                }
            }
            // JSON_TABLE, XMLTABLE: their expressions, and each column's input function (`filled`)
            NodeTag::T_TableFuncScan if self.through => match n.as_table_func_scan().and_then(|t| t.tablefunc).and_then(|t| t.as_table_func()) {
                Some(t) => {
                    [&t.ns_uris, &t.passingvalexprs].into_iter().for_each(|l| self.list(l));
                    [t.docexpr, t.rowexpr].into_iter().for_each(|e| self.opt(e));
                    [&t.colexprs, &t.coldefexprs, &t.colvalexprs].into_iter().flat_map(|l| l.iter()).for_each(|e| self.opt(e));
                    t.coltypes.iter().for_each(|ty| self.filled(ty));
                    self.raises();
                }
                None => self.unknown(),
            },
            // a write (a data-modifying CTE), a foreign / custom / table-function scan, Gather, any other node
            _ => self.unknown(),
        }
        let cut = match self.cut {
            Some(Cut::Kids(c)) => Some(c),
            _ => None,
        };
        // D3749: only a chain of one-child nodes reaches the first Sort at the first fetch (an Append's later arm, a
        // join's inner may run after it)
        let mut kids = 0;
        plan_kids(n, &mut |_| kids += 1);
        let top = self.top(self.at_top() && kids == 1);
        let arms = n.as_append().map(|a| &a.appendplans).or_else(|| n.as_merge_append().map(|a| &a.mergeplans));
        if let Some(arms) = arms.filter(|_| self.through && !self.arm) {
            // each arm by itself: what another walked before runs, for this one, when this one reads it
            for (at, k) in arms.iter().enumerate() {
                (self.arm, self.union) = (true, Some((arms, at)));
                let seen = core::mem::replace(&mut self.seen, ArenaVec::new_in(self.arena));
                self.plan(k);
                (self.arm, self.union, self.seen) = (false, None, seen);
            }
            self.asked.clear();
            self.top(top);
            return;
        }
        plan_kids(n, &mut |k| {
            if !cut.is_some_and(|c| c(n, k)) {
                self.plan(k)
            }
        });
        self.top(top);
    }
}

// The rerun set (v5 rerun home, decompose half; interfaces.md §2.11 as corrected by proto2 §6): PG's chgParam and
// ExecReScan for an owner's re-open (a nest loop's inner, a nested SubPlan, a recursive union's generation): which
// pipelines of the inner re-run when the owner re-opens it, and which keep their rows. The set is fixed here, before
// lowering, so a family's answer is an arm of `on_rescan` by the closing kind, never a lowering method.

/// PG's chgParam: the parameters changed since a node's last run. PG adds every owner param to the inner's chgParam at
/// every re-open, whatever its value. Borrowed: decompose allocates nothing in steady state (core_zero_alloc).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ParamSet<'a>(pub &'a [i32]);

impl<'a> ParamSet<'a> {
    pub fn of(params: &'a [i32]) -> ParamSet<'a> {
        ParamSet(params)
    }
}

/// The owner whose re-open runs a rerun set: plan node `node_id` rescanning its righttree (a nest, a recursive union), or
/// with a `plan_id`, a SubPlan's plan.
#[derive(Clone, Copy, Debug)]
pub struct Owner {
    pub node_id: i32,
    pub plan_id: i32,
}

impl From<i32> for Owner {
    fn from(node_id: i32) -> Owner {
        Owner { node_id, plan_id: 0 }
    }
}

/// The inner a re-open of owner `node_id` rescans: a nest's or a recursive union's righttree, a SubPlan's plan.
pub(crate) fn owner_inner<'p>(b: &Builder<'p, '_>, node_id: i32, plan_id: i32) -> Option<Node<'p>> {
    match plan_id {
        0 => lifetime::node_of(b.stmt, node_id).and_then(|(n, _)| n.as_plan()?.righttree),
        _ => subplan_root(b.stmt, plan_id),
    }
}

/// The rerun set of an inner mapped since pipeline `p0` (graph.rs `Rerun`): the pipelines whose answer is `Rebuild`,
/// closed over the slots they fill. The slots a rerun pipeline fills or reads are leased for the statement
/// (`breakers::leased`): they are filled and read again per outer row, so none is reassigned. A slot only the embedded
/// inner reads stays leased by that read (the inner is never pushed).
pub fn declare_rerun(b: &mut Builder<'_, '_>, p0: usize, node_id: i32, plan_id: i32, params: &[i32]) -> Result<(), Refusal> {
    let k = if plan_id == 0 { Kind::NestLoop } else { Kind::SubPlan };
    let (set, slots, kept_by) = lifetime::rerun_set(b, p0, params, k, Owner { node_id, plan_id })?;
    b.graph.kept_by.extend(kept_by.iter().copied());
    if !set.is_empty() {
        let (keep, _) = lifetime::kept_hashed(b, p0, &set, params, false).map_err(|why| Refusal::shape(k, node_id, why))?;
        b.graph.kept.extend(keep.iter().copied());
        let changed = lifetime::changed_params(b, &set, params);
        // A cached input of an inner rescan may still depend on an
        // enclosing loop. For stable, side-effect-free sorts let the
        // innermost owner rebuild it with both sets of parameters.
        for &q in set.iter().filter(|q| !keep.contains(q)) {
            if !b.graph.kept.contains(&q) {
                continue;
            }
            let Some(&n) = b.closers.get(q as usize) else { continue };
            if n.node_tag() != NodeTag::T_Sort || !n.as_plan().is_some_and(|p| p.allParam.overlap_list(&changed)) {
                continue;
            }
            let f = of_plan(b.stmt, b.facts, b.arena, n);
            if f.rescan_stable && !f.user_call && !f.acts && (f.raise_free || repeated_group_sort(b, q, n, f)) {
                b.graph.kept.retain(|m| *m != q);
            }
        }
        b.graph.reruns.push(Rerun { node_id, plan_id, pipelines: set, slots });
        let at = (b.graph.reruns.len() - 1) as u16;
        lifetime::claim_refills(b, p0, at, &changed);
        lifetime::refill_kept(b, at, &keep, &changed).map_err(|why| Refusal::shape(k, node_id, why))?;
    }
    Ok(())
}

/// A full sort directly below a nested GroupAggregate reads its entire
/// input on the first demand, even when HAVING rejects every group. A
/// repeat with the same parameters cannot reveal a later row's error.
/// Leave the first demand to the inner owner, including after a change
/// of outer parameter. The lowering still requires exclusive nested use
/// (D1337) and never opens the inner on behalf of an empty outer.
fn repeated_group_sort(b: &mut Builder<'_, '_>, q: u16, sort: Node<'_>, f: Found) -> bool {
    use crate::graph::{Op, Source};
    use crate::join::JoinDesc;
    use crate::ops::shared::{agg::AGG_SORTED, sort::SortForm};
    use types_nodes::jointype::JoinType;

    if f.volatility == crate::effects::Volatility::Volatile || f.may_write || f.local_state {
        return false;
    }
    let mut owners = b.graph.reruns.iter().filter(|r| r.pipelines.contains(&q));
    let Some(owner) = owners.next() else { return false };
    if owners.next().is_some() || owner.plan_id != 0 {
        return false;
    }
    let Some(agg) = owner_inner(b, owner.node_id, 0).and_then(|n| n.as_agg()) else { return false };
    if agg.aggstrategy != AGG_SORTED || !agg.groupingSets.is_nil()
        || agg.plan.lefttree.and_then(|n| n.as_plan()).map(|p| p.plan_node_id) != sort.as_plan().map(|p| p.plan_node_id)
    {
        return false;
    }
    let p = &b.graph.pipelines[q as usize];
    let Some((Op::Sort(s), input)) = p.ops.split_last() else { return false };
    if !matches!(s.form, SortForm::Runs) || s.presorted != 0 || !p.desc.consumes.is_empty() || p.union.is_some()
        || !matches!(p.source, Source::Index { am: crate::catalog::Am::Heap, .. })
    {
        return false;
    }
    let indexed = input.iter().all(|op| match op {
        Op::Filter(_) | Op::Project(_) => true,
        Op::Join(JoinDesc::Nest { unique: true, jointype: JoinType::JOIN_INNER | JoinType::JOIN_LEFT, inner, .. }) => {
            matches!(&inner.source, Source::Index { am: crate::catalog::Am::Heap, keys, .. } if !keys.is_empty())
                && inner.desc.consumes.is_empty() && inner.union.is_none()
                && inner.ops.iter().all(|op| matches!(op, Op::Filter(_) | Op::Project(_)))
        }
        _ => false,
    });
    indexed && !crate::effects::of_statement_acts(&crate::effects::Cx::new(b.stmt, b.facts, b.arena), &mut b.graph.acts_read)
}

/// D2711: the effects of the fill of the hashed Agg closing pipeline `q`, from the effects home's primitives: its input
/// subtree and its aggregates (arguments, FILTER, ORDER BY, transition calls). One that acts and may raise must not run
/// again where PG keeps its table: a call run again could raise anew.
pub(crate) fn fill_effects(b: &Builder<'_, '_>, q: usize) -> crate::effects::Effects {
    let Some(agg) = b.closers.get(q).and_then(|c| c.as_agg()) else { return crate::effects::Effects::UNKNOWN };
    let cx = crate::effects::Cx::new(b.stmt, b.facts, b.arena);
    let mut e = agg.plan.lefttree.map_or(crate::effects::Effects::UNKNOWN, |n| crate::effects::of_plan(&cx, n));
    for x in agg.plan.targetlist.iter().chain(agg.plan.qual.iter()) {
        crate::expr::run_aggrefs(x, &mut |a| e = e.and(crate::effects::of_expr(&cx, a, &crate::effects::PLAIN)));
    }
    e
}

/// D2612: whether pipeline `q` closes at a hashed Agg with one hash table (AGG_HASHED, no grouping sets), the one form
/// `kept_hashed` keeps (a grouping-sets table runs again at every re-open, as PG's spilled one does).
pub(crate) fn hashed_closer(b: &Builder<'_, '_>, q: usize) -> bool {
    b.closers.get(q).and_then(|c| c.as_agg()).is_some_and(|a| a.aggstrategy == crate::ops::shared::agg::AGG_HASHED && a.groupingSets.is_nil())
}

/// D4104: whether pipeline `q` closes at a hashed GROUPING SETS Agg in its tag form (ops/agg/gsets_tag.rs, D3029): one
/// pipeline whose one HashAgg breaker holds every set's groups (its group is no arm's `set`). PostgreSQL keeps every one of
/// that node's tables at a rescan that changes no param they read unless one spilled (ExecReScanAgg over all of
/// `perhash`), as it keeps a one-table one (`hashed_closer`), and lowerv4 reads its table again as it reads that one's.
/// The arm form (a spool and one HashAgg per set) is not this form.
pub(crate) fn tag_sets_closer(b: &Builder<'_, '_>, q: usize) -> bool {
    use gravity_abi::breaker::BreakerKind;
    b.closers.get(q).and_then(|c| c.as_agg()).is_some_and(|a| a.aggstrategy == crate::ops::shared::agg::AGG_HASHED && !a.groupingSets.is_nil())
        && matches!(b.graph.pipelines[q].desc.ends_in, gravity_program::End::Breaker(br) if matches!(br.kind, BreakerKind::HashAgg))
        && b.graph.group_of(gravity_program::LifeId(q as u16)).is_some_and(|g| g.set.is_none())
}

/// D1018 (nestloop item 9, main's option (a1)): a nest whose embedded inner reads breaker slot `slot` that no rerun set
/// of the nest refills (no NestLoopParam reaches the breaker's input). When PG re-executes every node that fills it at a
/// rescan (`reexecuted`), the pipelines that fill `slot` (a union's arms each feed it) and every pipeline since `p0` they
/// read from (through the slots those fill) join the nest's rerun set and run again per outer row. An InitPlan's
/// pipeline stays out: PG runs it once. When one of them is a node PG keeps (a Sort, a hashed aggregate, a hash build,
/// a Material, a CteScan: rewound or re-read, never re-run) there is no set and lowering refuses the inner by D1018's
/// name until reuse lands (item 9 (b)). An inner whose code acts (`acts`) gets no such set: a sorted aggregate's input
/// Sort, absorbed into its group here, is rewound by PG and would not repeat a VOLATILE call.
/// Item 9 (b), reuse: when the node closing the slot itself is one PG keeps at a rescan that changes no param (`kept_root`:
/// a Sort or a Limit's top-k rewinds, a hashed Agg or hashed SetOp keeps its table), PG re-executes nothing below it, so
/// the whole fill is one kept set: its pipelines join `graph.kept` too, and the set runs at its first run only, the
/// inner's first re-open (PG fills it at the first rescan, never under an empty outer); later re-opens rewind the emit
/// (lowerv4 `RERUN_KEPT`). A nest with a parameter-driven set already, a fill holding a hashed SubPlan's build (its own
/// road builds it once) or a Material root (nest.spool's road) gets no kept set; nor does a root the lifetime home's keep
/// table re-runs over an acting fill (a Sort without EXEC_FLAG_REWIND, which ExecInitNestLoop gives the inner only when
/// the nest has no NestLoopParam, D2616; an IncrementalSort, D2626) or keeps only while it never spilled (a hashed Agg
/// whose fill acts): D1018 refuses those. A call above the root (PG's postponed volatile target list under a LIMIT, the
/// inner's own ops) runs per re-open either way; a hashed SetOp, which PG always keeps, runs its fill's calls once, at the
/// first re-open, as PG does. D3978: a nested SubPlan's inner (`plan_id`) takes the re-executed roads alone (a plain Agg
/// over a constant-false Result, folded again at every evaluation as ExecReScanAgg does); its kept fills are D2117's.
/// Part 2: a re-executed root over a node PG keeps (a plain or sorted aggregate over a Sort, a top-k or a hashed group):
/// the set holds both, the kept node and its fill in `graph.kept` (run at the first re-open), the re-executed members run
/// at every re-open over its rewound rows; a hash build a re-executed member probes stays outside (built once, kept).
/// D3803 (DBeaver's lock tree: a nest inner HashSetOp Except over two CTE Scans): `also`, a hashed or sorted SetOp
/// emit's right group slot (the inner's op 0, `SetDesc::Set`), is walked as `slot` is, so both group fills join the set
/// (lowerv4 rerun/inner.rs `set_op` reads both as members; PG's ExecReScanSetOp keeps or rebuilds the table from both).
/// D4101 (n10): a Unique (or a Group whose own code is quiet, D1018) directly over a Sort the keep table keeps at this
/// rescan re-reads the rewound run and nothing else (`lifetime::rereads_run`), so under an inner that acts its pipeline, which holds both nodes, is a kept member and
/// a kept root as the Sort alone would be: the fill's VOLATILE calls run once, at the first re-open, and never under an
/// empty outer. A quiet inner keeps the (a1) set: its re-run shows nothing.
pub fn declare_breaker_rerun(b: &mut Builder<'_, '_>, p0: usize, (node_id, plan_id): (i32, i32), slot: u8, also: Option<u8>, acts: bool) {
    let n = b.graph.pipelines.len();
    let inner = owner_inner(b, node_id, plan_id);
    // a SubPlan mapped once per reference (D1337's copies, one key) owns the set its own mapping (since `p0`) declared
    let own = b.graph.reruns.iter().position(|r| r.node_id == node_id && r.plan_id == plan_id && (plan_id == 0 || r.pipelines.iter().all(|&q| q as usize >= p0)));
    if own.is_some_and(|i| slot_has(&b.graph.reruns[i].slots, slot)) {
        return;
    }
    let ps = &b.graph.pipelines;
    let init = |q: usize| b.graph.init_plans.iter().any(|i| i.pipeline as usize == q);
    let mut set: ArenaVec<u16> = ArenaVec::new_in(b.arena); // alloc: Cold
    let mut keep: ArenaVec<u16> = ArenaVec::new_in(b.arena); // alloc: Cold
    let mut edge: ArenaVec<u16> = ArenaVec::new_in(b.arena); // alloc: Cold
    let mut roots: ArenaVec<u16> = ArenaVec::new_in(b.arena); // alloc: Cold
    let mut todo: ArenaVec<(u8, usize, bool)> = ArenaVec::new_in(b.arena); // alloc: Cold
    let mut torn = false;
    todo.push((slot, n, false));
    todo.extend(also.map(|r| (r, n, false)));
    // every pipeline of the life of slot `s` its reader before `at` reads: the producers met walking back from the reader
    // (a union's arms all feed one slot; other readers of the same life may sit between), up to the first reader before
    // them (an earlier life of the slot number). `under`: the reader is one PG keeps, so it never rescans what it reads
    // (item 9 (b)); a hash build a re-executed member probes stays out of the set, as `rerun_set` leaves a one-batch Hash no
    // param reaches (built once, kept for the statement; ops/hashjoin/probe.rs judges such a kept table, D1904 / D1906)
    while let Some((s, at, under)) = todo.pop() {
        let mut met = false;
        for q in (p0..at).rev() {
            let d = ps[q].desc;
            if d.produces() == Some(s) {
                met = true;
                // D4101: a Unique or a Group that only re-reads its Sort's rewound run is kept with it (`lifetime::rereads_run`), asked
                // for an inner that acts alone: a quiet one keeps the (a1) road, where the re-run shows nothing
                let kq = under || !lifetime::reexecuted(b, q) || acts && lifetime::rereads_run(b, q);
                let hash = matches!(d.ends_in, gravity_program::End::Breaker(br) if br.kind == gravity_abi::breaker::BreakerKind::HashBuild);
                if init(q) || hash && !under && at != n {
                    continue;
                }
                if set.contains(&(q as u16)) {
                    torn |= keep.contains(&(q as u16)) != kq;
                    continue;
                }
                set.push(q as u16);
                if kq {
                    keep.push(q as u16);
                }
                if kq && !under && at != n {
                    edge.push(q as u16);
                }
                if at == n {
                    roots.push(q as u16);
                }
                todo.extend(d.consumes.iter().map(|&c| (c, q, kq)));
            } else if met && d.consumes.contains(&s) {
                break;
            }
        }
    }
    if set.is_empty() || torn {
        return;
    }
    if keep.len() == set.len() {
        // item 9 (b): kept whole when its root is a node PG keeps (the keep table: D2616's REWIND, D2626's IncrementalSort)
        if plan_id != 0 || own.is_some() || !roots.iter().all(|&q| kept_root(b, q as usize, inner)) || set.iter().any(|&q| sub_build(b, q as usize)) {
            return;
        }
    } else if acts || !keep.is_empty() && (own.is_some() || roots.iter().any(|q| keep.contains(q)) || keep.iter().any(|&q| sub_build(b, q as usize)) || !edge.iter().all(|&q| lifetime::keepable(b, q as usize))) {
        // a re-executed root: (a1) when nothing below is kept; item 9 (b) part 2 when what it reads includes a node PG
        // keeps (a Sort, a top-k, a hashed group under a plain or sorted aggregate): that node and its fill run at the first
        // re-open only, the re-executed members at every re-open over its rewound rows
        return;
    }
    b.graph.kept.extend(keep.iter().copied());
    let mut slots: SlotSet = own.map_or([0; 4], |i| b.graph.reruns[i].slots);
    for &q in set.iter() {
        for s in ps[q as usize].desc.consumes.iter().chain(ps[q as usize].desc.produces().iter()) {
            slot_set(&mut slots, *s);
        }
    }
    match own {
        Some(i) => {
            let r = &mut b.graph.reruns[i];
            for q in set {
                if !r.pipelines.contains(&q) {
                    r.pipelines.push(q);
                }
            }
            r.pipelines.sort_unstable();
            r.slots = slots;
        }
        None => {
            set.sort_unstable();
            b.graph.reruns.push(Rerun { node_id, plan_id, pipelines: set, slots });
        }
    }
}

/// D2117: nested SubPlan `plan_id` at node `node_id` (its plan mapped since pipeline `p0`, its embedded inner `inner`):
/// the fills the lifetime home keeps for it (`lifetime::sub_kept_fills`: run at the SubPlan's first evaluation, where
/// PostgreSQL 18.6's first scan of its plan runs them) join its rerun set as members PG keeps (`graph.kept`, lowerv4
/// `RERUN_KEPT`), the keep rule's earlier answers for them dropped; a SubPlan with no set gets one of those members alone.
pub fn declare_sub_kept(b: &mut Builder<'_, '_>, p0: usize, node_id: i32, plan_id: i32, inner: &crate::graph::PipelineNode<'_>) {
    let mut keep = lifetime::sub_kept_fills(b, p0, node_id, plan_id, inner);
    let own = b.graph.reruns.iter().position(|r| r.node_id == node_id && r.plan_id == plan_id);
    let ps = &b.graph.pipelines;
    if keep.is_empty() {
        return;
    }
    // the set runs them now: the keep rule's answers for them (`kept_by`, run once outside the set) no longer apply
    b.graph.kept_by.retain(|r| !(r.node_id == node_id && r.plan_id == plan_id && keep.contains(&r.pipeline)));
    b.graph.kept.extend(keep.iter().copied());
    let mut slots: SlotSet = own.map_or([0; 4], |i| b.graph.reruns[i].slots);
    for &q in keep.iter() {
        for s in ps[q as usize].desc.consumes.iter().chain(ps[q as usize].desc.produces().iter()) {
            slot_set(&mut slots, *s);
        }
    }
    match own {
        Some(i) => {
            let r = &mut b.graph.reruns[i];
            r.pipelines.extend(keep.iter().copied());
            r.pipelines.sort_unstable();
            r.slots = slots;
        }
        None => {
            keep.sort_unstable();
            b.graph.reruns.push(Rerun { node_id, plan_id, pipelines: keep, slots });
        }
    }
}

/// Whether pipeline `q` is a hashed SubPlan's build (its last op the build): built once by its own road, never a set's.
pub(crate) fn sub_build(b: &Builder<'_, '_>, q: usize) -> bool {
    matches!(b.graph.pipelines[q].ops.last(), Some(crate::graph::Op::SubPlan(d)) if matches!(d.form, crate::ops::shared::subplan::SubForm::Build))
}

/// Item 9 (b): whether pipeline `q`, a producer of a nest inner's slot, ends in a breaker lowering can rewind (a Sort, a
/// Limit's top-k, a hashed Agg or SetOp; not a re-executed closer, a Material, the spool road's, or a hash build) whose
/// closer the lifetime home's keep table keeps at a rescan that changes no param: by its PG node and flags, not the lowered
/// kind (a Sort rewinds only with randomAccess, which a nest inner gets from EXEC_FLAG_REWIND when the nest has no
/// NestLoopParam, D2616; an IncrementalSort always re-sorts, D2626; a hashed Agg keeps a table that never spilled), or
/// re-runs it over a quiet fill. An acting fill PG re-runs, or one whose spill decides it, is not kept (D1018 refuses).
/// D3908: a hashed Agg whose every key the planner dropped folds into one plain record (BreakerKind::PlainAgg); PG keeps
/// its one-entry table as any hashed Agg's, and the record's drain reads it again at each re-open, its aggregates
/// finished from the same transition values (none ordered, DISTINCT or ordered-set: those fold at the drain).
/// D4101 (n10): a re-executed closer is a kept root only as a Unique or a Group re-reading its kept Sort's run (`rereads_run`).
fn kept_root<'p>(b: &Builder<'p, '_>, q: usize, inner: Option<Node<'p>>) -> bool {
    use gravity_abi::breaker::BreakerKind;
    let gravity_program::End::Breaker(br) = b.graph.pipelines[q].desc.ends_in else { return false };
    let record = br.kind == BreakerKind::PlainAgg && hashed_closer(b, q) && plain_finals(b, q);
    let rewound = (matches!(br.kind, BreakerKind::Sort | BreakerKind::TopK | BreakerKind::HashAgg | BreakerKind::Distinct) || record) && (!lifetime::reexecuted(b, q) || lifetime::rereads_run(b, q)) && !sub_build(b, q);
    let site = lifetime::Site { keep_rerun: true, checks_unseen: false };
    rewound && b.closers.get(q).is_some_and(|&c| lifetime::keep_at(b, c, &[], inner, site).is_none_or(|k| matches!(k, lifetime::Kept::Keep { .. })))
}

/// D3908: every aggregate of the Agg closing pipeline `q` a plain one (no ORDER BY, no DISTINCT, not ordered-set); D4031's
/// quiet SubPlan fill too (lifetime/rerun.rs `member_reread`).
pub(crate) fn plain_finals(b: &Builder<'_, '_>, q: usize) -> bool {
    let Some(agg) = b.closers.get(q).and_then(|c| c.as_agg()) else { return false };
    let mut plain = true;
    for x in agg.plan.targetlist.iter().chain(agg.plan.qual.iter()) {
        crate::expr::run_aggrefs(x, &mut |a| plain &= a.as_aggref().is_some_and(|r| r.aggorder.is_nil() && r.aggdistinct.is_nil() && r.aggkind == types_nodes::primnodes::AGGKIND_NORMAL));
    }
    plain
}

/// D1920: a rescan of SubPlan `s`'s plan (its params and `changed` changed) keeps a VOLATILE call's rows: one of the stores
/// the lifetime home's walk finds (`lifetime::subplan_stores`) is filled by code that acts, by the effects home (an unknown
/// filler counts).
pub(crate) fn rescan_keeps<'p>(b: &Builder<'p, '_>, s: &'p SubPlan<'p>, changed: &[i32]) -> bool {
    let cx = crate::effects::Cx::new(b.stmt, b.facts, b.arena);
    lifetime::subplan_stores(b.stmt, b.arena, s, changed, &mut |st| match st {
        lifetime::Store::Plan(x) => crate::effects::of_plan(&cx, x).acts,
        lifetime::Store::Call(e) => crate::effects::of_expr(&cx, e, &crate::effects::PLAIN).acts,
        lifetime::Store::Unknown => true,
    })
}
