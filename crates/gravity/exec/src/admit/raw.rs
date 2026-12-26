//! The admission module's unsafe steps (rule R6, the module's raw home): the program tier's `Send + Sync` claim for a
//! shareable template, the regen check's scratch context, and a thread-local's value by reference past its `with`
//! (reentry's levels). Each keeps its contract here.
#![allow(unsafe_code)]

use gravity_driver::mem::root::Root;
use mcx::Mcx;

use super::SharedTpl;

// SAFETY: `shareable` files only templates with no InitPlan and no arm program, so no `RecipeTpl` is reachable from it;
// every other field is `Send + Sync` (`_TPL_PARTS`) and never mutated after `install` built it. planprod P6-b: the lists
// (`words`, `funcs`, `inits`, `arms`, `merge`, `checks`, `guards`: `TplVec`, whose `RootA` is neither) are blocks of the
// template's own root (`GraphTpl::root`), read in place and never grown after the build (`tpl_list`); the root's owner
// moves only under its lock (`GraphTpl::adopt`, `publish`); the lists free at the template's drop, which the last `Arc`
// runs on one thread, before the root (field order).
unsafe impl Send for SharedTpl {}
unsafe impl Sync for SharedTpl {}

// SAFETY: a `Portable` is built by `front_tier::portable` alone and never mutated after: each recipe is one its rung
// admitted, copied for the tier, and a reader only clones it (`front_tier::recipes`: `SiteRecipe::detached`, a kind's
// `Clone`). A heap-fetch and a bitmap-word recipe is `Send + Sync` by its type (`_WIDE_PARTS`). A range recipe
// (`RangeRecipe`) is not for one field: its attributes' `attcacheoff` (`CompactAttribute`, a `Cell`), which the recipe's
// build sets to -1 (hosts heap_source.rs) and nothing in Gravity reads or writes after (its deform keeps no offset
// cache), as the pool's worker threads rely on today. An index walk's (`SiteRecipe`) is not, for three fields, each empty in a copy `SiteRecipe::detached` gave: its shared empty probe
// (`misses`, an `Rc`: `None`), its compiled qual pre-check (`filter`: `None`) and its keys' function-manager frames
// (`FmgrInfo`: `fn_extra` is dropped by every clone, `fn_expr` is `None` or `detached` refuses). Its other fields are
// scalars, std lists of plain data, images behind `Arc<[u8]>` (a search array's, which its key's argument points
// into: alive with the copy) and `Arc` cells and pool forms (atomics, and the forms worker threads read today), which
// `detached` makes anew per copy where an execution writes them (the counters, the run cell). Nothing of it is in a
// memory context, so its drop is any thread's. A bitmap tree's or bitmap morsel's rung template (`front_tier::
// rung_portable`, a `sites_heap::Local` that here does cross threads) holds only such detached index walks, its shape and
// plan node ids (plain data) and a morsel's range recipe (as above); a reader downcasts it and copies it again. A
// computed-key walk's (`param_key::portable`) is a detached walk and plain lists of its own, a TID site's plain data.
unsafe impl Send for super::front_tier::Portable {}
unsafe impl Sync for super::front_tier::Portable {}

/// planprod P6-b: a new list of a template (`GraphTpl`; P6-c1: a `RecipeSet`) in its root `root`, which `install` (or
/// `registry`) builds the template beside.
pub(super) fn tpl_list<T>(root: &mut mcx::SendRoot) -> super::TplVec<T> {
    // SAFETY: `SendRoot::handle`'s contract: the list grows only on the building thread, before the template is shared; it
    // is then held by the template beside the root (`GraphTpl::root`, `RecipeSet::root`: the last field, so the lists drop
    // first) or, on an early return, dropped before the root (`install` and `registry` declare the root before every list);
    // the template moves and is shared only whole (`Arc<GraphTpl>`, `SharedTpl`; `Arc<RecipeSet>`, never off its backend)
    allocator_api2::vec::Vec::new_in(unsafe { root.handle() })
}

// SAFETY (`plan_note::Note`): its nodes and its scans' quals point into the plan it was noted for, a published plan's
// tree: built once, read only since, in an arena any thread may read and free (plancache `Entry`). The note is kept by
// that very entry, so it is read only while a backend's plan pins the tree, and its drop (after the tree's) reads no
// node. The rest is plain data and a weak hold on a `Wide`, which is Send + Sync.
unsafe impl Send for super::plan_note::Note {}
// SAFETY: as `Send`: nothing in it is written after it is built.
unsafe impl Sync for super::plan_note::Note {}

/// memsig E-prog (C): the handle a recipe set's rungs build their kept lists with (`AdmitCx::lists`), on the set's root.
pub(super) fn tpl_lists(root: &mut mcx::SendRoot) -> super::TplLists {
    // SAFETY: `SendRoot::handle`'s contract, as `tpl_list`'s: `registry` declares the root before the handle and every
    // list made with it, so an early return drops them first; a list made with it is a field of a rung's template, held
    // only by the set's list beside the root (`TplLists`: never cloned, the set moves and is shared only whole) and grown
    // only at its admission, on the building thread, before the set is shared
    super::TplLists(unsafe { root.handle() })
}

impl super::TplLists {
    /// A new list in the set's root, for a rung's template (`AdmitCx::lists`).
    pub(crate) fn list<T>(&self) -> super::TplVec<T> {
        // SAFETY: `RootA::again`'s contract: the new handle is held beside the same root (a list of a template its set
        // holds), by the same holder (`tpl_lists`)
        allocator_api2::vec::Vec::new_in(unsafe { self.0.again() })
    }
}

/// D3620 (reentry `enter`): a thread-local's value by reference past its `with`, so the caller's run is not inside `with`'s
/// closure (whose frame would sit on every nested statement's stack path). Only for a value with no drop glue: such a value
/// is never destroyed while its thread lives (its storage is the thread's own). The reference is `!Send` (`ThreadRef`), so
/// it never leaves the thread.
pub(crate) fn thread_ref<T: 'static>(key: &'static std::thread::LocalKey<T>) -> ThreadRef<T> {
    const { assert!(!core::mem::needs_drop::<T>(), "thread_ref: a value with drop glue") };
    // SAFETY: as above: no destructor ever runs on the value, its storage lives as long as this thread, and the reference
    // stays on it
    ThreadRef(key.with(|v| unsafe { &*(v as *const T) }), core::marker::PhantomData)
}

/// `thread_ref`'s reference, pinned to its thread (`!Send`, `!Sync`).
pub(crate) struct ThreadRef<T: 'static>(&'static T, core::marker::PhantomData<*const ()>);

impl<T: 'static> core::ops::Deref for ThreadRef<T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.0
    }
}

/// `regen::stale`'s scratch context, `ctx` the root it made for the one check.
pub(super) fn regen_mcx(ctx: &Root) -> Mcx<'static> {
    // SAFETY: `ctx` outlives the check and nothing opened in it escapes (the relation is closed, the part list is an `Arc`).
    unsafe { ctx.held() }
}

/// varatt.h VARTAG_ONDISK: an external datum's tag for a pointer into a toast relation.
const VARTAG_ONDISK: u8 = 18;

/// D3576 (`extern_word`): the image of the varlena at `ptr` when it is an on-disk toast pointer (`VARATT_IS_EXTERNAL_ONDISK`),
/// else none. `ptr` is a non-NULL by-reference varlena datum (the caller read its type's typlen -1), alive for the binding.
pub(super) fn ondisk_image(ptr: usize) -> Option<&'static [u8]> {
    let p = ptr as *const u8;
    // SAFETY: a live varlena datum: its header byte, then (a 1-byte external header) its tag byte
    let ondisk = unsafe { types_tuple::varatt::varatt_is_1b_e(p) && types_tuple::varatt::vartag_external(p) == VARTAG_ONDISK };
    // SAFETY: an external datum's whole image is `varsize_any` bytes, alive while the parameter list is
    ondisk.then(|| unsafe { core::slice::from_raw_parts(p, types_tuple::varatt::varsize_any(p)) })
}

/// D4786 (`list_salted`): the bytes of the class-keyed constant list at `image` (gravity_lower `class_keyed_lists`: a
/// non-null by-reference plan Const's image: an array, a literal table's cell, a set function's argument), alive with the
/// plan the admission reads. Its length is its type's: only a varlena has a header to read it from (an untyped literal
/// is a cstring, an interval 16 bytes).
pub(super) fn list_image(l: gravity_lower::inputs::key::Listed) -> &'static [u8] {
    let p = l.image as *const u8;
    // SAFETY: a live constant's whole image: `varsize_any` bytes from a varlena's header, a cstring to its NUL, else the
    // type's fixed length
    unsafe {
        match l.len {
            -1 => core::slice::from_raw_parts(p, types_tuple::varatt::varsize_any(p)),
            -2 => core::ffi::CStr::from_ptr(p.cast()).to_bytes(),
            n => core::slice::from_raw_parts(p, n.max(0) as usize),
        }
    }
}
