//! The bound on what a run reads ahead of a reader that may stop early (exec admit/entry `QueryDesc::ahead`): a statement
//! that never ends would fill a store nobody asked for, out of the pool all sessions share. While a `Scope` is held, the
//! statement's draws past its grant on this thread stop at `limit` bytes (`Reservation::grow_fits`), and `met` tells it: a
//! breaker that spills goes on, a store that cannot fails, and a recursive union ends at its next generation.
use core::cell::Cell;

thread_local! {
    static LIMIT: Cell<u64> = const { Cell::new(0) };
    static MET: Cell<bool> = const { Cell::new(false) };
}

pub struct Scope(u64, bool);

impl Scope {
    pub fn enter(limit: u64) -> Scope {
        Scope(LIMIT.replace(limit), MET.replace(false))
    }
}

impl Drop for Scope {
    fn drop(&mut self) {
        LIMIT.set(self.0);
        MET.set(self.1);
    }
}

/// A draw was refused at the limit since the scope began.
pub fn met() -> bool {
    MET.get()
}

/// Whether a statement holding `past` bytes past its grant keeps the limit.
pub(crate) fn fits(past: u64) -> bool {
    let limit = LIMIT.get();
    let fits = limit == 0 || past <= limit;
    if !fits {
        MET.set(true);
    }
    fits
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scope_bounds_its_own_draws_alone() {
        assert!(fits(u64::MAX) && !met(), "no scope, no bound");
        let outer = Scope::enter(100);
        assert!(fits(100) && !met());
        assert!(!fits(101) && met());
        {
            let _inner = Scope::enter(1000);
            assert!(!met() && fits(101) && !met());
        }
        assert!(met(), "the outer run met its own");
        drop(outer);
        assert!(!met() && fits(u64::MAX));
    }
}
