//! An ask its statement's grant cannot hold leaves the parked region in the depot, for the road past the grant to take
//! warm. It was taken, refused its charge and dropped, so a statement whose last breaker opened past its grant mapped and
//! faulted a fresh region every run (every small statement under SERIALIZABLE). One test: the depot is process-wide.

use gravity_driver::{try_region, Error, Grant, POOL, REGIONS};

const MIB: u64 = 1 << 20;

#[test]
fn an_ask_past_the_grant_leaves_the_parked_region() {
    POOL.arm(1024 * MIB);
    REGIONS.trim();
    let r = try_region(2 * MIB as usize).expect("room");
    let at = r.as_ptr();
    REGIONS.put(r);
    let before = REGIONS.stats();
    assert_eq!(before.entries, 1);

    let stmt = POOL.admit(Grant::of(8 * MIB), 1, 1, core::time::Duration::ZERO).expect("admitted");
    let rest = stmt.hold(stmt.left() - MIB).expect("inside the grant");
    for _ in 0..3 {
        assert!(matches!(REGIONS.take(2 * MIB as usize, Some(&stmt)), Err(Error::OutOfMemory { .. })), "past the grant");
        let s = REGIONS.stats();
        assert_eq!((s.entries, s.evictions), (1, before.evictions), "still parked");
        // the road past the grant (`region_past`) asks the depot with no statement
        let warm = REGIONS.take_parked(2 * MIB as usize, None, None).expect("the parked region");
        assert_eq!(warm.as_ptr(), at);
        REGIONS.put(warm);
    }
    // with room in the grant the same ask takes it, charged there
    drop(rest);
    let left = stmt.left();
    let warm = REGIONS.take(2 * MIB as usize, Some(&stmt)).expect("inside the grant");
    assert_eq!((warm.as_ptr(), left - stmt.left()), (at, 2 * MIB));
    drop(warm);
    REGIONS.trim();
}
