//! Portable zero-dependency binary disk cache (`P2SC`) for [`CachedSolvedBundle`].
//!
//! Persists the active solved crafting graph, all pre-solved strategy policies, and request/price
//! metadata under `<data_dir>/cache/last_solved_cache.bin` using an atomic sibling-temp rename so
//! interactive Copilot and Strategy Simulator remain instant across restarts without re-solving.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use poe2_core::{
    AffixDef, AffixId, AffixSlot, AffixSpecial, BoneTier, CurrencyId, ItemFlags, ItemKey,
    LichTarget, Provenance,
};
use poe2_market::MarketPrices;
use poe2_solver::{
    ACTION_NONE, ACTION_SALVAGE, Action, ActionKind, BuiltWandGraph, BuiltWandGraphMeta,
    CachedStrategyPolicy, CraftGraph, CraftPool, CraftSolveConfig, Outcome, StrategyKind,
};
use serde::{Deserialize, Serialize};

use crate::catalog_bridge::{SolveRequest, WandCatalogDto, find_item_class_spec};
use crate::server::{CachedSolvedBundle, RuntimeDataSnapshot};

const P2SC_MAGIC: [u8; 4] = *b"P2SC";
// v7: initial-catalyst quality layer state map (`init_quality_key_to_state_pairs`).
const P2SC_VERSION: u32 = 7;
const HEADER_LEN: usize = 16;

const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_JSON_BYTES: usize = 64 * 1024 * 1024;
const MAX_STATES: usize = 300_000;
const MAX_ACTIONS: usize = 4_000_000;
const MAX_OUTCOMES: usize = 35_000_000;
const MAX_AFFIX_DEFS: usize = 1_048_576;
const MAX_CURRENCIES: usize = 65_536;
const MAX_POLICIES: usize = 8;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

const CACHE_FILE_NAME: &str = "last_solved_cache.bin";

#[inline]
fn fnv1a_update(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV_PRIME);
    }
    h
}

struct HashingWriter<W: Write> {
    inner: W,
    hash: u64,
}

impl<W: Write> HashingWriter<W> {
    const fn new(inner: W) -> Self {
        Self {
            inner,
            hash: FNV_OFFSET,
        }
    }

    fn write_all_hashed(&mut self, buf: &[u8]) -> std::io::Result<()> {
        self.hash = fnv1a_update(self.hash, buf);
        self.inner.write_all(buf)
    }

    fn write_u8(&mut self, v: u8) -> std::io::Result<()> {
        self.write_all_hashed(&[v])
    }

    fn write_u16(&mut self, v: u16) -> std::io::Result<()> {
        self.write_all_hashed(&v.to_le_bytes())
    }

    fn write_u32(&mut self, v: u32) -> std::io::Result<()> {
        self.write_all_hashed(&v.to_le_bytes())
    }

    fn write_u64(&mut self, v: u64) -> std::io::Result<()> {
        self.write_all_hashed(&v.to_le_bytes())
    }

    fn write_u128(&mut self, v: u128) -> std::io::Result<()> {
        self.write_all_hashed(&v.to_le_bytes())
    }

    fn write_bytes_section(&mut self, data: &[u8]) -> std::io::Result<()> {
        let len = u32::try_from(data.len()).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidInput, "section too large")
        })?;
        self.write_u32(len)?;
        self.write_all_hashed(data)
    }
}

struct HashingReader<R: Read> {
    inner: R,
    hash: u64,
}

impl<R: Read> HashingReader<R> {
    const fn new(inner: R) -> Self {
        Self {
            inner,
            hash: FNV_OFFSET,
        }
    }

    fn read_exact_hashed(&mut self, buf: &mut [u8]) -> Result<(), String> {
        self.inner
            .read_exact(buf)
            .map_err(|e| format!("unexpected EOF or read error: {e}"))?;
        self.hash = fnv1a_update(self.hash, buf);
        Ok(())
    }

    fn read_u8(&mut self) -> Result<u8, String> {
        let mut b = [0u8; 1];
        self.read_exact_hashed(&mut b)?;
        Ok(b[0])
    }

    fn read_bool(&mut self) -> Result<bool, String> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(format!("invalid bool byte: {other}")),
        }
    }

    fn read_u16(&mut self) -> Result<u16, String> {
        let mut b = [0u8; 2];
        self.read_exact_hashed(&mut b)?;
        Ok(u16::from_le_bytes(b))
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        let mut b = [0u8; 4];
        self.read_exact_hashed(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    fn read_u64(&mut self) -> Result<u64, String> {
        let mut b = [0u8; 8];
        self.read_exact_hashed(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }

    fn read_u128(&mut self) -> Result<u128, String> {
        let mut b = [0u8; 16];
        self.read_exact_hashed(&mut b)?;
        Ok(u128::from_le_bytes(b))
    }

    fn read_bounded_bytes(&mut self, max_len: usize) -> Result<Vec<u8>, String> {
        let len = self.read_u32()? as usize;
        if len > max_len {
            return Err(format!("section length {len} exceeds bound {max_len}"));
        }
        let mut buf = vec![0u8; len];
        self.read_exact_hashed(&mut buf)?;
        Ok(buf)
    }

    fn verify_eof_and_checksum(&mut self, expected_checksum: u64) -> Result<(), String> {
        let mut extra = [0u8; 1];
        match self.inner.read(&mut extra) {
            Ok(0) => {}
            Ok(_) => return Err("unexpected trailing bytes after P2SC payload".to_owned()),
            Err(e) => return Err(format!("EOF check failed: {e}")),
        }
        if self.hash != expected_checksum {
            return Err(format!(
                "P2SC checksum mismatch: computed {:#018x} != header {:#018x}",
                self.hash, expected_checksum
            ));
        }
        Ok(())
    }
}

/// Structural cache identity verified before hydrating the full binary graph.
#[derive(Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct DiskCacheIdentity {
    pub solve_id: String,
    pub snapshot_id: i64,
    pub catalog_sig: String,
    pub weights_hash: u64,
    pub league: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct DiskCacheBundleMeta {
    item_class_id: String,
    original_req: SolveRequest,
    final_req: SolveRequest,
    original_req_json: String,
    final_req_json: String,
    pool: CraftPool,
    config: CraftSolveConfig,
    dto: WandCatalogDto,
    prices: MarketPrices,
    best_base_id: u16,
    best_base_name_en: String,
    best_base_name_ru: String,
    effective_ilvl: u8,
    divine_to_exalted_bits: u64,
    graph_meta: BuiltWandGraphMeta,
}

/// Serialized writer/reader coordinator for `<data_dir>/cache/last_solved_cache.bin`.
///
/// Uses a monotonic generation counter (`write_gen`) so an older slower background write NEVER
/// overwrites a fresher solve or a structural invalidation (dump import, weight edit, league change).
pub struct DiskCacheManager {
    io_lock: Mutex<()>,
    write_gen: AtomicU64,
}

impl Default for DiskCacheManager {
    fn default() -> Self {
        Self::new()
    }
}

impl DiskCacheManager {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            io_lock: Mutex::new(()),
            write_gen: AtomicU64::new(0),
        }
    }

    /// Returns the portable disk cache file path under `<data_dir>/cache/`.
    #[must_use]
    pub fn cache_path(data_dir: &Path) -> PathBuf {
        data_dir.join("cache").join(CACHE_FILE_NAME)
    }

    /// Reserves the next monotonic write generation token.
    #[must_use]
    pub fn next_write_gen(&self) -> u64 {
        self.write_gen
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1)
    }

    /// Deletes `<data_dir>/cache/last_solved_cache.bin` under `io_lock` IFF `expected_gen` is
    /// still the latest `write_gen`. Returns `true` if deletion was executed, `false` if a newer
    /// write or invalidation superseded `expected_gen` so a delayed invalidation can NEVER delete
    /// a fresher `P2SC` file.
    pub fn invalidate_if_current(&self, data_dir: &Path, expected_gen: u64) -> bool {
        if self.write_gen.load(Ordering::SeqCst) != expected_gen {
            return false;
        }
        let Ok(_guard) = self.io_lock.lock() else {
            return false;
        };
        if self.write_gen.load(Ordering::SeqCst) != expected_gen {
            return false;
        }
        let path = Self::cache_path(data_dir);
        if let Err(err) = fs::remove_file(&path)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            let _ = err;
        }
        true
    }

    /// Advances the write generation (canceling any slower in-flight writes) and deletes any
    /// existing cache file on disk unless a fresher `write_gen` superseded it before `io_lock`.
    pub fn invalidate(&self, data_dir: &Path) {
        let my_gen = self.next_write_gen();
        let _ = self.invalidate_if_current(data_dir, my_gen);
    }

    /// Atomically persists `bundle` to `<data_dir>/cache/last_solved_cache.bin` IFF `expected_gen`
    /// is still the latest generation. Returns `Ok(true)` if written, `Ok(false)` if superseded.
    ///
    /// # Errors
    /// Returns an error description if encoding, flushing, syncing, or atomic rename fails.
    pub fn write_if_current(
        &self,
        data_dir: &Path,
        expected_gen: u64,
        bundle: &CachedSolvedBundle,
    ) -> Result<bool, String> {
        if self.write_gen.load(Ordering::SeqCst) != expected_gen {
            return Ok(false);
        }
        let _guard = self
            .io_lock
            .lock()
            .map_err(|_| "disk cache io_lock poisoned".to_owned())?;
        if self.write_gen.load(Ordering::SeqCst) != expected_gen {
            return Ok(false);
        }

        let cache_dir = data_dir.join("cache");
        fs::create_dir_all(&cache_dir)
            .map_err(|e| format!("failed to create cache dir {}: {e}", cache_dir.display()))?;
        let final_path = cache_dir.join(CACHE_FILE_NAME);
        let tmp_name = format!(
            "last_solved_cache.{}.{expected_gen}.tmp",
            std::process::id()
        );
        let tmp_path = cache_dir.join(tmp_name);

        let write_res = write_bundle_to_file(&tmp_path, bundle);
        if let Err(err) = write_res {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        // Re-check generation right before atomic replace so a concurrent invalidation/newer solve
        // never gets clobbered by a slow serialization.
        if self.write_gen.load(Ordering::SeqCst) != expected_gen {
            let _ = fs::remove_file(&tmp_path);
            return Ok(false);
        }

        if let Err(err) = fs::rename(&tmp_path, &final_path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(format!(
                "atomic rename {} -> {} failed: {err}",
                tmp_path.display(),
                final_path.display()
            ));
        }

        Ok(true)
    }

    /// Loads and validates `<data_dir>/cache/last_solved_cache.bin` if it matches `expected_id`,
    /// hydrating its `data_snapshot` with the persisted `prices` and live `catalog`/`weights`.
    ///
    /// Returns `None` cleanly on missing file, identity mismatch, corruption, truncation, or
    /// bounds violation.
    #[must_use]
    pub fn load_matching(
        &self,
        data_dir: &Path,
        expected_id: &DiskCacheIdentity,
        live_snap: &RuntimeDataSnapshot,
    ) -> Option<Arc<CachedSolvedBundle>> {
        let _guard = self.io_lock.lock().ok()?;
        let path = Self::cache_path(data_dir);
        match read_bundle_from_file(&path, expected_id, live_snap) {
            Ok(opt) => opt.map(Arc::new),
            Err(_) => None,
        }
    }
}

const fn encode_strategy_kind(kind: StrategyKind) -> u8 {
    match kind {
        StrategyKind::Cheapest => 0,
        StrategyKind::Balanced => 1,
        StrategyKind::Fastest => 2,
        StrategyKind::RiskAverse => 3,
        StrategyKind::BudgetSafe => 4,
    }
}

fn decode_strategy_kind(tag: u8) -> Result<StrategyKind, String> {
    match tag {
        0 => Ok(StrategyKind::Cheapest),
        1 => Ok(StrategyKind::Balanced),
        2 => Ok(StrategyKind::Fastest),
        3 => Ok(StrategyKind::RiskAverse),
        4 => Ok(StrategyKind::BudgetSafe),
        other => Err(format!("invalid StrategyKind tag: {other}")),
    }
}

const fn encode_action_kind(kind: ActionKind) -> (u8, u16) {
    match kind {
        ActionKind::Stochastic => (0, 0),
        ActionKind::DesecrationChoose3 => (1, 0),
        ActionKind::DesecrationChoose3Echo => (2, 0),
        ActionKind::DesecrationChoose3Lich { lich_count } => (3, lich_count),
        ActionKind::DesecrationChoose3LichEcho { lich_count } => (4, lich_count),
    }
}

fn decode_action_kind(tag: u8, lich_count: u16) -> Result<ActionKind, String> {
    match tag {
        0 => Ok(ActionKind::Stochastic),
        1 => Ok(ActionKind::DesecrationChoose3),
        2 => Ok(ActionKind::DesecrationChoose3Echo),
        3 => Ok(ActionKind::DesecrationChoose3Lich { lich_count }),
        4 => Ok(ActionKind::DesecrationChoose3LichEcho { lich_count }),
        other => Err(format!("invalid ActionKind tag: {other}")),
    }
}

const fn encode_slot(slot: AffixSlot) -> u8 {
    match slot {
        AffixSlot::Prefix => 0,
        AffixSlot::Suffix => 1,
    }
}

fn decode_slot(tag: u8) -> Result<AffixSlot, String> {
    match tag {
        0 => Ok(AffixSlot::Prefix),
        1 => Ok(AffixSlot::Suffix),
        other => Err(format!("invalid AffixSlot tag: {other}")),
    }
}

const fn encode_provenance(p: Provenance) -> u8 {
    match p {
        Provenance::Normal => 0,
        Provenance::Essence => 1,
        Provenance::Fractured => 2,
        Provenance::Desecrated => 3,
    }
}

fn decode_provenance(tag: u8) -> Result<Provenance, String> {
    match tag {
        0 => Ok(Provenance::Normal),
        1 => Ok(Provenance::Essence),
        2 => Ok(Provenance::Fractured),
        3 => Ok(Provenance::Desecrated),
        other => Err(format!("invalid Provenance tag: {other}")),
    }
}

const fn encode_special(sp: AffixSpecial) -> (u8, u8, u8) {
    match sp {
        AffixSpecial::None => (0, 0, 0),
        AffixSpecial::PendingDesecrate { bone, lich } => (1, bone as u8, lich as u8),
        AffixSpecial::MarkOfAbyssalLord => (2, 0, 0),
        AffixSpecial::PendingForgemark { kind } => (3, kind, 0),
    }
}

fn decode_special(tag: u8, a: u8, b: u8) -> Result<AffixSpecial, String> {
    match tag {
        0 => Ok(AffixSpecial::None),
        1 => {
            let bone = match a {
                0 => BoneTier::Gnawed,
                1 => BoneTier::Preserved,
                2 => BoneTier::Ancient,
                3 => BoneTier::Putrefaction,
                other => return Err(format!("invalid BoneTier tag: {other}")),
            };
            let lich = match b {
                0 => LichTarget::None,
                1 => LichTarget::Ulaman,
                2 => LichTarget::Amanamu,
                3 => LichTarget::Kurgal,
                other => return Err(format!("invalid LichTarget tag: {other}")),
            };
            Ok(AffixSpecial::PendingDesecrate { bone, lich })
        }
        2 => Ok(AffixSpecial::MarkOfAbyssalLord),
        3 => Ok(AffixSpecial::PendingForgemark { kind: a }),
        other => Err(format!("invalid AffixSpecial tag: {other}")),
    }
}

#[allow(clippy::too_many_lines)]
fn write_bundle_to_file(path: &Path, bundle: &CachedSolvedBundle) -> Result<(), String> {
    let graph = &bundle.built.graph;
    if graph.states.len() > MAX_STATES
        || graph.actions.len() > MAX_ACTIONS
        || graph.outcomes.len() > MAX_OUTCOMES
        || graph.currency_costs.len() > MAX_CURRENCIES
        || bundle.built.affix_defs.len() > MAX_AFFIX_DEFS
        || bundle.policies.len() > MAX_POLICIES
    {
        return Err("strategy exceeds P2SC format limits".to_owned());
    }
    let identity = DiskCacheIdentity {
        solve_id: bundle.solve_id.clone(),
        snapshot_id: bundle.data_snapshot.snapshot_meta.id,
        catalog_sig: bundle.data_snapshot.catalog_sig.clone(),
        weights_hash: bundle.data_snapshot.weights_hash,
        league: bundle.data_snapshot.prices.league.clone(),
    };
    let (graph_meta, action_meta_indices, key_to_state_pairs, expanded_states) =
        bundle.built.export_persisted_parts();
    let init_quality_key_to_state_pairs = bundle.built.init_quality_key_to_state_pairs();
    let meta = DiskCacheBundleMeta {
        item_class_id: bundle.item_class_id.to_owned(),
        original_req: bundle.original_req.clone(),
        final_req: bundle.final_req.clone(),
        original_req_json: bundle.original_req_json.clone(),
        final_req_json: bundle.final_req_json.clone(),
        pool: bundle.pool.clone(),
        config: bundle.config.clone(),
        dto: bundle.dto.clone(),
        prices: (*bundle.data_snapshot.prices).clone(),
        best_base_id: bundle.best_base_id,
        best_base_name_en: bundle.best_base_name_en.clone(),
        best_base_name_ru: bundle.best_base_name_ru.clone(),
        effective_ilvl: bundle.effective_ilvl,
        divine_to_exalted_bits: bundle.divine_to_exalted.to_bits(),
        graph_meta,
    };

    let identity_bytes =
        serde_json::to_vec(&identity).map_err(|e| format!("identity JSON encode failed: {e}"))?;
    let meta_bytes =
        serde_json::to_vec(&meta).map_err(|e| format!("metadata JSON encode failed: {e}"))?;
    if identity_bytes.len() > MAX_JSON_BYTES || meta_bytes.len() > MAX_JSON_BYTES {
        return Err("strategy metadata exceeds P2SC format limits".to_owned());
    }

    let mut file = File::create(path)
        .map_err(|e| format!("failed to create temp cache {}: {e}", path.display()))?;
    // Write 16-byte header placeholder (checksum at [8..16] backfilled after payload stream).
    let mut header = [0u8; HEADER_LEN];
    header[0..4].copy_from_slice(&P2SC_MAGIC);
    header[4..8].copy_from_slice(&P2SC_VERSION.to_le_bytes());
    file.write_all(&header)
        .map_err(|e| format!("failed to write P2SC header: {e}"))?;

    let checksum = {
        let mut w = HashingWriter::new(BufWriter::with_capacity(256 * 1024, &mut file));
        w.write_bytes_section(&identity_bytes)
            .map_err(|e| format!("write identity failed: {e}"))?;
        w.write_bytes_section(&meta_bytes)
            .map_err(|e| format!("write metadata failed: {e}"))?;

        let g = &bundle.built.graph;
        let num_states =
            u32::try_from(g.states.len()).map_err(|_| "num_states overflows u32".to_owned())?;
        let num_currencies = u32::try_from(g.currency_costs.len())
            .map_err(|_| "num_currencies overflows u32".to_owned())?;
        let num_actions =
            u32::try_from(g.actions.len()).map_err(|_| "num_actions overflows u32".to_owned())?;
        let num_outcomes =
            u32::try_from(g.outcomes.len()).map_err(|_| "num_outcomes overflows u32".to_owned())?;
        let num_affix_defs = u32::try_from(bundle.built.affix_defs.len())
            .map_err(|_| "num_affix_defs overflows u32".to_owned())?;
        let num_key_to_state = u32::try_from(key_to_state_pairs.len())
            .map_err(|_| "key_to_state overflows u32".to_owned())?;
        let num_init_quality_key_to_state = u32::try_from(init_quality_key_to_state_pairs.len())
            .map_err(|_| "init_quality_key_to_state overflows u32".to_owned())?;

        (|| -> std::io::Result<()> {
            w.write_u32(g.start_state)?;
            w.write_u32(g.goal_state)?;
            w.write_u32(num_states)?;
            for &key in &g.states {
                w.write_u128(key.raw())?;
            }
            for &is_g in &g.is_goal {
                w.write_u8(u8::from(is_g))?;
            }
            for &sv in &g.salvage_value {
                w.write_u64(sv.to_bits())?;
            }
            for &exp in expanded_states {
                w.write_u8(u8::from(exp))?;
            }
            for &off in &g.state_action_offsets {
                w.write_u32(off)?;
            }

            w.write_u32(num_currencies)?;
            for &c in &g.currency_costs {
                w.write_u64(c.to_bits())?;
            }

            w.write_u32(num_actions)?;
            for act in &g.actions {
                let (tag, lich_count) = encode_action_kind(act.kind);
                w.write_u8(tag)?;
                w.write_u16(lich_count)?;
                w.write_u16(act.currency_id.0)?;
                w.write_u64(act.currency_qty.to_bits())?;
                w.write_u32(act.outcome_start)?;
                w.write_u32(act.outcome_end)?;
            }
            for &meta_idx in &action_meta_indices {
                w.write_u32(meta_idx)?;
            }

            w.write_u32(num_outcomes)?;
            for o in &g.outcomes {
                w.write_u32(o.next_state)?;
                w.write_u32(o.family_id)?;
                w.write_u64(o.weight.to_bits())?;
            }

            w.write_u32(num_affix_defs)?;
            for d in &bundle.built.affix_defs {
                w.write_u32(d.id.raw())?;
                w.write_u8(encode_slot(d.slot))?;
                w.write_u16(d.mod_group)?;
                w.write_u8(d.tier)?;
                w.write_u8(d.roll_class)?;
                w.write_u8(d.ilvl)?;
                w.write_u64(d.tag_mask)?;
                w.write_u8(encode_provenance(d.provenance))?;
                w.write_u8(u8::from(d.locked))?;
                w.write_u8(u8::from(d.is_crafted))?;
                let (sp_tag, sp_a, sp_b) = encode_special(d.special);
                w.write_u8(sp_tag)?;
                w.write_u8(sp_a)?;
                w.write_u8(sp_b)?;
            }

            w.write_u32(num_key_to_state)?;
            for &(raw_k, sid) in &key_to_state_pairs {
                w.write_u128(raw_k)?;
                w.write_u32(sid)?;
            }

            w.write_u32(num_init_quality_key_to_state)?;
            for &(raw_k, sid) in &init_quality_key_to_state_pairs {
                w.write_u128(raw_k)?;
                w.write_u32(sid)?;
            }

            let num_policies = u32::try_from(bundle.policies.len()).map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "too many policies")
            })?;
            w.write_u32(num_policies)?;
            for (&kind, pol) in &bundle.policies {
                w.write_u8(encode_strategy_kind(kind))?;
                if let Some(theta) = pol.risk_theta {
                    w.write_u8(1)?;
                    w.write_u64(theta.to_bits())?;
                } else {
                    w.write_u8(0)?;
                    w.write_u64(0)?;
                }
                w.write_u64(pol.expected_cost.to_bits())?;
                w.write_u64(pol.p50.to_bits())?;
                w.write_u64(pol.p90.to_bits())?;
                for &a in &pol.policy {
                    w.write_u32(a)?;
                }
                for &v in &pol.values {
                    w.write_u64(v.to_bits())?;
                }
                for &r in &pol.tie_ranks {
                    w.write_u32(r)?;
                }
                for &t in &pol.echo_thresholds {
                    w.write_u64(t.to_bits())?;
                }
                for &mv in &pol.monetary_values {
                    w.write_u64(mv.to_bits())?;
                }
                for &es in &pol.expected_steps {
                    w.write_u64(es.to_bits())?;
                }
            }
            w.inner.flush()
        })()
        .map_err(|e| format!("P2SC payload stream write failed: {e}"))?;

        w.hash
    };

    if file.stream_position().map_err(|e| e.to_string())? > MAX_FILE_BYTES {
        return Err("strategy exceeds P2SC file size limit".to_owned());
    }
    file.seek(SeekFrom::Start(8))
        .map_err(|e| format!("failed to seek to P2SC checksum: {e}"))?;
    file.write_all(&checksum.to_le_bytes())
        .map_err(|e| format!("failed to write P2SC checksum: {e}"))?;
    file.flush()
        .map_err(|e| format!("failed to flush P2SC file: {e}"))?;
    file.sync_all()
        .map_err(|e| format!("failed to sync P2SC file: {e}"))?;
    drop(file);
    Ok(())
}

fn decode_item_key_raw(raw: u128) -> Result<ItemKey, String> {
    let p0 = AffixId::new((raw & 0xF_FFFF) as u32).ok_or_else(|| "invalid p0".to_owned())?;
    let p1 =
        AffixId::new(((raw >> 20) & 0xF_FFFF) as u32).ok_or_else(|| "invalid p1".to_owned())?;
    let p2 =
        AffixId::new(((raw >> 40) & 0xF_FFFF) as u32).ok_or_else(|| "invalid p2".to_owned())?;
    let s0 =
        AffixId::new(((raw >> 60) & 0xF_FFFF) as u32).ok_or_else(|| "invalid s0".to_owned())?;
    let s1 =
        AffixId::new(((raw >> 80) & 0xF_FFFF) as u32).ok_or_else(|| "invalid s1".to_owned())?;
    let s2 =
        AffixId::new(((raw >> 100) & 0xF_FFFF) as u32).ok_or_else(|| "invalid s2".to_owned())?;
    let flags = ItemFlags::from_raw((raw >> 120) as u8);
    let canonical = ItemKey::new([p0, p1, p2], [s0, s1, s2], flags);
    if canonical.raw() != raw {
        return Err("non-canonical ItemKey in P2SC cache".to_owned());
    }
    Ok(canonical)
}

#[allow(clippy::too_many_lines)]
fn read_bundle_from_file(
    path: &Path,
    expected_id: &DiskCacheIdentity,
    live_snap: &RuntimeDataSnapshot,
) -> Result<Option<CachedSolvedBundle>, String> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("open failed: {e}")),
    };
    let meta_fs = file
        .metadata()
        .map_err(|e| format!("metadata failed: {e}"))?;
    if meta_fs.len() < HEADER_LEN as u64 || meta_fs.len() > MAX_FILE_BYTES {
        return Err(format!("P2SC file size {} out of bounds", meta_fs.len()));
    }

    let mut br = BufReader::with_capacity(256 * 1024, file);
    let mut header = [0u8; HEADER_LEN];
    br.read_exact(&mut header)
        .map_err(|e| format!("failed to read header: {e}"))?;
    if header[0..4] != P2SC_MAGIC {
        return Err("invalid P2SC magic".to_owned());
    }
    let version = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    if version != P2SC_VERSION {
        return Err(format!("unsupported P2SC version {version}"));
    }
    let expected_checksum = u64::from_le_bytes([
        header[8], header[9], header[10], header[11], header[12], header[13], header[14],
        header[15],
    ]);

    let mut r = HashingReader::new(br);

    // 1. Identity section: short-circuit cleanly on mismatch before reading bulk graph arrays.
    let identity_bytes = r.read_bounded_bytes(MAX_JSON_BYTES)?;
    let identity: DiskCacheIdentity = serde_json::from_slice(&identity_bytes)
        .map_err(|e| format!("identity JSON decode failed: {e}"))?;
    if &identity != expected_id {
        return Ok(None);
    }

    // 2. Full metadata JSON.
    let meta_bytes = r.read_bounded_bytes(MAX_JSON_BYTES)?;
    let meta: DiskCacheBundleMeta = serde_json::from_slice(&meta_bytes)
        .map_err(|e| format!("metadata JSON decode failed: {e}"))?;
    let class_spec = find_item_class_spec(&meta.item_class_id)
        .ok_or_else(|| format!("unknown item class `{}`", meta.item_class_id))?;

    // 3. Binary CraftGraph + BuiltWandGraph arrays (bounded BEFORE allocating).
    let start_state = r.read_u32()?;
    let goal_state = r.read_u32()?;
    let num_states = r.read_u32()? as usize;
    if num_states == 0 || num_states > MAX_STATES {
        return Err(format!("num_states {num_states} out of bounds"));
    }

    let mut states = Vec::with_capacity(num_states);
    for _ in 0..num_states {
        states.push(decode_item_key_raw(r.read_u128()?)?);
    }
    let mut is_goal = Vec::with_capacity(num_states);
    for _ in 0..num_states {
        is_goal.push(r.read_bool()?);
    }
    let mut salvage_value = Vec::with_capacity(num_states);
    for _ in 0..num_states {
        salvage_value.push(f64::from_bits(r.read_u64()?));
    }
    let mut expanded_states = Vec::with_capacity(num_states);
    for _ in 0..num_states {
        expanded_states.push(r.read_bool()?);
    }
    let mut state_action_offsets = Vec::with_capacity(num_states + 1);
    for _ in 0..=num_states {
        state_action_offsets.push(r.read_u32()?);
    }

    let num_currencies = r.read_u32()? as usize;
    if num_currencies > MAX_CURRENCIES {
        return Err(format!("num_currencies {num_currencies} out of bounds"));
    }
    let mut currency_costs = Vec::with_capacity(num_currencies);
    for _ in 0..num_currencies {
        currency_costs.push(f64::from_bits(r.read_u64()?));
    }

    let num_actions = r.read_u32()? as usize;
    if num_actions > MAX_ACTIONS {
        return Err(format!("num_actions {num_actions} out of bounds"));
    }
    let mut actions = Vec::with_capacity(num_actions);
    for _ in 0..num_actions {
        let kind_tag = r.read_u8()?;
        let lich_count = r.read_u16()?;
        let kind = decode_action_kind(kind_tag, lich_count)?;
        let currency_id = CurrencyId(r.read_u16()?);
        let currency_qty = f64::from_bits(r.read_u64()?);
        let outcome_start = r.read_u32()?;
        let outcome_end = r.read_u32()?;
        actions.push(Action {
            kind,
            currency_id,
            currency_qty,
            outcome_start,
            outcome_end,
        });
    }
    let mut action_meta_indices = Vec::with_capacity(num_actions);
    for _ in 0..num_actions {
        action_meta_indices.push(r.read_u32()?);
    }

    let num_outcomes = r.read_u32()? as usize;
    if num_outcomes > MAX_OUTCOMES {
        return Err(format!("num_outcomes {num_outcomes} out of bounds"));
    }
    let mut outcomes = Vec::with_capacity(num_outcomes);
    for _ in 0..num_outcomes {
        let next_state = r.read_u32()?;
        let family_id = r.read_u32()?;
        let weight = f64::from_bits(r.read_u64()?);
        outcomes.push(Outcome {
            next_state,
            family_id,
            weight,
        });
    }

    let num_affix_defs = r.read_u32()? as usize;
    if num_affix_defs == 0 || num_affix_defs > MAX_AFFIX_DEFS {
        return Err(format!("num_affix_defs {num_affix_defs} out of bounds"));
    }
    let mut affix_defs = Vec::with_capacity(num_affix_defs);
    for idx in 0..num_affix_defs {
        let raw_id = r.read_u32()?;
        let id = AffixId::new(raw_id).ok_or_else(|| format!("invalid AffixId {raw_id}"))?;
        if id.as_usize() != idx {
            return Err(format!("affix_defs[{idx}] has mismatched id {raw_id}"));
        }
        let slot = decode_slot(r.read_u8()?)?;
        let mod_group = r.read_u16()?;
        let tier = r.read_u8()?;
        let roll_class = r.read_u8()?;
        let ilvl = r.read_u8()?;
        let tag_mask = r.read_u64()?;
        let provenance = decode_provenance(r.read_u8()?)?;
        let locked = r.read_bool()?;
        let is_crafted = r.read_bool()?;
        let sp_tag = r.read_u8()?;
        let sp_a = r.read_u8()?;
        let sp_b = r.read_u8()?;
        let special = decode_special(sp_tag, sp_a, sp_b)?;
        affix_defs.push(AffixDef {
            id,
            slot,
            mod_group,
            tier,
            roll_class,
            ilvl,
            tag_mask,
            provenance,
            locked,
            is_crafted,
            special,
        });
    }

    let num_key_to_state = r.read_u32()? as usize;
    if num_key_to_state > MAX_STATES {
        return Err(format!("num_key_to_state {num_key_to_state} out of bounds"));
    }
    let mut key_to_state_pairs = Vec::with_capacity(num_key_to_state);
    for _ in 0..num_key_to_state {
        let raw_k = r.read_u128()?;
        let sid = r.read_u32()?;
        key_to_state_pairs.push((raw_k, sid));
    }

    let num_init_quality_key_to_state = r.read_u32()? as usize;
    if num_init_quality_key_to_state > MAX_STATES {
        return Err(format!(
            "num_init_quality_key_to_state {num_init_quality_key_to_state} out of bounds"
        ));
    }
    let mut init_quality_key_to_state_pairs = Vec::with_capacity(num_init_quality_key_to_state);
    for _ in 0..num_init_quality_key_to_state {
        let raw_k = r.read_u128()?;
        let sid = r.read_u32()?;
        init_quality_key_to_state_pairs.push((raw_k, sid));
    }

    // 4. Policies.
    let num_policies = r.read_u32()? as usize;
    if num_policies > MAX_POLICIES {
        return Err(format!("num_policies {num_policies} out of bounds"));
    }
    let mut policies: HashMap<StrategyKind, CachedStrategyPolicy> =
        HashMap::with_capacity(num_policies);
    for _ in 0..num_policies {
        let kind = decode_strategy_kind(r.read_u8()?)?;
        let has_theta = r.read_bool()?;
        let theta_bits = r.read_u64()?;
        let risk_theta = has_theta.then(|| f64::from_bits(theta_bits));
        let expected_cost = f64::from_bits(r.read_u64()?);
        let p50 = f64::from_bits(r.read_u64()?);
        let p90 = f64::from_bits(r.read_u64()?);

        let mut policy = Vec::with_capacity(num_states);
        for _ in 0..num_states {
            policy.push(r.read_u32()?);
        }
        let mut values = Vec::with_capacity(num_states);
        for _ in 0..num_states {
            values.push(f64::from_bits(r.read_u64()?));
        }
        let mut tie_ranks = Vec::with_capacity(num_states);
        for _ in 0..num_states {
            tie_ranks.push(r.read_u32()?);
        }
        let mut echo_thresholds = Vec::with_capacity(num_states);
        for _ in 0..num_states {
            echo_thresholds.push(f64::from_bits(r.read_u64()?));
        }
        let mut monetary_values = Vec::with_capacity(num_states);
        for _ in 0..num_states {
            monetary_values.push(f64::from_bits(r.read_u64()?));
        }
        let mut expected_steps = Vec::with_capacity(num_states);
        for _ in 0..num_states {
            expected_steps.push(f64::from_bits(r.read_u64()?));
        }
        policies.insert(
            kind,
            CachedStrategyPolicy {
                kind,
                policy,
                values,
                tie_ranks,
                echo_thresholds,
                monetary_values,
                expected_steps,
                risk_theta,
                expected_cost,
                p50,
                p90,
            },
        );
    }

    // 5. Full-file EOF + FNV-1a-64 integrity check BEFORE trusting any decoded structures.
    r.verify_eof_and_checksum(expected_checksum)?;

    // 6. Strict post-read CSR, index, affix_defs, and policy bounds validation.
    let graph = CraftGraph {
        states,
        is_goal,
        salvage_value,
        state_action_offsets,
        actions,
        outcomes,
        currency_costs,
        start_state,
        goal_state,
    };
    let built = BuiltWandGraph::from_persisted_parts_with_init_quality(
        graph,
        affix_defs,
        expanded_states,
        &action_meta_indices,
        &key_to_state_pairs,
        &init_quality_key_to_state_pairs,
        meta.graph_meta,
    )
    .map_err(|e| format!("persisted graph validation failed: {e}"))?;

    for pol in policies.values() {
        for (s, &act) in pol.policy.iter().enumerate() {
            if act != ACTION_NONE && act != ACTION_SALVAGE {
                let (a_start, a_end) = built.graph.state_action_range(s);
                if act < a_start || act >= a_end {
                    return Err(format!(
                        "policy[{s}] = {act} outside state action range {a_start}..{a_end}"
                    ));
                }
            }
        }
    }

    let hydrated_snapshot = Arc::new(RuntimeDataSnapshot {
        revision: live_snap.revision,
        price_revision: live_snap.price_revision,
        snapshot_meta: live_snap.snapshot_meta.clone(),
        catalog_sig: live_snap.catalog_sig.clone(),
        weights_hash: live_snap.weights_hash,
        catalog: Arc::clone(&live_snap.catalog),
        weights: Arc::clone(&live_snap.weights),
        prices: Arc::new(meta.prices),
    });

    Ok(Some(CachedSolvedBundle {
        solve_id: identity.solve_id,
        data_revision: live_snap.revision,
        data_snapshot: hydrated_snapshot,
        item_class_id: class_spec.id,
        original_req: meta.original_req,
        final_req: meta.final_req,
        original_req_json: meta.original_req_json,
        final_req_json: meta.final_req_json,
        built,
        pool: meta.pool,
        config: meta.config,
        dto: meta.dto,
        best_base_id: meta.best_base_id,
        best_base_name_en: meta.best_base_name_en,
        best_base_name_ru: meta.best_base_name_ru,
        effective_ilvl: meta.effective_ilvl,
        divine_to_exalted: f64::from_bits(meta.divine_to_exalted_bits),
        policies,
    }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use poe2_core::Rarity;
    use poe2_solver::{StrategyKind, solve_wand_craft_with_policies};

    use super::*;
    use crate::catalog_bridge::{
        CopilotStepRequest, CurrentItemInput, SolveModReqInput, build_item_catalog_dto,
        build_solve_inputs_for_base_at_ilvl, evaluate_copilot_step_cached, find_item_class_spec,
    };
    use crate::simulator::{SimStrategyRequest, run_strategy_simulation_cached};

    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_cache_dir(tag: &str) -> PathBuf {
        let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "poe2_disk_cache_{tag}_{}_{}",
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn p2sc_round_trip_preserves_exact_copilot_and_simulator_outputs_and_guards_corrupt_and_stale()
    {
        let dir = temp_cache_dir("roundtrip");
        let state =
            crate::server::AppState::initialize(dir.clone(), "tok".to_owned(), 0, None).unwrap();
        let snap = state.current_data_snapshot().unwrap();
        let dto = build_item_catalog_dto("Wand", &snap.catalog, &snap.weights, &snap.prices, &dir);
        let base_id = dto.bases[0].base_id;
        let base_name_en = dto.bases[0].name_en.clone();
        let base_name_ru = dto.bases[0].name_ru.clone();
        let spell_mod_group = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id.contains("spell_damage"))
            .unwrap()
            .mod_group;

        let mut req: SolveRequest = serde_json::from_value(serde_json::json!({})).unwrap();
        req.allowed_base_ids = vec![base_id];
        req.ilvl = 82;
        req.auto_ilvl = false;
        req.auto_base = false;
        req.allow_fracturing = false;
        req.allow_desecration = false;
        req.max_states = 512;
        req.mc_rollouts = 32;
        req.required = vec![SolveModReqInput {
            mod_group: spell_mod_group,
            min_tier: 1,
            max_tier: 3,
            min_roll_value: None,
            allow_essence_equivalents: false,
        }];

        let (pool, cfg) = build_solve_inputs_for_base_at_ilvl(
            &req,
            base_id,
            Some(82),
            &snap.catalog,
            &snap.weights,
            &snap.prices,
            &dto,
        )
        .unwrap();
        let solved = solve_wand_craft_with_policies(&pool, &cfg, None).unwrap();
        let req_json = serde_json::to_string(&req).unwrap();
        let solve_id = "solve-p2sc-roundtrip-001".to_owned();

        let orig_bundle = CachedSolvedBundle {
            solve_id: solve_id.clone(),
            data_revision: snap.revision,
            data_snapshot: Arc::clone(&snap),
            item_class_id: "Wand",
            original_req: req.clone(),
            final_req: req.clone(),
            original_req_json: req_json.clone(),
            final_req_json: req_json,
            built: solved.built,
            pool,
            config: cfg,
            dto,
            best_base_id: base_id,
            best_base_name_en: base_name_en,
            best_base_name_ru: base_name_ru,
            effective_ilvl: 82,
            divine_to_exalted: snap.prices.divine_to_exalted,
            policies: solved.policies,
        };

        let mgr = DiskCacheManager::new();
        let gen1 = mgr.next_write_gen();
        let gen2 = mgr.next_write_gen();

        // Stale write generation MUST be skipped without creating any cache file!
        assert!(
            !mgr.write_if_current(&dir, gen1, &orig_bundle).unwrap(),
            "stale write_gen must be skipped"
        );
        assert!(!DiskCacheManager::cache_path(&dir).exists());

        // Current generation writes cleanly.
        assert!(mgr.write_if_current(&dir, gen2, &orig_bundle).unwrap());
        assert!(DiskCacheManager::cache_path(&dir).exists());

        let expected_id = DiskCacheIdentity {
            solve_id: solve_id.clone(),
            snapshot_id: snap.snapshot_meta.id,
            catalog_sig: snap.catalog_sig.clone(),
            weights_hash: snap.weights_hash,
            league: snap.prices.league.clone(),
        };
        let loaded = mgr
            .load_matching(&dir, &expected_id, &snap)
            .expect("valid P2SC file must reload cleanly");

        // Compare exact Copilot recommendation before and after disk round-trip.
        let class_spec = find_item_class_spec("Wand").unwrap();
        let copilot_req = CopilotStepRequest {
            solve_request: req.clone(),
            live_item: CurrentItemInput {
                rarity: Rarity::Normal,
                base_id: Some(base_id),
                ilvl: Some(82),
                affixes: vec![],
                corrupted: false,
                mirrored: false,
                astrid_socketed: false,
                has_open_augment_socket: false,
                can_add_augment_socket: true,
                augment_socket_slots: None,
                quality: 0,
                catalyst_type: None,
                lock_seed: None,
            },
            desecration_choices: vec![],
            cached_solve_id: Some(solve_id.clone()),
            strategy_kind: Some(StrategyKind::Cheapest),
        };
        let cop_orig = evaluate_copilot_step_cached(
            &copilot_req,
            class_spec,
            &orig_bundle.built,
            &orig_bundle.pool,
            &orig_bundle.policies[&StrategyKind::Cheapest],
            &orig_bundle.dto,
            orig_bundle.best_base_id,
            orig_bundle.effective_ilvl,
            orig_bundle.divine_to_exalted,
        )
        .unwrap()
        .unwrap();
        let cop_loaded = evaluate_copilot_step_cached(
            &copilot_req,
            class_spec,
            &loaded.built,
            &loaded.pool,
            &loaded.policies[&StrategyKind::Cheapest],
            &loaded.dto,
            loaded.best_base_id,
            loaded.effective_ilvl,
            loaded.divine_to_exalted,
        )
        .unwrap()
        .unwrap();
        assert_eq!(cop_orig.action_id, cop_loaded.action_id);
        assert!(
            (cop_orig.remaining_expected_cost_ex - cop_loaded.remaining_expected_cost_ex).abs()
                < 1e-12
        );
        assert_eq!(
            cop_orig.clickable_outcomes.len(),
            cop_loaded.clickable_outcomes.len()
        );

        // Compare exact Simulator strategy rollout with identical seed before and after round-trip.
        let sim_req = SimStrategyRequest {
            solve_request: req,
            strategy_kind: Some(StrategyKind::Cheapest),
            mode: crate::simulator::SimStrategyMode::SingleTrace,
            seed: Some(12345),
            max_steps_per_run: Some(200),
            cached_solve_id: Some(solve_id),
            keep_base: false,
            allow_essences: true,
            allow_alloys: true,
            allow_catalysing: true,
            allow_hinekora_lock: true,
            allow_putrefaction: false,
            allow_sanctification: false,
            allow_vaal: false,
        };
        let sim_orig = run_strategy_simulation_cached(
            &sim_req,
            &orig_bundle.final_req,
            orig_bundle.item_class_id,
            orig_bundle.best_base_id,
            orig_bundle.effective_ilvl,
            &orig_bundle.built,
            &orig_bundle.pool,
            &orig_bundle.config,
            &orig_bundle.policies[&StrategyKind::Cheapest],
            &orig_bundle.data_snapshot.catalog,
            &orig_bundle.data_snapshot.weights,
            &orig_bundle.data_snapshot.prices,
            &dir,
        )
        .unwrap();
        let sim_loaded = run_strategy_simulation_cached(
            &sim_req,
            &loaded.final_req,
            loaded.item_class_id,
            loaded.best_base_id,
            loaded.effective_ilvl,
            &loaded.built,
            &loaded.pool,
            &loaded.config,
            &loaded.policies[&StrategyKind::Cheapest],
            &loaded.data_snapshot.catalog,
            &loaded.data_snapshot.weights,
            &loaded.data_snapshot.prices,
            &dir,
        )
        .unwrap();
        assert!(
            (sim_orig.theoretical_expected_ex.unwrap()
                - sim_loaded.theoretical_expected_ex.unwrap())
            .abs()
                < 1e-12
        );
        let t_orig = sim_orig.single_trace.unwrap();
        let t_loaded = sim_loaded.single_trace.unwrap();
        assert_eq!(t_orig.goal_achieved, t_loaded.goal_achieved);
        assert!((t_orig.total_cost_ex - t_loaded.total_cost_ex).abs() < 1e-12);
        assert_eq!(t_orig.total_steps, t_loaded.total_steps);

        // Mismatched weights_hash rejects cleanly.
        let mut bad_id = expected_id.clone();
        bad_id.weights_hash ^= 1;
        assert!(mgr.load_matching(&dir, &bad_id, &snap).is_none());

        // Corrupting a payload byte triggers checksum failure cleanly (returns None, no panic).
        let cache_path = DiskCacheManager::cache_path(&dir);
        let mut bytes = fs::read(&cache_path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xFF;
        fs::write(&cache_path, &bytes).unwrap();
        assert!(
            mgr.load_matching(&dir, &expected_id, &snap).is_none(),
            "bit-flipped P2SC payload must fail checksum cleanly"
        );

        // Truncated file rejects cleanly.
        fs::write(&cache_path, &bytes[..32]).unwrap();
        assert!(
            mgr.load_matching(&dir, &expected_id, &snap).is_none(),
            "truncated P2SC file must fail cleanly"
        );

        // Stale `invalidate_if_current` (delayed clear) MUST NOT delete a fresher `write_gen` file!
        let stale_inv_gen = mgr.next_write_gen();
        let fresher_write_gen = mgr.next_write_gen();
        assert!(
            mgr.write_if_current(&dir, fresher_write_gen, &orig_bundle)
                .unwrap()
        );
        assert!(cache_path.exists());
        assert!(
            !mgr.invalidate_if_current(&dir, stale_inv_gen),
            "stale clear_disk_cache generation must skip remove_file"
        );
        assert!(
            cache_path.exists(),
            "fresher P2SC file must survive a delayed stale invalidation"
        );
        // Fresh invalidation removes the file cleanly.
        mgr.invalidate(&dir);
        assert!(!cache_path.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn p2sc_v7_preserves_init_quality_layer_and_rejects_v6() {
        let dir = temp_cache_dir("v7_init_quality");
        let state =
            crate::server::AppState::initialize(dir.clone(), "tok".to_owned(), 0, None).unwrap();
        let snap = state.current_data_snapshot().unwrap();

        let ring_cat = poe2_data::CatalogData {
            base_items: vec![poe2_data::BaseItemRecord {
                id: "Metadata/Items/Rings/RingBreach".to_owned(),
                name_en: "Breach Ring".to_owned(),
                name_ru: Some("Кольцо Разлома".to_owned()),
                item_class_id: "Ring".to_owned(),
                inherits_from: String::new(),
                drop_level: 1,
                mod_domain: 1,
                tags: vec!["ring".to_owned(), "default".to_owned()],
                dds_icon: None,
                implicit_mods_en: vec!["+20% to Maximum Quality".to_owned()],
                implicit_mods_ru: vec![],
            }],
            mods: vec![
                poe2_data::ModRecord {
                    id: "IncreasedLife1".to_owned(),
                    name_en: "Vigorous".to_owned(),
                    name_ru: Some("Крепкий".to_owned()),
                    generation_type: 1,
                    domain: 1,
                    level: 1,
                    families: vec!["IncreasedLife".to_owned()],
                    tags: vec!["life".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    }],
                    stats: vec![poe2_data::ModStatBound {
                        stat_id: "base_maximum_life".to_owned(),
                        min: 90,
                        max: 100,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
                poe2_data::ModRecord {
                    id: "FireResist1".to_owned(),
                    name_en: "of the Salamander".to_owned(),
                    name_ru: Some("Саламандры".to_owned()),
                    generation_type: 2,
                    domain: 1,
                    level: 1,
                    families: vec!["FireResist".to_owned()],
                    tags: vec!["fire".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    }],
                    stats: vec![poe2_data::ModStatBound {
                        stat_id: "base_fire_damage_resistance_%".to_owned(),
                        min: 30,
                        max: 35,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
            ],
            ..poe2_data::CatalogData::default()
        };

        let dto = build_item_catalog_dto("Ring", &ring_cat, &[], &snap.prices, &dir);
        let base_id = dto.bases[0].base_id;
        let base_name_en = dto.bases[0].name_en.clone();
        let base_name_ru = dto.bases[0].name_ru.clone();
        let life_mod_group = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id.contains("maximum_life"))
            .unwrap()
            .mod_group;

        let fire_mod_group = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id.contains("fire_damage_resistance"))
            .unwrap()
            .mod_group;

        let mut req: SolveRequest = serde_json::from_value(serde_json::json!({})).unwrap();
        req.item_class = Some("Ring".to_owned());
        req.allowed_base_ids = vec![base_id];
        req.ilvl = 82;
        req.auto_ilvl = false;
        req.auto_base = false;
        req.allow_fracturing = false;
        req.allow_desecration = false;
        req.allow_catalysing = true;
        req.keep_base = true;
        req.current_item = Some(CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes: vec![crate::catalog_bridge::CurrentAffixInput {
                mod_group: fire_mod_group,
                tier: 1,
                roll_class: 0,
                provenance: poe2_core::Provenance::Normal,
                rolled_value: Some(32),
                is_crafted: false,
                special: poe2_core::AffixSpecial::None,
                slot: Some(poe2_core::AffixSlot::Suffix),
            }],
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: false,
            augment_socket_slots: None,
            quality: 20,
            catalyst_type: Some(poe2_core::CatalystKind::Life),
            lock_seed: None,
        });
        req.max_states = 512;
        req.mc_rollouts = 16;
        req.required = vec![SolveModReqInput {
            mod_group: life_mod_group,
            min_tier: 1,
            max_tier: 1,
            min_roll_value: None,
            allow_essence_equivalents: false,
        }];

        let (pool, cfg) = build_solve_inputs_for_base_at_ilvl(
            &req,
            base_id,
            Some(82),
            &ring_cat,
            &[],
            &snap.prices,
            &dto,
        )
        .unwrap();
        let solved = solve_wand_craft_with_policies(&pool, &cfg, None).unwrap();
        let mut orig_init_pairs = solved.built.init_quality_key_to_state_pairs();
        orig_init_pairs.sort_unstable();
        assert!(
            !orig_init_pairs.is_empty(),
            "Ring with starting_quality=20 Life catalyst must populate init_quality_key_to_state"
        );

        let req_json = serde_json::to_string(&req).unwrap();
        let solve_id = "solve-p2sc-v7-init-quality".to_owned();
        let orig_bundle = CachedSolvedBundle {
            solve_id: solve_id.clone(),
            data_revision: snap.revision,
            data_snapshot: Arc::clone(&snap),
            item_class_id: "Ring",
            original_req: req.clone(),
            final_req: req,
            original_req_json: req_json.clone(),
            final_req_json: req_json,
            built: solved.built,
            pool,
            config: cfg,
            dto,
            best_base_id: base_id,
            best_base_name_en: base_name_en,
            best_base_name_ru: base_name_ru,
            effective_ilvl: 82,
            divine_to_exalted: snap.prices.divine_to_exalted,
            policies: solved.policies,
        };

        let mgr = DiskCacheManager::new();
        let write_gen = mgr.next_write_gen();
        assert!(mgr.write_if_current(&dir, write_gen, &orig_bundle).unwrap());

        let expected_id = DiskCacheIdentity {
            solve_id,
            snapshot_id: snap.snapshot_meta.id,
            catalog_sig: snap.catalog_sig.clone(),
            weights_hash: snap.weights_hash,
            league: snap.prices.league.clone(),
        };
        let loaded = mgr
            .load_matching(&dir, &expected_id, &snap)
            .expect("v7 P2SC file must reload cleanly");
        let mut loaded_init_pairs = loaded.built.init_quality_key_to_state_pairs();
        loaded_init_pairs.sort_unstable();
        assert_eq!(
            orig_init_pairs, loaded_init_pairs,
            "v7 round-trip must preserve init_quality_key_to_state verbatim"
        );

        // Downgrading the header version to v6 MUST be rejected cleanly.
        let cache_path = DiskCacheManager::cache_path(&dir);
        let mut bytes = fs::read(&cache_path).unwrap();
        bytes[4..8].copy_from_slice(&6u32.to_le_bytes());
        fs::write(&cache_path, &bytes).unwrap();
        assert!(
            mgr.load_matching(&dir, &expected_id, &snap).is_none(),
            "v6 P2SC header must be rejected by v7 loader"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
