//! Whether memory a query thread faults first is advised huge. Under THP defrag `madvise` (the kernel's default) the
//! first fault of a 2 MiB piece in a MADV_HUGEPAGE range reclaims and compacts on the faulting thread; on a fragmented
//! host that is 20-250 ms a fault and most of them fail (fst stand: 95 % of compactions failed, a fresh connection's
//! query threads stalled 0.1-0.8 s a pass in pool faults). So the pool's chunks and the superpages it gives back map
//! with no advice, and a lazy span, a superpage given back and a superpage the claimer prefaults are advised huge only
//! while the host has done no direct compaction or reclaim for `HOLD_MS` (`query_huge`, sampled by the pool's threads
//! from /proc/vmstat); a Cold superpage a take claims unadvised faults in base pages. `PGRUST_POOL_QUERY_THP`: `1` advises as before (chunks, spans and give-backs huge), `0`
//! never, unset by the host.

use crate::os;
use crate::sync::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering::Relaxed};

/// What a range opened read-write is advised (`os::open`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Advice {
    /// MADV_NOHUGEPAGE.
    NoHuge,
    /// None: the kernel's default (no THP under `enabled=madvise`, one only if free under `always`: never a compaction).
    Plain,
    /// Huge while `query_huge`, else `Plain`: a query thread faults it first.
    Query,
    /// MADV_HUGEPAGE.
    Huge,
}

const UNREAD: u8 = 0;
const NEVER: u8 = 1;
const ALWAYS: u8 = 2;
const HOST: u8 = 3;

static MODE: AtomicU8 = AtomicU8::new(UNREAD);
/// The tick (+ 1) the last sample saw the host stall; 0: never.
static STALLED_AT: AtomicU32 = AtomicU32::new(0);
static NEXT_AT: AtomicU32 = AtomicU32::new(0);
/// The host's direct compaction and reclaim count at the last sample (u64::MAX: none yet).
static LAST: AtomicU64 = AtomicU64::new(u64::MAX);

/// An advised superpage is a mapping of its own until its neighbours are advised alike: none past this headroom.
static ROOM: AtomicBool = AtomicBool::new(true);
static SAMPLES: AtomicU32 = AtomicU32::new(0);

const SAMPLE_MS: u32 = 1_000;
const ROOM_EVERY: u32 = 16;
const ROOM_MIN: usize = 8_192;
/// How long after a stall memory a query thread faults stays unadvised.
const HOLD_MS: u32 = 60_000;

fn mode() -> u8 {
    match MODE.load(Relaxed) {
        UNREAD => {
            let m = match os::env_str(c"PGRUST_POOL_QUERY_THP") {
                Some("1") => ALWAYS,
                Some("0") => NEVER,
                _ => HOST,
            };
            MODE.store(m, Relaxed);
            m
        }
        m => m,
    }
}

/// Test seam: 0 = never, 1 = always (as before), 2 = by the host.
#[doc(hidden)]
pub fn set_mode(m: u8) {
    MODE.store(match m {
        0 => NEVER,
        1 => ALWAYS,
        _ => HOST,
    }, Relaxed);
}

/// The chunks' advice at reservation: huge only as before (`ALWAYS`); else each superpage is advised when claimed.
pub(crate) fn chunk_advice() -> Advice {
    if mode() == ALWAYS { Advice::Huge } else { Advice::Plain }
}

/// Whether memory a query thread faults first is advised huge now.
pub(crate) fn query_huge() -> bool {
    match mode() {
        NEVER => false,
        ALWAYS => true,
        _ => quiet(STALLED_AT.load(Relaxed), crate::purger::tick()),
    }
}

/// No stall seen (`at` 0), or the last one `HOLD_MS` or more before `now`.
fn quiet(at: u32, now: u32) -> bool {
    at == 0 || now.wrapping_sub(at - 1) >= HOLD_MS
}

/// The claimer, before it prefaults the Cold superpage at `at`: advised huge while `query_huge` where the chunk was opened
/// without it.
pub(crate) fn advise_superpage(at: usize) {
    if mode() == HOST && ROOM.load(Relaxed) && query_huge() {
        os::advise(at, crate::superpage::SUPER, Advice::Huge);
    }
}

/// The pool's threads, about once a second: a moved direct compaction or reclaim count marks the host stalled.
pub(crate) fn sample() {
    if mode() != HOST {
        return;
    }
    let now = crate::purger::tick();
    let next = NEXT_AT.load(Relaxed);
    if next != 0 && now.wrapping_sub(next) > u32::MAX / 2 || NEXT_AT.compare_exchange(next, now.wrapping_add(SAMPLE_MS).max(1), Relaxed, Relaxed).is_err() {
        return;
    }
    if SAMPLES.fetch_add(1, Relaxed) % ROOM_EVERY == 0 {
        ROOM.store(os::map_headroom().is_none_or(|h| h >= ROOM_MIN), Relaxed);
    }
    let Some(n) = os::host_stalls() else { return };
    if moved(LAST.swap(n, Relaxed), n) {
        STALLED_AT.store(now.wrapping_add(1).max(1), Relaxed);
    }
}

fn moved(prev: u64, now: u64) -> bool {
    prev != u64::MAX && now != prev
}

/// `/proc/vmstat`'s `compact_stall` plus every `allocstall_*` in `text`.
pub(crate) fn stalls_in(text: &[u8]) -> u64 {
    let mut n = 0u64;
    for line in text.split(|&b| b == b'\n') {
        let mut f = line.splitn(2, |&b| b == b' ');
        let (Some(k), Some(v)) = (f.next(), f.next()) else { continue };
        if k == b"compact_stall" || k.starts_with(b"allocstall_") {
            let v = v.trim_ascii().iter().try_fold(0u64, |a, &d| d.is_ascii_digit().then(|| a.wrapping_mul(10).wrapping_add((d - b'0') as u64)));
            n = n.wrapping_add(v.unwrap_or(0));
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalls_sum_compaction_and_reclaim() {
        let t = b"nr_free_pages 12\ncompact_stall 7\ncompact_fail 6\nallocstall_normal 3\nallocstall_movable 2\npgfault 9\n";
        assert_eq!(stalls_in(t), 12);
        assert_eq!(stalls_in(b""), 0);
        assert_eq!(stalls_in(b"compact_stall x\nallocstall_dma 4"), 4);
    }

    #[test]
    fn a_stall_holds_query_memory_unadvised() {
        assert!(quiet(0, 5));
        assert!(!quiet(1001, 1000 + HOLD_MS - 1));
        assert!(quiet(1001, 1000 + HOLD_MS));
        // the tick wraps
        assert!(!quiet(u32::MAX, 5));
        assert!(!moved(u64::MAX, 3));
        assert!(!moved(3, 3));
        assert!(moved(3, 4));
    }
}
