//! The columnar catalog's load dropped before its run (a pool that ends): the server's start does not wait for it, and the
//! first serve may hand it over once more. One test in its own binary: the load is process-wide
//! state (its kick, its end and its second try are statics), so another test here would find it spent.
use gravity_hosts::ops::scan::pgrc::prime;

#[test]
fn a_load_dropped_before_its_run_ends_the_wait() {
    let (kicked, was_kicked) = std::sync::mpsc::channel();
    let (done, wait) = std::sync::mpsc::channel();
    // the job is dropped once the wait is on
    std::thread::spawn(move || {
        assert!(prime::kick_off(&|job| {
            let kicked = kicked.clone();
            std::thread::spawn(move || {
                kicked.send(()).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(50));
                drop(job);
            });
            true
        }));
    });
    was_kicked.recv().unwrap();
    std::thread::spawn(move || done.send(prime::wait_done()));
    assert!(wait.recv_timeout(std::time::Duration::from_secs(30)).is_ok(), "the wait ends");
    assert_eq!(prime::report().expect("it is over").errors, 1);
    // `wait_done` may answer before the second kick is let in
    let refused = |job: Box<dyn FnOnce() + Send>| {
        drop(job);
        false
    };
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert!(!prime::kick_off(&refused));
    assert_eq!(prime::report().unwrap().errors, 2, "handed over once more");
    assert!(!prime::kick_off(&refused));
    assert_eq!(prime::report().unwrap().errors, 2, "and no more");
}
