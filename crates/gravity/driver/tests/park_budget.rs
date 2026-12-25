//! What the sessions' parks hold together, a process-wide count: it is their sum whatever ends them, and past its budget each
//! session goes down to its least share at its own next put, no other's Nodes touched. One test: the count is the process's.

use gravity_driver_rig as common;

use std::sync::{Arc, Barrier};

use common::*;
use gravity_driver::park::nodes_held;
use gravity_driver::{Node, Park};
use gravity_program::{Generation, Handle, PlanKey, Program};
use mempolicy::consts::{set, K};

const LEAST: usize = 1 << 20;
const MOST: usize = 4 << 20;
const BUDGET: usize = 10 << 20;
/// How far a park may be from what the process counts of it.
const STEP: usize = 64 << 10;

fn key(k: usize) -> PlanKey {
    PlanKey { handle: Handle(0xa000 + k as u64), generation: Generation(1) }
}

/// `n` statements run in turn, each taking its Node or building it.
fn run(park: &mut Park, program: &Arc<Program>, n: usize, rounds: usize) {
    for k in (0..rounds).flat_map(|_| 0..n) {
        let node = park.take(key(k), program.key);
        let node = node.unwrap_or_else(|| Box::new(Node::build(program.clone(), &mut FakeDerive::ranges(RangeTable::new(24, 10)))));
        park.put(key(k), node);
    }
}

#[test]
fn the_parks_share_a_budget_and_their_count_never_drifts() {
    set(K::SessionNodesBytes, LEAST as u64);
    set(K::SessionNodesMost, MOST as u64);
    set(K::NodesBudget, BUDGET as u64);
    let program = Arc::new(p_rows(4 << 10));
    assert_eq!(nodes_held(), 0);

    // Alone, a session goes to its most; idle, it keeps that while the budget is half free, else goes to its least.
    let mut one = Park::with_bytes(512, usize::MAX);
    run(&mut one, &program, 1, 1);
    let b = one.bytes();
    let n = MOST / b + 20;
    assert!(n < 512 && b * (mempolicy::keep::SESSION_NEWEST + 1) < LEAST, "{b} bytes a Node");
    run(&mut one, &program, n, 2);
    assert!(one.bytes() <= MOST && one.bytes() + b > MOST, "{} of {MOST}", one.bytes());
    assert!(nodes_held().abs_diff(one.bytes() as u64) < STEP as u64);
    let was = one.bytes();
    one.trim_idle();
    assert_eq!(one.bytes(), was);
    set(K::NodesBudget, MOST as u64);
    one.trim_idle();
    set(K::NodesBudget, BUDGET as u64);
    assert!(one.bytes() <= LEAST && one.bytes() + b > LEAST);
    assert_eq!(nodes_held(), one.bytes() as u64);
    // Dropped Nodes are taken off the count.
    (0..n).for_each(|k| { one.drop_for(key(k).handle); });
    assert!(one.is_empty() && nodes_held() < STEP as u64);
    drop(one);
    assert_eq!(nodes_held(), 0);

    // Eight at once, ended in each way a session ends.
    const SESSIONS: usize = 8;
    let at = Arc::new(Barrier::new(SESSIONS + 1));
    let (tell, told) = std::sync::mpsc::channel();
    let sessions: Vec<_> = (0..SESSIONS).map(|s| {
        let (at, tell, program) = (at.clone(), tell.clone(), program.clone());
        std::thread::spawn(move || {
            let mut park = Park::with_bytes(512, usize::MAX);
            run(&mut park, &program, n, 6);
            at.wait();
            // every other session is at rest from here: one by one each sees the sum at its own put
            tell.send(park.bytes()).unwrap();
            at.wait();
            match s % 3 {
                0 => drop(park),
                1 => {
                    let _park = park;
                    std::panic::resume_unwind(Box::new("a session's error"));
                }
                // its thread ends without dropping what it held (admit `reentry::release_thread_mappings`)
                _ => {
                    park.untell();
                    std::mem::forget(park);
                }
            }
        })
    }).collect();
    at.wait();
    let bytes: Vec<usize> = (0..SESSIONS).map(|_| told.recv().unwrap()).collect();
    let sum: usize = bytes.iter().sum();
    assert!(nodes_held().abs_diff(sum as u64) < (SESSIONS * STEP) as u64, "counted {}, the parks hold {sum}", nodes_held());
    // those at rest keep what they had, the rest go down to their least and no further
    assert!(sum <= BUDGET + SESSIONS * LEAST, "{sum} of {BUDGET}: {bytes:?}");
    assert!(bytes.iter().all(|&x| x <= MOST) && bytes.iter().any(|&x| x < MOST / 2), "{bytes:?}");
    at.wait();
    let failed = sessions.into_iter().map(|s| s.join().is_err()).filter(|e| *e).count();
    assert_eq!((failed, nodes_held()), (3, 0));
}
