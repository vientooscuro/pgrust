//! What a run reads ahead of a reader that may stop early (exec admit/entry `QueryDesc::ahead`) takes past its grant, and
//! the end it puts to a recursion that never ends. While a run's `Scope` is held, those bytes are counted on the `Run`
//! (`take`): the leader's draws, its workers' (their thread's account is the leader's), the overdrafts no road refuses and
//! the temp files mapped in a refused draw's place. Past the limit:
//! - a draw that may be refused is (`fits`): a breaker spills, a store goes on in a mapped temp file. What reads a finite
//!   input runs to its end there, held by temp_file_limit alone (53400), as PostgreSQL's tuplestore is;
//! - a recursive union, whose input may have no end, ends (`met`): at its next generation, or its seen set's next growth.
use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;

/// One statement's count, kept over its runs (a suspended portal keeps its stores).
#[derive(Debug)]
pub struct Run {
    limit: u64,
    past: AtomicU64,
}

impl Run {
    pub fn new(limit: u64) -> Arc<Run> {
        Arc::new(Run { limit, past: AtomicU64::new(0) }) // alloc: Cold
    }
}

const ON: u8 = 1;
const MET: u8 = 2;

/// Per ledger account: `ON` while a run is entered on it, `MET` once that run met its limit.
static STATE: [AtomicU8; memledger::ACCOUNT_SLOTS] = [const { AtomicU8::new(0) }; memledger::ACCOUNT_SLOTS];
/// The runs entered now, by account (locked only under `ON`: at a draw past the grant, never per row).
static RUNS: pgsync::Mutex<Vec<(u32, Arc<Run>)>> = pgsync::Mutex::new(Vec::new());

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

/// Whether the entered run may take `bytes` more past its grant (asked before a draw that may be refused).
pub(crate) fn fits(bytes: u64) -> bool {
    let fits = current().is_none_or(|r| r.past.load(Ordering::Acquire).saturating_add(bytes) <= r.limit);
    if !fits {
        state().fetch_or(MET, Ordering::AcqRel);
    }
    fits
}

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
