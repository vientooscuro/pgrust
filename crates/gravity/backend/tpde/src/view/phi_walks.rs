use super::{VBlock, filled_in};
use mcx::{Mcx, PgVec};

// One bit per (source, excluded successor) walk. A lane propagates from
// the successors of its source until its target is reached. In particular
// the source is reached only on a cycle that avoids that target.
#[derive(Clone, Copy, Default)]
struct WalkMask {
    blocked: u64,
    reached: u64,
    pending: u64,
    next: u32,
    batch: u32,
}

pub(super) struct PhiWalks<'m> {
    marks: PgVec<'m, WalkMask>,
    batch: u32,
    head: u32,
    tail: u32,
}

impl<'m> PhiWalks<'m> {
    const EMPTY: u32 = u32::MAX;

    pub(super) fn new(m: Mcx<'m>, n: usize) -> Self {
        Self {
            marks: filled_in(m, WalkMask::default(), n),
            batch: 0,
            head: Self::EMPTY,
            tail: Self::EMPTY,
        }
    }

    fn mark(&mut self, b: u32) -> &mut WalkMask {
        let mark = &mut self.marks[b as usize];
        if mark.batch != self.batch {
            *mark = WalkMask {
                batch: self.batch,
                next: Self::EMPTY,
                ..WalkMask::default()
            };
        }
        mark
    }

    #[inline]
    fn enqueue(&mut self, b: u32, lanes: u64) {
        let mark = self.mark(b);
        let fresh = lanes & !(mark.blocked | mark.reached);
        if fresh == 0 {
            return;
        }
        mark.reached |= fresh;
        let queued = mark.pending != 0;
        mark.pending |= fresh;
        if !queued {
            mark.next = Self::EMPTY;
            if self.head == Self::EMPTY {
                self.head = b;
            } else {
                self.marks[self.tail as usize].next = b;
            }
            self.tail = b;
        }
    }

    pub(super) fn walk(&mut self, blocks: &[VBlock<'_>], paths: &[(u32, u32)]) {
        // There cannot be more batches than SSA values.
        self.batch += 1;
        for (i, &(x, target)) in paths.iter().enumerate() {
            let bit = 1u64 << i;
            self.mark(target).blocked |= bit;
            for &s in blocks[x as usize].succs.iter() {
                self.enqueue(s, bit);
            }
        }
        // A block has at most one pending queue entry. Later arrivals
        // propagate only previously unseen lanes, including at loop headers.
        let mut steps = 0usize;
        while self.head != Self::EMPTY {
            let b = self.head as usize;
            let m = &mut self.marks[b];
            self.head = m.next;
            let delta = core::mem::take(&mut m.pending);
            for &s in blocks[b].succs.iter() {
                self.enqueue(s, delta);
            }
            steps += 1;
            if steps % 2048 == 0 {
                crate::stop_point();
            }
        }
    }

    #[inline]
    pub(super) fn reached(&self, b: usize, bit: u64) -> bool {
        let mark = &self.marks[b];
        mark.batch == self.batch && mark.reached & bit != 0
    }
}

#[cfg(test)]
mod phi_regions {
    use super::super::Successors;
    use super::*;
    use core::cell::Cell;

    #[test]
    fn batched_phi_walks_match_target_excluding_dfs() {
        let ctx = mcx::MemoryContext::new("phi regions");
        let m = ctx.mcx();
        // A cycle, an exit, a self-edge, an unreachable component, splits,
        // and reconverging edges where another lane arrives after a dequeue.
        let edges: &[&[u32]] = &[
            &[1, 2],
            &[2, 3],
            &[5, 5],
            &[4],
            &[1, 6],
            &[6],
            &[7, 8],
            &[2],
            &[],
            &[9, 10],
            &[11],
            &[9, 12],
            &[],
        ];
        let blocks: alloc::vec::Vec<_> = edges
            .iter()
            .enumerate()
            .map(|(i, out)| VBlock {
                orig: Some(i as u32),
                phis: PgVec::new_in(m),
                inst_begin: 0,
                inst_end: 0,
                succs: {
                    let mut targets = Successors::new(out.len(), m);
                    for &t in *out { targets.push(t); }
                    targets
                },
                layout_succs: Successors::new(0, m),
                info: Cell::new(0),
                info2: Cell::new(0),
            })
            .collect();
        let n = blocks.len();
        let mut batched = PhiWalks::new(m, n);
        let paths: alloc::vec::Vec<_> = (0..n * n).map(|i| ((i % n) as u32, (i / n) as u32)).collect();
        for group in paths.chunks(64) {
            batched.walk(&blocks, group);
            for (i, &(source, target)) in group.iter().enumerate() {
                let mut seen = alloc::vec![false; n];
                let mut todo = edges[source as usize].to_vec();
                while let Some(b) = todo.pop() {
                    if b == target || seen[b as usize] {
                        continue;
                    }
                    seen[b as usize] = true;
                    todo.extend_from_slice(edges[b as usize]);
                }
                for (b, expected) in seen.into_iter().enumerate() {
                    assert_eq!(
                        batched.reached(b, 1 << i),
                        expected,
                        "from {source}, avoiding {target}, to {b}"
                    );
                }
            }
        }
    }
}
