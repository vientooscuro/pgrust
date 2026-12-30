//! Op 14 (JOIN's deferred build error, main 09-24): the spill table's held errors, one per slot; every raise returns a copy and stashes the host payload again on the raising thread
//! (two probes on two threads each raise the same error, as PG's participants may); a clear (every exit path) drops it
//! unraised. One test: it registers the process-wide hooks.

use std::sync::atomic::{AtomicUsize, Ordering};

use gravity_driver::{Error, HeldError, HeldHooks, SpillTable, HELD_HOOKS};

static TAKEN: AtomicUsize = AtomicUsize::new(0);
static RESTASHED: AtomicUsize = AtomicUsize::new(0);

fn take() -> Option<Box<dyn std::any::Any + Send + Sync>> {
    TAKEN.fetch_add(1, Ordering::Relaxed);
    Some(Box::new(String::from("division by zero")))
}

fn restash(p: &(dyn std::any::Any + Send + Sync)) {
    assert_eq!(p.downcast_ref::<String>().map(String::as_str), Some("division by zero"), "the payload held");
    RESTASHED.fetch_add(1, Ordering::Relaxed);
}

#[test]
fn a_held_error_is_raised_by_every_participant_and_dropped_unraised_at_the_clear() {
    assert!(HELD_HOOKS.set(HeldHooks { take, restash }).is_ok());
    let mut t = SpillTable::with_slots(2);
    assert_eq!((t.held(), t.raise_held(&[1])), (None, None), "nothing held: a raise answers None");

    let payload = (HELD_HOOKS.get().unwrap().take)();
    t.hold_for(HeldError { err: Error::host("pg"), payload }, 0, Some(1));

    let t_ref = &t;
    let raised: Vec<Option<Error>> = std::thread::scope(|s| {
        let a = s.spawn(|| t_ref.raise_held(&[1]));
        let b = s.spawn(|| t_ref.raise_held(&[1]));
        vec![a.join().unwrap(), b.join().unwrap()]
    });
    assert_eq!(raised, vec![Some(Error::host("pg")), Some(Error::host("pg"))], "each participant raises the same error");
    assert_eq!((TAKEN.load(Ordering::Relaxed), RESTASHED.load(Ordering::Relaxed)), (1, 2), "the payload taken once, stashed again per raise");
    assert_eq!(t.held(), Some(Error::host("pg")), "a raise leaves it for the next raiser");

    t.clear();
    assert_eq!((t.held(), t.raise_held(&[1])), (None, None), "the clear drops it unraised");
    assert_eq!(RESTASHED.load(Ordering::Relaxed), 2);
}

/// Each reader raises the error of the region it reads, the first it probes first; a slot's next life drops its error, and a
/// later error of the slot or the pipeline replaces it.
#[test]
fn a_reader_raises_the_error_of_its_own_slot() {
    let mut t = SpillTable::with_slots(4);
    let hold = |t: &SpillTable, e: &'static str, region: usize, slot: Option<u8>| t.hold_for(HeldError { err: Error::host(e), payload: None }, region, slot);
    hold(&t, "three", 3, Some(3));
    hold(&t, "one", 1, Some(1));
    let raised = |t: &SpillTable, slots: &[u8]| t.raise_held(slots);
    assert_eq!(raised(&t, &[3]), Some(Error::host("three")));
    assert_eq!(raised(&t, &[0, 1, 3]), Some(Error::host("one")), "the first probed that failed");
    assert_eq!(raised(&t, &[2]), Some(Error::host("one")), "no slot of the reader's: the last held");
    hold(&t, "one again", 1, Some(1));
    assert_eq!(raised(&t, &[1]), Some(Error::host("one again")));
    t.begin_life(1);
    assert_eq!(raised(&t, &[1, 3]), Some(Error::host("three")), "slot 1 is produced again: its old error is gone");
    hold(&t, "no slot", 5, None);
    hold(&t, "no slot again", 5, None);
    t.begin_life(3);
    assert_eq!(raised(&t, &[3]), Some(Error::host("no slot again")));
    t.clear();
    assert_eq!(t.held(), None);
}

/// A plan re-armed for a later outer row drops the errors held for its members' regions, and no other.
#[test]
fn a_re_armed_plan_drops_the_errors_held_for_its_members() {
    let t = SpillTable::with_slots(2);
    let hold = |text: &'static str, region: usize, slot: u8| t.hold_for(HeldError { err: Error::host(text), payload: None }, region, Some(slot));
    hold("outside", 1, 0);
    hold("member", 3, 1);
    t.drop_held(&|b| b == 4);
    assert_eq!(t.held(), Some(Error::host("member")), "another plan's re-arm leaves it");
    t.drop_held(&|b| b == 3);
    assert_eq!(t.held(), Some(Error::host("outside")), "the earlier row's error is gone, the other stays");
    hold("member again", 3, 1);
    assert_eq!(t.held(), Some(Error::host("member again")));
    t.drop_held(&|b| b == 3 || b == 1);
    assert_eq!(t.held(), None);
}
