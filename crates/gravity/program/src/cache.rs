use std::collections::HashMap;
use std::sync::Arc;

use crate::program::{ContentKey, Program};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Handle(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Generation(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PlanKey {
    pub handle: Handle,
    pub generation: Generation,
}

impl PlanKey {
    /// The handle bit of a content park key (exec `park_key`: the program's content and its recipes' salt); a generic
    /// plan's key never carries it (exec glue `plan_key`).
    pub const CONTENT: u64 = 1 << 63;

    /// D3253: a content park key, whose parked Node any admission of that content may take (its recipes hold nothing of
    /// the admitting statement); else a plan key, whose Node only the admission that built it may take (`Entry::acquire`).
    pub const fn is_content(&self) -> bool {
        self.handle.0 & Self::CONTENT != 0
    }

    /// D3865 L5: the generation word's bit of an identity key: the plan key of a CURRENT-OF-eligible cursor's statement
    /// served over its identity copy (exec entry `current_of`), filed apart from the plain program of the same statement.
    /// The handle stays the plan's, so an invalidation by handle drops both. A plan key's generation keeps 23 bits (exec
    /// glue `plan_key`).
    pub const IDENTITY: u32 = 1 << 23;

    /// D3865 L5: this plan key's identity key.
    pub const fn identity(self) -> PlanKey {
        PlanKey { handle: self.handle, generation: Generation(self.generation.0 | Self::IDENTITY) }
    }

    /// D3865 L5: an identity key (`identity`); never a content key.
    pub const fn is_identity(&self) -> bool {
        !self.is_content() && self.generation.0 & Self::IDENTITY != 0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub l1_hits: u64,
    pub l2_hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

struct L2Entry {
    program: Arc<Program>,
    last_use: u64,
    /// D2948: the eviction weight `l2_bytes` counted when the entry was filed: a tier-0 program's code grows when it is promoted
    /// (`Code::bytes`), and subtracting its later size at eviction underflowed the count (a debug panic; in a release build
    /// a near-2^64 `l2_bytes`, after which every filing evicted the whole L2).
    bytes: usize,
}

pub struct ProgramCache {
    l1: HashMap<PlanKey, Arc<Program>>,
    l2: HashMap<ContentKey, L2Entry>,
    clock: u64,
    l2_bytes: usize,
    budget_bytes: usize,
    max_entries: usize,
    stats: CacheStats,
}

impl ProgramCache {
    /// D3620: the tables grow with their filings (up to `max_entries`): a backend level that files one program holds one
    /// entry's table, not `max_entries`' (every level of a deep SQL-function recursion builds its own cache).
    pub fn new(budget_bytes: usize, max_entries: usize) -> ProgramCache {
        ProgramCache { l1: HashMap::new(), l2: HashMap::new(), clock: 0, l2_bytes: 0, budget_bytes, max_entries, stats: CacheStats::default() }
    }

    pub fn l1(&mut self, key: PlanKey) -> Option<Arc<Program>> {
        let hit = self.l1.get(&key).cloned();
        if hit.is_some() {
            self.stats.l1_hits += 1;
        }
        hit
    }

    pub fn l2(&mut self, key: ContentKey) -> Option<Arc<Program>> {
        self.clock += 1;
        match self.l2.get_mut(&key) {
            Some(e) => {
                e.last_use = self.clock;
                self.stats.l2_hits += 1;
                Some(e.program.clone())
            }
            None => {
                self.stats.misses += 1;
                None
            }
        }
    }

    pub fn insert(&mut self, plan: Option<PlanKey>, program: Arc<Program>) {
        if let Some(k) = plan {
            self.l1.insert(k, program.clone());
        }
        let content = program.key;
        if let Some(e) = self.l2.get_mut(&content) {
            e.last_use = self.clock;
            return;
        }
        self.file(content, program);
    }

    /// File `program` under a front key (`Program::front_key`): a later `l2(front)` returns it. The
    /// entry is an L2 entry like any other (budget, eviction, `reset`).
    pub fn install(&mut self, front: ContentKey, program: Arc<Program>) {
        self.take_out(front);
        self.file(front, program);
    }

    fn file(&mut self, key: ContentKey, program: Arc<Program>) {
        // a program filed under its other key already weighs there
        let bytes = if self.l2.values().any(|e| Arc::ptr_eq(&e.program, &program)) { 0 } else { program.cache_bytes() };
        if self.l2_bytes + bytes > self.budget_bytes {
            self.weigh_again();
        }
        // bounded("other: each turn evicts one entry (`evict_one`), until none is left")
        while !self.l2.is_empty() && (self.l2.len() >= self.max_entries || self.l2_bytes + bytes > self.budget_bytes) {
            self.evict_one();
        }
        self.clock += 1;
        self.l2.insert(key, L2Entry { program, last_use: self.clock, bytes });
        self.l2_bytes += bytes;
    }

    /// Entry `k` out; where its program stays under another key, that one weighs it from here.
    fn take_out(&mut self, k: ContentKey) {
        let Some(e) = self.l2.remove(&k) else { return };
        match self.l2.values_mut().find(|o| e.bytes != 0 && Arc::ptr_eq(&o.program, &e.program)) {
            Some(o) => o.bytes += e.bytes,
            None => self.l2_bytes -= e.bytes,
        }
    }

    /// Every program at what it weighs now (a compiled one lost its IR), once whatever its keys.
    fn weigh_again(&mut self) {
        let mut seen = std::collections::HashSet::new(); // alloc: Cold
        for e in self.l2.values_mut() {
            e.bytes = if seen.insert(Arc::as_ptr(&e.program)) { e.program.cache_bytes() } else { 0 }; // alloc: Cold
        }
        self.l2_bytes = self.l2.values().map(|e| e.bytes).sum();
    }

    fn evict_one(&mut self) {
        let victim = self.l2.iter().min_by_key(|(_, e)| e.last_use).map(|(k, _)| *k);
        if let Some(k) = victim {
            self.take_out(k);
            self.stats.evictions += 1;
        }
    }

    pub fn drop_for(&mut self, handle: Handle) -> usize {
        let before = self.l1.len();
        self.l1.retain(|k, _| k.handle != handle);
        before - self.l1.len()
    }

    pub fn reset(&mut self) {
        self.l1.clear();
        self.l2.clear();
        self.l2_bytes = 0;
    }

    pub fn stats(&self) -> CacheStats {
        self.stats
    }

    pub fn l1_len(&self) -> usize {
        self.l1.len()
    }

    pub fn l2_len(&self) -> usize {
        self.l2.len()
    }

    pub fn l2_bytes(&self) -> usize {
        self.l2_bytes
    }
}

/// The process-wide program tier (PROGCACHE, V4R-35): the values a
/// backend filed under a catalog-stamped graph key (exec admit.rs `shared_key`), shared read-only by every backend
/// thread behind its own `ProgramCache`. `SHARDS` shards, each an LRU bounded by entries and bytes; a lookup takes
/// its shard's read lock and stamps the entry's use with one atomic store. Eviction drops the tier's `Arc` only: a
/// backend that took the value keeps it. Plan-shape keyed, never results.
pub struct SharedCache<V> {
    shards: Box<[pgsync::RwLock<HashMap<u128, SharedEntry<V>>>]>,
    max_entries: usize,
    budget_bytes: usize,
    /// A value's footprint now, where it changes after the filing (a tier-0 program's: its IR, then its code). Such a tier
    /// is bounded by its whole budget over `total`, not shard by shard: one value may be larger than a shard's part.
    weigh: Option<fn(&V) -> usize>,
    /// The bytes of every entry, and of the ones a filing makes room for now (`Weight`).
    total: Arc<std::sync::atomic::AtomicUsize>,
    /// One filing weighs the tier and evicts at a time (`make_room`).
    room: pgsync::Mutex<()>,
    hits: std::sync::atomic::AtomicU64,
    misses: std::sync::atomic::AtomicU64,
    inserts: std::sync::atomic::AtomicU64,
    evictions: std::sync::atomic::AtomicU64,
}

/// One clock for every tier, so the uses of a program two of them hold compare.
static USES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// An entry's bytes in its tier's `total`, out of it with the entry whichever way that goes.
struct Weight {
    bytes: usize,
    total: Arc<std::sync::atomic::AtomicUsize>,
}

impl Weight {
    fn new(bytes: usize, total: &Arc<std::sync::atomic::AtomicUsize>) -> Weight {
        total.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
        Weight { bytes, total: total.clone() }
    }

    fn set(&mut self, bytes: usize) {
        *self = Weight::new(bytes, &self.total);
    }
}

impl Drop for Weight {
    fn drop(&mut self) {
        self.total.fetch_sub(self.bytes, std::sync::atomic::Ordering::Relaxed);
    }
}

struct SharedEntry<V> {
    value: V,
    weight: Weight,
    last_use: std::sync::atomic::AtomicU64,
}

/// The tier's census (tests, the report line).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SharedStats {
    pub hits: u64,
    pub misses: u64,
    pub inserts: u64,
    pub evictions: u64,
    pub entries: usize,
    pub bytes: usize,
}

pub const SHARDS: usize = 16;

impl<V: Clone> SharedCache<V> {
    /// `max_entries` / `budget_bytes` bound the whole tier; each shard takes its `1 / SHARDS` part (at least one entry).
    pub fn new(max_entries: usize, budget_bytes: usize) -> SharedCache<V> {
        use std::sync::atomic::AtomicU64;
        let shards = (0..SHARDS).map(|_| pgsync::RwLock::new(HashMap::new())).collect::<Vec<_>>().into_boxed_slice(); // alloc: Cold
        SharedCache { shards, max_entries: (max_entries / SHARDS).max(1), budget_bytes: budget_bytes / SHARDS, weigh: None, total: Arc::default(), room: pgsync::Mutex::new(()), hits: AtomicU64::new(0), misses: AtomicU64::new(0), inserts: AtomicU64::new(0), evictions: AtomicU64::new(0) }
    }

    /// `new`, whose values are weighed again before any goes for bytes.
    pub fn new_weighed(max_entries: usize, budget_bytes: usize, weigh: fn(&V) -> usize) -> SharedCache<V> {
        SharedCache { weigh: Some(weigh), ..SharedCache::new(max_entries, budget_bytes) }
    }

    fn shard(&self, key: u128) -> &pgsync::RwLock<HashMap<u128, SharedEntry<V>>> {
        let h = (key as u64) ^ ((key >> 64) as u64);
        &self.shards[gravity_abi::hash::phi_top(h, 4) as usize % SHARDS]
    }

    fn tick(&self) -> u64 {
        USES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    }

    pub fn get(&self, key: u128) -> Option<V> {
        use std::sync::atomic::Ordering::Relaxed;
        let s = self.shard(key).read().unwrap_or_else(|e| e.into_inner());
        match s.get(&key) {
            Some(e) => {
                e.last_use.store(self.tick(), Relaxed);
                self.hits.fetch_add(1, Relaxed);
                Some(e.value.clone())
            }
            None => {
                self.misses.fetch_add(1, Relaxed);
                None
            }
        }
    }

    /// Files `value` (`bytes` its footprint) under `key`: a key already filed keeps the first value (two backends that
    /// lowered one shape at once built equal programs) and returns it; else the value filed. A value over the shard's
    /// whole budget is not filed.
    pub fn insert(&self, key: u128, value: V, bytes: usize) -> V {
        self.insert_filed(key, value, bytes).0
    }

    /// `insert`, and whether `value` itself was filed (false: the key's earlier value came back, or `value` is over the
    /// shard's budget and came back unfiled).
    pub fn insert_filed(&self, key: u128, value: V, bytes: usize) -> (V, bool) {
        self.insert_over(key, value, bytes, |_| true)
    }

    /// `insert_filed`, where a value already filed is kept only while `live` holds of it (a stale one is replaced). In a
    /// weighed tier `bytes` count in full from before the filing: a value over a quarter of the tier, or one no eviction
    /// makes room for, is not filed, and what stood under `key` stays.
    pub fn insert_over(&self, key: u128, value: V, bytes: usize, live: impl Fn(&V) -> bool) -> (V, bool) {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        // declared before the lock: what goes out drops after it is released
        let mut gone: Vec<V> = Vec::new(); // alloc: Cold
        let standing = |s: &HashMap<u128, SharedEntry<V>>| {
            let e = s.get(&key).filter(|e| live(&e.value))?;
            e.last_use.store(self.tick(), Relaxed);
            Some(e.value.clone())
        };
        if self.weigh.is_some() {
            if let Some(v) = standing(&self.shard(key).read().unwrap_or_else(|e| e.into_inner())) {
                return (v, false);
            }
        }
        if bytes > if self.weigh.is_some() { self.budget_bytes * SHARDS / 4 } else { self.budget_bytes } {
            return (value, false);
        }
        let weight = Weight::new(bytes, &self.total);
        if self.weigh.is_some_and(|w| !self.make_room(w, key, &mut gone)) {
            return (value, false);
        }
        let mut s = self.shard(key).write().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = standing(&s) {
            return (v, false);
        }
        if let Some(old) = s.remove(&key) {
            gone.push(old.value); // alloc: Cold
            self.evictions.fetch_add(1, Relaxed);
        }
        let mut used: usize = if self.weigh.is_some() { 0 } else { bytes + s.values().map(|e| e.weight.bytes).sum::<usize>() };
        // bounded("other: each turn removes one entry of the shard, until none is left")
        while !s.is_empty() && (s.len() >= self.max_entries || used > self.budget_bytes) {
            let victim = s.iter().min_by_key(|(_, e)| e.last_use.load(Relaxed)).map(|(k, _)| *k).expect("a non-empty shard");
            let e = s.remove(&victim).expect("victim present");
            used = used.saturating_sub(e.weight.bytes);
            gone.push(e.value); // alloc: Cold
            self.evictions.fetch_add(1, Relaxed);
        }
        s.insert(key, SharedEntry { value: value.clone(), weight, last_use: AtomicU64::new(self.tick()) }); // alloc: Program
        self.inserts.fetch_add(1, Relaxed);
        (value, true)
    }

    /// Whether `total` is within the tier's budget, once every value is weighed again and the least recently used of all
    /// shards went, never `keep`'s, until a sixteenth of the budget is free: a full tier is not weighed at each filing.
    fn make_room(&self, weigh: fn(&V) -> usize, keep: u128, gone: &mut Vec<V>) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let budget = self.budget_bytes * SHARDS;
        if self.total.load(Relaxed) <= budget {
            return true;
        }
        let _one = pgsync::lock(&self.room);
        // the filing waited for made room for this one too
        if self.total.load(Relaxed) <= budget {
            return true;
        }
        let mut by_use: Vec<(u64, usize, u128)> = Vec::new(); // alloc: Cold
        for (i, s) in self.shards.iter().enumerate() {
            let mut s = s.write().unwrap_or_else(|e| e.into_inner());
            for (k, e) in s.iter_mut() {
                e.weight.set(weigh(&e.value));
                by_use.push((e.last_use.load(Relaxed), i, *k)); // alloc: Cold
            }
        }
        by_use.sort_unstable();
        for (_, i, k) in by_use.into_iter().filter(|x| x.2 != keep) {
            if self.total.load(Relaxed) <= budget - budget / 16 {
                break;
            }
            let e = self.shards[i].write().unwrap_or_else(|e| e.into_inner()).remove(&k);
            if let Some(e) = e {
                gone.push(e.value); // alloc: Cold
                self.evictions.fetch_add(1, Relaxed);
            }
        }
        self.total.load(Relaxed) <= budget
    }

    pub fn contains(&self, key: u128) -> bool {
        self.shard(key).read().unwrap_or_else(|e| e.into_inner()).contains_key(&key)
    }

    /// The value under `key` without a use: no stamp, no census (a holder asking what the tier holds, not serving it).
    pub fn peek(&self, key: u128) -> Option<V> {
        self.shard(key).read().unwrap_or_else(|e| e.into_inner()).get(&key).map(|e| e.value.clone())
    }

    /// Takes out the value under `key` (one that can never be served again), dropped outside the shard's lock by the caller.
    pub fn remove(&self, key: u128) -> Option<V> {
        let e = self.shard(key).write().unwrap_or_else(|e| e.into_inner()).remove(&key)?;
        self.evictions.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Some(e.value)
    }

    /// D4579: takes out every entry whose value `doomed` names (one that can never be served again: its database dropped,
    /// a relation it read superseded) and hands each to `gone` outside the shard's lock, where the tier's `Arc` drops. Per
    /// shard: ONE read pass collects up to `PASS` doomed keys, ONE write lock takes them (`doomed` asked again there),
    /// then their values drop; a shard with nothing doomed is only read. Without allocating: the pass's keys and values are
    /// on the stack. The caller sizes `PASS` to its shards' entry bound (the program tier: SHARED_ENTRIES / SHARDS), so
    /// each shard takes one pass, O(entries) `doomed` calls; a shard over `PASS` takes one more pass per full one. The
    /// entries taken.
    pub fn remove_where<const PASS: usize>(&self, doomed: impl Fn(&V) -> bool, mut gone: impl FnMut(V)) -> usize {
        use std::sync::atomic::Ordering::Relaxed;
        let mut n = 0;
        for s in self.shards.iter() {
            // bounded("a shard's doomed entries, PASS per pass: a pass that finds fewer, or takes none, ends the shard")
            loop {
                let mut keys = [0u128; PASS];
                let mut found = 0;
                {
                    let r = s.read().unwrap_or_else(|e| e.into_inner());
                    // bounded("a shard's entries, read once per pass")
                    for (k, e) in r.iter() {
                        if doomed(&e.value) {
                            keys[found] = *k;
                            found += 1;
                            if found == PASS {
                                break;
                            }
                        }
                    }
                }
                if found == 0 {
                    break;
                }
                let mut taken: [Option<V>; PASS] = std::array::from_fn(|_| None);
                let mut took = 0;
                {
                    let mut w = s.write().unwrap_or_else(|e| e.into_inner());
                    // bounded("the pass's keys, at most PASS")
                    for (k, slot) in keys[..found].iter().zip(taken.iter_mut()) {
                        if w.get(k).is_some_and(|e| doomed(&e.value)) {
                            *slot = w.remove(k).map(|e| e.value);
                            took += 1;
                        }
                    }
                }
                // bounded("the pass's values, at most PASS")
                for v in taken.into_iter().flatten() {
                    n += 1;
                    self.evictions.fetch_add(1, Relaxed);
                    gone(v);
                }
                if found < PASS || took == 0 {
                    break;
                }
            }
        }
        n
    }

    /// Every value with its key and last use (`USES`), without waiting: a shard another thread holds is passed over.
    pub fn each(&self, mut f: impl FnMut(u128, &V, u64)) {
        for s in self.shards.iter().filter_map(|s| s.try_read().ok()) {
            s.iter().for_each(|(k, e)| f(*k, &e.value, e.last_use.load(std::sync::atomic::Ordering::Relaxed)));
        }
    }

    /// `remove` that never waits: `None` also while another thread holds the shard.
    pub fn take(&self, key: u128) -> Option<V> {
        let e = self.shard(key).try_write().ok()?.remove(&key)?;
        self.evictions.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Some(e.value)
    }

    pub fn reset(&self) {
        for s in self.shards.iter() {
            s.write().unwrap_or_else(|e| e.into_inner()).clear();
        }
    }

    pub fn stats(&self) -> SharedStats {
        use std::sync::atomic::Ordering::Relaxed;
        let (mut entries, mut bytes) = (0, 0);
        for s in self.shards.iter() {
            let s = s.read().unwrap_or_else(|e| e.into_inner());
            entries += s.len();
            bytes += s.values().map(|e| e.weight.bytes).sum::<usize>();
        }
        SharedStats { hits: self.hits.load(Relaxed), misses: self.misses.load(Relaxed), inserts: self.inserts.load(Relaxed), evictions: self.evictions.load(Relaxed), entries, bytes }
    }
}
