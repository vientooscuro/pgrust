//! The process-wide front tier: what a front hit needs that lived only in the backend that filed it, published for the
//! other backends of the process. A new connection's first execution of a statement another backend admitted misses its
//! own front memo (inputs/front.rs: thread-local) and paid decompose, the content key and the recipes' rebuild over the
//! graph although the program came from the process-wide program tier. Here it finds, under the same front key, the
//! variant's shape (positions, never pointers: `front::Shape`), the program and template the publisher filed it for, and
//! a copy of its recipes; it files them as its own (`adopt`) and the hit that follows is its own front memo's, every
//! guard decided by the code a local hit runs (`admit_in`).
//!
//! What is per backend stays per backend: the host owner (`hir::rebuild`), the recipe set (a copy with cells of its own,
//! in a root of the adopting statement), the words (bound from this plan's nodes) and the admission.
//!
//! The front key holds the database, the road-off set, the parallel width and the session's serial class (front.rs's
//! module doc), so it means the same in every backend of the process; the catalog is not keyed, so an entry is served
//! only while the reads of its variant and of its program are current for the reader (`Deps::current`, the program
//! tier's rule), and is let go once they are superseded.
//!
//! A licensed form the lowering refused is an entry too, with no program: its shape names the refusal
//! (`super::SharedRefusal`), and the statement's plan-order form, filed under a front key of its own (`super::order_front`),
//! is asked for without the licensed one's decompose.
//!
//! Never published, never read: under a private build (`l2cache::private_build_mode`), with the program tier off
//! (`shared_key`), for an instrumented or publishing statement (no front walk), or with
//! `PGRUST_GRAVITY_SHARED_FRONT=off` (read once), which restores the per-backend front memo alone.

use std::sync::Arc;

use gravity_program::cache::{SharedCache, SHARDS};
use gravity_hosts::HostRegistry;
use gravity_program::{ContentKey, Program};
use types_error::PgResult;

use super::{raw, tpl_push, tpl_room, AdmitTpl, BindCx, Filed, GraphTpl, RecipeSet, RecipeTpl, Refused, SharedTpl, TplVec, PROGRAM_CACHES, RECIPE_ROOT};
use crate::inputs::front::{self, Front, Shape, FRONT_VARIANTS};
use crate::shapes::KeyExprs;
use crate::Backend;

/// The tier's bounds (front keys, split over its shards, and the bytes of what their variants hold: shape, recipes,
/// program and template, `super::tier_bytes`); past either, the least recently used key is evicted and its
/// statement's next first execution takes the content-key path. Capacity bounds, not thresholds. A variant's program is
/// counted here too although the program tier usually holds the same one: the bound then holds however that tier evicts.
pub const ENTRIES: usize = 4096;

/// A published variant: the shape, what its admission read, the program and template it was filed for (the pair the
/// program tier held under the shape's key then), and its recipes.
pub(super) struct Wide {
    /// The shape's and the reads' bytes, the program caches' (C2) until the last holder drops the variant, on whichever
    /// thread. Declared first: its drop gives the bytes to the dropping thread before the frees land there.
    _charge: memledger::Charge,
    shape: Shape,
    pub(super) deps: gravity_deps::Deps,
    /// `None`: the shape's key names a refusal (`super::SharedRefusal`).
    pub(super) body: Option<Body>,
    db: types_core::Oid,
    /// Its bytes beside the program's.
    own: usize,
}

pub(super) struct Body {
    pub(super) program: Arc<Program>,
    pub(super) tpl: SharedTpl,
    pub(super) recipes: Portable,
}

/// A recipe set as another backend may copy it: each recipe as its rung admitted it, with cells of its own
/// (`portable`). Its `Send + Sync` claim and the contract behind it: raw.rs.
pub(super) struct Portable(Box<[AdmitTpl]>);

const _WIDE_PARTS: () = {
    const fn ok<T: Send + Sync>() {}
    ok::<Shape>();
    ok::<gravity_deps::Deps>();
    ok::<Arc<Program>>();
    ok::<memledger::Charge>();
    // the recipe kinds a `Portable` holds beside an index walk's and a range's (whose claim is raw.rs's)
    ok::<gravity_hosts::ops::sort::heap_fetch::HeapFetchRecipe>();
    ok::<Arc<crate::ops::scan::bitmap_param::ParamWords>>();
};

/// A front key's variants, most recently published first, at most `FRONT_VARIANTS`.
type Variants = Arc<[Arc<Wide>]>;

pub(super) struct Tier(SharedCache<Variants>);

static TIER: pgsync::OnceLock<Tier> = pgsync::OnceLock::new();

fn tier() -> &'static Tier {
    TIER.get_or_init(|| Tier::new(ENTRIES, super::tier_bytes()))
}

/// Each variant's program with its front key and the key's last use; `held`: a session holds the variant or its list, so
/// the program through them.
pub(super) fn each(mut f: impl FnMut(u128, &Arc<Program>, u64, bool)) {
    let Some(t) = TIER.get() else { return };
    t.0.each(|k, v, used| {
        let listed = Arc::strong_count(v) > 1;
        v.iter().filter_map(|w| w.body.as_ref().map(|b| (b, listed || Arc::strong_count(w) > 1))).for_each(|(b, held)| f(k, &b.program, used, held));
    });
}

/// Lets go front key `main` whole, its programs shown to `f` first; false: its shard is held now, or it went already.
pub(super) fn take(main: u128, f: impl FnMut(&Program)) -> bool {
    let Some(v) = TIER.get().and_then(|t| t.0.take(main)) else { return false };
    v.iter().filter_map(|w| w.body.as_ref()).map(|b| &*b.program).for_each(f);
    true
}

/// `PGRUST_GRAVITY_SHARED_FRONT` as the switch reads it: on unless it says `off`.
fn switch(text: Option<&str>) -> bool {
    !text.is_some_and(|t| t.trim().eq_ignore_ascii_case("off"))
}

/// Whether the tier is on, read once per process.
pub fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| switch(gravity_driver::env::text("PGRUST_GRAVITY_SHARED_FRONT").as_deref()))
}

impl Wide {
    fn new(shape: Shape, deps: gravity_deps::Deps, db: types_core::Oid, body: Option<Body>) -> Arc<Wide> {
        use memledger::charge::{release_of, Charge, Door};
        let own = shape.heap_bytes() as u64 + deps.heap_bytes() + memledger::arc_bytes::<Wide>();
        let recipes = body.as_ref().map_or(0, |b| b.recipes.0.len() * core::mem::size_of::<AdmitTpl>());
        let mut w = Arc::new(Wide { _charge: Charge::NONE, shape, deps, body, db, own: own as usize + recipes }); // alloc: Program
        // the blocks the allocator just counted on this thread move to the program caches
        if let Some(m) = Arc::get_mut(&mut w) {
            m._charge = Charge::open(PROGRAM_CACHES, release_of(PROGRAM_CACHES), memledger::Kind::Region, Door::Heap, own);
        }
        w
    }

    fn bytes(&self) -> usize {
        self.own + self.body.as_ref().map_or(0, |b| super::filed_weight(&b.program))
    }

    /// Nothing it was made from can be served again in its database (`Deps::superseded_in`), whatever any thread's view.
    fn dead(&self) -> bool {
        self.deps.superseded_in(self.db) || self.body.as_ref().is_some_and(|b| b.tpl.0.deps.superseded_in(self.db))
    }
}

impl Tier {
    fn new(entries: usize, bytes: usize) -> Tier {
        Tier(SharedCache::new_weighed(entries, bytes, |v| v.iter().map(|w| w.bytes()).sum()))
    }

    /// Files `w` under front key `main`, ahead of the key's variants that are not `dead`, `FRONT_VARIANTS` in all. A
    /// variant that serves the same statements by the same key is already there: the first stays (whoever adopted it
    /// holds its program), and `w` is not filed. Two publishers of one key at once may lose one variant: a miss.
    fn file(&self, main: u128, w: Arc<Wide>, dead: impl Fn(&Wide) -> bool) -> bool {
        if self.holds(main, &w.shape, &w.deps, w.body.is_some(), &dead) {
            return false;
        }
        let old = self.0.peek(main);
        let old = old.as_deref().unwrap_or(&[]);
        let mut list: Vec<Arc<Wide>> = Vec::with_capacity(FRONT_VARIANTS); // alloc: Cold
        list.push(w);
        list.extend(old.iter().filter(|o| !dead(o)).take(FRONT_VARIANTS - 1).cloned());
        let bytes = list.iter().map(|w| w.bytes()).sum();
        self.0.insert_over(main, Arc::from(list), bytes, |_| false).1
    }

    /// Whether a variant under `main` that is not `dead` serves the statements `shape` serves, by the same key and under
    /// the settings `deps` was read under (another role's or search path's variant stands beside it); `served`: by a
    /// program, not a refusal.
    fn holds(&self, main: u128, shape: &Shape, deps: &gravity_deps::Deps, served: bool, dead: impl Fn(&Wide) -> bool) -> bool {
        self.0.peek(main).is_some_and(|v| v.iter().any(|o| !dead(o) && o.body.is_some() == served && o.shape.same(shape) && o.deps.same_settings(deps)))
    }

    fn variants(&self, main: u128) -> Option<Variants> {
        self.0.get(main)
    }

    /// Lets go the `dead` variants under `main` (the key with its last one).
    fn retire(&self, main: u128, dead: impl Fn(&Wide) -> bool) {
        let Some(v) = self.0.peek(main) else { return };
        let keep: Vec<Arc<Wide>> = v.iter().filter(|w| !dead(w)).cloned().collect(); // alloc: Cold
        if keep.len() == v.len() {
            return;
        }
        if keep.is_empty() {
            drop(self.0.remove(main));
        } else {
            let bytes = keep.iter().map(|w| w.bytes()).sum();
            self.0.insert_over(main, Arc::from(keep), bytes, |_| false);
        }
    }

    /// Lets go every key with a variant `doomed` names; the keys removed.
    fn drop_where(&self, doomed: impl Fn(&Wide) -> bool) -> usize {
        self.0.remove_where::<{ ENTRIES / SHARDS }>(|v| v.iter().any(|w| doomed(w)), drop)
    }
}

/// `set`'s recipes as another backend may copy them, or `None` when one is this backend's alone: a kind whose template
/// holds what only its admission's backend may read (a pgrc granule walk or fetch, a rung's own recipe but those
/// `rung_portable` copies: their shared lists and cells are not audited for a second backend), a graph-bound bitmap
/// (never filed under the front key anyway), or an index walk `SiteRecipe::detached` refuses.
fn portable(set: &[RecipeTpl]) -> Option<Portable> {
    let mut out: Vec<AdmitTpl> = Vec::with_capacity(set.len()); // alloc: Cold
    for t in set {
        out.push(match t {
            RecipeTpl::Index(s) => RecipeTpl::Index(s.portable()?),
            RecipeTpl::Bitmap(s, relid, indexid, node, heap @ Some(_), words) => RecipeTpl::Bitmap(s.portable()?, *relid, *indexid, *node, *heap, words.clone()),
            RecipeTpl::Range(r) => RecipeTpl::Range(r.clone()),
            RecipeTpl::HeapFetch(r) => RecipeTpl::HeapFetch(r.clone()),
            RecipeTpl::Rung(r) => match rung_portable(r) {
                Some(r) => RecipeTpl::Rung(r),
                None => {
                    fires::fire("front_tier.unportable.rung");
                    return None;
                }
            },
            RecipeTpl::Bitmap(..) | RecipeTpl::Granule(_) | RecipeTpl::Fetch(_) => {
                fires::fire(match t {
                    RecipeTpl::Bitmap(..) => "front_tier.unportable.bitmap_graph",
                    RecipeTpl::Granule(_) => "front_tier.unportable.granule",
                    _ => "front_tier.unportable.fetch",
                });
                return None;
            }
        });
    }
    Some(Portable(out.into_boxed_slice()))
}

/// A bitmap tree's template whose recheck a front hit reads from its own plan (D2754 `TreeTpl::heap`), or a bitmap
/// morsel's, with each index walk detached (`SiteRecipe::detached`, cells of its own); the rest of either is plain data
/// (the tree's shape, the plan node ids, the morsel's range recipe as a `Range` recipe is). A computed-key walk that reads
/// its keys from the hit's own plan (`param_key::portable`) and a TID site's recipe (plain data) cross too. `None` for any
/// other rung: a sample's and a rows road site's name their plan node by address.
fn rung_portable(r: &Arc<dyn core::any::Any + Send + Sync>) -> Option<Arc<dyn core::any::Any + Send + Sync>> {
    use crate::ops::scan::sites_heap::{Local, MorselTpl, TreeTpl};
    use gravity_hosts::ops::scan::bitmap_morsel::MorselBitmap;
    use gravity_hosts::ops::scan::bitmap_window::TreeRecipe;
    let tree = |t: &TreeRecipe| -> Option<TreeRecipe> {
        let leaves = t.leaves.iter().map(|l| l.detached()).collect::<Option<Vec<_>>>()?; // alloc: Cold
        Some(TreeRecipe { leaves, shape: t.shape.clone() })
    };
    if let Some(Local(t)) = r.downcast_ref::<Local<TreeTpl>>() {
        // a tree whose recheck binds from the graph is never filed under the front key (D411)
        t.heap?;
        return Some(Arc::new(Local(TreeTpl { tree: tree(&t.tree)?, relid: t.relid, root: t.root, heap: t.heap, words: t.words.clone() }))); // alloc: Cold
    }
    if let Some(Local(t)) = r.downcast_ref::<Local<MorselTpl>>() {
        let bitmap = match &t.bitmap {
            MorselBitmap::Leaf(s) => MorselBitmap::Leaf(s.detached()?),
            MorselBitmap::Tree(t) => MorselBitmap::Tree(tree(t)?),
        };
        return Some(Arc::new(Local(MorselTpl { range: t.range.clone(), bitmap }))); // alloc: Cold
    }
    if let Some(t) = r.downcast_ref::<gravity_hosts::ops::scan::tid_sample::TidRecipe>() {
        return Some(Arc::new(t.clone())); // alloc: Cold
    }
    crate::ops::scan::param_key::portable(&**r)
}

/// This backend's recipe set from a published one, as `registry` makes one: in a root of the adopting statement, each
/// index walk with cells of its own again (the tier's copy is every adopter's source).
fn recipes(p: &Portable) -> Option<Arc<RecipeSet>> {
    // declared before the list made in it, so an early return drops the list first
    let owner = memledger::charge::statement_owner();
    let mut root = mcx::SendRoot::new_owned_small(RECIPE_ROOT, owner);
    let mut reg: TplVec<RecipeTpl> = raw::tpl_list(&mut root);
    tpl_room(&mut reg, p.0.len(), true, RECIPE_ROOT);
    for t in p.0.iter() {
        let t = own(t)?.file(&mut root);
        tpl_push(&mut reg, t, RECIPE_ROOT);
    }
    Some(RecipeSet::shared(reg, root, owner))
}

/// This backend's copy of a published recipe, each index walk with cells of its own.
fn own(t: &AdmitTpl) -> Option<AdmitTpl> {
    Some(match t {
        RecipeTpl::Index(s) => RecipeTpl::Index(s.detached()?),
        RecipeTpl::Bitmap(s, relid, indexid, node, heap, words) => RecipeTpl::Bitmap(s.detached()?, *relid, *indexid, *node, *heap, words.clone()),
        RecipeTpl::Range(r) => RecipeTpl::Range(r.clone()),
        RecipeTpl::HeapFetch(r) => RecipeTpl::HeapFetch(r.clone()),
        RecipeTpl::Rung(r) => RecipeTpl::Rung(rung_portable(r)?),
        RecipeTpl::Granule(_) | RecipeTpl::Fetch(_) => return None,
    })
}

/// `registry_from` over a published set, for an admission that files no recipe set of its own (`super::plan_note`): each
/// recipe is copied once, into the execution. `None`: a recipe that is another backend's alone.
pub(super) fn bind_recipes(p: &Portable, cx: &BindCx<'_>, exprs: &mut KeyExprs) -> PgResult<Option<Result<HostRegistry, Refused>>> {
    let mut reg = crate::shapes::empty_registry();
    reg.charge_to(cx.owner);
    // declared before the recipe filed in it
    let mut root = None;
    for t in p.0.iter() {
        let t = match own(t) {
            Some(RecipeTpl::Index(r)) => {
                crate::ops::scan::sites::bind_index(r, &mut reg, cx, exprs)?;
                continue;
            }
            Some(t) => t.file(root.get_or_insert_with(|| mcx::SendRoot::new_owned_small(RECIPE_ROOT, memledger::charge::statement_owner()))),
            None => return Ok(None),
        };
        if let Err(r) = super::bind_recipe(&t, &mut reg, cx, exprs)? {
            return Ok(Some(Err(r)));
        }
    }
    Ok(Some(Ok(reg)))
}

/// Whether this admission may read (`publish` false) or publish the tier: it is on, the program tier is for this
/// session (`shared_key`: its GUC, the L2 switch) and this thread does not build privately (uncommitted DDL, a parallel
/// worker, a historic snapshot: stricter than the program tier's read, which serves under the backend's own DDL).
pub(super) fn open(publish: bool) -> bool {
    on() && !l2cache::private_build_mode() && super::shared_key(ContentKey(0), publish).is_some()
}

/// After this admission filed a variant of `f` under `key` in its own front memo: the variant published, when the
/// process-wide program tier holds exactly this program and template under `key` (a private program, a salted one or one
/// the tier refused never is), its reads and its program's are the committed catalog's and current, and its recipes
/// are `portable`. Nothing is published for a shape the front memo refused (the caller files first).
pub(super) fn publish(f: &Front<'_>, key: ContentKey, program: &Arc<Program>, tpl: &Arc<GraphTpl>, set: &[RecipeTpl]) -> bool {
    if !open(true) {
        fires::fire("front_tier.unpublished.closed");
        return false;
    }
    let held = super::shared_cache().peek(key.0).is_some_and(|(p, t)| Arc::ptr_eq(&p, program) && Arc::ptr_eq(&t.0, tpl));
    // the report's fires name why a variant stays this backend's
    let not = |why: &'static str| {
        fires::fire(why);
        false
    };
    if !held {
        return not("front_tier.unpublished.not_held");
    }
    if program.owner.is_some() {
        return not("front_tier.unpublished.owner");
    }
    if !tpl.inits.is_empty() || !tpl.arms.is_empty() {
        return not("front_tier.unpublished.inits_arms");
    }
    let Some((shape, deps)) = front::filed_shape(f).filter(|(s, _)| s.key() == key) else { return not("front_tier.unpublished.shape") };
    // what may not be the committed catalog state (a lagged view, this backend's own DDL) is never shared
    if deps.committed_stamp().is_none() || tpl.deps.committed_stamp().is_none() || !deps.current() || !tpl.deps.current() {
        return not("front_tier.unpublished.deps");
    }
    // published already (this backend's earlier filing, another's): nothing is copied
    if tier().holds(f.main, &shape, &deps, true, Wide::dead) {
        return false;
    }
    let Some(recipes) = portable(set) else { return not("front_tier.unpublished.recipes") };
    let body = Body { program: program.clone(), tpl: SharedTpl(tpl.clone()), recipes };
    let filed = tier().file(f.main, Wide::new(shape, deps, tpl.db, Some(body)), Wide::dead);
    FILED.with(|n| n.set(n.get() + filed as u64));
    filed
}

/// `publish` for a variant this admission filed under the key of a shared refusal.
pub(super) fn publish_refusal(f: &Front<'_>, key: ContentKey) -> bool {
    if !open(true) {
        return false;
    }
    let Some((shape, deps)) = front::filed_shape(f).filter(|(s, _)| s.key() == key) else { return false };
    if deps.committed_stamp().is_none() || !deps.current() || tier().holds(f.main, &shape, &deps, false, Wide::dead) {
        return false;
    }
    tier().file(f.main, Wide::new(shape, deps, init_small::globals::MyDatabaseId(), None), Wide::dead)
}

leader_tls::leader_tls! {
    thread_local! {
        static FILED: core::cell::Cell<u64> = const { core::cell::Cell::new(0) };
    }
}

/// The variants this thread published to the tier since it started.
pub fn filed() -> u64 {
    FILED.with(core::cell::Cell::get)
}

/// A miss of this backend's front memo for `f`: the variant another backend published for the shape, filed here as this
/// backend's own (the program, the template and a recipe set of its own under the variant's key, the host owner rebuilt
/// from the program's template, unless this backend holds that program there already; then the variant in the front
/// memo), so the caller's next look at its own front memo decides the hit, guard for guard. False: nothing filed (no
/// variant alike, one whose reads or whose program's are not current here, a host owner that does not rebuild here):
/// the content-key path.
pub(super) fn adopt(b: &mut Backend, f: &Front<'_>) -> bool {
    if !open(false) {
        return false;
    }
    let Some(v) = tier().variants(f.main) else { return false };
    // each variant alike in turn: one read under another role or search path is that session's, and one whose reads moved
    // (the program tier's rule, `shared_find`: every recorded read at the generation this thread's view holds) may stand
    // ahead of one filed since
    let mut skip = 0u32;
    let mut stale = false;
    let w = loop {
        let open = || v.iter().enumerate().filter(|&(i, w)| skip >> i & 1 == 0 && w.deps.settings_hold());
        let Some((i, w)) = front::pick(open().map(|(_, w)| &w.shape), f).and_then(|n| open().nth(n)) else { break None };
        let Some(d) = [Some(&w.deps), w.body.as_ref().map(|b| &b.tpl.0.deps)].into_iter().flatten().find(|d| !d.current()) else { break Some(w) };
        super::note_stale("front", d);
        (skip, stale) = (skip | 1 << i, true);
    };
    if stale {
        tier().retire(f.main, Wide::dead);
    }
    let Some(w) = w else { return false };
    debug_assert_eq!(w.db, init_small::globals::MyDatabaseId(), "the front key holds the database");
    if w.db != init_small::globals::MyDatabaseId() {
        return false;
    }
    let Some(body) = &w.body else {
        front::adopt(f, &w.shape, &w.deps);
        return true;
    };
    if body.program.owner.is_some() {
        return false;
    }
    // this backend holds the variant's very program and template under the key (another shape of the same content key
    // brought them): only the variant is filed. Else they are filed first, which drops the front variants filed for the
    // program before them (`file_at`): a variant's estimates are bound over its own program's pipelines.
    let key = w.shape.key();
    let held = b.graph_registry.contains_key(&key) && b.graph_words.get(&key).is_some_and(|(t, _)| Arc::ptr_eq(t, &body.tpl.0)) && b.cache.l2(key).is_some_and(|p| Arc::ptr_eq(&p, &body.program));
    if !held {
        // D3438: this backend's host state for a program filed without one (`None`: it does not rebuild here, a miss)
        let owner = match body.program.hosted.as_ref().map(gravity_lowerv4::hir::rebuild) {
            Some(None) => return false,
            o => o.flatten(),
        };
        let Some(set) = recipes(&body.recipes) else { return false };
        let h: Filed = (body.program.clone(), body.tpl.0.clone(), set, owner);
        super::file_at(b, key, &h);
    }
    front::adopt(f, &w.shape, &w.deps);
    true
}

/// The published variant a hit of `f` under `key` takes, while it holds this very program and template: what a note of
/// the plan names (`super::plan_note`).
pub(super) fn holding(f: &Front<'_>, key: ContentKey, program: &Arc<Program>, tpl: &Arc<GraphTpl>) -> Option<Arc<Wide>> {
    let v = tier().0.peek(f.main)?;
    v.iter()
        .find(|w| w.shape.key() == key && w.body.as_ref().is_some_and(|b| Arc::ptr_eq(&b.program, program) && Arc::ptr_eq(&b.tpl.0, tpl)) && w.deps.settings_hold() && front::pick(core::iter::once(&w.shape), f).is_some())
        .cloned()
}

/// A note served a variant under front key `main` without asking the tier: the key is as used as by a look, so the tier
/// does not let a program go that every new session runs.
pub(super) fn used(main: u128) {
    let _ = tier().variants(main);
}

/// D4579, as the program tier's sweep: the keys whose variants can never be served again go (their programs' modules
/// are the caller's `evict_doomed`).
pub(super) fn sweep_superseded() {
    if let Some(t) = TIER.get() {
        t.drop_where(Wide::dead);
    }
}

/// D4579: DROP DATABASE: every variant lowered in `db` goes.
pub(super) fn forget_database(db: types_core::Oid) {
    if let Some(t) = TIER.get() {
        t.drop_where(|w| w.db == db);
    }
}

/// The tier's census (tests, a report).
pub fn stats() -> gravity_program::cache::SharedStats {
    TIER.get().map(|t| t.0.stats()).unwrap_or_default()
}

#[cfg(test)]
#[allow(unsafe_code)]
pub(super) mod tests {
    use super::*;

    unsafe extern "C-unwind" fn nop(_: *mut gravity_abi::Ctx) -> i64 {
        0
    }

    /// A program of one hand-made pipeline: the tier holds it and never runs it.
    fn program() -> Arc<Program> {
        use gravity_program::{Code, End, Layout, Pipeline, Reason, WritePlan};
        let layout = Layout { nsites: 0, out_natts: 0, out_rows: 1, scratch_bytes: 0, exec_bytes: 0 };
        Arc::new(Program::with_pipelines(layout, &[], &[], WritePlan::SELECT, [(Pipeline::serial(-1, End::Sink, Reason::NoDrivingSite), Code::hand(nop))])) // alloc: Cold
    }

    fn tpl(deps: gravity_deps::Deps) -> SharedTpl {
        let mut root = mcx::SendRoot::new("front tier test");
        let held = Arc::new(crate::runner::held::plan(&types_nodes::plannodes::PlannedStmt::default()));
        SharedTpl(Arc::new(GraphTpl { words: raw::tpl_list(&mut root), funcs: raw::tpl_list(&mut root), inits: raw::tpl_list(&mut root), arms: raw::tpl_list(&mut root), prune: None, exec_prune: false, merge: raw::tpl_list(&mut root), names: pgsync::Mutex::new(memledger::charge::Charge::NONE), own: pgsync::Mutex::new(memledger::charge::Charge::NONE), checks: raw::tpl_list(&mut root), held, no_proc: false, guards: raw::tpl_list(&mut root), deps, db: 0, published: core::sync::atomic::AtomicBool::new(false), root: pgsync::Mutex::new(root) }))
    }

    /// A filing of a hand-made program, with no recipe.
    pub(in crate::admit) fn filing() -> Filed {
        (program(), tpl(gravity_deps::Deps::default()).0, recipes(&Portable(Box::new([]))).expect("no recipe"), None) // alloc: Cold
    }

    /// A variant under content key `key` whose baked image is `image`, with `deps` its reads.
    pub(in crate::admit) fn wide(key: u128, image: u8, deps: gravity_deps::Deps) -> Arc<Wide> {
        let body = Body { program: program(), tpl: tpl(deps.clone()), recipes: Portable(Box::new([])) }; // alloc: Cold
        Wide::new(front::shape_for_test(ContentKey(key), image), deps, 0, Some(body))
    }

    fn keys(t: &Tier, main: u128) -> Vec<(u128, usize)> {
        t.variants(main).map(|v| v.iter().map(|w| (w.shape.key().0, w.shape.heap_bytes())).collect()).unwrap_or_default()
    }

    /// The switch: on unless the variable says `off`.
    #[test]
    fn the_switch_is_on_unless_it_says_off() {
        assert!(switch(None));
        assert!(switch(Some("on")) && switch(Some("")) && switch(Some("1")));
        assert!(!switch(Some("off")) && !switch(Some(" OFF ")));
    }

    /// A key holds its variants most recently published first, `FRONT_VARIANTS` at most, one per set of statements.
    #[test]
    fn a_key_holds_its_newest_variants_and_one_of_each() {
        let t = Tier::new(64, 1 << 30);
        let none = gravity_deps::Deps::default();
        for i in 0..FRONT_VARIANTS as u8 + 2 {
            assert!(t.file(7, wide(100, i, none.clone()), Wide::dead), "variant {i} is filed");
        }
        assert_eq!(keys(&t, 7).len(), FRONT_VARIANTS, "the oldest go");
        let first = t.variants(7).unwrap()[0].clone();
        assert!(!t.file(7, wide(100, FRONT_VARIANTS as u8 + 1, none.clone()), Wide::dead), "the same variant again: the first stays");
        assert!(Arc::ptr_eq(&t.variants(7).unwrap()[0], &first));
        assert!(t.variants(8).is_none(), "another front key");
    }

    /// A variant read under another role's rights stands beside this role's, never in its place: both are filed once.
    #[test]
    fn a_variant_of_another_role_is_filed_beside_this_roles() {
        let under = |role| gravity_deps::recording(|| gravity_deps::note_setting(gravity_deps::SETTING_ROLE, role)).1;
        let t = Tier::new(64, 1 << 30);
        assert!(t.file(7, wide(100, 1, under(10)), Wide::dead));
        assert!(!t.file(7, wide(100, 1, under(10)), Wide::dead), "the same role again: the first stays");
        assert!(t.file(7, wide(100, 1, under(20)), Wide::dead));
        assert!(!t.file(7, wide(100, 1, under(10)), Wide::dead));
        assert_eq!(keys(&t, 7).len(), 2);
    }

    /// A refusal's shape stands beside a program's of the same key and images: neither hides the other's filing.
    #[test]
    fn a_refusals_variant_is_filed_beside_a_programs() {
        let none = gravity_deps::Deps::default();
        let refused = || Wide::new(front::shape_for_test(ContentKey(100), 1), gravity_deps::Deps::default(), 0, None);
        let t = Tier::new(64, 1 << 30);
        assert!(t.file(7, refused(), Wide::dead) && !t.file(7, refused(), Wide::dead));
        assert!(t.file(7, wide(100, 1, none.clone()), Wide::dead));
        assert!(!t.file(7, wide(100, 1, none), Wide::dead) && !t.file(7, refused(), Wide::dead));
        assert_eq!(t.variants(7).unwrap().iter().map(|w| w.body.is_some()).collect::<Vec<_>>(), [true, false]);
        assert_eq!(t.drop_where(|w| w.db == 0), 1, "a dropped database's go together");
    }

    /// A bitmap tree whose recheck a front hit reads from its own plan is copied for the tier, and again for each
    /// adopter, never shared; one whose recheck binds from the graph, and an unknown rung, keep the set private.
    #[test]
    fn a_plan_rechecked_bitmap_tree_is_portable_and_copied_per_reader() {
        use crate::ops::scan::sites_heap::{Local, TreeTpl};
        use gravity_hosts::ops::scan::bitmap_window::{Shape, TreeRecipe};
        let tree = |heap| RecipeTpl::Rung(Arc::new(Local(TreeTpl { tree: TreeRecipe { leaves: Vec::new(), shape: Shape::And(vec![Shape::Leaf(0), Shape::Leaf(1)]) }, relid: 1, root: 2, heap, words: None }))); // alloc: Cold
        let planned = tree(Some(3));
        let p = portable(core::slice::from_ref(&planned)).expect("a plan-rechecked tree is portable");
        let copied = |t: &AdmitTpl| match t {
            RecipeTpl::Rung(r) => r.downcast_ref::<Local<TreeTpl>>().map(|Local(t)| (t.tree.shape.clone(), t.relid, t.root, t.heap, Arc::as_ptr(r) as *const () as usize)),
            _ => None,
        };
        let (shape, relid, root, heap, at) = copied(&p.0[0]).expect("a tree template");
        assert_eq!((shape, relid, root, heap), (Shape::And(vec![Shape::Leaf(0), Shape::Leaf(1)]), 1, 2, Some(3))); // alloc: Cold
        let RecipeTpl::Rung(orig) = &planned else { unreachable!() };
        assert_ne!(at, Arc::as_ptr(orig) as *const () as usize, "the tier holds a copy");
        let RecipeTpl::Rung(tier) = &p.0[0] else { unreachable!() };
        let mine = rung_portable(tier).expect("an adopter copies it");
        assert!(!Arc::ptr_eq(&mine, tier), "each adopter has its own");
        assert!(portable(&[tree(None)]).is_none(), "a graph-bound recheck stays private");
        let (_, other) = crate::ops::scan::front_kind::fixture_tpls();
        assert!(portable(&[other]).is_none(), "an unknown rung stays private");
    }

    /// What compiling `int4 + int4` asks the catalog.
    fn key_seams() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            syscache_seams::lookup_pg_type_shape::set(|_| Ok(Some(types_tuple::PgTypeShape { typlen: 4, typbyval: true, typalign: b'i' as i8, typstorage: b'p' as i8, typcollation: 0 })));
            miscinit_seams::get_user_id::set(|| 10);
            aclchk_seams::object_aclcheck::set(|_, _, _, _| Ok(0));
        });
    }

    /// An index scan (plan node 3) by `i.k = $5 + n`, and its key's expression.
    fn keyed_plan(mcx: mcx::Mcx<'static>, n: i32) -> (&'static types_nodes::plannodes::PlannedStmt<'static>, types_nodes::Node<'static>) {
        use types_nodes::plannodes::{IndexScan, Plan, PlannedStmt, Scan};
        use types_nodes::primnodes::{OpExpr, Param, ParamKind};
        use types_nodes::{Node, NodeList};
        let op = |opno, opfuncid, opresulttype, a, b| Node::mk(mcx, OpExpr { opno, opfuncid, opresulttype, opretset: false, opcollid: 0, inputcollid: 0, args: NodeList::make2(mcx, a, b).unwrap(), location: -1 }).unwrap();
        let int4 = |v| Node::mk_const(mcx, 23, -1, 0, 4, datum::Datum::from_i32(v), false, true).unwrap();
        let outer = Node::mk(mcx, Param { paramkind: ParamKind::PARAM_EXEC, paramid: 5, paramtype: 23, paramtypmod: -1, paramcollid: 0, location: -1 }).unwrap();
        let key = op(551, 177, 23, outer, int4(n));
        // the walk reads no operand but the key's: a constant stands for `i.k`
        let indexqual = NodeList::from_slice(mcx, &[op(96, 65, 16, int4(0), key)]).unwrap();
        let scan = Scan { plan: Plan { plan_node_id: 3, ..Default::default() }, scanrelid: 1 };
        let tree = Node::mk(mcx, IndexScan { scan, indexqual, ..Default::default() }).unwrap();
        (Box::leak(Box::new(PlannedStmt { planTree: Some(tree), ..Default::default() })), key) // alloc: Cold
    }

    /// A computed-key walk crosses backends when its keys are read from the hit's own plan: the tier's copy holds nothing
    /// of the recipe set's root, and each adopter copies it again. One that binds from the graph stays private.
    #[test]
    fn a_plan_keyed_walk_is_portable_and_copied_per_reader() {
        use crate::ops::scan::param_key::{fixture_bind, fixture_cells, fixture_read, fixture_tpl};
        use gravity_hosts_rig as rig;
        let leaf = || {
            let ctx = mcx::MemoryContext::new("front tier key walk");
            let mcx = ctx.mcx();
            let heap = types_rel::Relation::open(rig::heap_relation_data(mcx), None);
            let index = types_rel::Relation::open(rig::index_relation_data(mcx, true), None);
            let none = types_nodes::NodeList::nil();
            gravity_hosts::SiteRecipe::from_plan(&heap, &index, &none, &none, types_storage::lock::NoLock, &[1]).unwrap().with_run_bound(gravity_hosts::ops::scan::index_window::RunBound { limit: None, root: true, stops: false })
        };
        let tag = types_nodes::NodeTag::T_OpExpr;
        let mut root = mcx::SendRoot::new("front tier key lists");
        let (mut words, mut ids, mut at) = (raw::tpl_list(&mut root), raw::tpl_list(&mut root), raw::tpl_list(&mut root));
        words.push(0u16);
        ids.push(5i32);
        at.push((0usize, 2usize, tag));
        let mine = fixture_tpl(leaf(), words, ids, Some(at));
        let RecipeTpl::Rung(publisher) = &mine else { panic!("a rung") };
        let published = fixture_cells(&**publisher);
        let p = portable(core::slice::from_ref(&mine)).expect("its keys are the plan's");
        drop(mine);
        drop(root);
        let RecipeTpl::Rung(tier) = &p.0[0] else { panic!("a rung") };
        assert_eq!(fixture_read(&**tier), (vec![0], vec![5], vec![(0, 2, tag)], 3, true)); // alloc: Cold
        let adopted = std::thread::scope(|s| s.spawn(|| rung_portable(tier).expect("an adopter copies it")).join().unwrap());
        assert!(!Arc::ptr_eq(&adopted, tier), "each adopter has its own");
        assert_eq!(fixture_read(&*adopted), fixture_read(&**tier));
        let apart = |a: &[Arc<_>; 2], b: &[Arc<_>; 2]| a.iter().zip(b).all(|(a, b)| !Arc::ptr_eq(a, b));
        let (held, own) = (fixture_cells(&**tier), fixture_cells(&*adopted));
        assert!(apart(&held, &published) && apart(&own, &published) && apart(&own, &held), "the heap fetches and the run bound are each holder's own");
        // one recipe over two plans of its shape, `i.k = o.a + 1` then `i.k = o.a + 2`: each bind takes its plan's own key
        key_seams();
        let mcx = Box::leak(Box::new(mcx::MemoryContext::new("front tier key plans"))).mcx(); // alloc: Cold
        for n in [1, 2] {
            let (pstmt, key) = keyed_plan(mcx, n);
            let keys = fixture_bind(adopted.clone(), mcx, pstmt).expect("the plan has the key");
            assert!(matches!(keys[..], [(0, v)] if v.ptr_eq(key)), "o.a + {n}");
        }
        let mut root = mcx::SendRoot::new("front tier key lists");
        let bound = fixture_tpl(leaf(), raw::tpl_list(&mut root), raw::tpl_list(&mut root), None);
        assert!(portable(&[bound]).is_none(), "keys of the graph alone stay private");
        let tid = gravity_hosts::ops::scan::tid_sample::TidRecipe { heap: 1, heap_natts: 1, attnos: vec![1], clauses: Vec::new(), range: false }; // alloc: Cold
        assert!(portable(&[RecipeTpl::Rung(Arc::new(tid))]).is_some(), "a TID site is plain data");
    }

    /// The tier is bounded by keys and by bytes: past either the least recently used key goes.
    #[test]
    fn the_tier_is_bounded_by_keys_and_bytes() {
        let none = gravity_deps::Deps::default();
        let t = Tier::new(2 * SHARDS, 1 << 30);
        for main in 0..64 * SHARDS as u128 {
            t.file(main, wide(main, 0, none.clone()), Wide::dead);
        }
        let s = t.0.stats();
        assert!(s.entries <= 2 * SHARDS && s.evictions > 0, "at most two keys a shard: {s:?}");
        let one = wide(1, 0, none.clone()).bytes();
        let t = Tier::new(1 << 20, 3 * one * SHARDS);
        for main in 0..64 * SHARDS as u128 {
            t.file(main, wide(main, 0, none.clone()), Wide::dead);
        }
        let s = t.0.stats();
        assert!(s.bytes <= 3 * one * SHARDS && s.entries <= 3 * SHARDS && s.evictions > 0, "the bytes of three variants a shard, wherever they are: {s:?}");
        let small = Tier::new(64, one * SHARDS / 2);
        assert!(small.file(1, wide(1, 0, none.clone()), Wide::dead), "a variant over a shard's part is filed");
        let small = Tier::new(64, 3 * one);
        assert!(!small.file(1, wide(1, 0, none.clone()), Wide::dead), "one over a quarter of the tier is not");
        // room for one variant a key, not for two: the second is refused and the first stays
        let small = Tier::new(64, 6 * one);
        assert!(small.file(1, wide(1, 0, none.clone()), Wide::dead));
        assert!(!small.file(1, wide(2, 1, none), Wide::dead));
        assert_eq!(keys(&small, 1).iter().map(|k| k.0).collect::<Vec<_>>(), [1]);
    }

    /// A variant whose recorded reads moved is let go: at a filing beside it, at a read (`retire`) and at the sweep;
    /// one whose reads stand stays.
    #[test]
    fn a_variant_whose_reads_are_dead_is_let_go() {
        let (r, other): (u32, u32) = (0xFFFF_E4D1, 0xFFFF_E4D2);
        let ((), read) = gravity_deps::recording(|| gravity_deps::note_rel(r));
        let ((), stands) = gravity_deps::recording(|| gravity_deps::note_rel(other));
        let t = Tier::new(64, 1 << 30);
        assert!(t.file(1, wide(10, 0, read.clone()), Wide::dead));
        assert!(t.file(1, wide(10, 1, stands.clone()), Wide::dead));
        assert!(t.file(2, wide(20, 0, read.clone()), Wide::dead));
        assert!(t.file(3, wide(30, 0, stands.clone()), Wide::dead));
        assert!(t.variants(1).unwrap().iter().all(|w| w.deps.current() && !w.dead()));
        l2cache::invalidate_key(l2cache::Domain::Rel(r), l2cache::rel_key(r, 0));
        let v = t.variants(1).unwrap();
        assert_eq!(v.iter().map(|w| (w.deps.current(), w.dead())).collect::<Vec<_>>(), [(true, false), (false, true)], "the read relation moved");
        // a reader that met the dead variant retires it; the live one stays
        t.retire(1, Wide::dead);
        assert_eq!(keys(&t, 1).len(), 1);
        assert!(t.variants(1).unwrap()[0].deps.current());
        // a filing beside a dead variant drops it
        assert!(t.file(2, wide(20, 1, stands.clone()), Wide::dead));
        assert_eq!(keys(&t, 2).len(), 1);
        // the sweep takes the keys with a dead variant, and a key's last dead variant takes the key
        assert!(t.file(4, wide(40, 0, read.clone()), Wide::dead));
        assert!(t.variants(4).unwrap()[0].dead(), "read at the old generation");
        t.retire(4, Wide::dead);
        assert!(t.variants(4).is_none());
        assert!(t.file(5, wide(50, 0, read), Wide::dead));
        assert_eq!(t.drop_where(Wide::dead), 1);
        assert!(t.variants(5).is_none() && t.variants(3).is_some() && t.variants(1).is_some());
        assert_eq!(t.drop_where(|w| w.db == 0), 3, "a dropped database's variants all go");
        assert_eq!(t.0.stats().entries, 0);
    }

    /// A variant published by one thread is read by another, which outlives the publisher: nothing of it is the
    /// publishing thread's, and its bytes are the program caches' until the last holder drops it, there.
    #[test]
    fn a_published_variant_is_another_threads_to_read_and_drop() {
        static T: pgsync::OnceLock<Tier> = pgsync::OnceLock::new();
        let t = T.get_or_init(|| Tier::new(64, 1 << 30));
        let own = std::thread::spawn(move || {
            let w = wide(77, 3, gravity_deps::Deps::default());
            let own = w.shape.heap_bytes();
            assert!(t.file(9, w, Wide::dead));
            own
        })
        .join()
        .unwrap();
        std::thread::spawn(move || {
            let v = t.variants(9).expect("published");
            assert_eq!(keys(t, 9), [(77, own)]);
            let body = v[0].body.as_ref().expect("a program's variant");
            assert!(v[0].deps.current() && body.tpl.0.deps.current() && body.program.owner.is_none());
            assert!(recipes(&body.recipes).is_some_and(|r| r.is_empty()), "a recipe set of this thread's own");
            drop(t.0.remove(9));
            drop(v);
        })
        .join()
        .unwrap();
        assert!(t.variants(9).is_none());
    }
}
