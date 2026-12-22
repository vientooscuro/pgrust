//! An ask its statement's grant cannot hold leaves the parked region in the depot, for the road past the grant to take
//! warm. It was taken, refused its charge and dropped, so a statement whose last breaker opened past its grant mapped and
//! faulted a fresh region every run. A parked
//! region warm past its slot's start is charged its start there and the rest past it. One test: the depot is process-wide.

use gravity_driver::mem::region::{commit_witness, laid_witness};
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

    // a slot that starts small, grown in place by its run and parked with its grown pages
    let (start, share, reserve) = (2 * MIB as usize, 4 * MIB as usize, 8 * MIB as usize);
    let mut r = laid_witness(start, reserve, share, &stmt).expect("a fresh reservation");
    let at = r.as_ptr();
    commit_witness(&mut r, 6 * MIB as usize).expect("grown in place");
    REGIONS.put(r);
    let (left, grown, held) = (stmt.left(), stmt.grown(), POOL.held());
    let warm = laid_witness(start, reserve, share, &stmt).expect("the warm region");
    assert_eq!((warm.as_ptr(), warm.len() as u64), (at, 8 * MIB), "taken back whole");
    assert_eq!(left - stmt.left(), 2 * MIB, "the grant holds the start admission counted");
    assert_eq!(stmt.grown() - grown, 6 * MIB, "the rest is growth past it");
    REGIONS.put(warm);
    assert_eq!(POOL.held() - held, 6 * MIB - start as u64, "the growth, less the hold its first parking left");

    // opened again and again under a cap on the statement's part of the pool: it never holds more than once its length
    stmt.set_pool_fraction(16_000); // of 1 GiB: 16 MiB, past the 8 MiB it reserves
    for _ in 0..16 {
        let warm = laid_witness(start, reserve, share, &stmt).expect("the warm region");
        assert_eq!((warm.as_ptr(), warm.len() as u64), (at, 8 * MIB), "never refused for what it gave back");
        REGIONS.put(warm);
    }
    REGIONS.trim();
}
