//! Body verdicts: a fresh crate's body whose check's inputs are as a stored check saw them is
//! replayed, not checked -- its facts (relax_types body_facts.rs: what the crate passes after the
//! bodies read of it) recorded as that check left them.
//!
//! A body verdict's key is the crate's body base (check_reuse.rs `body_base`: the crate key's
//! parts without the crate's text, the crate's interface and its checked dependencies'
//! interfaces), the owner's stable identity (cache.rs `def_key_in`) and its body's text
//! (cache/items.rs `owner_body_hash`: a fn body no other item's check sees, with what its macros
//! expanded to). Only such a fn's body is stored, and only one whose check was clean and whose
//! facts hold no position (no lint reported, no expectation met, no dead-code note, nothing
//! accepted only in relaxed Rust): any other is checked every time. A check that met a
//! constant's evaluation failure, a query error or a delayed bug stores none.
//!
//! A crate's verdicts are one blob in the check store (`KIND_BODIES`, keyed by the body base):
//! the late inputs its check read (any value changed, none of them stands), a stable table, and
//! each body's facts by key. The table names definitions, modules, crates and symbols: their
//! process-local indices cannot survive another process or another load order. Resolution
//! computes def_key_in only for matching name-and-kind candidates (about 1.6 us per def,
//! measured), never for a crate's whole definition list.
//!
//! A replayed body is still parsed and its macros expanded (check.rs): the late inputs it reads,
//! the names its expansions write and the expansion records the early lints read come from that.
//!
//! Keys, decoding and encoding run on the pool: the definition keys are shared (`DefIndex`, each
//! computed once a check), the bodies decode in slices with a resolver each, and the blobs
//! encode side by side, each table's indices assigned by one thread in the bodies' order -- the
//! bytes written do not depend on the thread count.
//! Verify mode (cache Mode::Verify) checks every body and compares the stored verdicts under each
//! body's key with its check's facts.

use crate::cache::{def_key_in, def_kind_code};
use crate::program::{DefId, DefKind, Program, Sym};
use crate::tcx::Tcx;
use relax_types::body_facts::{BodyFacts, FactCodec, FactDecodec};
use relax_types::lint::par_each;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};
#[cfg(test)]
use std::cell::Cell;

/// A definition's stable identity, with name and kind narrowing the expensive key comparisons.
#[derive(Clone)]
struct DefEntry {
    /// The defining crate's identity, independent of the order crates were loaded.
    krate: u128,
    /// The spelling used to find candidates without interning new symbols.
    name: String,
    /// The cache's stable kind tag, so equally named items of other kinds are not candidates.
    kind: u32,
    /// The cache's definition key, distinguishing candidates within the crate.
    key: u128,
}

/// A worker's memo of the keys it computed (cache.rs `def_key_in`): parents and files recur.
#[derive(Default)]
struct Memo {
    keys: HashMap<DefId, u128>,
    files: HashMap<u32, u128>,
}

/// The program's definitions by crate, name and kind, with their stable keys: shared by every
/// table and every worker of a check, so a key is computed once, and only for the names asked.
pub(crate) struct DefIndex<'a> {
    /// The checked program supplies names and module ownership.
    prog: &'a Program,
    /// Collected types provide the impl identities used by definition keys.
    tcx: &'a Tcx,
    /// Crate identities in this program's crate order.
    idents: &'a [u128],
    /// Identity lookup, independent of the reading program's crate order.
    crate_ids: HashMap<u128, u32>,
    /// Every definition by crate: one pass, at the first name asked.
    crate_defs: OnceLock<Vec<Vec<DefId>>>,
    /// A crate's name-and-kind buckets, built when its first definition is asked.
    names: Vec<OnceLock<HashMap<(Sym, u32), Bucket>>>,
}

/// The definitions of one crate with one name and kind.
#[derive(Default)]
struct Bucket {
    /// In definition order.
    defs: Vec<DefId>,
    /// Computed when first asked.
    keys: OnceLock<Keys>,
}

/// A bucket's keys.
struct Keys {
    /// By position in the bucket's definitions.
    of: Vec<u128>,
    /// The definition a key names; None: two of them share it.
    only: HashMap<u128, Option<DefId>>,
}

/// Looks definitions up by their stored names, computing keys only for matching candidates.
impl<'a> DefIndex<'a> {
    /// `idents` names every crate of the program.
    pub(crate) fn new(prog: &'a Program, tcx: &'a Tcx, idents: &'a [u128]) -> DefIndex<'a> {
        DefIndex {
            prog, tcx, idents,
            crate_ids: idents.iter().enumerate().map(|(i, &k)| (k, i as u32)).collect(),
            crate_defs: OnceLock::new(),
            names: prog.crates.iter().map(|_| OnceLock::new()).collect(),
        }
    }

    /// The bucket of a name and kind in crate `krate`, its keys computed.
    fn bucket(&self, krate: u32, name: Sym, kind: u32, memo: &mut Memo) -> Option<(&Bucket, &Keys)> {
        let names = self.names.get(krate as usize)?.get_or_init(|| {
            let by_crate = self.crate_defs.get_or_init(|| {
                let mut by_crate = vec![Vec::new(); self.prog.crates.len()];
                for (i, def) in self.prog.defs.iter().enumerate() { by_crate[def.krate as usize].push(DefId(i as u32)); }
                by_crate
            });
            let mut names: HashMap<(Sym, u32), Bucket> = HashMap::new();
            for &d in &by_crate[krate as usize] {
                let def = self.prog.def(d);
                names.entry((def.name, def_kind_code(&def.kind))).or_default().defs.push(d);
            }
            names
        });
        let bucket = names.get(&(name, kind))?;
        // (the initialiser asks the index nothing, so no cell waits on itself)
        let keys = bucket.keys.get_or_init(|| {
            let of: Vec<u128> = bucket.defs.iter().map(|&d| def_key_in(self.prog, self.tcx, self.idents, &mut memo.keys, &mut memo.files, d)).collect();
            let mut only = HashMap::with_capacity(of.len());
            for (&key, &d) in of.iter().zip(&bucket.defs) { only.entry(key).and_modify(|x| *x = None).or_insert(Some(d)); }
            Keys { of, only }
        });
        Some((bucket, keys))
    }

    /// `d`'s stable key (cache.rs `def_key_in`).
    fn key(&self, d: DefId, memo: &mut Memo) -> u128 {
        let def = self.prog.def(d);
        let at = self.bucket(def.krate, def.name, def_kind_code(&def.kind), memo)
            .and_then(|(b, k)| b.defs.binary_search(&d).ok().map(|i| k.of[i]));
        at.unwrap_or_else(|| def_key_in(self.prog, self.tcx, self.idents, &mut memo.keys, &mut memo.files, d))
    }

    /// The stable entry of `d`; None: no definition of this program.
    fn entry(&self, d: DefId, memo: &mut Memo) -> Option<DefEntry> {
        if d.0 as usize >= self.prog.defs.len() { return None; }
        let def = self.prog.def(d);
        Some(DefEntry {
            krate: *self.idents.get(def.krate as usize)?,
            name: self.prog.syms.str(def.name).to_string(),
            kind: def_kind_code(&def.kind),
            key: self.key(d, memo),
        })
    }

    /// The one definition an entry names (no symbol interned); None: absent or ambiguous.
    fn resolve(&self, e: &DefEntry, memo: &mut Memo) -> Option<DefId> {
        let krate = *self.crate_ids.get(&e.krate)?;
        let name = self.prog.syms.get(&e.name)?;
        *self.bucket(krate, name, e.kind, memo)?.1.only.get(&e.key)?
    }

    /// The module a module's own definition owns; a block borrowing another module's def: None.
    fn module_of(&self, d: DefId) -> Option<u32> {
        let def = self.prog.def(d);
        if def.kind != DefKind::Mod { return None; }
        (self.prog.mods.get(def.sub as usize)?.def == d).then_some(def.sub)
    }
}

/// A blob's stable table.
#[derive(Clone, Default)]
struct Table {
    /// Stored definition names and keys in table order.
    defs: Vec<DefEntry>,
    /// Module definitions by definition index, so load-local module numbers are never written.
    modules: Vec<u32>,
    /// Crate identities in table order.
    crates: Vec<u128>,
    /// Symbol text in table order.
    syms: Vec<String>,
}

/// Builds a single table for a blob so its bodies share stable names.
pub(crate) struct FactTable<'i, 'a> {
    /// The definitions' keys, shared with every other table.
    index: &'i DefIndex<'a>,
    /// The entries in the order their indices were assigned.
    table: Table,
    /// This table's key memo.
    memo: Memo,
    /// Definition indices or failed stable names, so a failure is not recomputed per reference.
    def_indices: HashMap<DefId, Option<u32>>,
    /// Module indices or failed ownership checks, including block modules.
    module_indices: HashMap<u32, Option<u32>>,
    /// Crate indices already assigned to identities.
    crate_indices: HashMap<u128, u32>,
    /// Symbol indices already assigned to text.
    sym_indices: HashMap<String, u32>,
    /// A stored table's definitions by identity (`extend`), used again where they resolve to the
    /// definition named.
    def_at: HashMap<(u128, String, u32, u128), u32>,
    /// A stored table's modules by their definition's index (`extend`).
    module_at: HashMap<u32, u32>,
}

/// Assigns indices in the order the bodies name their values.
impl<'i, 'a> FactTable<'i, 'a> {
    /// Starts empty.
    pub(crate) fn new(index: &'i DefIndex<'a>) -> FactTable<'i, 'a> {
        FactTable {
            index, table: Table::default(), memo: Memo::default(),
            def_indices: HashMap::new(), module_indices: HashMap::new(),
            crate_indices: HashMap::new(), sym_indices: HashMap::new(),
            def_at: HashMap::new(), module_at: HashMap::new(),
        }
    }

    /// The table of a stored blob (`stored`), its entries kept at their indices (the facts of
    /// the bodies replayed from it name them) and new ones added after them; an entry already
    /// there is used again when it resolves to the value named.
    pub(crate) fn extend(stored: &FactResolver<'i, 'a>) -> FactTable<'i, 'a> {
        let table = Table::clone(&stored.table);
        let mut t = FactTable::new(stored.index);
        t.def_at = table.defs.iter().enumerate().rev().map(|(i, e)| ((e.krate, e.name.clone(), e.kind, e.key), i as u32)).collect();
        t.module_at = table.modules.iter().enumerate().rev().map(|(i, &d)| (d, i as u32)).collect();
        t.crate_indices = table.crates.iter().enumerate().rev().map(|(i, &k)| (k, i as u32)).collect();
        t.sym_indices = table.syms.iter().enumerate().rev().map(|(i, s)| (s.clone(), i as u32)).collect();
        t.table = table;
        t
    }

    /// Writes the stable table in index order so a new resolver needs no encoder-side state.
    pub(crate) fn write(&self, out: &mut Vec<u8>) {
        let mut w = W(out);
        w.u32(self.table.defs.len() as u32);
        for e in &self.table.defs { w.u128(e.krate); w.str(&e.name); w.u32(e.kind); w.u128(e.key); }
        w.u32(self.table.modules.len() as u32);
        for &m in &self.table.modules { w.u32(m); }
        w.u32(self.table.crates.len() as u32);
        for &k in &self.table.crates { w.u128(k); }
        w.u32(self.table.syms.len() as u32);
        for s in &self.table.syms { w.str(s); }
    }
}

/// Rejects definitions and modules whose stable names cannot find the original value uniquely.
impl FactCodec for FactTable<'_, '_> {
    /// Adds a definition only when its name finds exactly this DefId, remembering failures too.
    fn def(&mut self, d: DefId) -> Option<u32> {
        if let Some(&got) = self.def_indices.get(&d) { return got; }
        let got = (|| {
            let e = self.index.entry(d, &mut self.memo)?;
            if self.index.resolve(&e, &mut self.memo) != Some(d) { return None; }
            if let Some(&i) = self.def_at.get(&(e.krate, e.name.clone(), e.kind, e.key)) { return Some(i); }
            let i = u32::try_from(self.table.defs.len()).ok()?;
            self.table.defs.push(e);
            Some(i)
        })();
        self.def_indices.insert(d, got);
        got
    }

    /// Names a module by its own definition; a block borrowing another module's def is rejected.
    fn module(&mut self, m: u32) -> Option<u32> {
        if let Some(&got) = self.module_indices.get(&m) { return got; }
        let got = (|| {
            let d = self.index.prog.mods.get(m as usize)?.def;
            let def = self.def(d)?;
            if self.index.module_of(d) != Some(m) { return None; }
            if let Some(&i) = self.module_at.get(&def) { return Some(i); }
            let i = u32::try_from(self.table.modules.len()).ok()?;
            self.table.modules.push(def);
            Some(i)
        })();
        self.module_indices.insert(m, got);
        got
    }

    /// Deduplicates crate identities so a later load can assign different crate numbers.
    fn krate(&mut self, k: u32) -> Option<u32> {
        let ident = *self.index.idents.get(k as usize)?;
        if let Some(&i) = self.crate_indices.get(&ident) { return Some(i); }
        let i = u32::try_from(self.table.crates.len()).ok()?;
        self.table.crates.push(ident);
        self.crate_indices.insert(ident, i);
        Some(i)
    }

    /// Deduplicates symbol text so no interner indices enter stored facts.
    fn sym(&mut self, s: Sym) -> Option<u32> {
        let name = self.index.prog.syms.str(s);
        if let Some(&i) = self.sym_indices.get(name) { return Some(i); }
        let i = u32::try_from(self.table.syms.len()).ok()?;
        self.table.syms.push(name.to_string());
        self.sym_indices.insert(name.to_string(), i);
        Some(i)
    }
}

/// Computes the keys an encoding will ask, naming nothing: run over slices of the bodies on the
/// pool, it leaves the one thread that assigns a table's indices only look-ups.
struct WarmKeys<'i, 'a> {
    index: &'i DefIndex<'a>,
    memo: Memo,
    seen: HashSet<DefId>,
}

/// Answers every name so that a body is walked to its end.
impl FactCodec for WarmKeys<'_, '_> {
    fn def(&mut self, d: DefId) -> Option<u32> {
        if (d.0 as usize) < self.index.prog.defs.len() && self.seen.insert(d) { self.index.key(d, &mut self.memo); }
        Some(0)
    }
    fn module(&mut self, m: u32) -> Option<u32> {
        if let Some(module) = self.index.prog.mods.get(m as usize) { self.def(module.def); }
        Some(0)
    }
    fn krate(&mut self, _: u32) -> Option<u32> { Some(0) }
    fn sym(&mut self, _: Sym) -> Option<u32> { Some(0) }
}

/// A table in the reading program, resolving only requested entries and memoizing misses too.
pub(crate) struct FactResolver<'i, 'a> {
    /// The reading program's definitions by stable name.
    index: &'i DefIndex<'a>,
    /// The stored table, shared by the resolvers of its blob (`fork`).
    table: Arc<Table>,
    /// This resolver's key memo.
    memo: Memo,
    /// Queried definitions; None keeps an absent or ambiguous one from being retried.
    resolved_defs: HashMap<u32, Option<DefId>>,
    /// Queried symbols, including names absent from this program's interner.
    resolved_syms: HashMap<u32, Option<Sym>>,
}

/// Reconstructs table state without carrying anything from the encoding program's tables.
impl<'i, 'a> FactResolver<'i, 'a> {
    /// Reads one table prefix, leaving body bytes to their own codec and rejecting malformed entries.
    pub(crate) fn read(index: &'i DefIndex<'a>, bytes: &mut &[u8]) -> Option<FactResolver<'i, 'a>> {
        if index.idents.len() != index.prog.crates.len() { return None; }
        let mut r = R(*bytes);
        let mut table = Table::default();
        for _ in 0..r.u32()? {
            table.defs.push(DefEntry { krate: r.u128()?, name: r.str()?, kind: r.u32()?, key: r.u128()? });
        }
        for _ in 0..r.u32()? {
            let def = r.u32()?;
            if def as usize >= table.defs.len() { return None; }
            table.modules.push(def);
        }
        for _ in 0..r.u32()? { table.crates.push(r.u128()?); }
        for _ in 0..r.u32()? { table.syms.push(r.str()?); }
        *bytes = r.0;
        Some(FactResolver { index, table: Arc::new(table), memo: Memo::default(), resolved_defs: HashMap::new(), resolved_syms: HashMap::new() })
    }

    /// A resolver of the same table for another worker.
    fn fork(&self) -> FactResolver<'i, 'a> {
        FactResolver { index: self.index, table: self.table.clone(), memo: Memo::default(), resolved_defs: HashMap::new(), resolved_syms: HashMap::new() }
    }
}

/// Maps stored indices to current values without interning names or accepting ambiguous keys.
impl FactDecodec for FactResolver<'_, '_> {
    /// Computes keys only for matching name-and-kind candidates and requires exactly one match.
    fn def(&mut self, i: u32) -> Option<DefId> {
        if let Some(&got) = self.resolved_defs.get(&i) { return got; }
        let got = self.index.resolve(self.table.defs.get(i as usize)?, &mut self.memo);
        self.resolved_defs.insert(i, got);
        got
    }

    /// Uses a module definition's documented sub index and verifies that it owns that module.
    fn module(&mut self, i: u32) -> Option<u32> {
        let def = *self.table.modules.get(i as usize)?;
        let d = self.def(def)?;
        self.index.module_of(d)
    }

    /// Resolves a crate identity so reordered loads do not change the fact's meaning.
    fn krate(&mut self, i: u32) -> Option<u32> {
        self.index.crate_ids.get(self.table.crates.get(i as usize)?).copied()
    }

    /// Finds existing symbol text without mutating the reading program's symbol table.
    fn sym(&mut self, i: u32) -> Option<Sym> {
        if let Some(&got) = self.resolved_syms.get(&i) { return got; }
        let got = self.index.prog.syms.get(self.table.syms.get(i as usize)?);
        self.resolved_syms.insert(i, got);
        got
    }
}

/// `items` in the slices the pool's workers take: a few each, so an unevenly costly one does not
/// leave the others idle.
fn slices<T>(items: &[T]) -> std::slice::Chunks<'_, T> {
    items.chunks(items.len().div_ceil(crate::preload::jobs() * 4).max(1))
}

/// A body to decode: its blob (an index into the resolvers), the owner and the stored bytes.
type Stored<'r> = (usize, DefId, &'r [u8]);

/// Each stored body's facts, in `bodies`' order, decoded in slices on the pool (None: a name
/// this program does not have). A blob's bodies are adjacent.
fn decode_bodies(tables: &[Option<FactResolver>], bodies: &[Stored]) -> Vec<(DefId, Option<BodyFacts>)> {
    let tasks: Vec<&[Stored]> = slices(bodies).collect();
    par_each(&tasks, |task| {
        let mut resolver: Option<(usize, FactResolver)> = None;
        task.iter().map(|&(bi, d, bytes)| {
            if resolver.as_ref().is_none_or(|r| r.0 != bi) { resolver = tables[bi].as_ref().map(|t| (bi, t.fork())); }
            (d, resolver.as_mut().and_then(|r| BodyFacts::decode(bytes, &mut r.1)))
        }).collect::<Vec<_>>()
    }).into_iter().flatten().collect()
}

/// One blob to encode: the stored table it extends, if any, and the facts to add.
struct Encode<'r, 'i, 'a> {
    extends: Option<FactResolver<'i, 'a>>,
    facts: &'r [(DefId, BodyFacts)],
}

/// One blob encoded: its table, and each body that has a stable encoding.
struct Encoded<'i, 'a> {
    table: FactTable<'i, 'a>,
    bodies: Vec<(DefId, Vec<u8>)>,
}

/// Encodes the blobs on the pool, the keys first (`WarmKeys`, in slices across all of them),
/// then each blob's table by one thread in its bodies' order.
fn encode_blobs<'i, 'a>(index: &'i DefIndex<'a>, blobs: &[Encode<'_, 'i, 'a>]) -> Vec<Encoded<'i, 'a>> {
    let warm: Vec<&[(DefId, BodyFacts)]> = blobs.iter().flat_map(|b| slices(b.facts)).collect();
    par_each(&warm, |facts| {
        let mut keys = WarmKeys { index, memo: Memo::default(), seen: HashSet::new() };
        let mut scratch = Vec::new();
        for (_, f) in facts.iter() {
            scratch.clear();
            f.encode(&mut keys, &mut scratch);
        }
    });
    // (the biggest first: the pool's workers end together)
    let mut order: Vec<usize> = (0..blobs.len()).collect();
    order.sort_by_key(|&i| (std::cmp::Reverse(blobs[i].facts.len()), i));
    let mut out: Vec<(usize, Encoded)> = order.iter().copied().zip(par_each(&order, |&i| {
        let blob = &blobs[i];
        let mut table = blob.extends.as_ref().map_or_else(|| FactTable::new(index), FactTable::extend);
        let mut bodies = Vec::new();
        for (d, f) in blob.facts {
            let mut bytes = Vec::new();
            if f.encode(&mut table, &mut bytes) { bodies.push((*d, bytes)); }
        }
        Encoded { table, bodies }
    })).collect();
    out.sort_by_key(|x| x.0);
    out.into_iter().map(|x| x.1).collect()
}

/// The blob format's version: a blob of another is no blob of this check's (it is in the key).
pub(crate) const BLOB_VERSION: u32 = 2;

/// One fresh crate's stored body verdicts as this check read them.
struct Blob {
    /// The crate.
    krate: u32,
    /// Its body base: the blob's store key.
    key: u128,
    /// The payload when it stands (its late inputs unchanged), else empty.
    raw: Vec<u8>,
    /// The table's range in `raw`.
    table: (usize, usize),
    /// Each stored body's facts: body key -> range in `raw`.
    entries: HashMap<u128, (usize, usize)>,
}

/// What `Bodies` counted.
#[derive(Default)]
pub(crate) struct Stats {
    /// The owners whose verdicts can be stored.
    pub(crate) owners: usize,
    /// The owners replayed from stored verdicts.
    pub(crate) replayed: usize,
    /// Verify: the stored verdicts compared, and those that differ.
    pub(crate) verified: usize,
    pub(crate) differ: usize,
    /// The verdicts this check stored anew.
    pub(crate) stored: usize,
    /// The replayed owners checked after all (lint_imports::Judge), and those whose stored
    /// verdict differed from what their check found.
    pub(crate) rechecked: usize,
    pub(crate) recheck_differ: usize,
    /// Where the time went: keys, blob reads and decoding before the bodies; encoding after.
    pub(crate) open: std::time::Duration,
    pub(crate) store: std::time::Duration,
}

/// One check's body verdicts (module doc): the replayed owners, and after the bodies the facts
/// to store.
pub(crate) struct Bodies {
    /// Verify mode: compare, never replay.
    verify: bool,
    /// The check stores what it finds.
    write: bool,
    /// By fresh crate.
    blobs: Vec<Blob>,
    /// The owners whose verdicts can be stored: owner -> (blob, body key).
    owners: HashMap<DefId, (usize, u128)>,
    /// The owners replayed, and in Verify mode the stored facts of the owners with a verdict.
    replayed: HashSet<DefId>,
    expected: HashMap<DefId, BodyFacts>,
    /// The fresh owners' facts to store (`collect`), canonical.
    fresh: Vec<(DefId, BodyFacts)>,
    /// By crate: checked (a stored verdict keeps the import uses in their modules).
    checked: Vec<bool>,
    pub(crate) stats: Stats,
}

impl Bodies {
    /// Before the bodies: each fresh crate's blob, each storable owner's key among `fns`, and the
    /// stored facts of the owners whose verdict stands (to replay: none in Verify mode).
    pub(crate) fn open(reuse: &mut crate::check_reuse::Reuse, prog: &Program, tcx: &Tcx, fresh: &[u32], fns: &[(crate::borrowck::body::CheckedBody, bool)]) -> (Bodies, Vec<(DefId, BodyFacts)>) {
        let t0 = std::time::Instant::now();
        let mut b = Bodies {
            verify: reuse.verifying(), write: reuse.writes(), blobs: Vec::new(), owners: HashMap::new(),
            replayed: HashSet::new(), expected: HashMap::new(), fresh: Vec::new(), checked: vec![false; prog.crates.len()],
            stats: Stats::default(),
        };
        for &c in reuse.checked() { b.checked[c as usize] = true; }
        let mut slot: Vec<Option<usize>> = vec![None; prog.crates.len()];
        for &c in fresh {
            let Some(key) = reuse.body_base(prog, c) else { continue };
            slot[c as usize] = Some(b.blobs.len());
            b.blobs.push(Blob { krate: c, key, raw: Vec::new(), table: (0, 0), entries: HashMap::new() });
        }
        let idents = reuse.idents().to_vec();
        let index = DefIndex::new(prog, tcx, &idents);
        // (owner, blob, its file and that file's digest)
        let mut owned = Vec::new();
        for (owner, _) in fns {
            if owner.kind != crate::borrowck::body::BodyKind::Function { continue; }
            let d = owner.owner;
            let def = prog.def(d);
            let Some(bi) = slot.get(def.krate as usize).copied().flatten() else { continue };
            let (Some(pf), Some(dg)) = (prog.files.get(def.file as usize), reuse.digest(def.file as usize)) else { continue };
            owned.push((d, bi, pf, dg.clone()));
        }
        let blobs = &b.blobs;
        let tasks: Vec<_> = slices(&owned).collect();
        // (owner, blob, owner key, body key)
        let keyed: Vec<(DefId, usize, u128, u128)> = par_each(&tasks, |task| {
            let mut memo = Memo::default();
            task.iter().filter_map(|(d, bi, pf, dg)| {
                let text = crate::cache::owner_body_hash(pf, dg, prog.def(*d).item)?;
                let owner_key = index.key(*d, &mut memo);
                let mut h = crate::sip::Sip128::new();
                h.str("relax-check-body");
                h.u128(blobs[*bi].key);
                h.u128(owner_key);
                h.u128(text);
                Some((*d, *bi, owner_key, h.finish128()))
            }).collect::<Vec<_>>()
        }).into_iter().flatten().collect();
        // two owners of one stable identity: neither is stored (a verdict names no other's facts)
        let mut seen: HashMap<(usize, u128), usize> = HashMap::new();
        for k in &keyed { *seen.entry((k.1, k.2)).or_default() += 1; }
        b.owners = keyed.into_iter().filter(|k| seen[&(k.1, k.2)] == 1).map(|(d, bi, _, key)| (d, (bi, key))).collect();
        b.stats.owners = b.owners.len();
        // the blobs whose late inputs stand
        let mut late_memo: HashMap<(String, u8, String), u128> = HashMap::new();
        let keys: Vec<u128> = b.blobs.iter().map(|x| x.key).collect();
        for (blob, raw) in b.blobs.iter_mut().zip(reuse.body_blobs(&keys)) {
            let Some(raw) = raw else { continue };
            let Some(parsed) = parse_blob(&raw) else { continue };
            // (a blob bound to another worktree: its crate's bodies are checked)
            let Some(late) = reuse.unstow_late(parsed.tree, parsed.late) else { continue };
            let stands = late.iter().all(|(c, kind, name, hash)| {
                *late_memo.entry((c.clone(), *kind, name.clone())).or_insert_with(|| crate::check_reuse::late_now(c, *kind, name)) == *hash
            });
            if !stands { continue; }
            blob.table = parsed.table;
            blob.entries = parsed.entries;
            blob.raw = raw;
        }
        // the owners whose verdicts stand: decoded with their blob's table
        let mut by_blob: Vec<Vec<(DefId, u128)>> = vec![Vec::new(); b.blobs.len()];
        for (&d, &(bi, key)) in &b.owners { if b.blobs[bi].entries.contains_key(&key) { by_blob[bi].push((d, key)); } }
        let mut tables = Vec::new();
        let mut stored: Vec<Stored> = Vec::new();
        for (bi, (blob, mut want)) in b.blobs.iter().zip(by_blob).enumerate() {
            let mut table = &blob.raw[blob.table.0..blob.table.1];
            tables.push(if want.is_empty() { None } else { FactResolver::read(&index, &mut table) });
            if tables[bi].is_none() { continue; }
            want.sort_unstable();
            stored.extend(want.into_iter().map(|(d, key)| { let (lo, hi) = blob.entries[&key]; (bi, d, &blob.raw[lo..hi]) }));
        }
        let mut replay = Vec::new();
        for (d, facts) in decode_bodies(&tables, &stored) {
            let Some(facts) = facts else { continue };
            if b.verify { b.expected.insert(d, facts); continue; }
            #[cfg(test)]
            let facts = test_dropped_uses(prog, d, facts);
            b.replayed.insert(d);
            replay.push((d, facts));
        }
        b.stats.replayed = b.replayed.len();
        b.stats.open = t0.elapsed();
        (b, replay)
    }

    /// The owners replayed.
    pub(crate) fn replayed(&self) -> &HashSet<DefId> { &self.replayed }

    /// The replayed owners `again` checked after all (lint_imports::Judge: a crate's import
    /// reports wait on them), `facts` their facts (`unclean`: the failed ones), taken out of the
    /// replayed: each one's stored verdict against its check, the differences described (a
    /// verdict that lacked a use is how a report would have been false), and its facts stored
    /// anew, as a checked owner's.
    pub(crate) fn rechecked(&mut self, prog: &Program, tcx: &Tcx, idents: &[u128], facts: &[(DefId, BodyFacts)], unclean: &HashSet<DefId>, again: &[DefId]) -> Vec<String> {
        let mut out = Vec::new();
        let none = BodyFacts::default();
        let mut by_blob: HashMap<usize, Vec<DefId>> = HashMap::new();
        let index = DefIndex::new(prog, tcx, idents);
        for &d in again {
            if self.replayed.remove(&d) { by_blob.entry(self.owners[&d].0).or_default().push(d); }
        }
        for (bi, mut ds) in by_blob {
            ds.sort_unstable();
            let blob = &self.blobs[bi];
            let mut table = &blob.raw[blob.table.0..blob.table.1];
            let mut resolver = FactResolver::read(&index, &mut table);
            for d in ds {
                self.stats.rechecked += 1;
                let (lo, hi) = blob.entries[&self.owners[&d].1];
                let stored = resolver.as_mut().and_then(|r| BodyFacts::decode(&blob.raw[lo..hi], r));
                let fresh = if unclean.contains(&d) { None } else {
                    let f = facts.binary_search_by_key(&d, |x| x.0).map_or(&none, |i| &facts[i].1);
                    f.stored(prog, prog.def(d).krate).map(|mut f| { f.retain_uses(prog, |c| self.checked[c as usize]); f.canonical() })
                };
                let why = match (&stored, &fresh) {
                    (Some(s), Some(f)) => s.canonical().first_difference(prog, f),
                    (_, None) => Some("the body's check failed or left facts with positions".to_string()),
                    (None, Some(_)) => Some("its stored verdict reads no more".to_string()),
                };
                if let Some(why) = why {
                    self.stats.recheck_differ += 1;
                    out.push(format!("`{}`: {}", prog.def_path(d), why));
                }
                if let Some(f) = fresh.filter(|_| self.write && !self.verify) { self.fresh.push((d, f)); }
            }
        }
        out
    }

    /// Verify mode: the stored verdicts are compared, none replayed.
    pub(crate) fn verifying(&self) -> bool { self.verify }

    /// After the bodies (and their anonymous constants), before the facts are published: the
    /// facts of each fresh owner whose check was clean (`unclean`: the others) and that hold no
    /// position, to store. Verify mode: each against its stored verdict; the differences, as the
    /// check's internal errors.
    pub(crate) fn collect(&mut self, prog: &Program, facts: &[(DefId, BodyFacts)], unclean: &HashSet<DefId>) -> Vec<String> {
        let mut out = Vec::new();
        let mut owners: Vec<DefId> = self.owners.keys().copied().filter(|d| !self.replayed.contains(d)).collect();
        owners.sort_unstable();
        let none = BodyFacts::default();
        let checked = &self.checked;
        let tasks: Vec<&[DefId]> = slices(&owners).collect();
        let found: Vec<(DefId, Option<BodyFacts>)> = par_each(&tasks, |task| task.iter().map(|&d| {
            let stored = if unclean.contains(&d) { None } else {
                let f = facts.binary_search_by_key(&d, |x| x.0).map_or(&none, |i| &facts[i].1);
                f.stored(prog, prog.def(d).krate).map(|mut f| { f.retain_uses(prog, |c| checked[c as usize]); f.canonical() })
            };
            (d, stored)
        }).collect::<Vec<_>>()).into_iter().flatten().collect();
        for (d, stored) in found {
            let failed = unclean.contains(&d);
            if let Some(expected) = self.expected.remove(&d) {
                self.stats.verified += 1;
                let why = match &stored {
                    None if failed => Some("the body's check failed or met a file the load skipped".to_string()),
                    None => Some("the body's check left facts with positions (a lint, an expectation, a note)".to_string()),
                    Some(f) => expected.canonical().first_difference(prog, f),
                };
                if let Some(why) = why {
                    self.stats.differ += 1;
                    out.push(format!("internal: a stored body verdict differs from the body's check: `{}`: {}", prog.def_path(d), why));
                }
            }
            if let Some(f) = stored.filter(|_| self.write && !self.verify) { self.fresh.push((d, f)); }
        }
        out
    }

    /// At the end of the check: the blob of each fresh crate with a body checked and stored anew,
    /// its replayed bodies' facts as they were (`blocked`: the check met a failure no body is
    /// charged with -- nothing stored), handed to `reuse` to store. What was counted.
    pub(crate) fn store(mut self, reuse: &mut crate::check_reuse::Reuse, prog: &Program, tcx: &Tcx, blocked: bool) -> Stats {
        if !self.write || self.verify { return self.stats; }
        let t0 = std::time::Instant::now();
        let idents = reuse.idents().to_vec();
        let mut fresh: Vec<Vec<(DefId, BodyFacts)>> = (0..self.blobs.len()).map(|_| Vec::new()).collect();
        if !blocked {
            for (d, f) in std::mem::take(&mut self.fresh) { fresh[self.owners[&d].0].push((d, f)); }
        }
        let mut replayed: Vec<Vec<u128>> = vec![Vec::new(); self.blobs.len()];
        for d in &self.replayed { let (bi, key) = self.owners[d]; replayed[bi].push(key); }
        let (mut new, mut keep) = (Vec::new(), Vec::new());
        let index = DefIndex::new(prog, tcx, &idents);
        let (mut which, mut jobs) = (Vec::new(), Vec::new());
        for (bi, blob) in self.blobs.iter().enumerate() {
            if fresh[bi].is_empty() {
                if !blob.raw.is_empty() { keep.push((blob.key, blob.raw.clone())); }
                continue;
            }
            // the stored table, extended, while its bodies are replayed (their facts name its
            // indices: carried only with it); else a new one
            let extends = if replayed[bi].is_empty() { None } else {
                let mut t = &blob.raw[blob.table.0..blob.table.1];
                FactResolver::read(&index, &mut t)
            };
            which.push(bi);
            jobs.push(Encode { extends, facts: &fresh[bi] });
        }
        let late = crate::sip::late_inputs();
        for ((&bi, job), encoded) in which.iter().zip(&jobs).zip(encode_blobs(&index, &jobs)) {
            let blob = &self.blobs[bi];
            let carried: &[u128] = if job.extends.is_some() { &replayed[bi] } else { &[] };
            self.stats.stored += encoded.bodies.len();
            let mut entries: Vec<(u128, &[u8])> = carried.iter().map(|key| { let (lo, hi) = blob.entries[key]; (*key, &blob.raw[lo..hi]) }).collect();
            entries.extend(encoded.bodies.iter().map(|(d, v)| (self.owners[d].1, v.as_slice())));
            entries.sort_unstable_by_key(|e| e.0);
            entries.dedup_by_key(|e| e.0);
            new.push((blob.key, write_blob(reuse.stow_late(reuse.late_inputs_of(prog, blob.krate, &late)), &encoded.table, &entries)));
        }
        reuse.put_bodies(new, keep);
        self.stats.store = t0.elapsed();
        self.stats
    }
}

/// A test's stand-in for a stored verdict that lacks a use (check_reuse_tests): the stored
/// facts of the owner whose path ends with RELAX_CHECK_REUSE_DROP_USES hold no import uses.
#[cfg(test)]
fn test_dropped_uses(prog: &Program, d: DefId, mut facts: BodyFacts) -> BodyFacts {
    if std::env::var("RELAX_CHECK_REUSE_DROP_USES").is_ok_and(|n| prog.def_path(d).ends_with(n.as_str())) {
        facts.import_uses = Default::default();
    }
    facts
}

/// A blob: the version, the worktree it is bound to and the late inputs (crate, kind, name, value)
/// as check_reuse.rs stores them (`Reuse::stow_late`: tree 0, worktree-free), the table (its
/// length first), the bodies by key (key, length, facts).
fn write_blob((tree, late): (u128, Vec<(String, u8, String, u128)>), table: &FactTable<'_, '_>, entries: &[(u128, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut tb = Vec::new();
    table.write(&mut tb);
    let mut w = W(&mut out);
    w.u32(BLOB_VERSION);
    w.u128(tree);
    w.u32(late.len() as u32);
    for (c, kind, name, hash) in &late { w.str(c); w.u8(*kind); w.str(name); w.u128(*hash); }
    w.u32(tb.len() as u32);
    w.0.extend_from_slice(&tb);
    w.u32(entries.len() as u32);
    for (key, bytes) in entries { w.u128(*key); w.u32(bytes.len() as u32); w.0.extend_from_slice(bytes); }
    out
}

/// A blob read (`write_blob`): its worktree and late inputs as stored, and the table's and each
/// body's range.
struct Parsed {
    tree: u128,
    late: Vec<(String, u8, String, u128)>,
    table: (usize, usize),
    entries: HashMap<u128, (usize, usize)>,
}

fn parse_blob(p: &[u8]) -> Option<Parsed> {
    let mut r = R(p);
    let at = |r: &R| p.len() - r.0.len();
    if r.u32()? != BLOB_VERSION { return None; }
    let tree = r.u128()?;
    let mut late = Vec::new();
    for _ in 0..r.u32()? { late.push((r.str()?, r.u8()?, r.str()?, r.u128()?)); }
    let n = r.u32()? as usize;
    let lo = at(&r);
    r.take(n)?;
    let table = (lo, lo + n);
    let mut entries = HashMap::new();
    for _ in 0..r.u32()? {
        let key = r.u128()?;
        let n = r.u32()? as usize;
        let lo = at(&r);
        r.take(n)?;
        entries.insert(key, (lo, lo + n));
    }
    r.0.is_empty().then_some(Parsed { tree, late, table, entries })
}

/// Little-endian table output, following check_reuse's length-prefixed encoding.
struct W<'a>(&'a mut Vec<u8>);

/// Keeps the table's scalar and string encoding together so the reader mirrors it.
impl W<'_> {
    /// Writes a late input's kind.
    fn u8(&mut self, x: u8) { self.0.push(x); }
    /// Writes a table count or index in a process-independent byte order.
    fn u32(&mut self, x: u32) { self.0.extend_from_slice(&x.to_le_bytes()); }
    /// Writes an identity or key without depending on machine endianness.
    fn u128(&mut self, x: u128) { self.0.extend_from_slice(&x.to_le_bytes()); }
    /// Prefixes UTF-8 text with its byte length so adjacent names remain distinct.
    fn str(&mut self, s: &str) { self.u32(s.len() as u32); self.0.extend_from_slice(s.as_bytes()); }
}

/// A table-prefix reader whose remaining slice preserves the body bytes following the table.
struct R<'a>(&'a [u8]);

/// Checks byte availability before every scalar or text read, avoiding limits unrelated to the input.
impl<'a> R<'a> {
    /// Takes an available prefix, rejecting truncation before splitting the input.
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if self.0.len() < n { return None; }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Some(a)
    }
    /// Reads a late input's kind.
    fn u8(&mut self) -> Option<u8> { Some(self.take(1)?[0]) }
    /// Reads a count or index in the writer's little-endian order.
    fn u32(&mut self) -> Option<u32> { Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?)) }
    /// Reads a complete crate identity or definition key.
    fn u128(&mut self) -> Option<u128> { Some(u128::from_le_bytes(self.take(16)?.try_into().ok()?)) }
    /// Rejects truncated or invalid UTF-8 names instead of inventing a replacement symbol.
    fn str(&mut self) -> Option<String> { let n = self.u32()? as usize; String::from_utf8(self.take(n)?.to_vec()).ok() }
}

#[cfg(test)]
thread_local! {
    /// Opts one check on the test thread into the codec proof without changing ordinary checks.
    pub(crate) static FACT_CODEC_CHECK: Cell<bool> = const { Cell::new(false) };
    /// The checked owners the proof found unstorable (facts with positions), by path.
    pub(crate) static FACT_CODEC_REFUSED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Proves stored facts keep their meaning with a fresh resolver, before publishing the original facts.
#[cfg(test)]
pub(crate) fn assert_round_trip(prog: &Program, tcx: &Tcx, own_all: &[bool], facts: &[(DefId, relax_types::body_facts::BodyFacts)]) {
    let idents: Vec<_> = (0..prog.crates.len()).map(|k| crate::check_reuse::ident(prog, k as u32)).collect();
    let index = DefIndex::new(prog, tcx, &idents);
    let mut table = FactTable::new(&index);
    let mut encoded = Vec::new();
    let mut storable = Vec::new();
    let mut failed = 0;
    for (owner, facts) in facts {
        let krate = prog.def(*owner).krate;
        if !own_all[krate as usize] { continue; }
        let Some(stored) = facts.stored(prog, krate) else {
            FACT_CODEC_REFUSED.with(|r| r.borrow_mut().push(prog.def_path(*owner)));
            continue;
        };
        let mut bytes = Vec::new();
        if stored.encode(&mut table, &mut bytes) { encoded.push((*owner, bytes)); storable.push((*owner, stored)); } else { failed += 1; }
    }
    let mut bytes = Vec::new();
    table.write(&mut bytes);
    // the pool's encoding, from keys nothing computed yet, writes the bytes one thread writes:
    // two blobs of the same bodies side by side
    let cold = DefIndex::new(prog, tcx, &idents);
    let jobs = [Encode { extends: None, facts: &storable }, Encode { extends: None, facts: &storable }];
    for pooled in encode_blobs(&cold, &jobs) {
        let mut pooled_table = Vec::new();
        pooled.table.write(&mut pooled_table);
        assert!(pooled_table == bytes, "the pool's body-fact table differs from one thread's");
        assert!(pooled.bodies == encoded, "the pool's body-fact bytes differ from one thread's");
    }
    // a stored table extended by its own bodies adds nothing and writes them as they were
    let mut tail = bytes.as_slice();
    let read = FactResolver::read(&cold, &mut tail).expect("body-fact table did not decode");
    assert!(tail.is_empty(), "body-fact table left trailing bytes");
    let again = encode_blobs(&cold, &[Encode { extends: Some(read.fork()), facts: &storable }]).remove(0);
    let mut extended = Vec::new();
    again.table.write(&mut extended);
    assert!(extended == bytes && again.bodies == encoded, "a stored table extended by its own bodies changed");
    // each body decodes to its facts, in slices on the pool, in the order asked
    let tables = [Some(read)];
    let asked: Vec<Stored> = encoded.iter().map(|(d, b)| (0, *d, b.as_slice())).collect();
    let decoded = decode_bodies(&tables, &asked);
    assert_eq!(decoded.len(), storable.len(), "a body was not decoded");
    for ((owner, stored), (d, facts)) in storable.iter().zip(decoded) {
        assert_eq!(*owner, d, "bodies decoded out of order");
        let facts = facts.unwrap_or_else(|| panic!("body facts did not decode: {}", prog.def_path(d)));
        assert!(stored.same_stored(&facts), "body facts changed through the store codec: {}", prog.def_path(d));
    }
    assert!(!encoded.is_empty(), "no body facts exercised the store codec");
    assert_eq!(failed, 0, "storable test owners had no stable fact encoding");
}
