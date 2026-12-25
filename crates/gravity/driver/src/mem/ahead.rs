//! What a run reads ahead of a reader that may stop early (exec admit/entry `QueryDesc::ahead`) takes past its grant, and
//! the end it puts to a recursion that never ends. While a run's `Scope` is held, those bytes are counted on the `Run`
//! (`take`): the leader's draws, its workers' (their thread's account is the leader's), the overdrafts no road refuses and
//! the temp files mapped in a refused draw's place. Past the limit:
//! - a draw that may be refused is (`fits`): a breaker spills, a store goes on in a mapped temp file. What reads a finite
//!   input goes on there to `DISK` times the limit (`past_disk`): PostgreSQL may stream those rows. A run that takes every
//!   row (`Run::reads_all`) is held by temp_file_limit alone (53400), as PostgreSQL's tuplestore is;
//! - a recursive union, whose input may have no end, ends (`met`): at its next generation, or its seen set's next growth.
//!
//! A probe (`Run::probe`) answers how many rows a reader gets before an error of a union's term: the union ends at that
//! error instead of keeping it (`cut`), as if its rows were all.
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;

/// One statement's count, kept over its runs (a suspended portal keeps its stores).
#[derive(Debug)]
pub struct Run {
    limit: u64,
    past: AtomicU64,
    probe: bool,
    cut: AtomicBool,
    all: AtomicBool,
}

/// The limits' worth of temp files a run may map for rows its reader has not asked for.
const DISK: u64 = 4;

impl Run {
    pub fn new(limit: u64) -> Arc<Run> {
        Arc::new(Run { limit, past: AtomicU64::new(0), probe: false, cut: AtomicBool::new(false), all: AtomicBool::new(false) }) // alloc: Cold
    }

    pub fn probe(limit: u64) -> Arc<Run> {
        Arc::new(Run { limit, past: AtomicU64::new(0), probe: true, cut: AtomicBool::new(false), all: AtomicBool::new(false) }) // alloc: Cold
    }

    /// The run entered next takes every row left, or not.
    pub fn reads_all(&self, all: bool) {
        self.all.store(all, Ordering::Release);
    }

    /// An error ended a union of this probe.
    pub fn was_cut(&self) -> bool {
        self.cut.load(Ordering::Acquire)
    }
}

const ON: u8 = 1;
const MET: u8 = 2;
/// The next generation's term is not run (`end_next`).
const END: u8 = 4;

/// Per ledger account: `ON` while a run is entered on it, `MET` once that run met its limit.
static STATE: [AtomicU8; memledger::ACCOUNT_SLOTS] = [const { AtomicU8::new(0) }; memledger::ACCOUNT_SLOTS];
/// The runs entered now, by account (locked only under `ON`: at a draw past the grant, never per row).
static RUNS: pgsync::Mutex<Vec<(u32, Arc<Run>)>> = pgsync::Mutex::new(Vec::new()); // alloc: Cold

fn runs() -> pgsync::MutexGuard<'static, Vec<(u32, Arc<Run>)>> {
    RUNS.lock().unwrap_or_else(|e| e.into_inner())
}

fn state() -> &'static AtomicU8 {
    &STATE[(memledger::current().0 as usize).min(memledger::ACCOUNT_SLOTS - 1)]
}

fn current() -> Option<Arc<Run>> {
    if state().load(Ordering::Acquire) & ON == 0 {
        return None;
    }
    let a = memledger::current().0;
    runs().iter().rev().find(|(i, _)| *i == a).map(|(_, r)| r.clone())
}

/// `run` entered on the calling leader's account, the one it nests in put back at the drop.
pub struct Scope {
    acct: u32,
    outer: u8,
}

impl Scope {
    pub fn enter(run: &Arc<Run>) -> Scope {
        let acct = memledger::current().0;
        runs().push((acct, run.clone())); // alloc: Cold
        Scope { acct, outer: state().swap(ON, Ordering::AcqRel) }
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        let mut all = runs();
        if let Some(i) = all.iter().rposition(|(a, _)| *a == self.acct) {
            all.remove(i); // in order: an account's last entered is its current
        }
        drop(all);
        STATE[(self.acct as usize).min(memledger::ACCOUNT_SLOTS - 1)].store(self.outer, Ordering::Release);
    }
}

/// The run entered on the calling thread's account met its limit.
pub fn met() -> bool {
    state().load(Ordering::Acquire) & MET != 0
}

/// In a probe, a union's term error is its end: the caller drops the error and calls `end_next` at its next generation.
pub fn cut() -> bool {
    let probe = current().filter(|r| r.probe);
    if let Some(r) = &probe {
        r.cut.store(true, Ordering::Release);
    }
    probe.is_some()
}

/// The term set the calling thread runs next is a cut union's: it adds no row.
pub fn end_next() {
    state().fetch_or(END, Ordering::AcqRel);
}

pub fn take_end() -> bool {
    let s = state();
    s.load(Ordering::Acquire) & END != 0 && s.fetch_and(!END, Ordering::AcqRel) & END != 0
}

/// Whether the entered run may take `bytes` more past its grant (asked before a draw that may be refused).
pub(crate) fn fits(bytes: u64) -> bool {
    let fits = current().is_none_or(|r| r.past.load(Ordering::Acquire).saturating_add(bytes) <= r.limit);
    if !fits {
        state().fetch_or(MET, Ordering::AcqRel);
    }
    fits
}

/// Whether a temp file of `bytes` more takes the entered run past its bound on disk.
pub fn past_disk(bytes: u64) -> bool {
    current().is_some_and(|r| !r.all.load(Ordering::Acquire) && r.past.load(Ordering::Acquire).saturating_add(bytes) > r.limit.saturating_mul(DISK))
}

/// The refusal's message of what a run ahead outgrew (exec generation.rs `outgrew`).
pub const OUTGROWN: &str = "what a cursor read ahead of its reader outgrew its bound";

/// Bytes counted on a run until they are given back, on whichever thread.
#[derive(Debug)]
pub(crate) struct Taken(Arc<Run>, u64);

impl Taken {
    /// `more` (the same run's: one statement's) held with these.
    pub(crate) fn join(&mut self, mut more: Taken) {
        if Arc::ptr_eq(&self.0, &more.0) {
            self.1 += core::mem::take(&mut more.1);
        }
    }

    /// Cut to `to` bytes (the rest given back).
    pub(crate) fn cut(&mut self, to: u64) {
        if self.1 > to {
            self.0.past.fetch_sub(self.1 - to, Ordering::AcqRel);
            self.1 = to;
        }
    }
}

impl Drop for Taken {
    fn drop(&mut self) {
        self.cut(0);
    }
}

/// `bytes` taken past the grant, refusable or not: every such road counts here. `None` with no run entered.
pub(crate) fn take(bytes: u64) -> Option<Taken> {
    let run = current()?;
    if run.past.fetch_add(bytes, Ordering::AcqRel).saturating_add(bytes) > run.limit {
        state().fetch_or(MET, Ordering::AcqRel);
    }
    Some(Taken(run, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::grant::{Held, Overdraw, POOL};

    const MIB: u64 = 1 << 20;

    /// `f` on a thread bound to its own ledger account: no other test's draws are on it.
    fn as_backend(procno: u32, f: impl FnOnce() + Send + 'static) {
        std::thread::spawn(move || {
            memledger::bind_backend(procno, 0);
            f()
        })
        .join()
        .unwrap();
    }

    #[test]
    fn a_run_bounds_its_own_draws_alone() {
        as_backend(3990, || {
            assert!(fits(u64::MAX) && take(MIB).is_none() && !met(), "no run, no bound");
            let (outer, inner) = (Run::new(4 * MIB), Run::new(8 * MIB));
            let scope = Scope::enter(&outer);
            let mut held = take(3 * MIB);
            assert!(fits(MIB) && !met());
            assert!(!fits(2 * MIB) && met(), "a refused draw is told");
            {
                let _nested = Scope::enter(&inner);
                assert!(!met() && fits(8 * MIB), "the nested run counts from nothing");
            }
            assert!(met(), "the outer run met its own");
            drop(scope);
            assert!(!met() && fits(u64::MAX));
            // a suspended portal's stores still count at its next fetch, and what they give back does not
            let _next = Scope::enter(&outer);
            assert!(!met() && !fits(2 * MIB));
            held.as_mut().unwrap().cut(MIB);
            assert!(fits(3 * MIB));
            drop(held);
            assert!(fits(4 * MIB));
        });
    }

    #[test]
    fn a_store_on_disk_is_bounded_for_a_reader_that_may_stop() {
        as_backend(3985, || {
            assert!(!past_disk(u64::MAX), "no run entered");
            let run = Run::new(MIB);
            let _scope = Scope::enter(&run);
            let held = take(MIB).unwrap();
            assert!(!past_disk(3 * MIB) && past_disk(3 * MIB + 1));
            run.reads_all(true);
            assert!(!past_disk(64 * MIB), "a reader of every row takes what PostgreSQL's store does");
            drop(held);
        });
    }

    #[test]
    fn a_probe_alone_ends_a_union_at_its_error() {
        as_backend(3986, || {
            assert!(!cut() && !take_end());
            let run = Run::new(MIB);
            {
                let _scope = Scope::enter(&run);
                assert!(!cut(), "a run that serves rows keeps the error");
            }
            let probe = Run::probe(MIB);
            let _scope = Scope::enter(&probe);
            assert!(!probe.was_cut() && cut() && probe.was_cut());
            end_next();
            assert!(take_end() && !take_end(), "one term set");
        });
    }

    /// The roads that refuse nothing: an overdraft, a hosted build's, and a worker's on another thread.
    #[test]
    fn a_draw_never_refused_meets_the_limit_too() {
        for (n, worker, site) in [(3987, false, Overdraw::Seen), (3988, false, Overdraw::Scratch), (3989, true, Overdraw::Seen)] {
            as_backend(n, move || {
                let run = Run::new(4 * MIB);
                let _scope = Scope::enter(&run);
                let counted = run.clone();
                let draw = move || {
                    let held: Held = match site {
                        Overdraw::Scratch => POOL.overdraw_pool(5 * MIB, site),
                        _ => POOL.overdraw(5 * MIB, None, site),
                    };
                    assert_eq!(counted.past.load(Ordering::Acquire), 5 * MIB);
                    drop(held);
                    assert_eq!(counted.past.load(Ordering::Acquire), 0, "given back");
                };
                if worker {
                    let leader = memledger::current();
                    std::thread::spawn(move || {
                        let _claim = memledger::charge::enter_as(memledger::charge::context_of(leader).0); // as hosts worker_arm.rs arms a claim
                        draw()
                    })
                    .join()
                    .unwrap();
                } else {
                    draw();
                }
                assert!(met(), "the leader is told ({site:?}, worker {worker})");
            });
        }
    }
}
