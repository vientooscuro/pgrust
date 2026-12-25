//! The LIMIT / OFFSET above a row lock whose EvalPlanQual the runner makes (the `LockLimit` proto, lowerv4
//! ops/limit/lower.rs). PostgreSQL's ExecLimit counts the row ExecLockRows hands on after EvalPlanQual like any other. The
//! recheck node sends that row itself, past the stopped node's Limit, so the runner counts it here, in the stopped node's
//! words: the resumed call reads them first, and a count now reached ends it before the next row is locked.
use gravity_program::protos::{LimitWords, OFFSET_PASSED};

use super::{Entry, Exec};
use crate::mem::region::{frame_word, set_frame_word};
use crate::node::Node;

/// The counts of a stopped node's Limit (`Exec::limit_count`), put back once the row is counted (`Exec::keep_limit`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LimitCount {
    words: LimitWords,
    emitted: u64,
    skipped: u64,
    offset: u64,
}

impl LimitCount {
    /// ExecLimit over one more row: whether it goes on, past the OFFSET.
    pub fn takes(&mut self) -> bool {
        let on = self.skipped >= self.offset;
        match on {
            true => self.emitted += 1,
            false => self.skipped += 1,
        }
        on
    }
}

impl Entry {
    /// The pipeline the last recheck stop came from.
    pub fn stopped_pipeline(&self) -> usize {
        self.recheck_pipeline
    }
}

impl Exec {
    /// The counts of the LIMIT / OFFSET above the lock of pipeline `stopped`, `None` where the runner counts none.
    pub fn limit_count(&self, stopped: usize) -> Option<LimitCount> {
        let words = limit_words(&self.node, stopped)?;
        let read = |w: u16| frame_word(&self.node, w).unwrap_or(0);
        let (skipped, offset) = words.offset.map_or((0, 0), |o| (read(o.skipped), read(o.value)));
        Some(LimitCount { words, emitted: read(words.emitted), skipped, offset })
    }

    pub fn keep_limit(&self, c: &LimitCount) {
        set_frame_word(&self.node, c.words.emitted, c.emitted);
        if let Some(o) = c.words.offset {
            set_frame_word(&self.node, o.skipped, c.skipped);
        }
    }
}

/// Whether recheck node `node`'s LIMIT / OFFSET above the lock of pipeline `stopped` passes every row (`on`: for the
/// recheck's call; off before the node serves anything else). An Append's arms share its count, which only the union's
/// first open clears: an earlier recheck's row is taken off it here.
pub(super) fn pass_offset(node: &Node, stopped: usize, on: bool) {
    let Some(w) = limit_words(node, stopped) else { return };
    set_frame_word(node, w.emitted, 0);
    if let Some(o) = w.offset {
        set_frame_word(node, o.skipped, 0);
        set_frame_word(node, o.pass, if on { OFFSET_PASSED } else { 0 });
    }
}

fn limit_words(node: &Node, stopped: usize) -> Option<LimitWords> {
    let protos = node.program().v4.as_ref().map_or(&[][..], |d| &d.protos[..]);
    protos.iter().filter(|p| usize::from(p.pipeline) == stopped).find_map(|p| p.limit_words())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rechecked_row_is_skipped_by_the_offset_then_counted() {
        let words = LimitWords { emitted: 0, offset: None };
        let mut c = LimitCount { words, emitted: 3, skipped: 1, offset: 2 };
        assert!(!c.takes(), "the second of OFFSET 2");
        assert_eq!((c.emitted, c.skipped), (3, 2));
        assert!(c.takes());
        assert_eq!((c.emitted, c.skipped), (4, 2));
    }
}
