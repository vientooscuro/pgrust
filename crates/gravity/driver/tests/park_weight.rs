//! What a park says it holds against what the session's account gives back for it: Nodes of different weights, some of
//! them out for a run, and a nested level's park beside the outer one. The limits stand on that number.

use gravity_driver_rig as common;

use std::sync::Arc;

use common::*;
use gravity_abi::{Datum, ScanPos};
use gravity_driver::mem::root::Root;
use gravity_driver::{box_source, ArenaBox, ArenaRef, BindingRef, Cursor, Derive, Locker, Node, Park, Result, Source, SourceBox, Window, Writer};
use gravity_program::{Generation, Handle, PlanKey, SiteDesc, WritePlan};
use mempolicy::consts::{get, K};

/// A source with a scratch of two contexts, as the hosts': `kept` bytes of the Node's life in one, a run's in the other.
struct Scratch {
    cur: Cursor,
    node: Root,
    exec: Root,
}

impl Source for Scratch {
    fn bind(&mut self, _b: &BindingRef<'_>) -> Result<()> {
        Ok(())
    }

    /// A run's allocations: `keys[0]` bytes.
    fn seek(&mut self, keys: &[Datum], _keys_null: &[u8]) -> Result<()> {
        self.exec.reset();
        self.exec.mcx().alloc_bytes(keys[0] as usize).unwrap();
        Ok(())
    }

    fn window(&mut self, _w: &mut Window<'_>) -> Result<u32> {
        Ok(0)
    }

    fn lanes_hint(&self) -> usize {
        1
    }

    fn cursor(&self) -> &Cursor {
        &self.cur
    }

    fn cursor_mut(&mut self) -> &mut Cursor {
        &mut self.cur
    }

    fn refetch(&mut self, _values: &mut [Datum], _isnull: &mut [u8]) -> Result<bool> {
        Ok(false)
    }

    fn substitute(&mut self, _pos: ScanPos) {}

    fn unbind(&mut self) {}

    fn park(&mut self) {
        self.exec.reset();
    }

    fn rest(&mut self) {
        self.node.rest();
        self.exec.rest();
    }

    fn context_bytes(&self) -> usize {
        self.node.held_bytes() + self.exec.held_bytes()
    }
}

struct ScratchDerive {
    kept: usize,
}

impl Derive for ScratchDerive {
    fn size_hint(&self, _desc: &SiteDesc) -> usize {
        core::mem::size_of::<Scratch>()
    }

    fn derive_source(&mut self, _desc: &SiteDesc, a: ArenaRef) -> SourceBox {
        let s = Scratch { cur: Cursor::new(), node: Root::bump("TestNode").rested(), exec: Root::bump("TestExec").rested() };
        if self.kept != 0 {
            s.node.mcx().alloc_bytes(self.kept).unwrap();
        }
        box_source(s, a)
    }

    fn writer_size_hint(&self) -> usize {
        0
    }

    fn derive_writer(&mut self, _plan: &WritePlan, _a: ArenaRef) -> ArenaBox<dyn Writer> {
        unreachable!()
    }

    fn locker_size_hint(&self) -> usize {
        0
    }

    fn derive_locker(&mut self, _plan: &WritePlan, _a: ArenaRef) -> ArenaBox<dyn Locker> {
        unreachable!()
    }
}

/// Statement `k`: its program's rows (the arena's weight) and what its source keeps differ from its neighbours'.
fn build(k: u64) -> Box<Node> {
    let rows = 64usize << (2 * (k % 5));
    let kept = [0, 200, 9_000, 0, 40_000, 1_500, 120_000][(k % 7) as usize];
    Box::new(Node::build(Arc::new(p_rows(rows)), &mut ScratchDerive { kept }))
}

fn key(k: u64) -> PlanKey {
    PlanKey { handle: Handle(0x9000 + k), generation: Generation(1) }
}

/// One run of statement `k`: its Node taken or built, its source given a run's bytes.
fn start(park: &mut Park, k: u64) -> Box<Node> {
    let rows = 64usize << (2 * (k % 5));
    let mut n = park.take(key(k), p_rows(rows).key).unwrap_or_else(|| build(k));
    let run = 100 + 7_000 * (k % 4);
    n.source_mut(0).expect("a source").seek(&[run as Datum], &[0]).unwrap();
    n
}

#[test]
fn the_parks_count_is_what_the_account_gives_back() {
    std::thread::spawn(|| {
        memledger::bind_backend(3990, 9990);
        let limit = get(K::SessionNodesBytes) as usize;
        let heaviest = (0..35).map(|k| { let n = build(k); let b = n.bytes(); n.teardown(); b }).max().unwrap();
        let (mut outer, mut inner) = (Park::with_bytes(256, usize::MAX), Park::with_bytes(256, usize::MAX));
        let base = memledger::net_now();
        let agrees = |counted: usize, at: &str| {
            let real = memledger::net_now() - base;
            assert!((counted as i64 - real).abs() * 10 <= real, "{at}: counted {counted}, the account holds {real}");
        };
        // held open over other statements' runs, as cursors
        let mut open: Vec<(u64, Box<Node>)> = Vec::new();
        let (mut full, mut x) = (0, 0x9e37_79b9_7f4a_7c15u64);
        for step in 0..1_500u64 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            // some statements hot, the rest once in a long while
            let k = if x % 3 == 0 { x / 3 % 12 } else { x / 3 % 600 };
            let n = start(&mut outer, k);
            // its functions' statements, on the level below, while it runs
            for j in 0..x / 7 % 3 {
                let k = x / 11 % 300 + j;
                let m = start(&mut inner, k);
                inner.put(key(k), m);
            }
            if open.len() < 6 && x / 13 % 5 == 0 {
                open.push((k, n));
            } else {
                outer.put(key(k), n);
            }
            if x / 17 % 9 == 0 && !open.is_empty() {
                let (k, n) = open.remove((x / 19) as usize % open.len());
                outer.put(key(k), n);
            }
            for p in [&outer, &inner] {
                assert!(p.len() <= mempolicy::keep::SESSION_NEWEST || p.bytes() <= limit, "step {step}: {} in {}", p.bytes(), p.len());
                full += usize::from(p.bytes() + heaviest > limit);
            }
            if step % 50 == 49 {
                let out = open.iter().map(|(_, n)| n.bytes()).sum::<usize>();
                agrees(outer.bytes() + inner.bytes() + out, &format!("step {step}, {} open", open.len()));
            }
        }
        assert!(full > 1_000 && outer.evictions() > 100 && inner.evictions() > 100, "both at their limit: {full}, {}, {}", outer.evictions(), inner.evictions());
        for (k, n) in open.drain(..) {
            outer.put(key(k), n);
        }
        agrees(outer.bytes() + inner.bytes(), "all parked");
        inner.clear();
        agrees(outer.bytes(), "the nested level ended");
        outer.clear();
        let left = memledger::net_now() - base;
        assert!(left.unsigned_abs() < 64 << 10, "{left} bytes left behind by empty parks");
        memledger::unbind_backend();
    })
    .join()
    .unwrap();
}
