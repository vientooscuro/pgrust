//! `PGRUST_POOL_QUERY_THP` (qthp.rs): under `0` the chunks and lazy spans a query thread faults first carry no huge
//! advice (no compaction on the faulting thread under THP defrag `madvise`); under `1` a span opened after is advised
//! huge as before. Own binary: the mode is process-wide and read before the chunks are opened.
#![cfg(target_os = "linux")]

mod common;
use common::*;
use pagepool::*;

fn vm_flags(p: usize) -> Vec<String> {
    let maps = std::fs::read_to_string("/proc/self/smaps").unwrap();
    let mut inside = false;
    for l in maps.lines() {
        let range = l.split_once(' ').and_then(|(r, _)| r.split_once('-'));
        if let Some((Ok(lo), Ok(hi))) = range.map(|(lo, hi)| (usize::from_str_radix(lo, 16), usize::from_str_radix(hi, 16))) {
            inside = lo <= p && p < hi;
        } else if let Some(f) = l.strip_prefix("VmFlags:").filter(|_| inside) {
            return f.split_whitespace().map(str::to_string).collect();
        }
    }
    panic!("no mapping holds {p:#x}")
}

fn touched(bytes: usize) -> (usize, core::ptr::NonNull<[u8]>) {
    let p = take(bytes, 64, Hint::new(Class::Task, Tag::OTHER)).expect("a block");
    let a = p.cast::<u8>().as_ptr() as usize;
    // SAFETY: inside the block we hold.
    unsafe { core::ptr::write_volatile(a as *mut u8, 7) };
    (a, p)
}

#[test]
fn query_memory_is_advised_by_the_mode() {
    pagepool::set_query_thp(0);
    assert!(pagepool::init(&cfg()), "pagepool::init refused");
    let (runs, rb) = touched(9 * (64 << 10));
    let (lazy, lb) = touched(64 * MIB);
    for (what, a) in [("a runs block", runs), ("a lazy span", lazy)] {
        let f = vm_flags(a);
        assert!(!f.iter().any(|x| x == "hg" || x == "nh"), "{what}: no advice under 0: {f:?}");
    }
    pagepool::set_query_thp(1);
    let (huge, hb) = touched(64 * MIB);
    if std::fs::read_to_string("/sys/kernel/mm/transparent_hugepage/enabled").is_ok_and(|s| !s.contains("[never]")) {
        assert!(vm_flags(huge).iter().any(|x| x == "hg"), "a lazy span opened under 1 is advised huge");
    }
    // SAFETY: ours, each freed once.
    unsafe {
        give(rb.cast(), 9 * (64 << 10));
        give(lb.cast(), 64 * MIB);
        give(hb.cast(), 64 * MIB);
    }
}
