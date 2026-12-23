//! Reads made while this thread's views are ahead of the messages it has processed (`Deps::settle`): its own binary, as a
//! sender's mark (l2cache `Sending`) is process-wide.
use std::sync::mpsc::channel;

use gravity_deps::{note_cat, recording, replay, Held};
use l2cache::Domain::Cat;

const CACHE: i32 = 61;

#[test]
fn a_read_ahead_of_its_message_is_never_shared_and_holds_until_the_views_move() {
    let db = init_small::globals::MyDatabaseId();
    let row = 0x0BAD_3001u32;
    let commit = move || l2cache::invalidate_key(Cat(CACHE), l2cache::cat_key(CACHE, db, row));
    let ((), before) = recording(|| note_cat(CACHE, row));
    assert!(before.current() && before.committed_stamp().is_some());

    // A committer stands between its bump and the queue, and another message of the cache reaches this thread.
    let (stands, bumped) = channel();
    let (queue, queued) = channel::<()>();
    let committer = std::thread::spawn(move || {
        let sending = l2cache::sending();
        commit();
        stands.send(()).unwrap();
        queued.recv().unwrap();
        drop(sending);
    });
    bumped.recv().unwrap();
    assert!(l2cache::sync_view(Cat(CACHE)));
    let ((), ahead) = recording(|| note_cat(CACHE, row));
    let ((), memo) = Held::fill(|| note_cat(CACHE, row));
    let ((), of_memo) = recording(|| assert!(memo.holds()));
    let ((), merged) = recording(|| replay(&ahead));
    for d in [&ahead, memo.deps(), &of_memo, &merged] {
        assert!(!d.lagged() && d.current(), "what this thread's caches hold");
        assert_eq!(d.committed_stamp(), None, "the row read may be the old one");
    }
    queue.send(()).unwrap();
    committer.join().unwrap();

    // The message is processed: it moves no generation this thread does not know.
    assert!(!l2cache::sync_view(Cat(CACHE)));
    assert!(!ahead.current() && !of_memo.current() && !merged.current() && !memo.holds());
    assert_eq!(ahead.moved().as_deref(), Some("a read ahead of the messages processed"));
    let ((), after) = recording(|| note_cat(CACHE, row));
    assert!(after.current() && after.committed_stamp().is_some());

    // A message processed between two reads of one recording, and two recordings of different views in a third.
    let ((), across) = recording(|| {
        note_cat(CACHE, row);
        l2cache::sync_view(Cat(CACHE));
        note_cat(CACHE, row + 1);
    });
    assert!(across.current() && across.committed_stamp().is_none());
    l2cache::sync_view(Cat(CACHE));
    let ((), later) = recording(|| {
        note_cat(CACHE, row);
        l2cache::sync_view(Cat(CACHE));
    });
    let mut both = across.clone();
    both.absorb(&later);
    assert!(both.lagged() && !both.current());
    let ((), nothing) = recording(|| _ = l2cache::sync_view(Cat(CACHE)));
    l2cache::sync_view(Cat(CACHE));
    assert!(nothing.current(), "nothing was read");
}
