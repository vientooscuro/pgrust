//! The reaper: a mapped reservation (`RegionBuf::map_reserved`) its owner drops goes back to the kernel off the dropping
//! thread. Its pool charge goes with it (`Held::take_pool`): the reaper thread unmaps it, then releases the charge
//! (`grant::give_back`), so the pool never counts as free the room the kernel has not got back, and a statement's end or a
//! parked region's eviction never waits on the kernel tearing down the pages a breaker touched. A reservation under
//! `REAP_MIN` writable bytes, a charge the pool has no room to take over, a full queue or a thread the OS refuses is unmapped
//! by the dropping thread, as before. `PGRUST_GRAVITY_REAP=off` (developer, read once per process): every one is.
//! The one thread lives as long as the process.
//! D4404: the memory ladder's thread never waits for it (`drain` returns inside its pass); what the reaper still owes is
//! the pass's landing credit (`landing_credit`): each handed reservation's resident bytes, until it is unmapped and for at
//! most `cancel_landing_ms` after its hand-off.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use pgsync::{Condvar, Mutex};

/// The least writable extent (`RegionBuf`'s `rw`) a dropped reservation goes to the reaper with (`cost::runtime`).
pub use gravity_program::cost::runtime::REAP_MIN_BYTES as REAP_MIN;

/// The most reservations waiting for the reaper (`cost::runtime`): past it the dropping thread unmaps its own.
use gravity_program::cost::runtime::REAP_QUEUE_MAX as QUEUE_MAX;

/// One dropped reservation: its base and length (`reserve`, as `region::unmap` takes them), and the pool bytes it
/// held (a keep's or not), released once it is unmapped.
struct Job {
    at: usize,
    reserve: usize,
    pool: u64,
    kept: bool,
    /// C8: its writable bytes as the reaper's charge (`Cache(Reaping)`: the ledger's pending account `Acct::REAPING`) from
    /// the hand-off to the unmap, given back after it.
    charge: memledger::Charge,
    /// D3872: its residency entry on `Acct::REAPING` (`resident::NONE` = not listed).
    res: u32,
    /// D4404: its landing credit's slot (`NO_CREDIT` = none).
    credit: u32,
}

struct Queue {
    jobs: Vec<Job>,
    /// `PGRUST_GRAVITY_REAP` read (at the first large drop): the reaper is on.
    on: Option<bool>,
    /// The thread is running (spawned at the first hand-off).
    thread: bool,
    /// Who gives back a batch taken off `jobs` now: the thread, a waiter in its place (`await_idle`), both for a while.
    busy: usize,
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue { jobs: Vec::new(), on: None, thread: false, busy: 0 }); // alloc: Cold
static WAKE: Condvar = Condvar::new();
static IDLE: Condvar = Condvar::new();

/// D4404: the landing credit's slots, lock-free (the ladder's pass reads them without the queue's lock): a handed
/// reservation's resident bytes and its hand-off (`credit_ms`; 0 = slot free). At most `QUEUE_MAX` wait in
/// the queue and `QUEUE_MAX` more in the batch the reaper is unmapping, so a hand-off always finds one.
const CREDIT_SLOTS: usize = 2 * QUEUE_MAX;
const NO_CREDIT: u32 = u32::MAX;
static CREDIT_BYTES: [AtomicU64; CREDIT_SLOTS] = [const { AtomicU64::new(0) }; CREDIT_SLOTS];
static CREDIT_AT: [AtomicU64; CREDIT_SLOTS] = [const { AtomicU64::new(0) }; CREDIT_SLOTS];
static CREDIT_LIVE: AtomicU32 = AtomicU32::new(0);

/// D4404: a credit of `bytes` from `at_ms` (from 1): its slot, `NO_CREDIT` for none or no slot free.
fn credit_open(bytes: u64, at_ms: u64) -> u32 {
    if bytes == 0 {
        return NO_CREDIT;
    }
    let at_ms = at_ms.max(1);
    for (i, at) in CREDIT_AT.iter().enumerate() {
        if at.compare_exchange(0, at_ms, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
            CREDIT_BYTES[i].store(bytes, Ordering::Release);
            CREDIT_LIVE.fetch_add(1, Ordering::AcqRel);
            return i as u32;
        }
    }
    NO_CREDIT
}

/// D4404: the reservation is unmapped: its credit ends.
fn credit_close(i: u32) {
    let Some(at) = CREDIT_AT.get(i as usize) else { return };
    CREDIT_BYTES[i as usize].store(0, Ordering::Release);
    at.store(0, Ordering::Release);
    CREDIT_LIVE.fetch_sub(1, Ordering::AcqRel);
}

/// D4404: the bytes still owed at `now_ms` whose hand-off is less than `landing_ms` ago (one relaxed load when none).
pub fn landing_credit_at(now_ms: u64, landing_ms: u64) -> u64 {
    if CREDIT_LIVE.load(Ordering::Acquire) == 0 {
        return 0;
    }
    let mut owed = 0u64;
    for (at, bytes) in CREDIT_AT.iter().zip(CREDIT_BYTES.iter()) {
        let at = at.load(Ordering::Acquire);
        if at != 0 && now_ms < at.saturating_add(landing_ms) {
            owed = owed.saturating_add(bytes.load(Ordering::Acquire));
        }
    }
    owed
}

/// D4404: the ladder pass's landing credit now (`mcx::ladder::set_unmap_landing`): each for at most `cancel_landing_ms`.
/// D4692: and the cache runs waiting for the page releaser (`allocarena::own::landing_bytes`, 0 with cache_release_bg off),
/// which this hook replaced when the reaper started. H3 step (4): and the give-back service's job lane
/// (`mem::giveback::landing_bytes`, 0 with give_back_spill off), as the service's own landing account counts it.
/// pagepool P3: plus the page pool's R1 ask its purger has not served yet (`pagepool::landing`, as long):
/// bytes on their way to the OS like the reaper's, landing to the ladder thread's pass, never room to a gate or an asker.
/// None of the pool's past the watchdog's cancel line (`mcx::ladder::past_cancel`, R5's flag).
pub fn landing_credit() -> u64 {
    let ms = mempolicy::consts::get(mempolicy::consts::K::CancelLandingMs);
    // past the watchdog's cancel line the pool's landing holds nothing off: a slow purger pass must not keep R2b / R6
    // waiting while the read climbs
    let pool = if mcx::ladder::past_cancel() { 0 } else { pagepool::landing(u32::try_from(ms).unwrap_or(u32::MAX)) as u64 };
    let (reaper, own, giveback) = (landing_credit_at(credit_ms(), ms), allocarena::own::landing_bytes() as u64, crate::mem::giveback::landing_bytes() as u64);
    // ladder_reconcile: each part with its own kind (resident, mapped, mapped, asked)
    use mempolicy::reconcile::Term;
    mcx::reconcile::put(Term::LandingReaper, reaper);
    mcx::reconcile::put(Term::LandingOwn, own);
    mcx::reconcile::put(Term::LandingGiveback, giveback);
    mcx::reconcile::put(Term::LandingPool, pool);
    reaper.saturating_add(own).saturating_add(giveback).saturating_add(pool)
}

/// The ladder pass's landing credit (`landing_credit`) as the hook's (`mcx::ladder::set_unmap_landing`) from the
/// server's start (the postmaster, once memruntime started, so it replaces the releaser's narrower hook): live before
/// any reservation reaches the reaper, and with no reaper at all. Idempotent: the reaper's first spawn installs it again.
pub fn start() {
    // pppress card 15: its bytes hold the page pool's landing (`landing_credit`), so the claimer's room counts it once
    mcx::ladder::set_unmap_landing_with_pool(landing_credit);
}

/// D4404: what a handed reservation's credit counts: its resident bytes at the residency pass's last read (`res`'s
/// charged bytes less the ones not resident then), never its writable or reserved bytes: a region with a gigabyte
/// writable and 100 MiB touched credits about 100 MiB. Not listed, or no pass has read it yet: none.
pub(crate) fn owed_of(res: u32) -> u64 {
    crate::mem::resident::resident_of(res).unwrap_or(0) as u64
}

/// D4404: the credit's clock (monotonic ms, from 1).
fn credit_ms() -> u64 {
    pg_clock::MonoStamp::now().as_ns() / 1_000_000 + 1
}

/// Reservations handed to the reaper, and given back by it (unmapped, their charge released), this process.
pub static HANDED: AtomicU64 = AtomicU64::new(0);
pub static REAPED: AtomicU64 = AtomicU64::new(0);

/// A mapped reservation of `reserve` bytes at `at` (`rw` of them writable), dropped by its only owner, handed to the reaper
/// with `held`'s pool charge (`Held::take_pool`: a charge to G becomes the pool's first; taken outside the queue's lock, as
/// it may drop the statement's context) and its pages' `charge` (C8: given back, the pages then the reaper's); false = not handed,
/// `held` as it was, the pages' charge given back here: the caller unmaps it now. A queue that filled meanwhile: unmapped
/// here and both charges released, true all the same (nothing is left for the caller).
pub(crate) fn defer(at: *mut u8, reserve: usize, rw: usize, held: &mut crate::mem::grant::Held, res: u32, charge: memledger::Charge) -> bool {
    if rw < REAP_MIN {
        return false;
    }
    {
        let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if !*q.on.get_or_insert_with(|| crate::env::text("PGRUST_GRAVITY_REAP").is_none_or(|v| v.trim() != "off")) {
            return false;
        }
        if !q.thread {
            q.jobs.reserve_exact(QUEUE_MAX); // alloc: Cold
            match pgsync::thread::Builder::new().name("gravity-reap".into()).stack_size(256 << 10).spawn(pagegive::pinned(reaper)) {
                Ok(_) => {
                    q.thread = true;
                    start();
                }
                Err(_) => return false,
            }
        }
        if q.jobs.len() >= QUEUE_MAX {
            return false;
        }
    }
    let Some((pool, kept)) = held.take_pool() else { return false };
    let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if q.jobs.len() >= QUEUE_MAX {
        drop(q);
        drop(charge);
        crate::mem::resident::unregister(res);
        crate::mem::region::unmap(at, reserve);
        crate::mem::grant::give_back(pool, kept);
        return true;
    }
    // under the queue's lock: the reaper takes the job (and gives its charge back) only after this one is made. The pages
    // leave their breaker's kind with the owner's charge and wait as the reaper's mapped bytes, as before the home.
    drop(charge);
    let charge = memledger::Charge::open(memledger::Owner::Cache(memledger::Holder::Reaping), memledger::Release::Evict, memledger::Kind::Mapped, memledger::charge::Door::Mapped, rw as u64);
    // D3872: its residency entry moves to REAPING with its last numbers, so the residency pass bounds what the reaper
    // still holds by its resident pages
    crate::mem::resident::update_at(res, at as usize, rw, rw, memledger::Acct::REAPING, charge.nr_home());
    // D4404: its landing credit, from now
    let credit = credit_open(owed_of(res), credit_ms());
    q.jobs.push(Job { at: at as usize, reserve, pool, kept, res, charge, credit });
    HANDED.fetch_add(1, Ordering::Relaxed);
    WAKE.notify_one();
    true
}

/// One reservation unmapped, then its pool bytes released.
fn reap(j: Job) {
    #[cfg(test)]
    poisoned();
    crate::mem::resident::unregister(j.res);
    crate::mem::region::unmap(j.at as *mut u8, j.reserve);
    credit_close(j.credit);
    drop(j.charge);
    crate::mem::grant::give_back(j.pool, j.kept);
    REAPED.fetch_add(1, Ordering::Relaxed);
}

/// The jobs off the queue, held by whoever gives them back, one of `busy` from `take` to `done`. A panic on the way (one
/// job's: its reservation and its pool bytes stay taken) leaves the rest to the queue and its own count, and on the
/// reaper's thread no thread: the next hand-off starts another, and until then a waiter does the work (`await_idle`).
struct Duty {
    batch: Vec<Job>,
    on: bool,
    thread: bool,
}

impl Duty {
    fn take(&mut self, q: &mut Queue) {
        core::mem::swap(&mut q.jobs, &mut self.batch);
        q.busy += 1;
        self.on = true;
    }

    fn run(&mut self) {
        while let Some(j) = self.batch.pop() {
            reap(j);
        }
    }

    fn done(&mut self, q: &mut Queue) {
        q.jobs.append(&mut self.batch);
        q.busy -= usize::from(core::mem::take(&mut self.on));
        IDLE.notify_all();
    }
}

impl Drop for Duty {
    fn drop(&mut self) {
        let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        self.done(&mut q);
        if self.thread {
            q.thread = false;
            eprintln!("WARNING:  gravity: the reaper thread ended, {} reservations left to its waiters", q.jobs.len()); // alloc: Cold
        }
    }
}

/// The thread: each batch of handed reservations given back.
fn reaper() {
    let mut duty = Duty { batch: Vec::with_capacity(QUEUE_MAX), on: false, thread: true }; // alloc: Cold
    loop {
        {
            let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            duty.done(&mut q);
            // bounded("other: the service thread's sleep between hand-offs, which nobody waits for: a hand-off wakes it")
            while q.jobs.is_empty() {
                q = WAKE.wait(q).unwrap_or_else(|e| e.into_inner());
            }
            duty.take(&mut q);
        }
        duty.run();
    }
}

/// Until the queue is empty and nobody busy, or `stop` or the backend's own pending cancel says so (asked every 2 ms: a
/// step outside a kernel call never stops). Jobs no thread is there for are done here.
/// Past `ReapWaitMs` of a live thread's batch it gives up with a warning: the caller goes on without that room.
fn await_idle(mut stop: impl FnMut() -> bool) {
    let limit = mempolicy::consts::get(mempolicy::consts::K::ReapWaitMs);
    let t0 = credit_ms();
    let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    // bounded("other: each turn ends the wait, empties the queue here, or sleeps 2 ms of at most `reap_wait_ms`")
    while q.busy != 0 || !q.jobs.is_empty() {
        if !q.thread && !q.jobs.is_empty() {
            let mut duty = Duty { batch: Vec::new(), on: false, thread: false }; // alloc: Cold
            duty.take(&mut q);
            drop(q);
            duty.run();
            drop(duty);
            q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            continue;
        }
        if stop() || cancelpoll::interrupts::pending_abort() {
            return;
        }
        if credit_ms().saturating_sub(t0) >= limit {
            eprintln!("WARNING:  gravity: gave up waiting for the reaper after {limit} ms ({} reservations queued)", q.jobs.len()); // alloc: Cold
            return;
        }
        q = IDLE.wait_timeout(q, core::time::Duration::from_millis(2)).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// Waits until every reservation handed so far is given back: a trim that frees room for a draw (`GrantPool::trim_depots`,
/// `RegionDepot::trim`, `slots::Depot::trim`) reads the pool's room only after it, so the room the reaper still owes is
/// never missed (a lone draw refuses at once when no other holder can give bytes back, D3239). The statement end's own
/// trims (`trim_idle_holds`) never wait on it.
/// D4404: inside the memory ladder's pass it returns at once: the pass never waits for the reaper (D4098 saw this wait
/// last 323 ms under memory pressure); what it still owes is the pass's landing credit (`landing_credit`), re-read next pass.
pub fn drain() {
    drain_jobs(true);
}

/// `drain` after its caller waited for the give-back service's jobs itself (`RegionDepot::trim`): the reaper's queue alone.
pub(crate) fn drain_reaper() {
    drain_jobs(false);
}

fn drain_jobs(jobs: bool) {
    if memledger::ladder_pass::in_pass() {
        return;
    }
    // the wait ticks a step, so the running statement's cancel ends it (`drain_polled`)
    let _ = drain_polled_jobs(&mut cancelpoll::step("reap drain"), jobs);
}

/// Ladder step 1.1 (`gate_now`): `drain` in 2 ms steps that ends early once `stop` says so (an admission's interrupt probe
/// and its step's tick); the reaper gives the rest back on its own. With no stop it is `drain`'s wait.
pub fn drain_until(stop: &mut dyn FnMut() -> bool) {
    if memledger::ladder_pass::in_pass() {
        return;
    }
    crate::mem::giveback::drain_here(true);
    await_idle(stop);
}

/// D4098: `drain` for a draw inside a kernel call (`GrantPool::take_wait`): it wakes every 2 ms (the draw's own pause) to
/// tick the draw's step, and the statement's cancel ends the wait (the reaper gives the rest back on its own). Unpolled, a canceled
/// statement's draw sat through the reaper's whole batch of unmaps (323 ms under memory pressure).
pub fn drain_polled(step: &mut cancelpoll::Step) -> Result<(), cancelpoll::Canceled> {
    drain_polled_jobs(step, true)
}

fn drain_polled_jobs(step: &mut cancelpoll::Step, jobs: bool) -> Result<(), cancelpoll::Canceled> {
    if memledger::ladder_pass::in_pass() {
        return Ok(()); // D4404, as `drain`
    }
    // H3 step (4): the give-back service's jobs hold pool bytes too (`mem::giveback`): no wait for them (the ladder's
    // landing credit), given back here first past the cancel line
    if jobs {
        crate::mem::giveback::drain_here(true);
    }
    let mut canceled = Ok(());
    await_idle(|| {
        canceled = step.tick();
        canceled.is_err()
    });
    canceled
}

/// A test's: the reaper's thread panics at its next job once `HANDED` reached this (0 = off), the jobs handed meanwhile
/// left on the queue.
#[cfg(test)]
static POISON: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
fn poisoned() {
    let at = POISON.load(Ordering::Acquire);
    if at == 0 || std::thread::current().name() != Some("gravity-reap") {
        return;
    }
    let t0 = credit_ms();
    while HANDED.load(Ordering::Relaxed) < at && credit_ms() < t0 + 10_000 {
        std::thread::sleep(core::time::Duration::from_millis(1));
    }
    POISON.store(0, Ordering::Release);
    panic!("a test's poisoned job");
}

/// D4098's test: the reaper held mid-batch (its queue busy) until the guard drops, which wakes `drain`'s waiters.
/// D4404: one holder at a time (`HOLD`), so two tests holding it never end each other's hold.
#[cfg(test)]
pub(crate) struct Busy;

#[cfg(test)]
static HOLD: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
impl Drop for Busy {
    fn drop(&mut self) {
        QUEUE.lock().unwrap_or_else(|e| e.into_inner()).busy -= 1;
        IDLE.notify_all();
        HOLD.store(false, Ordering::Release);
    }
}

#[cfg(test)]
pub(crate) fn hold_busy() -> Busy {
    while HOLD.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
        std::thread::sleep(core::time::Duration::from_millis(5));
    }
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).busy += 1;
    Busy
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1 << 20;

    /// A job that panics takes the reaper's thread with it: what it left is given back by who waits, and the next hand-off
    /// has a thread again. On a thread of its own, and the process ends if it hangs: every other test's drain would too.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_dead_reaper_leaves_its_batch_to_the_waiter() {
        use std::io::Write;
        let (done, wait) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for round in 0..2usize {
                let region = |i: usize| crate::mem::region::reserved_region(REAP_MIN, (80 << 20) + (round * 4 + i) * (1 << 16), None, None, true);
                let regions: Vec<_> = (0..4).map(|i| region(i).expect("a reservation")).collect();
                let (handed, reaped) = (HANDED.load(Ordering::Relaxed), REAPED.load(Ordering::Relaxed));
                POISON.store(handed + 4, Ordering::Release);
                drop(regions);
                assert!(HANDED.load(Ordering::Relaxed) >= handed + 4, "round {round}: a thread took the hand-offs");
                drain();
                assert_eq!(POISON.load(Ordering::Acquire), 0, "round {round}: the reaper's thread panicked");
                assert!(REAPED.load(Ordering::Relaxed) >= reaped + 3, "round {round}: the other three are given back");
            }
            done.send(()).unwrap();
        });
        if let Err(e) = wait.recv_timeout(core::time::Duration::from_secs(60)) {
            let _ = writeln!(std::io::stderr(), "a_dead_reaper_leaves_its_batch_to_the_waiter: {e}");
            std::process::exit(101);
        }
    }

    /// A waiter gives back what a dead thread left while a new thread does the next hand-off: the queue is not idle before
    /// both are done.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_new_threads_batch_does_not_end_a_waiters() {
        let mut waiter = Duty { batch: Vec::new(), on: false, thread: false }; // alloc: Cold
        waiter.take(&mut QUEUE.lock().unwrap_or_else(|e| e.into_inner()));
        let reaped = REAPED.load(Ordering::Relaxed);
        drop(crate::mem::region::reserved_region(REAP_MIN, 90 << 20, None, None, true).expect("a reservation"));
        let t0 = credit_ms();
        while REAPED.load(Ordering::Relaxed) == reaped && credit_ms() < t0 + 10_000 {
            std::thread::sleep(core::time::Duration::from_millis(1));
        }
        assert!(REAPED.load(Ordering::Relaxed) > reaped, "the thread did its batch");
        let mut asked = 0;
        await_idle(|| {
            asked += 1;
            asked > 20
        });
        assert!(asked > 20, "idle while the waiter still works, after {asked} looks");
        waiter.run();
        drop(waiter);
    }

    /// D4404 (i): a handed reservation's credit counts as landing for `cancel_landing_ms` after its hand-off and no
    /// longer (the reaper held past it: the bytes count as present and the ladder's pass climbs), and ends at its unmap.
    #[test]
    fn d4404_the_landing_credit_expires_after_the_landing_window() {
        // a hand-off far past any real one (the reaper's own credits are long expired at these clocks)
        let at = 1u64 << 60;
        let landing = 2_750;
        assert_eq!(credit_open(0, at), NO_CREDIT, "nothing resident: no credit");
        let i = credit_open(64 * MIB, at);
        assert_ne!(i, NO_CREDIT);
        assert_eq!(landing_credit_at(at, landing), 64 * MIB, "landing from its hand-off");
        assert_eq!(landing_credit_at(at + landing - 1, landing), 64 * MIB, "within the window");
        assert_eq!(landing_credit_at(at + landing, landing), 0, "expired: present to the pass");
        let j = credit_open(16 * MIB, at + 1_000);
        assert_eq!(landing_credit_at(at + landing, landing), 16 * MIB, "each expires on its own hand-off");
        credit_close(i);
        assert_eq!(landing_credit_at(at + 1_000, landing), 16 * MIB, "unmapped: no longer owed");
        credit_close(j);
        assert_eq!(landing_credit_at(at + 1_000, landing), 0);
    }
}
