//! What admitting a published plan takes, noted beside the plan (plancache `PlanNotes`). A plan another backend published
//! is read in place, so its nodes are the same for every session, and so is what an admission works out from them alone:
//! the front walk, that no table access method is asked for a road, the scans a parameter may re-estimate, the guards on
//! the plan's own literals and charges. A session's first execution finds the note (`admit`) and binds the program to the
//! noted nodes: no walk, no look in its own caches, nothing filed in them.
//!
//! Asked at every take, since the plan cannot answer it: the session's part of the front key (`Session`), what the noted
//! admission read from the catalog and the settings it read under (the role, the search path), by generation
//! (`Deps::current`), that this transaction has no DDL of its own (`front_tier::open`), the pages a relation guard decides
//! on, and the rows a parameter re-estimates. Never noted: an admission whose key holds a parameter's value, the session's
//! zone or a domain's constraints (`Front::varies`), one that asked a road, one whose program is a backend's own. The
//! permission checks, the snapshot and the words are each execution's, as on any other road.
use std::sync::{Arc, Weak};

use gravity_program::{ContentKey, PipeEst};
use mcx::Mcx;
use types_error::PgResult;
use types_nodes::plannodes::PlannedStmt;
use types_nodes::Node;
use types_portal::ParamListHandle;

use super::front_tier::{self, Wide};
use super::{Admitted, Bound, Filed, Recipes, Timing};
use crate::inputs::{front, genp};
use crate::Backend;

/// `Timing::tier` of an admission a note served.
pub(super) const TIER: &str = "plan";

/// What the front key takes from the session and the execution, beside the plan (front.rs `run`, `reader_front`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Session {
    /// The database and the road-off set.
    tier: u64,
    width: Option<u16>,
    serial: Option<bool>,
    relsets: bool,
    /// The text parameters that are loud LIKE patterns (`externs_salt`).
    texts: u64,
}

impl Session {
    fn now(relsets: bool, facts: &[(i32, i64)]) -> Session {
        use gravity_hosts::inputs::{parallel_width, serial_session};
        Session { tier: gravity_hosts::ops::scan::pgrc::residency::tier_salt(), width: parallel_width(), serial: serial_session(), relsets, texts: gravity_decompose::admit::texts_salt(facts) }
    }
}

/// Its `Send + Sync` claim and the contract behind it: raw.rs.
pub(super) struct Note {
    at: Session,
    /// The front key, the tier's name for the variant.
    main: u128,
    key: ContentKey,
    /// The key walk's nodes, all the plan's.
    nodes: Box<[Node<'static>]>,
    est: Option<Box<[PipeEst]>>,
    /// `None`: noted by an execution without parameters, which looks for none.
    genp: Option<Box<[genp::Site]>>,
    /// What the variant's admission and its program's lowering read.
    deps: gravity_deps::Deps,
    /// The tier's: a program it let go is not kept for the plan's sake.
    wide: Weak<Wide>,
}

impl Note {
    /// The variant, where it serves an execution of the plan in this session now.
    fn serves(&self, now: &Session) -> Option<Arc<Wide>> {
        if self.at != *now || !self.deps.current() {
            return None;
        }
        self.wide.upgrade().filter(|w| w.body.as_ref().is_some_and(|b| super::rels_hold(&b.tpl.0.guards)))
    }
}

fn notes(kept: &[Option<plancache::KeptNote>]) -> impl Iterator<Item = &Note> {
    kept.iter().flatten().filter_map(|n| n.get::<Note>())
}

/// Whether this admission is of the kind notes are for: a whole reader's plain program, every parameter bound.
pub(super) fn applies(pstmt: &'static PlannedStmt<'static>, params: ParamListHandle) -> bool {
    !super::is_instrumented() && !super::is_publishing() && !gravity_decompose::effects::denying() && !crate::inputs::knobs::seam::facts_on()
        && !(!params.is_null() && types_portal::params::defers_to_evaluation(params))
        && !super::entry::partial_reader(pstmt)
        && !small(pstmt)
        && front_tier::open(false)
}

/// One node, or one over another, and no subplan. The walk over so few costs less than a look at the note: one more piece
/// of shared memory a session's first execution reads before it is in this processor's cache.
fn small(pstmt: &PlannedStmt<'_>) -> bool {
    let leaf = |n| matches!(inputs(n), Some((None, None)));
    pstmt.subplans.len() == 0 && match pstmt.planTree.and_then(inputs) {
        Some((None, None)) => true,
        Some((Some(under), None)) => leaf(under),
        _ => false,
    }
}

fn inputs<'m>(n: Node<'m>) -> Option<(Option<Node<'m>>, Option<Node<'m>>)> {
    n.as_plan().filter(|_| !holds_plans(n)).map(|p| (p.lefttree, p.righttree))
}

/// A node whose inputs are no `lefttree` / `righttree`.
fn holds_plans(n: Node<'_>) -> bool {
    use types_nodes::NodeTag::*;
    matches!(n.node_tag(), T_Append | T_MergeAppend | T_SubqueryScan | T_BitmapAnd | T_BitmapOr | T_CustomScan | T_ForeignScan | T_ModifyTable)
}

/// The admission of `pstmt` from its plan's notes into `out`; false, with `out` empty: none serves it.
pub(super) fn admit(b: &mut Backend, mcx: Mcx<'static>, pstmt: &'static PlannedStmt<'static>, params: ParamListHandle, of: &plancache::PlanNotes, relsets: bool, out: &mut Option<Admitted>) -> PgResult<bool> {
    let kept = of.all();
    if notes(&kept).next().is_none() {
        return Ok(false);
    }
    let phases = crate::phases::on();
    let t0 = (b.reporting() || phases).then(std::time::Instant::now);
    let facts = super::extern_ints(params); // alloc: Program
    let now = Session::now(relsets, &facts);
    let Some((n, w)) = notes(&kept).find_map(|n| n.serves(&now).map(|w| (n, w))) else { return Ok(false) };
    let Some(body) = w.body.as_ref() else { return Ok(false) };
    let mut gp = genp::Genp::default();
    if !params.is_null() {
        let Some(sites) = n.genp.as_deref() else { return Ok(false) };
        if !sites.is_empty() {
            gp.sites = sites.to_vec(); // alloc: Program
            gp.octaves = gp.now(params).unwrap_or_else(|_| vec![0; gp.sites.len()].into_boxed_slice()); // alloc: Program
            if gp.octaves.iter().any(|&o| o != 0) {
                return Ok(false);
            }
        }
    }
    let owner = match body.program.hosted.as_ref().map(gravity_lowerv4::hir::rebuild) {
        Some(None) => return Ok(false),
        o => o.flatten(),
    };
    if let Some(o) = &owner {
        super::adopt_owner(&**o);
    }
    gravity_deps::replay(&n.deps);
    let t = Timing { decompose: 0, key: 0, lower: 0, backend: 0, hit: true, front: true, ir: None, shared: false, tier: TIER, unfiled: None, plan: (0, 0), ir_bytes: 0, salted: false, wide: true };
    let bound = Bound { program: body.program.clone(), tpl: body.tpl.0.clone(), recipes: Recipes::Published(&body.recipes), owner };
    let Ok(t) = super::bind(mcx, pstmt, params, n.key, &n.nodes, bound, None, n.est.clone(), t, &mut *out)? else {
        *out = None;
        return Ok(false);
    };
    front_tier::used(n.main);
    let a = out.as_mut().expect("bind wrote the admission");
    if let Some(g) = a.graph.as_mut() {
        // the text parameters' facts, as every admission keeps them (`folded_hold`); an integer's value was read by none
        g.folded = facts.into_iter().filter(|f| f.1 < gravity_decompose::admit::QUIET_FACT + 4).collect(); // alloc: Program
        g.genp = gp;
    }
    if phases {
        super::admission_phases(&t, t0.map_or(0, super::us));
    }
    if b.reporting() {
        b.report_line(&format!("gravity: graph admit hit shared plan key={:032x} total={}us words={} sites={} pipelines={} tier={TIER}", n.key.0, t0.map_or(0, super::us), a.nkparams, a.program.sites.len(), a.program.pipelines.len())); // alloc: Cold
    }
    Ok(true)
}

/// A front hit's chance to leave a note: the plan's place, and what this admission knows beside the walk.
pub(super) struct Noting<'a> {
    pub notes: &'static plancache::PlanNotes,
    pub relsets: bool,
    pub facts: &'a [(i32, i64)],
    pub genp: Option<&'a [genp::Site]>,
}

impl Noting<'_> {
    /// The hit of `f` under `key`, over `nodes`, served by `h`: noted when nothing of it is this session's alone and no
    /// note says so already. Under the shadow check (which takes no note) a note that would serve this execution must
    /// say what the walk just did.
    pub(super) fn note(&self, f: &front::Front<'static>, key: ContentKey, nodes: &[Node<'static>], est: Option<&[PipeEst]>, h: &Filed) -> PgResult<()> {
        if f.varies || !front::filed_derived(f).is_empty() {
            fires::fire("front.plan_note.varies");
            return Ok(());
        }
        let at = Session::now(self.relsets, self.facts);
        let kept = self.notes.all();
        if front::check_on() {
            let differs = |n: &Note| n.key != key || n.nodes.len() != nodes.len() || n.nodes.iter().zip(nodes).any(|(a, b)| !a.ptr_eq(*b)) || n.est.as_deref() != est;
            if let Some(n) = notes(&kept).find(|n| n.serves(&at).is_some()).filter(|&n| differs(n)) {
                return Err(Box::new(types_error::PgError::error(format!("gravity plan note: Reason::Bug: the plan's note says {:032x} over {} nodes, the front walk {:032x} over {}", n.key.0, n.nodes.len(), key.0, nodes.len())).with_sqlstate(types_error::ERRCODE_INTERNAL_ERROR))); // alloc: Cold
            }
        }
        let Some(w) = front_tier::holding(f, key, &h.0, &h.1) else {
            fires::fire("front.plan_note.private");
            return Ok(());
        };
        if notes(&kept).any(|n| n.at == at && n.genp.is_some() == self.genp.is_some() && Weak::ptr_eq(&n.wide, &Arc::downgrade(&w))) {
            return Ok(());
        }
        // a note of before a catalog change, or of a program the tier let go, serves nobody again
        let spent = kept.iter().flatten().find(|n| n.get::<Note>().is_some_and(|n| n.wide.strong_count() == 0 || !n.deps.current()));
        let replaced = self.notes.keep(spent, || {
            let mut deps = w.deps.clone(); // alloc: Cold
            deps.absorb(&h.1.deps);
            Arc::new(Note { at, main: f.main, key, nodes: nodes.into(), est: est.map(Box::from), genp: self.genp.map(Box::from), deps, wide: Arc::downgrade(&w) }) // alloc: Cold
        });
        fires::fire(if replaced { "front.plan_note.replaced" } else { "front.plan_note.filed" });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use core::cell::Cell;

    use super::*;

    thread_local! {
        static ROLE: Cell<u64> = const { Cell::new(10) };
        static PATH: Cell<u64> = const { Cell::new(20) };
        static OWN_DDL: Cell<bool> = const { Cell::new(false) };
    }

    fn setting(key: u32) -> Option<u64> {
        match key {
            gravity_deps::SETTING_ROLE => Some(ROLE.get()),
            gravity_deps::SETTING_SEARCH_PATH => Some(PATH.get()),
            _ => None,
        }
    }

    const HERE: Session = Session { tier: 1, width: Some(4), serial: Some(false), relsets: true, texts: 0 };

    /// A note of an admission that read relation `rel` under this test's role and search path, and its variant.
    fn noted(rel: u32) -> (Note, Arc<Wide>) {
        gravity_deps::set_setting_probe(setting);
        let ((), deps) = gravity_deps::recording(|| {
            gravity_deps::note_setting(gravity_deps::SETTING_ROLE, ROLE.get());
            gravity_deps::note_setting(gravity_deps::SETTING_SEARCH_PATH, PATH.get());
            gravity_deps::note_rel(rel);
        });
        let w = front_tier::tests::wide(100, 0, deps.clone());
        (Note { at: HERE, main: 7, key: ContentKey(100), nodes: Box::new([]), est: None, genp: None, deps, wide: Arc::downgrade(&w) }, w) // alloc: Cold
    }

    /// Each thing that may make a session's first walk of the plan come out otherwise turns the note down, and its return
    /// makes the note good again; a change of the catalog turns it down for good, and so does the tier letting the program go.
    #[test]
    fn a_note_serves_only_where_its_admission_would_come_out_the_same() {
        let (n, w) = noted(0xFFFF_E5D1);
        assert!(n.serves(&HERE).is_some_and(|got| Arc::ptr_eq(&got, &w)));
        for (what, other) in [
            ("another database or road set", Session { tier: 2, ..HERE }),
            ("another parallel width", Session { width: Some(1), ..HERE }),
            ("a session without workers", Session { serial: Some(true), ..HERE }),
            ("relation sets off", Session { relsets: false, ..HERE }),
            ("a loud pattern", Session { texts: 5, ..HERE }),
        ] {
            assert!(n.serves(&other).is_none(), "{what}");
        }
        ROLE.set(11);
        assert!(n.serves(&HERE).is_none(), "another role");
        ROLE.set(10);
        PATH.set(21);
        assert!(n.serves(&HERE).is_none(), "another search path");
        PATH.set(20);
        assert!(n.serves(&HERE).is_some());
        gravity_deps::invalidate_rel_for_test(0xFFFF_E5D1);
        assert!(n.serves(&HERE).is_none(), "the relation changed (DDL, ANALYZE)");

        let (n, w) = noted(0xFFFF_E5D2);
        assert!(n.serves(&HERE).is_some());
        drop(w);
        assert!(n.serves(&HERE).is_none(), "the tier let the program go");
    }

    /// A plan of one or two nodes takes and leaves no note; a third node, a second input, a node with its inputs in a list of
    /// its own or a subplan makes the note worth the look.
    #[test]
    fn a_plan_of_one_or_two_nodes_has_no_note() {
        use types_nodes::plannodes::{Append, NestLoop, Plan, SeqScan, Sort};
        let ctx = mcx::MemoryContext::new("small plans");
        let m = ctx.mcx();
        let scan = || Node::mk(m, SeqScan::default()).unwrap();
        fn over<'m>(m: Mcx<'m>, under: Node<'m>) -> Node<'m> {
            Node::mk(m, Sort { plan: Plan { lefttree: Some(under), ..Default::default() }, ..Default::default() }).unwrap()
        }
        let sort = |under| over(m, under);
        let of = |n| small(&PlannedStmt { planTree: Some(n), ..Default::default() });
        assert!(of(scan()) && of(sort(scan())));
        assert!(!of(sort(sort(scan()))));
        let join = NestLoop { join: types_nodes::plannodes::Join { plan: Plan { lefttree: Some(scan()), righttree: Some(scan()), ..Default::default() }, ..Default::default() }, ..Default::default() };
        assert!(!of(Node::mk(m, join).unwrap()));
        assert!(!of(Node::mk(m, Append::default()).unwrap()) && !of(sort(Node::mk(m, Append::default()).unwrap())));
        assert!(!small(&PlannedStmt::default()), "no plan, no note either way");
    }

    /// A transaction with DDL of its own admits by the whole walk (`applies`).
    #[test]
    fn no_note_is_taken_under_the_transactions_own_ddl() {
        l2cache::set_pending_invals_probe(|| OWN_DDL.get());
        assert!(front_tier::open(false));
        OWN_DDL.set(true);
        assert!(!front_tier::open(false));
        OWN_DDL.set(false);
        assert!(front_tier::open(false));
    }
}
