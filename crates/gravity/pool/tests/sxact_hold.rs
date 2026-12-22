//! A section's leader holds its serializable transaction (predicate_seams `SxactHold`) exactly while claims may read it: a
//! long READ ONLY transaction found safe between two sections gives its predicate locks back, as PostgreSQL's does.

use std::sync::Arc;

use gravity_driver::{ClaimOrder, Error};
use gravity_parallel::{BlockRange, ClaimSize, Job, MorselSource, Pool};
use gravity_pool::{Ambient, RuntimePool};
use predicate_seams::sxact_held;
use runtime::{Runtime, RuntimeConfig, WorkerPool};

#[test]
fn a_leader_holds_its_sxact_while_its_section_runs() {
    let rt = Runtime::new(RuntimeConfig::new(3));
    let workers = WorkerPool::spawn_std(Arc::clone(&rt)).expect("pool threads");
    let pool = RuntimePool::new(Arc::clone(&rt), Ambient::HARNESS);
    assert!(!sxact_held());

    for fails in [false, true] {
        let claims = BlockRange::new(16, ClaimSize::Fixed(1));
        let order = ClaimOrder::new(6, 3, claims.first_live_at(0));
        let job: Box<Job<'_>> = Box::new(|_ordinal, _range| if fails { Err(Error::host("sxact_hold fixture")) } else { Ok(()) });
        let (mut rounds, mut held, mut emitted) = (0, 0, Vec::new());
        let r = {
            let mut lead = || {
                rounds += 1;
                held += sxact_held() as u32;
                order.ready(&|u| claims.first_live_at(u), &mut emitted);
            };
            pool.run_leading(3, &claims, &job, &mut lead, &order)
        };
        assert_eq!(r.is_err(), fails);
        assert!(rounds > 0 && held == rounds, "held in {held} of the leader's {rounds} rounds");
        assert!(!sxact_held(), "given back at the section's end (failed: {fails})");
    }

    pool.spawn(Box::new(|| ()));
    assert!(!sxact_held(), "a background job holds nothing");
    workers.shutdown();
}
