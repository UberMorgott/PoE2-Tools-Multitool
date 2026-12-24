use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::dat64::{
    BaseItemRecord, CatalogData, CurrencyRecord, EssenceModRecord, EssenceRecord, ItemClassRecord,
    ModRecord, OmenRecord, TagRecord, TieredCurrencyRecord,
};
use crate::error::{DataError, Result};
use crate::weights::{WeightConfidence, WeightEntry, WeightOverlay};

const SCHEMA_SQL: &str = r"
CREATE TABLE IF NOT EXISTS snapshots (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    fingerprint TEXT NOT NULL,
    source TEXT NOT NULL,
    patch_hint TEXT NOT NULL,
    schema_revision TEXT NOT NULL,
    is_active INTEGER NOT NULL DEFAULT 0 CHECK (is_active IN (0, 1)),
    created_at INTEGER NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_snapshots_single_active
    ON snapshots(is_active) WHERE is_active = 1;

CREATE TABLE IF NOT EXISTS item_classes (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    name_en TEXT NOT NULL,
    name_ru TEXT,
    PRIMARY KEY (snapshot_id, id)
);

CREATE TABLE IF NOT EXISTS tags (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    display_en TEXT NOT NULL,
    display_ru TEXT,
    PRIMARY KEY (snapshot_id, id)
);

CREATE TABLE IF NOT EXISTS base_items (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    item_class_id TEXT NOT NULL,
    name_en TEXT NOT NULL,
    name_ru TEXT,
    inherits_from TEXT NOT NULL,
    drop_level INTEGER NOT NULL,
    mod_domain INTEGER NOT NULL,
    tags_json TEXT NOT NULL,
    dds_icon TEXT,
    implicit_mods_en_json TEXT NOT NULL DEFAULT '[]',
    implicit_mods_ru_json TEXT NOT NULL DEFAULT '[]',
    PRIMARY KEY (snapshot_id, id),
    FOREIGN KEY (snapshot_id, item_class_id) REFERENCES item_classes(snapshot_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_base_items_class
    ON base_items(snapshot_id, item_class_id);

CREATE TABLE IF NOT EXISTS mods (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    name_en TEXT NOT NULL,
    name_ru TEXT,
    domain INTEGER NOT NULL,
    generation_type INTEGER NOT NULL,
    level INTEGER NOT NULL,
    families_json TEXT NOT NULL,
    tags_json TEXT NOT NULL,
    stats_json TEXT NOT NULL,
    spawn_weights_json TEXT NOT NULL,
    is_essence_only INTEGER NOT NULL CHECK (is_essence_only IN (0, 1)),
    spawn_level_override INTEGER NOT NULL,
    PRIMARY KEY (snapshot_id, id)
);

CREATE INDEX IF NOT EXISTS idx_mods_domain_gen
    ON mods(snapshot_id, domain, generation_type);

CREATE TABLE IF NOT EXISTS currencies (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(id) ON DELETE CASCADE,
    base_item_id TEXT NOT NULL,
    name_en TEXT NOT NULL,
    name_ru TEXT,
    stack_size INTEGER NOT NULL,
    use_type INTEGER NOT NULL,
    action TEXT NOT NULL,
    directions_en TEXT NOT NULL,
    directions_ru TEXT,
    description_en TEXT NOT NULL,
    description_ru TEXT,
    is_gold INTEGER NOT NULL CHECK (is_gold IN (0, 1)),
    dds_icon TEXT,
    PRIMARY KEY (snapshot_id, base_item_id),
    FOREIGN KEY (snapshot_id, base_item_id) REFERENCES base_items(snapshot_id, id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS tiered_currencies (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(id) ON DELETE CASCADE,
    base_item_id TEXT NOT NULL,
    tier INTEGER NOT NULL,
    minimum_mod_level INTEGER NOT NULL,
    lower_tier_base_item_id TEXT,
    PRIMARY KEY (snapshot_id, base_item_id),
    FOREIGN KEY (snapshot_id, base_item_id) REFERENCES base_items(snapshot_id, id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS essences (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(id) ON DELETE CASCADE,
    base_item_id TEXT NOT NULL,
    name_en TEXT NOT NULL,
    name_ru TEXT,
    tier INTEGER NOT NULL,
    is_perfect INTEGER NOT NULL CHECK (is_perfect IN (0, 1)),
    dds_icon TEXT,
    PRIMARY KEY (snapshot_id, base_item_id),
    FOREIGN KEY (snapshot_id, base_item_id) REFERENCES base_items(snapshot_id, id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS essence_mods (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(id) ON DELETE CASCADE,
    row_ord INTEGER NOT NULL,
    essence_base_item_id TEXT NOT NULL,
    target_category_id TEXT NOT NULL,
    target_item_classes_json TEXT NOT NULL,
    mod_id TEXT,
    display_mod_id TEXT,
    text_en TEXT NOT NULL,
    text_ru TEXT,
    outcome_mod_ids_json TEXT NOT NULL,
    outcome_mod_weights_json TEXT,
    PRIMARY KEY (snapshot_id, row_ord),
    FOREIGN KEY (snapshot_id, essence_base_item_id) REFERENCES essences(snapshot_id, base_item_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS omens (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(id) ON DELETE CASCADE,
    base_item_id TEXT NOT NULL,
    name_en TEXT NOT NULL,
    name_ru TEXT,
    description_en TEXT NOT NULL,
    description_ru TEXT,
    has_known_effect INTEGER NOT NULL CHECK (has_known_effect IN (0, 1)),
    dds_icon TEXT,
    PRIMARY KEY (snapshot_id, base_item_id),
    FOREIGN KEY (snapshot_id, base_item_id) REFERENCES base_items(snapshot_id, id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS mod_stat_descriptions (
    snapshot_id INTEGER NOT NULL REFERENCES snapshots(id) ON DELETE CASCADE,
    mod_id TEXT NOT NULL,
    display_json TEXT NOT NULL,
    PRIMARY KEY (snapshot_id, mod_id)
);

CREATE TABLE IF NOT EXISTS mod_weights (
    mod_id TEXT NOT NULL,
    base_tag TEXT NOT NULL,
    manual_override INTEGER NOT NULL CHECK (manual_override IN (0, 1)),
    weight REAL NOT NULL CHECK (weight >= 0.0),
    source TEXT NOT NULL,
    patch TEXT NOT NULL,
    confidence TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (mod_id, base_tag, manual_override)
);

CREATE INDEX IF NOT EXISTS idx_mod_weights_tag
    ON mod_weights(base_tag, mod_id);

CREATE TABLE IF NOT EXISTS app_settings (
    key TEXT PRIMARY KEY,
    value_json TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS wallet (
    currency_id TEXT PRIMARY KEY,
    amount REAL NOT NULL CHECK (amount >= 0.0),
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS saved_goals (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    goal_json TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS market_cache (
    league TEXT NOT NULL,
    item_key TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    fetched_at INTEGER NOT NULL,
    PRIMARY KEY (league, item_key)
);

CREATE TABLE IF NOT EXISTS workspace_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    revision INTEGER NOT NULL,
    active_history_id TEXT,
    state_json TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    last_op_id TEXT
);

CREATE TABLE IF NOT EXISTS craft_history (
    id TEXT PRIMARY KEY,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    title TEXT NOT NULL,
    item_class TEXT NOT NULL,
    base_name_ru TEXT NOT NULL,
    base_name_en TEXT NOT NULL,
    ilvl INTEGER NOT NULL,
    rule_profile TEXT NOT NULL,
    status TEXT NOT NULL,
    expected_cost_ex REAL NOT NULL,
    expected_cost_div REAL NOT NULL,
    spent_ex REAL NOT NULL,
    steps_completed INTEGER NOT NULL,
    snapshot_id INTEGER NOT NULL,
    catalog_sig TEXT NOT NULL,
    plan_json TEXT NOT NULL,
    progress_json TEXT NOT NULL,
    progress_revision INTEGER NOT NULL DEFAULT 1,
    last_progress_op_id TEXT
);

CREATE INDEX IF NOT EXISTS idx_craft_history_order
    ON craft_history(updated_at DESC, created_at DESC, id DESC);

CREATE TABLE IF NOT EXISTS applied_client_ops (
    op_id TEXT PRIMARY KEY,
    scope TEXT NOT NULL,
    record_key TEXT NOT NULL,
    resulting_revision INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_applied_client_ops_created
    ON applied_client_ops(created_at_ms ASC, op_id ASC);
";

/// Metadata describing an imported or fallback catalog snapshot in SQLite.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SnapshotMeta {
    pub id: i64,
    pub fingerprint: String,
    pub source: String,
    pub patch_hint: String,
    pub schema_revision: String,
    pub is_active: bool,
    pub created_at: i64,
}

/// Definition of a Runeforged skill/meta/support gem loaded from the active catalog snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuneforgedGemDef {
    pub name_en: String,
    pub name_ru: Option<String>,
    pub is_support: bool,
}

/// Persisted user crafting goal preset stored in SQLite.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct SavedGoal {
    pub id: String,
    pub name: String,
    pub goal_json: String,
    pub updated_at: i64,
}

/// Cached market/trade JSON entry stored in SQLite.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MarketCacheEntry {
    pub league: String,
    pub item_key: String,
    pub payload_json: String,
    pub fetched_at: i64,
}

/// Persisted portable workspace session state (`id = 1`) with optimistic concurrency revision.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceState {
    pub revision: i64,
    pub active_history_id: Option<String>,
    pub state_json: String,
    pub updated_at: i64,
}

/// Causal client mutation identity for idempotent replay and conflict-free advancement within
/// the same record's uncommitted chain without relying on tab IDs.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ClientOpMeta {
    pub op_id: String,
    pub parent_op_id: Option<String>,
}

/// Optional bundled workspace update performed atomically alongside a craft history mutation.
#[derive(Clone, Copy, Debug)]
pub struct WorkspaceUpdateInput<'a> {
    pub expected_revision: Option<i64>,
    pub state_json: &'a str,
    pub client_op: Option<&'a ClientOpMeta>,
}

/// Result of saving [`WorkspaceState`] with an optimistic `expected_revision` check.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WorkspaceSaveOutcome {
    Saved(WorkspaceState),
    Conflict(WorkspaceState),
}

const WALLET_REVISION_SETTING_KEY: &str = "wallet_revision";

/// Snapshot of the portable currency wallet plus its monotonically increasing revision.
#[derive(Clone, Debug, PartialEq)]
pub struct WalletSnapshot {
    pub balances: std::collections::BTreeMap<String, f64>,
    pub revision: u64,
}

/// Outcome of an optimistic-concurrency wallet replacement via
/// [`CatalogStore::replace_wallet_checked`].
#[derive(Clone, Debug, PartialEq)]
pub enum WalletSaveOutcome {
    Saved(WalletSnapshot),
    Conflict(WalletSnapshot),
}

/// Lightweight summary row for the craft history list (excludes large `plan_json` / `progress_json`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CraftHistorySummary {
    pub id: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub title: String,
    pub item_class: String,
    pub base_name_ru: String,
    pub base_name_en: String,
    pub ilvl: u8,
    pub rule_profile: String,
    pub status: String,
    pub expected_cost_ex: f64,
    pub expected_cost_div: f64,
    pub spent_ex: f64,
    pub steps_completed: u32,
    pub snapshot_id: i64,
    pub catalog_sig: String,
    pub progress_revision: i64,
}

/// Full persisted craft history entry including immutable `plan_json` and mutable `progress_json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CraftHistoryEntry {
    pub summary: CraftHistorySummary,
    pub plan_json: String,
    pub progress_json: String,
}

/// Input parameters for creating a new [`CraftHistoryEntry`] atomically.
#[derive(Clone, Copy, Debug)]
pub struct NewCraftHistoryInput<'a> {
    pub id: &'a str,
    pub op_id: Option<&'a str>,
    pub title: &'a str,
    pub item_class: &'a str,
    pub base_name_ru: &'a str,
    pub base_name_en: &'a str,
    pub ilvl: u8,
    pub rule_profile: &'a str,
    pub status: &'a str,
    pub expected_cost_ex: f64,
    pub expected_cost_div: f64,
    pub spent_ex: f64,
    pub steps_completed: u32,
    pub snapshot_id: i64,
    pub catalog_sig: &'a str,
    pub plan_json: &'a str,
    pub progress_json: &'a str,
}

/// Compact progress update parameters for an existing [`CraftHistoryEntry`].
#[derive(Clone, Copy, Debug)]
pub struct CraftHistoryProgressInput<'a> {
    pub status: &'a str,
    pub spent_ex: f64,
    pub steps_completed: u32,
    pub progress_json: &'a str,
}

/// Outcome of atomically creating a craft history entry (with optional workspace revision update).
#[derive(Clone, Debug, PartialEq)]
pub enum HistoryCreateOutcome {
    Created {
        summary: Box<CraftHistorySummary>,
        workspace: Option<WorkspaceState>,
    },
    AlreadyExists {
        summary: Box<CraftHistorySummary>,
        workspace: Option<WorkspaceState>,
    },
    Conflict(WorkspaceState),
}

/// Outcome of atomically updating progress on an existing craft history entry.
#[derive(Clone, Debug, PartialEq)]
pub enum HistoryProgressOutcome {
    Updated {
        summary: Box<CraftHistorySummary>,
        workspace: Option<WorkspaceState>,
    },
    NotFound,
    Conflict {
        workspace: Option<WorkspaceState>,
        current_progress_revision: i64,
    },
}

/// Portable SQLite catalog, weights, and application state store located under `<data_dir>/poe2-craft.db`.
pub struct CatalogStore {
    db_path: PathBuf,
    conn: Connection,
}

impl CatalogStore {
    /// Opens (or initializes) `<data_dir>/poe2-craft.db` without touching `%APPDATA%` or the Registry.
    ///
    /// # Errors
    /// Returns an error if the directory cannot be created or SQLite initialization fails.
    pub fn open(data_dir: &Path) -> Result<Self> {
        fs::create_dir_all(data_dir).map_err(|e| DataError::io(data_dir, e))?;
        let db_path = data_dir.join("poe2-craft.db");
        let mut conn = Connection::open(&db_path)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        conn.execute_batch(SCHEMA_SQL)?;
        migrate_base_items_implicit_columns(&mut conn)?;
        migrate_session_causal_op_columns(&mut conn)?;
        Ok(Self { db_path, conn })
    }

    /// Opens an existing SQLite catalog file directly in read-only mode without creating
    /// sibling files or mutating the database.
    ///
    /// # Errors
    /// Returns an error if `db_path` does not exist, is not a regular file, or SQLite cannot open it.
    pub fn open_db_file_readonly(db_path: &Path) -> Result<Self> {
        let meta = fs::metadata(db_path).map_err(|e| DataError::io(db_path, e))?;
        if !meta.is_file() {
            return Err(DataError::Validation(format!(
                "catalog database path is not a file: {}",
                db_path.display()
            )));
        }
        let flags =
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(db_path, flags)?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        Ok(Self {
            db_path: db_path.to_path_buf(),
            conn,
        })
    }

    #[must_use]
    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Atomically validates, stages, and promotes a new catalog snapshot inside one
    /// `BEGIN IMMEDIATE` transaction. If any step fails, the transaction rolls back and
    /// the previously active snapshot remains intact.
    ///
    /// # Errors
    /// Returns an error on relational validation, SQLite, or serialization failure.
    pub fn publish_snapshot(
        &mut self,
        fingerprint: &str,
        source: &str,
        patch_hint: &str,
        catalog: &CatalogData,
    ) -> Result<i64> {
        self.publish_snapshot_with_hook(fingerprint, source, patch_hint, catalog, |_| Ok(()))
    }

    /// Stages and promotes a snapshot, running `before_promote(snapshot_id)` inside the same
    /// transaction right before flipping `is_active` (useful for verifying Steam index stability
    /// and testing atomic rollback).
    ///
    /// # Errors
    /// Returns an error if validation, staging, `before_promote`, or promotion fails.
    pub fn publish_snapshot_with_hook<F>(
        &mut self,
        fingerprint: &str,
        source: &str,
        patch_hint: &str,
        catalog: &CatalogData,
        before_promote: F,
    ) -> Result<i64>
    where
        F: FnOnce(i64) -> Result<()>,
    {
        validate_catalog_references(catalog)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let snapshot_id = stage_snapshot_rows(&tx, fingerprint, source, patch_hint, catalog)?;
        before_promote(snapshot_id)?;
        tx.execute("UPDATE snapshots SET is_active = 0 WHERE is_active = 1", [])?;
        tx.execute(
            "UPDATE snapshots SET is_active = 1 WHERE id = ?1",
            params![snapshot_id],
        )?;
        tx.commit()?;
        Ok(snapshot_id)
    }

    /// Atomically publishes a fallback catalog + community weight overlay ONLY if no active
    /// snapshot exists yet (preventing TOCTOU races where fallback overwrites a concurrent
    /// Steam import). Returns `true` if fallback was published, `false` if an active snapshot
    /// already existed.
    ///
    /// # Errors
    /// Returns an error if validation or SQLite transaction fails.
    pub fn publish_fallback_if_empty(
        &mut self,
        fingerprint: &str,
        source: &str,
        patch_hint: &str,
        catalog: &CatalogData,
        overlay: &WeightOverlay,
    ) -> Result<bool> {
        validate_catalog_references(catalog)?;
        overlay.validate()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let existing: Option<i64> = tx
            .query_row("SELECT id FROM snapshots WHERE is_active = 1", [], |r| {
                r.get(0)
            })
            .optional()?;
        if existing.is_some() {
            return Ok(false);
        }

        let snapshot_id = stage_snapshot_rows(&tx, fingerprint, source, patch_hint, catalog)?;
        tx.execute(
            "UPDATE snapshots SET is_active = 1 WHERE id = ?1",
            params![snapshot_id],
        )?;
        replace_community_weights_in_tx(&tx, overlay)?;
        tx.commit()?;
        Ok(true)
    }

    /// Returns metadata for the currently active snapshot, if any.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] if the query fails.
    pub fn active_snapshot_meta(&self) -> Result<Option<SnapshotMeta>> {
        let meta = self
            .conn
            .query_row(
                "SELECT id, fingerprint, source, patch_hint, schema_revision, is_active, created_at
                 FROM snapshots WHERE is_active = 1",
                [],
                |row| {
                    Ok(SnapshotMeta {
                        id: row.get(0)?,
                        fingerprint: row.get(1)?,
                        source: row.get(2)?,
                        patch_hint: row.get(3)?,
                        schema_revision: row.get(4)?,
                        is_active: row.get::<_, i32>(5)? != 0,
                        created_at: row.get(6)?,
                    })
                },
            )
            .optional()?;
        Ok(meta)
    }

    /// Lists all snapshots ordered newest-first.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] if the query fails.
    pub fn list_snapshots(&self) -> Result<Vec<SnapshotMeta>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, fingerprint, source, patch_hint, schema_revision, is_active, created_at
             FROM snapshots ORDER BY id DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(SnapshotMeta {
                id: row.get(0)?,
                fingerprint: row.get(1)?,
                source: row.get(2)?,
                patch_hint: row.get(3)?,
                schema_revision: row.get(4)?,
                is_active: row.get::<_, i32>(5)? != 0,
                created_at: row.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        Ok(out)
    }

    /// Loads the complete active catalog inside a single consistent read transaction.
    ///
    /// # Errors
    /// Returns an error on SQLite or JSON deserialization failure.
    #[allow(clippy::too_many_lines)]
    pub fn load_active_catalog(&mut self) -> Result<Option<(SnapshotMeta, CatalogData)>> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Deferred)?;
        let meta = tx
            .query_row(
                "SELECT id, fingerprint, source, patch_hint, schema_revision, is_active, created_at
                 FROM snapshots WHERE is_active = 1",
                [],
                |row| {
                    Ok(SnapshotMeta {
                        id: row.get(0)?,
                        fingerprint: row.get(1)?,
                        source: row.get(2)?,
                        patch_hint: row.get(3)?,
                        schema_revision: row.get(4)?,
                        is_active: row.get::<_, i32>(5)? != 0,
                        created_at: row.get(6)?,
                    })
                },
            )
            .optional()?;

        let Some(meta) = meta else {
            return Ok(None);
        };
        let sid = meta.id;

        let item_classes = {
            let mut stmt =
                tx.prepare("SELECT id, name_en, name_ru FROM item_classes WHERE snapshot_id = ?1")?;
            let rows = stmt.query_map(params![sid], |r| {
                Ok(ItemClassRecord {
                    id: r.get(0)?,
                    name_en: r.get(1)?,
                    name_ru: r.get(2)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };

        let tags = {
            let mut stmt =
                tx.prepare("SELECT id, display_en, display_ru FROM tags WHERE snapshot_id = ?1")?;
            let rows = stmt.query_map(params![sid], |r| {
                Ok(TagRecord {
                    id: r.get(0)?,
                    display_en: r.get(1)?,
                    display_ru: r.get(2)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };

        let base_items = {
            let mut stmt = tx.prepare(
                "SELECT id, item_class_id, name_en, name_ru, inherits_from, drop_level, mod_domain,
                        tags_json, dds_icon, implicit_mods_en_json, implicit_mods_ru_json
                 FROM base_items WHERE snapshot_id = ?1",
            )?;
            let mut rows = stmt.query(params![sid])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let tags_json: String = r.get(7)?;
                let imp_en_json: String = r.get(9)?;
                let imp_ru_json: String = r.get(10)?;
                out.push(BaseItemRecord {
                    id: r.get(0)?,
                    item_class_id: r.get(1)?,
                    name_en: r.get(2)?,
                    name_ru: r.get(3)?,
                    inherits_from: r.get(4)?,
                    drop_level: r.get(5)?,
                    mod_domain: r.get(6)?,
                    tags: serde_json::from_str(&tags_json)?,
                    dds_icon: r.get(8)?,
                    implicit_mods_en: serde_json::from_str(&imp_en_json)?,
                    implicit_mods_ru: serde_json::from_str(&imp_ru_json)?,
                });
            }
            out
        };

        let mods = {
            let mut stmt = tx.prepare(
                "SELECT id, name_en, name_ru, domain, generation_type, level,
                        families_json, tags_json, stats_json, spawn_weights_json,
                        is_essence_only, spawn_level_override
                 FROM mods WHERE snapshot_id = ?1",
            )?;
            let mut rows = stmt.query(params![sid])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let families_json: String = r.get(6)?;
                let tags_json: String = r.get(7)?;
                let stats_json: String = r.get(8)?;
                let spawn_weights_json: String = r.get(9)?;
                out.push(ModRecord {
                    id: r.get(0)?,
                    name_en: r.get(1)?,
                    name_ru: r.get(2)?,
                    domain: r.get(3)?,
                    generation_type: r.get(4)?,
                    level: r.get(5)?,
                    families: serde_json::from_str(&families_json)?,
                    tags: serde_json::from_str(&tags_json)?,
                    stats: serde_json::from_str(&stats_json)?,
                    spawn_weights: serde_json::from_str(&spawn_weights_json)?,
                    is_essence_only: r.get::<_, i32>(10)? != 0,
                    spawn_level_override: r.get(11)?,
                });
            }
            out
        };

        let currencies = {
            let mut stmt = tx.prepare(
                "SELECT base_item_id, name_en, name_ru, stack_size, use_type, action,
                        directions_en, directions_ru, description_en, description_ru, is_gold, dds_icon
                 FROM currencies WHERE snapshot_id = ?1",
            )?;
            let rows = stmt.query_map(params![sid], |r| {
                Ok(CurrencyRecord {
                    base_item_id: r.get(0)?,
                    name_en: r.get(1)?,
                    name_ru: r.get(2)?,
                    stack_size: r.get(3)?,
                    use_type: r.get(4)?,
                    action: r.get(5)?,
                    directions_en: r.get(6)?,
                    directions_ru: r.get(7)?,
                    description_en: r.get(8)?,
                    description_ru: r.get(9)?,
                    is_gold: r.get::<_, i32>(10)? != 0,
                    dds_icon: r.get(11)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };

        let tiered_currencies = {
            let mut stmt = tx.prepare(
                "SELECT base_item_id, tier, minimum_mod_level, lower_tier_base_item_id
                 FROM tiered_currencies WHERE snapshot_id = ?1",
            )?;
            let rows = stmt.query_map(params![sid], |r| {
                Ok(TieredCurrencyRecord {
                    base_item_id: r.get(0)?,
                    tier: r.get(1)?,
                    minimum_mod_level: r.get(2)?,
                    lower_tier_base_item_id: r.get(3)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };

        let essences = {
            let mut stmt = tx.prepare(
                "SELECT base_item_id, name_en, name_ru, tier, is_perfect, dds_icon
                 FROM essences WHERE snapshot_id = ?1",
            )?;
            let rows = stmt.query_map(params![sid], |r| {
                Ok(EssenceRecord {
                    base_item_id: r.get(0)?,
                    name_en: r.get(1)?,
                    name_ru: r.get(2)?,
                    tier: r.get(3)?,
                    is_perfect: r.get::<_, i32>(4)? != 0,
                    dds_icon: r.get(5)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };

        let essence_mods = {
            let mut stmt = tx.prepare(
                "SELECT essence_base_item_id, target_category_id, target_item_classes_json,
                        mod_id, display_mod_id, text_en, text_ru,
                        outcome_mod_ids_json, outcome_mod_weights_json
                 FROM essence_mods WHERE snapshot_id = ?1 ORDER BY row_ord ASC",
            )?;
            let mut rows = stmt.query(params![sid])?;
            let mut out = Vec::new();
            while let Some(r) = rows.next()? {
                let classes_json: String = r.get(2)?;
                let out_ids_json: String = r.get(7)?;
                let out_weights_json: Option<String> = r.get(8)?;
                let outcome_mod_weights = match out_weights_json {
                    Some(raw) => Some(serde_json::from_str(&raw)?),
                    None => None,
                };
                out.push(EssenceModRecord {
                    essence_base_item_id: r.get(0)?,
                    target_category_id: r.get(1)?,
                    target_item_classes: serde_json::from_str(&classes_json)?,
                    mod_id: r.get(3)?,
                    display_mod_id: r.get(4)?,
                    text_en: r.get(5)?,
                    text_ru: r.get(6)?,
                    outcome_mod_ids: serde_json::from_str(&out_ids_json)?,
                    outcome_mod_weights,
                });
            }
            out
        };

        let omens = {
            let mut stmt = tx.prepare(
                "SELECT base_item_id, name_en, name_ru, description_en, description_ru, has_known_effect, dds_icon
                 FROM omens WHERE snapshot_id = ?1",
            )?;
            let rows = stmt.query_map(params![sid], |r| {
                Ok(OmenRecord {
                    base_item_id: r.get(0)?,
                    name_en: r.get(1)?,
                    name_ru: r.get(2)?,
                    description_en: r.get(3)?,
                    description_ru: r.get(4)?,
                    has_known_effect: r.get::<_, i32>(5)? != 0,
                    dds_icon: r.get(6)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()?
        };

        let mod_descriptions = {
            let has_table: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'mod_stat_descriptions')",
                [],
                |r| r.get::<_, i32>(0).map(|v| v != 0),
            )?;
            let mut out = BTreeMap::new();
            if has_table {
                let mut stmt = tx.prepare(
                    "SELECT mod_id, display_json
                     FROM mod_stat_descriptions WHERE snapshot_id = ?1",
                )?;
                let mut rows = stmt.query(params![sid])?;
                while let Some(r) = rows.next()? {
                    let mod_id: String = r.get(0)?;
                    let display_json: String = r.get(1)?;
                    out.insert(mod_id, serde_json::from_str(&display_json)?);
                }
            }
            out
        };

        let catalog = CatalogData {
            schema_revision: meta.schema_revision.clone(),
            item_classes,
            tags,
            base_items,
            mods,
            currencies,
            tiered_currencies,
            essences,
            essence_mods,
            omens,
            mod_descriptions,
        };
        Ok(Some((meta, catalog)))
    }

    /// Loads distinct `(name_ru, name_en)` item display-name pairs from the active snapshot's
    /// `base_items` table for registering localized aliases into a live market price book.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] if the query fails.
    pub fn load_localized_item_aliases(&self) -> Result<Vec<(String, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT trim(name_ru), trim(name_en)
             FROM base_items
             WHERE snapshot_id = (SELECT id FROM snapshots WHERE is_active = 1)
               AND name_ru IS NOT NULL
               AND trim(name_ru) != ''
               AND trim(name_en) != ''
               AND trim(name_ru) != trim(name_en)
             ORDER BY trim(name_ru) ASC, trim(name_en) ASC",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Loads unique Runeforged skill, meta, and support gems from the active snapshot's
    /// `base_items` table, requiring the exact `"runeforged"` tag in `tags_json` and
    /// deduplicating by `(name_en, is_support)`.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] or [`DataError::Json`] if querying or parsing `tags_json` fails.
    pub fn load_runeforged_gems(&self) -> Result<Vec<RuneforgedGemDef>> {
        let mut stmt = self.conn.prepare(
            "SELECT DISTINCT name_en, name_ru, item_class_id, tags_json
             FROM base_items
             WHERE snapshot_id = (SELECT id FROM snapshots WHERE is_active = 1)
               AND item_class_id IN ('Active Skill Gem', 'Meta Skill Gem', 'Support Skill Gem')
             ORDER BY name_en ASC, item_class_id ASC",
        )?;
        let mut rows = stmt.query([])?;
        let mut dedup: BTreeMap<(String, bool), Option<String>> = BTreeMap::new();
        while let Some(r) = rows.next()? {
            let tags_json: String = r.get(3)?;
            let tags: Vec<String> = serde_json::from_str(&tags_json)?;
            if !tags.iter().any(|t| t == "runeforged") {
                continue;
            }
            let name_en = r.get::<_, String>(0)?.trim().to_owned();
            if name_en.is_empty() {
                continue;
            }
            let name_ru = r
                .get::<_, Option<String>>(1)?
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            let item_class_id: String = r.get(2)?;
            let is_support = item_class_id == "Support Skill Gem";

            match dedup.entry((name_en, is_support)) {
                std::collections::btree_map::Entry::Vacant(v) => {
                    v.insert(name_ru);
                }
                std::collections::btree_map::Entry::Occupied(mut o) => {
                    if o.get().is_none() && name_ru.is_some() {
                        *o.get_mut() = name_ru;
                    }
                }
            }
        }
        Ok(dedup
            .into_iter()
            .map(|((name_en, is_support), name_ru)| RuneforgedGemDef {
                name_en,
                name_ru,
                is_support,
            })
            .collect())
    }

    /// Atomically replaces the community weight layer (`manual_override = 0`) with `overlay`
    /// while strictly preserving all user manual overrides (`manual_override = 1`).
    /// Rejects any overlay containing `manual_override = true` entries.
    ///
    /// # Errors
    /// Returns an error if validation fails or SQLite writes fail.
    pub fn replace_weight_overlay(&mut self, overlay: &WeightOverlay) -> Result<usize> {
        overlay.validate()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let count = replace_community_weights_in_tx(&tx, overlay)?;
        tx.commit()?;
        Ok(count)
    }

    /// Online feeds are incremental. Only an explicit pack replacement may prune existing rows.
    ///
    /// # Errors
    /// Returns a validation or database error without advancing the sync metadata.
    pub fn merge_weight_overlay(
        &mut self,
        overlay: &WeightOverlay,
        settings: &[(&str, String)],
    ) -> Result<usize> {
        overlay.validate()?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let count = upsert_community_weights(&tx, overlay)?;
        for (key, json) in settings {
            upsert_setting(&tx, key, json)?;
        }
        tx.commit()?;
        Ok(count)
    }

    /// Returns `true` if at least one community weight entry (`manual_override = 0`) is persisted.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] if the query fails.
    pub fn has_community_weights(&self) -> Result<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(1) FROM mod_weights WHERE manual_override = 0",
            [],
            |r| r.get(0),
        )?;
        Ok(count > 0)
    }

    /// Persists a user manual weight override (`manual_override = 1`) for `(mod_id, base_tag)`.
    ///
    /// # Errors
    /// Returns an error if `weight` is invalid or SQLite fails.
    pub fn set_manual_weight_override(
        &mut self,
        mod_id: &str,
        base_tag: &str,
        weight: f64,
        patch: &str,
    ) -> Result<()> {
        let entry = WeightEntry {
            mod_id: mod_id.to_owned(),
            base_tag: base_tag.to_owned(),
            weight,
            source: "manual_override".to_owned(),
            patch: patch.to_owned(),
            confidence: WeightConfidence::ManualOverride,
            manual_override: true,
        };
        entry.validate()?;

        let now = unix_timestamp_secs();
        self.conn.execute(
            "INSERT INTO mod_weights
             (mod_id, base_tag, manual_override, weight, source, patch, confidence, updated_at)
             VALUES (?1, ?2, 1, ?3, 'manual_override', ?4, 'manual_override', ?5)
             ON CONFLICT(mod_id, base_tag, manual_override) DO UPDATE SET
                weight = excluded.weight,
                patch = excluded.patch,
                updated_at = excluded.updated_at",
            params![mod_id, base_tag, weight, patch, now],
        )?;
        Ok(())
    }

    /// Removes a user manual weight override, falling back to any community overlay entry.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] if the delete statement fails.
    pub fn clear_manual_weight_override(&mut self, mod_id: &str, base_tag: &str) -> Result<bool> {
        let deleted = self.conn.execute(
            "DELETE FROM mod_weights WHERE mod_id = ?1 AND base_tag = ?2 AND manual_override = 1",
            params![mod_id, base_tag],
        )?;
        Ok(deleted > 0)
    }

    /// Loads persisted weight entries (both community and manual overrides), optionally filtered by `base_tag`.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] if the query fails.
    pub fn load_weights(&self, base_tag: Option<&str>) -> Result<Vec<WeightEntry>> {
        let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<WeightEntry> {
            let conf_str: String = r.get(6)?;
            Ok(WeightEntry {
                mod_id: r.get(0)?,
                base_tag: r.get(1)?,
                manual_override: r.get::<_, i32>(2)? != 0,
                weight: r.get(3)?,
                source: r.get(4)?,
                patch: r.get(5)?,
                confidence: WeightConfidence::from_db_str(&conf_str),
            })
        };

        let mut out = Vec::new();
        if let Some(tag) = base_tag {
            let mut stmt = self.conn.prepare(
                "SELECT mod_id, base_tag, manual_override, weight, source, patch, confidence
                 FROM mod_weights WHERE base_tag = ?1 ORDER BY mod_id, manual_override",
            )?;
            let rows = stmt.query_map(params![tag], map_row)?;
            for item in rows {
                out.push(item?);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT mod_id, base_tag, manual_override, weight, source, patch, confidence
                 FROM mod_weights ORDER BY base_tag, mod_id, manual_override",
            )?;
            let rows = stmt.query_map([], map_row)?;
            for item in rows {
                out.push(item?);
            }
        }
        Ok(out)
    }

    /// Upserts an application setting JSON value.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] on write failure.
    pub fn set_app_setting(&mut self, key: &str, value_json: &str) -> Result<()> {
        upsert_setting(&self.conn, key, value_json)
    }

    /// Atomically applies a batch of `app_settings` upserts (`Some(json)`) and deletes (`None`)
    /// inside a single SQLite transaction.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] on transaction or write failure.
    pub fn set_app_settings_batch(&mut self, ops: &[(&str, Option<&str>)]) -> Result<()> {
        let tx = self.conn.transaction()?;
        for &(key, val) in ops {
            match val {
                Some(json) => upsert_setting(&tx, key, json)?,
                None => {
                    tx.execute("DELETE FROM app_settings WHERE key = ?1", params![key])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Fetches an application setting JSON value by key.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] on query failure.
    pub fn get_app_setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT value_json FROM app_settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Upserts a currency balance in the portable `wallet` table.
    ///
    /// # Errors
    /// Returns an error if `amount` is negative/non-finite or SQLite fails.
    pub fn set_wallet_balance(&mut self, currency_id: &str, amount: f64) -> Result<()> {
        if !amount.is_finite() || amount < 0.0 {
            return Err(DataError::Validation(format!(
                "invalid wallet amount {amount} for {currency_id}"
            )));
        }
        let now = unix_timestamp_secs();
        self.conn.execute(
            "INSERT INTO wallet (currency_id, amount, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(currency_id) DO UPDATE SET amount = excluded.amount, updated_at = excluded.updated_at",
            params![currency_id, amount, now],
        )?;
        Ok(())
    }

    /// Loads all saved wallet currency balances sorted by `currency_id`.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] if the query fails.
    pub fn load_wallet(&self) -> Result<std::collections::BTreeMap<String, f64>> {
        load_wallet_balances_conn(&self.conn)
    }

    /// Loads wallet balances and the current `wallet_revision` atomically inside one read
    /// transaction.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] if the query fails.
    pub fn load_wallet_snapshot(&mut self) -> Result<WalletSnapshot> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Deferred)?;
        let balances = load_wallet_balances_conn(&tx)?;
        let revision = load_wallet_revision_conn(&tx)?;
        Ok(WalletSnapshot { balances, revision })
    }

    /// Atomically replaces the entire portable `wallet` table with `balances` and bumps
    /// `wallet_revision`.
    ///
    /// # Errors
    /// Returns an error if any amount is invalid or SQLite fails.
    pub fn replace_wallet(
        &mut self,
        balances: &std::collections::BTreeMap<String, f64>,
    ) -> Result<()> {
        let _ = self.replace_wallet_checked(balances, None)?;
        Ok(())
    }

    /// Atomically replaces the entire portable `wallet` table inside a `BEGIN IMMEDIATE`
    /// transaction, enforcing `expected_revision` when provided and incrementing `wallet_revision`
    /// in `app_settings` within the same transaction.
    ///
    /// # Errors
    /// Returns an error if any amount is invalid or SQLite fails.
    pub fn replace_wallet_checked(
        &mut self,
        balances: &std::collections::BTreeMap<String, f64>,
        expected_revision: Option<u64>,
    ) -> Result<WalletSaveOutcome> {
        for (currency_id, &amount) in balances {
            if currency_id.trim().is_empty() || !amount.is_finite() || amount < 0.0 {
                return Err(DataError::Validation(format!(
                    "invalid wallet entry ({currency_id}, {amount})"
                )));
            }
        }
        let now = unix_timestamp_secs();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current_revision = load_wallet_revision_conn(&tx)?;
        if let Some(expected) = expected_revision
            && expected != current_revision
        {
            let current_balances = load_wallet_balances_conn(&tx)?;
            return Ok(WalletSaveOutcome::Conflict(WalletSnapshot {
                balances: current_balances,
                revision: current_revision,
            }));
        }
        tx.execute("DELETE FROM wallet", [])?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO wallet (currency_id, amount, updated_at) VALUES (?1, ?2, ?3)",
            )?;
            for (currency_id, &amount) in balances {
                if amount > 0.0 {
                    stmt.execute(params![currency_id, amount, now])?;
                }
            }
        }
        let next_revision = current_revision.saturating_add(1);
        upsert_setting(&tx, WALLET_REVISION_SETTING_KEY, &next_revision.to_string())?;
        let saved_balances = load_wallet_balances_conn(&tx)?;
        tx.commit()?;
        Ok(WalletSaveOutcome::Saved(WalletSnapshot {
            balances: saved_balances,
            revision: next_revision,
        }))
    }

    /// Upserts a saved crafting goal JSON payload.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] on write failure.
    pub fn save_goal(&mut self, id: &str, name: &str, goal_json: &str) -> Result<()> {
        let now = unix_timestamp_secs();
        self.conn.execute(
            "INSERT INTO saved_goals (id, name, goal_json, updated_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, goal_json = excluded.goal_json, updated_at = excluded.updated_at",
            params![id, name, goal_json, now],
        )?;
        Ok(())
    }

    /// Lists all saved crafting goals ordered most-recently-updated first.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] if the query fails.
    pub fn list_goals(&self) -> Result<Vec<SavedGoal>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, goal_json, updated_at FROM saved_goals ORDER BY updated_at DESC, id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(SavedGoal {
                id: r.get(0)?,
                name: r.get(1)?,
                goal_json: r.get(2)?,
                updated_at: r.get(3)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Deletes a saved crafting goal by `id`. Returns `true` if a row was deleted.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] on delete failure.
    pub fn delete_goal(&mut self, id: &str) -> Result<bool> {
        let n = self
            .conn
            .execute("DELETE FROM saved_goals WHERE id = ?1", params![id])?;
        Ok(n > 0)
    }

    /// Loads the persisted portable workspace session snapshot (`id = 1`), if present.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] on query failure.
    pub fn load_workspace_state(&self) -> Result<Option<WorkspaceState>> {
        load_workspace_state_conn(&self.conn)
    }

    /// Atomically saves the portable workspace session snapshot with optimistic `expected_revision`
    /// and causal [`ClientOpMeta`] (`op_id` / `parent_op_id`) concurrency control. If
    /// `active_history_id` references a row that no longer exists in `craft_history`, it is cleared
    /// to `None` so deleted history entries cannot leave dangling IDs.
    ///
    /// Inside `BEGIN IMMEDIATE`:
    /// - If `op_id` already exists in `applied_client_ops` for `("workspace", "singleton")`,
    ///   returns `Saved` with the current row without modifying the database.
    /// - Concurrency succeeds iff `expected_revision.is_none()`, `expected_revision == Some(cur.revision)`,
    ///   or `parent_op_id` matches `cur.last_op_id`.
    /// - Otherwise returns `Conflict` with the current row.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] on transaction or write failure.
    pub fn save_workspace_state(
        &mut self,
        expected_revision: Option<i64>,
        active_history_id: Option<&str>,
        state_json: &str,
        client_op: Option<&ClientOpMeta>,
    ) -> Result<WorkspaceSaveOutcome> {
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let cur = load_workspace_row_conn(&tx)?;
        let (op_id, parent_op_id) = normalize_client_op(client_op);
        if let Some(oid) = op_id
            && is_client_op_applied(&tx, oid, SCOPE_WORKSPACE, WORKSPACE_RECORD_KEY)?
            && let Some(existing) = cur
        {
            return Ok(WorkspaceSaveOutcome::Saved(existing.state));
        }

        let cur_rev = cur.as_ref().map_or(0, |r| r.state.revision);
        let cur_last_op = cur.as_ref().and_then(|r| r.last_op_id.as_deref());
        if !is_causal_write_allowed(expected_revision, cur_rev, parent_op_id, cur_last_op) {
            return Ok(WorkspaceSaveOutcome::Conflict(
                cur.map_or_else(empty_workspace_state, |r| r.state),
            ));
        }

        let verified_active = verify_active_history_id(&tx, active_history_id)?;
        let next_rev = cur_rev.saturating_add(1);
        let saved = upsert_workspace_state_tx(
            &tx,
            next_rev,
            verified_active.as_deref(),
            state_json,
            op_id,
        )?;
        if let Some(oid) = op_id {
            record_applied_client_op(&tx, oid, SCOPE_WORKSPACE, WORKSPACE_RECORD_KEY, next_rev)?;
        }
        tx.commit()?;
        Ok(WorkspaceSaveOutcome::Saved(saved))
    }

    /// Atomically inserts a new [`CraftHistoryEntry`] (starting at `progress_revision = 1`),
    /// optionally updates [`WorkspaceState`] to point at the new entry (checking optimistic
    /// `expected_revision` / `parent_op_id`), and prunes oldest rows beyond `max_entries` while
    /// protecting the active entry from eviction.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] on insert, constraint, or transaction failure.
    pub fn create_craft_history(
        &mut self,
        input: &NewCraftHistoryInput<'_>,
        workspace_update: Option<WorkspaceUpdateInput<'_>>,
        max_entries: usize,
    ) -> Result<HistoryCreateOutcome> {
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let cur_ws = load_workspace_row_conn(&tx)?;
        let cur_ws_rev = cur_ws.as_ref().map_or(0, |r| r.state.revision);
        let cur_ws_last_op = cur_ws.as_ref().and_then(|r| r.last_op_id.as_deref());

        let create_op_id = input.op_id.map(str::trim).filter(|s| !s.is_empty());
        let existing_row = get_craft_history_summary_and_op_conn(&tx, input.id)?;

        if let Some(oid) = create_op_id {
            let op_recorded = is_client_op_applied(&tx, oid, SCOPE_HISTORY_CREATE, input.id)?;
            if let Some((existing_summary, existing_last_op)) = existing_row {
                if op_recorded || existing_last_op.as_deref() == Some(oid) {
                    return Ok(HistoryCreateOutcome::AlreadyExists {
                        summary: Box::new(existing_summary),
                        workspace: workspace_update.and_then(|_| cur_ws.map(|w| w.state)),
                    });
                }
                return Ok(HistoryCreateOutcome::Conflict(
                    cur_ws.map_or_else(empty_workspace_state, |r| r.state),
                ));
            }
            if op_recorded {
                // This create op already committed earlier and the entry was later deleted; do not resurrect.
                return Ok(HistoryCreateOutcome::Conflict(
                    cur_ws.map_or_else(empty_workspace_state, |r| r.state),
                ));
            }
        } else if existing_row.is_some() {
            return Ok(HistoryCreateOutcome::Conflict(
                cur_ws.map_or_else(empty_workspace_state, |r| r.state),
            ));
        }

        let ws_plan = if let Some(ws_upd) = workspace_update {
            let (ws_op_id, ws_parent) = normalize_client_op(ws_upd.client_op);
            let ws_already_applied = match ws_op_id {
                Some(oid) => is_client_op_applied(&tx, oid, SCOPE_WORKSPACE, WORKSPACE_RECORD_KEY)?,
                None => false,
            };
            if !ws_already_applied
                && !is_causal_write_allowed(
                    ws_upd.expected_revision,
                    cur_ws_rev,
                    ws_parent,
                    cur_ws_last_op,
                )
            {
                return Ok(HistoryCreateOutcome::Conflict(
                    cur_ws.map_or_else(empty_workspace_state, |r| r.state),
                ));
            }
            Some((ws_upd.state_json, ws_upd.client_op, ws_already_applied))
        } else {
            None
        };

        let now = unix_timestamp_secs();
        let summary = insert_craft_history_row_tx(&tx, input, create_op_id, now)?;
        if let Some(oid) = create_op_id {
            record_applied_client_op(&tx, oid, SCOPE_HISTORY_CREATE, input.id, 1)?;
        }

        let next_ws = match ws_plan {
            Some((_, _, true)) => cur_ws.as_ref().map(|w| w.state.clone()),
            Some((state_json, ws_op, false)) => Some(commit_workspace_update_tx(
                &tx,
                cur_ws_rev,
                Some(input.id),
                state_json,
                ws_op,
            )?),
            None => None,
        };

        let protected_id = next_ws
            .as_ref()
            .and_then(|w| w.active_history_id.as_deref())
            .or_else(|| {
                cur_ws
                    .as_ref()
                    .and_then(|w| w.state.active_history_id.as_deref())
            })
            .unwrap_or(input.id);
        prune_craft_history_tx(&tx, max_entries.max(1), protected_id)?;

        tx.commit()?;
        Ok(HistoryCreateOutcome::Created {
            summary: Box::new(summary),
            workspace: next_ws,
        })
    }

    /// Atomically updates progress (`status`, `spent_ex`, `steps_completed`, `progress_json`) on
    /// an EXISTING [`CraftHistoryEntry`] (returns [`HistoryProgressOutcome::NotFound`] if deleted,
    /// never resurrecting a deleted craft), ALWAYS enforcing per-history `progress_revision` /
    /// causal `progress_op` concurrency even when `workspace_update` is `None`.
    ///
    /// When `workspace_update` is also bundled, both history and workspace concurrency checks run
    /// atomically inside the same `BEGIN IMMEDIATE` transaction before either table is modified.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] on SQLite query or write failure.
    pub fn update_craft_history_progress(
        &mut self,
        id: &str,
        input: &CraftHistoryProgressInput<'_>,
        expected_progress_revision: Option<i64>,
        progress_op: Option<&ClientOpMeta>,
        workspace_update: Option<WorkspaceUpdateInput<'_>>,
    ) -> Result<HistoryProgressOutcome> {
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let hist_row: Option<(i64, Option<String>)> = tx
            .query_row(
                "SELECT progress_revision, last_progress_op_id FROM craft_history WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((cur_prog_rev, cur_last_prog_op)) = hist_row else {
            return Ok(HistoryProgressOutcome::NotFound);
        };

        let cur_ws = load_workspace_row_conn(&tx)?;
        let cur_ws_rev = cur_ws.as_ref().map_or(0, |r| r.state.revision);
        let cur_ws_last_op = cur_ws.as_ref().and_then(|r| r.last_op_id.as_deref());

        let (prog_op_id, prog_parent_op_id) = normalize_client_op(progress_op);
        let prog_already_applied = match prog_op_id {
            Some(oid) => is_client_op_applied(&tx, oid, SCOPE_HISTORY_PROGRESS, id)?,
            None => false,
        };
        if !prog_already_applied
            && !is_causal_write_allowed(
                expected_progress_revision,
                cur_prog_rev,
                prog_parent_op_id,
                cur_last_prog_op.as_deref(),
            )
        {
            return Ok(HistoryProgressOutcome::Conflict {
                workspace: cur_ws.map(|w| w.state),
                current_progress_revision: cur_prog_rev,
            });
        }

        let ws_plan = if let Some(ws_upd) = workspace_update {
            let (ws_op_id, ws_parent_op_id) = normalize_client_op(ws_upd.client_op);
            let ws_already_applied = match ws_op_id {
                Some(oid) => is_client_op_applied(&tx, oid, SCOPE_WORKSPACE, WORKSPACE_RECORD_KEY)?,
                None => false,
            };
            if !ws_already_applied
                && !is_causal_write_allowed(
                    ws_upd.expected_revision,
                    cur_ws_rev,
                    ws_parent_op_id,
                    cur_ws_last_op,
                )
            {
                return Ok(HistoryProgressOutcome::Conflict {
                    workspace: cur_ws.map(|w| w.state),
                    current_progress_revision: cur_prog_rev,
                });
            }
            Some((ws_upd.state_json, ws_upd.client_op, ws_already_applied))
        } else {
            None
        };

        if !prog_already_applied {
            let now = unix_timestamp_secs();
            let next_prog_rev = cur_prog_rev.saturating_add(1);
            tx.execute(
                "UPDATE craft_history
                 SET status = ?1, spent_ex = ?2, steps_completed = ?3, progress_json = ?4,
                     updated_at = ?5, progress_revision = ?6, last_progress_op_id = ?7
                 WHERE id = ?8",
                params![
                    input.status,
                    input.spent_ex,
                    i64::from(input.steps_completed),
                    input.progress_json,
                    now,
                    next_prog_rev,
                    prog_op_id,
                    id,
                ],
            )?;
            if let Some(oid) = prog_op_id {
                record_applied_client_op(&tx, oid, SCOPE_HISTORY_PROGRESS, id, next_prog_rev)?;
            }
        }

        let next_ws = match ws_plan {
            Some((_, _, true)) => cur_ws.map(|w| w.state),
            Some((state_json, ws_op, false)) => Some(commit_workspace_update_tx(
                &tx,
                cur_ws_rev,
                Some(id),
                state_json,
                ws_op,
            )?),
            None => None,
        };

        let summary = get_craft_history_summary_conn(&tx, id)?.ok_or_else(|| {
            DataError::Validation(format!("craft_history row {id} disappeared mid-tx"))
        })?;
        tx.commit()?;
        Ok(HistoryProgressOutcome::Updated {
            summary: Box::new(summary),
            workspace: next_ws,
        })
    }

    /// Lists lightweight craft history summaries ordered by `(updated_at DESC, created_at DESC, id DESC)`.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] on query failure.
    pub fn list_craft_history(&self, limit: usize) -> Result<Vec<CraftHistorySummary>> {
        let lim = i64::try_from(limit.clamp(1, 500)).unwrap_or(100);
        let mut stmt = self.conn.prepare(
            "SELECT id, created_at, updated_at, title, item_class, base_name_ru, base_name_en,
                    ilvl, rule_profile, status, expected_cost_ex, expected_cost_div,
                    spent_ex, steps_completed, snapshot_id, catalog_sig, progress_revision
             FROM craft_history
             ORDER BY updated_at DESC, created_at DESC, id DESC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![lim], row_to_history_summary)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Loads a full [`CraftHistoryEntry`] (including `plan_json` and `progress_json`) by `id`.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] on query failure.
    pub fn get_craft_history(&self, id: &str) -> Result<Option<CraftHistoryEntry>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, created_at, updated_at, title, item_class, base_name_ru, base_name_en,
                        ilvl, rule_profile, status, expected_cost_ex, expected_cost_div,
                        spent_ex, steps_completed, snapshot_id, catalog_sig, progress_revision,
                        plan_json, progress_json
                 FROM craft_history
                 WHERE id = ?1",
                params![id],
                |r| {
                    let summary = row_to_history_summary(r)?;
                    Ok(CraftHistoryEntry {
                        summary,
                        plan_json: r.get(17)?,
                        progress_json: r.get(18)?,
                    })
                },
            )
            .optional()?)
    }

    /// Atomically deletes a craft history entry by `id`, clearing `workspace_state.active_history_id`
    /// and bumping `revision` if the deleted entry was active.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] on delete or transaction failure.
    pub fn delete_craft_history(&mut self, id: &str) -> Result<(bool, Option<WorkspaceState>)> {
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let n = tx.execute("DELETE FROM craft_history WHERE id = ?1", params![id])?;
        let mut updated_ws = None;
        if let Some(cur) = load_workspace_state_conn(&tx)?
            && cur.active_history_id.as_deref() == Some(id)
        {
            updated_ws = Some(upsert_workspace_state_tx(
                &tx,
                cur.revision.saturating_add(1),
                None,
                &cur.state_json,
                None,
            )?);
        }
        tx.commit()?;
        Ok((n > 0, updated_ws))
    }

    /// Atomically deletes ALL craft history entries, clearing `workspace_state.active_history_id`
    /// and bumping `revision` if an active history entry was set.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] on delete or transaction failure.
    pub fn clear_craft_history(&mut self) -> Result<(usize, Option<WorkspaceState>)> {
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let n = tx.execute("DELETE FROM craft_history", [])?;
        let mut updated_ws = None;
        if let Some(cur) = load_workspace_state_conn(&tx)?
            && cur.active_history_id.is_some()
        {
            updated_ws = Some(upsert_workspace_state_tx(
                &tx,
                cur.revision.saturating_add(1),
                None,
                &cur.state_json,
                None,
            )?);
        }
        tx.commit()?;
        Ok((n, updated_ws))
    }

    /// Upserts a cached market payload for `(league, item_key)`.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] on write failure.
    pub fn put_market_cache(
        &mut self,
        league: &str,
        item_key: &str,
        payload_json: &str,
    ) -> Result<()> {
        let now = unix_timestamp_secs();
        self.conn.execute(
            "INSERT INTO market_cache (league, item_key, payload_json, fetched_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(league, item_key) DO UPDATE SET payload_json = excluded.payload_json, fetched_at = excluded.fetched_at",
            params![league, item_key, payload_json, now],
        )?;
        Ok(())
    }

    /// Fetches a cached market payload for `(league, item_key)`, if present.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] on query failure.
    pub fn get_market_cache(
        &self,
        league: &str,
        item_key: &str,
    ) -> Result<Option<MarketCacheEntry>> {
        Ok(self
            .conn
            .query_row(
                "SELECT league, item_key, payload_json, fetched_at
                 FROM market_cache WHERE league = ?1 AND item_key = ?2",
                params![league, item_key],
                |r| {
                    Ok(MarketCacheEntry {
                        league: r.get(0)?,
                        item_key: r.get(1)?,
                        payload_json: r.get(2)?,
                        fetched_at: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    /// Lists all cached market payloads for `league` whose `item_key` starts with `prefix`.
    ///
    /// # Errors
    /// Returns [`DataError::Sqlite`] on query failure.
    pub fn list_market_cache_prefix(
        &self,
        league: &str,
        prefix: &str,
    ) -> Result<Vec<MarketCacheEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT league, item_key, payload_json, fetched_at
             FROM market_cache
             WHERE league = ?1 AND substr(item_key, 1, length(?2)) = ?2
             ORDER BY item_key ASC",
        )?;
        let rows = stmt.query_map(params![league, prefix], |r| {
            Ok(MarketCacheEntry {
                league: r.get(0)?,
                item_key: r.get(1)?,
                payload_json: r.get(2)?,
                fetched_at: r.get(3)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }
}

fn migrate_base_items_implicit_columns(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let cols: HashSet<String> = {
        let mut stmt = tx.prepare("PRAGMA table_info(base_items)")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
        rows.collect::<rusqlite::Result<HashSet<_>>>()?
    };
    if !cols.contains("implicit_mods_en_json") {
        tx.execute(
            "ALTER TABLE base_items ADD COLUMN implicit_mods_en_json TEXT NOT NULL DEFAULT '[]'",
            [],
        )?;
    }
    if !cols.contains("implicit_mods_ru_json") {
        tx.execute(
            "ALTER TABLE base_items ADD COLUMN implicit_mods_ru_json TEXT NOT NULL DEFAULT '[]'",
            [],
        )?;
    }
    tx.commit()?;
    Ok(())
}

fn migrate_session_causal_op_columns(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let ws_cols: HashSet<String> = {
        let mut stmt = tx.prepare("PRAGMA table_info(workspace_state)")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
        rows.collect::<rusqlite::Result<HashSet<_>>>()?
    };
    if !ws_cols.contains("last_op_id") {
        tx.execute("ALTER TABLE workspace_state ADD COLUMN last_op_id TEXT", [])?;
    }

    let hist_cols: HashSet<String> = {
        let mut stmt = tx.prepare("PRAGMA table_info(craft_history)")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
        rows.collect::<rusqlite::Result<HashSet<_>>>()?
    };
    if !hist_cols.contains("progress_revision") {
        tx.execute(
            "ALTER TABLE craft_history ADD COLUMN progress_revision INTEGER NOT NULL DEFAULT 1",
            [],
        )?;
    }
    if !hist_cols.contains("last_progress_op_id") {
        tx.execute(
            "ALTER TABLE craft_history ADD COLUMN last_progress_op_id TEXT",
            [],
        )?;
    }
    tx.commit()?;
    Ok(())
}

fn validate_catalog_references(catalog: &CatalogData) -> Result<()> {
    let class_ids: HashSet<&str> = catalog.item_classes.iter().map(|c| c.id.as_str()).collect();
    let base_ids: HashSet<&str> = catalog.base_items.iter().map(|b| b.id.as_str()).collect();
    let essence_ids: HashSet<&str> = catalog
        .essences
        .iter()
        .map(|e| e.base_item_id.as_str())
        .collect();
    let mod_ids: HashSet<&str> = catalog.mods.iter().map(|m| m.id.as_str()).collect();

    for b in &catalog.base_items {
        if !class_ids.contains(b.item_class_id.as_str()) {
            return Err(DataError::Validation(format!(
                "base item `{}` references unknown item_class `{}`",
                b.id, b.item_class_id
            )));
        }
    }
    for c in &catalog.currencies {
        if !base_ids.contains(c.base_item_id.as_str()) {
            return Err(DataError::Validation(format!(
                "currency references unknown base_item `{}`",
                c.base_item_id
            )));
        }
    }
    for tc in &catalog.tiered_currencies {
        if !base_ids.contains(tc.base_item_id.as_str()) {
            return Err(DataError::Validation(format!(
                "tiered currency references unknown base_item `{}`",
                tc.base_item_id
            )));
        }
        if let Some(ref lower) = tc.lower_tier_base_item_id
            && !base_ids.contains(lower.as_str())
        {
            return Err(DataError::Validation(format!(
                "tiered currency `{}` references unknown lower_tier `{lower}`",
                tc.base_item_id
            )));
        }
    }
    for e in &catalog.essences {
        if !base_ids.contains(e.base_item_id.as_str()) {
            return Err(DataError::Validation(format!(
                "essence references unknown base_item `{}`",
                e.base_item_id
            )));
        }
    }
    for em in &catalog.essence_mods {
        if !essence_ids.contains(em.essence_base_item_id.as_str()) {
            return Err(DataError::Validation(format!(
                "essence_mod references unknown essence `{}`",
                em.essence_base_item_id
            )));
        }
        if let Some(ref m) = em.mod_id
            && !mod_ids.contains(m.as_str())
        {
            return Err(DataError::Validation(format!(
                "essence_mod references unknown mod `{m}`"
            )));
        }
        for out_m in &em.outcome_mod_ids {
            if !mod_ids.contains(out_m.as_str()) {
                return Err(DataError::Validation(format!(
                    "essence_mod references unknown outcome mod `{out_m}`"
                )));
            }
        }
    }
    for o in &catalog.omens {
        if !base_ids.contains(o.base_item_id.as_str()) {
            return Err(DataError::Validation(format!(
                "omen references unknown base_item `{}`",
                o.base_item_id
            )));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn stage_snapshot_rows(
    tx: &Transaction<'_>,
    fingerprint: &str,
    source: &str,
    patch_hint: &str,
    catalog: &CatalogData,
) -> Result<i64> {
    let now = unix_timestamp_secs();
    tx.execute(
        "INSERT INTO snapshots (fingerprint, source, patch_hint, schema_revision, is_active, created_at)
         VALUES (?1, ?2, ?3, ?4, 0, ?5)",
        params![fingerprint, source, patch_hint, catalog.schema_revision, now],
    )?;
    let snapshot_id = tx.last_insert_rowid();

    {
        let mut stmt = tx.prepare(
            "INSERT INTO item_classes (snapshot_id, id, name_en, name_ru)
             VALUES (?1, ?2, ?3, ?4)",
        )?;
        for row in &catalog.item_classes {
            stmt.execute(params![snapshot_id, row.id, row.name_en, row.name_ru])?;
        }
    }

    {
        let mut stmt = tx.prepare(
            "INSERT INTO tags (snapshot_id, id, display_en, display_ru)
             VALUES (?1, ?2, ?3, ?4)",
        )?;
        for row in &catalog.tags {
            stmt.execute(params![snapshot_id, row.id, row.display_en, row.display_ru])?;
        }
    }

    {
        let mut stmt = tx.prepare(
            "INSERT INTO base_items
             (snapshot_id, id, item_class_id, name_en, name_ru, inherits_from, drop_level, mod_domain,
              tags_json, dds_icon, implicit_mods_en_json, implicit_mods_ru_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        )?;
        for row in &catalog.base_items {
            let tags_json = serde_json::to_string(&row.tags)?;
            let imp_en_json = serde_json::to_string(&row.implicit_mods_en)?;
            let imp_ru_json = serde_json::to_string(&row.implicit_mods_ru)?;
            stmt.execute(params![
                snapshot_id,
                row.id,
                row.item_class_id,
                row.name_en,
                row.name_ru,
                row.inherits_from,
                row.drop_level,
                row.mod_domain,
                tags_json,
                row.dds_icon,
                imp_en_json,
                imp_ru_json,
            ])?;
        }
    }

    {
        let mut stmt = tx.prepare(
            "INSERT INTO mods
             (snapshot_id, id, name_en, name_ru, domain, generation_type, level,
              families_json, tags_json, stats_json, spawn_weights_json, is_essence_only, spawn_level_override)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        )?;
        for row in &catalog.mods {
            let families_json = serde_json::to_string(&row.families)?;
            let tags_json = serde_json::to_string(&row.tags)?;
            let stats_json = serde_json::to_string(&row.stats)?;
            let spawn_weights_json = serde_json::to_string(&row.spawn_weights)?;
            stmt.execute(params![
                snapshot_id,
                row.id,
                row.name_en,
                row.name_ru,
                row.domain,
                row.generation_type,
                row.level,
                families_json,
                tags_json,
                stats_json,
                spawn_weights_json,
                i32::from(row.is_essence_only),
                row.spawn_level_override,
            ])?;
        }
    }

    {
        let mut stmt = tx.prepare(
            "INSERT INTO currencies
             (snapshot_id, base_item_id, name_en, name_ru, stack_size, use_type, action,
              directions_en, directions_ru, description_en, description_ru, is_gold, dds_icon)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        )?;
        for row in &catalog.currencies {
            stmt.execute(params![
                snapshot_id,
                row.base_item_id,
                row.name_en,
                row.name_ru,
                row.stack_size,
                row.use_type,
                row.action,
                row.directions_en,
                row.directions_ru,
                row.description_en,
                row.description_ru,
                i32::from(row.is_gold),
                row.dds_icon,
            ])?;
        }
    }

    {
        let mut stmt = tx.prepare(
            "INSERT INTO tiered_currencies
             (snapshot_id, base_item_id, tier, minimum_mod_level, lower_tier_base_item_id)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        for row in &catalog.tiered_currencies {
            stmt.execute(params![
                snapshot_id,
                row.base_item_id,
                row.tier,
                row.minimum_mod_level,
                row.lower_tier_base_item_id,
            ])?;
        }
    }

    {
        let mut stmt = tx.prepare(
            "INSERT INTO essences
             (snapshot_id, base_item_id, name_en, name_ru, tier, is_perfect, dds_icon)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;
        for row in &catalog.essences {
            stmt.execute(params![
                snapshot_id,
                row.base_item_id,
                row.name_en,
                row.name_ru,
                row.tier,
                i32::from(row.is_perfect),
                row.dds_icon,
            ])?;
        }
    }

    {
        let mut stmt = tx.prepare(
            "INSERT INTO essence_mods
             (snapshot_id, row_ord, essence_base_item_id, target_category_id,
              target_item_classes_json, mod_id, display_mod_id, text_en, text_ru,
              outcome_mod_ids_json, outcome_mod_weights_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        )?;
        for (ord, row) in catalog.essence_mods.iter().enumerate() {
            let classes_json = serde_json::to_string(&row.target_item_classes)?;
            let out_ids_json = serde_json::to_string(&row.outcome_mod_ids)?;
            let out_weights_json = match row.outcome_mod_weights {
                Some(ref w) => Some(serde_json::to_string(w)?),
                None => None,
            };
            let ord_i64 = i64::try_from(ord).map_err(|_| {
                DataError::Validation("essence_mods row ordinal overflow".to_owned())
            })?;
            stmt.execute(params![
                snapshot_id,
                ord_i64,
                row.essence_base_item_id,
                row.target_category_id,
                classes_json,
                row.mod_id,
                row.display_mod_id,
                row.text_en,
                row.text_ru,
                out_ids_json,
                out_weights_json,
            ])?;
        }
    }

    {
        let mut stmt = tx.prepare(
            "INSERT INTO omens
             (snapshot_id, base_item_id, name_en, name_ru, description_en, description_ru, has_known_effect, dds_icon)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        for row in &catalog.omens {
            stmt.execute(params![
                snapshot_id,
                row.base_item_id,
                row.name_en,
                row.name_ru,
                row.description_en,
                row.description_ru,
                i32::from(row.has_known_effect),
                row.dds_icon,
            ])?;
        }
    }

    {
        let mut stmt = tx.prepare(
            "INSERT INTO mod_stat_descriptions (snapshot_id, mod_id, display_json)
             VALUES (?1, ?2, ?3)",
        )?;
        for (mod_id, display) in &catalog.mod_descriptions {
            let display_json = serde_json::to_string(display)?;
            stmt.execute(params![snapshot_id, mod_id, display_json])?;
        }
    }

    Ok(snapshot_id)
}

fn upsert_setting(conn: &Connection, key: &str, json: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO app_settings (key, value_json, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
        params![key, json, unix_timestamp_secs()],
    )?;
    Ok(())
}

fn load_wallet_revision_conn(conn: &Connection) -> Result<u64> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value_json FROM app_settings WHERE key = ?1",
            params![WALLET_REVISION_SETTING_KEY],
            |r| r.get(0),
        )
        .optional()?;
    Ok(raw.and_then(|s| s.trim().parse::<u64>().ok()).unwrap_or(0))
}

fn load_wallet_balances_conn(conn: &Connection) -> Result<std::collections::BTreeMap<String, f64>> {
    let mut stmt =
        conn.prepare("SELECT currency_id, amount FROM wallet ORDER BY currency_id ASC")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))?;
    let mut out = std::collections::BTreeMap::new();
    for row in rows {
        let (id, amount) = row?;
        out.insert(id, amount);
    }
    Ok(out)
}

fn replace_community_weights_in_tx(tx: &Transaction<'_>, overlay: &WeightOverlay) -> Result<usize> {
    tx.execute("DELETE FROM mod_weights WHERE manual_override = 0", [])?;
    upsert_community_weights(tx, overlay)
}

fn upsert_community_weights(tx: &Transaction<'_>, overlay: &WeightOverlay) -> Result<usize> {
    let now = unix_timestamp_secs();
    let mut count = 0usize;
    {
        let mut stmt = tx.prepare(
            "INSERT INTO mod_weights
             (mod_id, base_tag, manual_override, weight, source, patch, confidence, updated_at)
             VALUES (?1, ?2, 0, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(mod_id, base_tag, manual_override) DO UPDATE SET
                weight = excluded.weight,
                source = excluded.source,
                patch = excluded.patch,
                confidence = excluded.confidence,
                updated_at = excluded.updated_at",
        )?;
        for entry in &overlay.entries {
            stmt.execute(params![
                entry.mod_id,
                entry.base_tag,
                entry.weight,
                entry.source,
                entry.patch,
                entry.confidence.as_str(),
                now,
            ])?;
            count += 1;
        }
    }
    Ok(count)
}

const SCOPE_WORKSPACE: &str = "workspace";
const WORKSPACE_RECORD_KEY: &str = "singleton";
const SCOPE_HISTORY_CREATE: &str = "history_create";
const SCOPE_HISTORY_PROGRESS: &str = "history_progress";
const MAX_APPLIED_CLIENT_OPS: i64 = 512;

struct WorkspaceRow {
    state: WorkspaceState,
    last_op_id: Option<String>,
}

fn empty_workspace_state() -> WorkspaceState {
    WorkspaceState {
        revision: 0,
        active_history_id: None,
        state_json: "{}".to_owned(),
        updated_at: 0,
    }
}

fn normalize_client_op(client_op: Option<&ClientOpMeta>) -> (Option<&str>, Option<&str>) {
    let Some(meta) = client_op else {
        return (None, None);
    };
    let op_id = Some(meta.op_id.trim()).filter(|s| !s.is_empty());
    let parent_op_id = meta
        .parent_op_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    (op_id, parent_op_id)
}

fn is_causal_write_allowed(
    expected_revision: Option<i64>,
    current_revision: i64,
    parent_op_id: Option<&str>,
    current_last_op_id: Option<&str>,
) -> bool {
    expected_revision.is_none()
        || expected_revision == Some(current_revision)
        || (parent_op_id.is_some() && current_last_op_id == parent_op_id)
}

fn is_client_op_applied(
    conn: &Connection,
    op_id: &str,
    scope: &str,
    record_key: &str,
) -> Result<bool> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM applied_client_ops
             WHERE op_id = ?1 AND scope = ?2 AND record_key = ?3",
            params![op_id, scope, record_key],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

fn record_applied_client_op(
    conn: &Connection,
    op_id: &str,
    scope: &str,
    record_key: &str,
    resulting_revision: i64,
) -> Result<()> {
    let now_ms = unix_timestamp_ms();
    conn.execute(
        "INSERT OR IGNORE INTO applied_client_ops
         (op_id, scope, record_key, resulting_revision, created_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![op_id, scope, record_key, resulting_revision, now_ms],
    )?;
    conn.execute(
        "DELETE FROM applied_client_ops
         WHERE op_id NOT IN (
             SELECT op_id FROM applied_client_ops
             ORDER BY created_at_ms DESC, rowid DESC
             LIMIT ?1
         )",
        params![MAX_APPLIED_CLIENT_OPS],
    )?;
    Ok(())
}

fn load_workspace_row_conn(conn: &Connection) -> Result<Option<WorkspaceRow>> {
    Ok(conn
        .query_row(
            "SELECT revision, active_history_id, state_json, updated_at, last_op_id
             FROM workspace_state WHERE id = 1",
            [],
            |r| {
                Ok(WorkspaceRow {
                    state: WorkspaceState {
                        revision: r.get(0)?,
                        active_history_id: r.get(1)?,
                        state_json: r.get(2)?,
                        updated_at: r.get(3)?,
                    },
                    last_op_id: r.get(4)?,
                })
            },
        )
        .optional()?)
}

fn load_workspace_state_conn(conn: &Connection) -> Result<Option<WorkspaceState>> {
    Ok(load_workspace_row_conn(conn)?.map(|row| row.state))
}

fn verify_active_history_id(
    conn: &Connection,
    active_history_id: Option<&str>,
) -> Result<Option<String>> {
    let Some(id) = active_history_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let exists: bool = conn
        .query_row(
            "SELECT 1 FROM craft_history WHERE id = ?1",
            params![id],
            |_| Ok(true),
        )
        .optional()?
        .unwrap_or(false);
    Ok(exists.then(|| id.to_owned()))
}

fn commit_workspace_update_tx(
    conn: &Connection,
    cur_rev: i64,
    active_history_id: Option<&str>,
    state_json: &str,
    client_op: Option<&ClientOpMeta>,
) -> Result<WorkspaceState> {
    let (op_id, _) = normalize_client_op(client_op);
    let next_rev = cur_rev.saturating_add(1);
    let saved = upsert_workspace_state_tx(conn, next_rev, active_history_id, state_json, op_id)?;
    if let Some(oid) = op_id {
        record_applied_client_op(conn, oid, SCOPE_WORKSPACE, WORKSPACE_RECORD_KEY, next_rev)?;
    }
    Ok(saved)
}

fn upsert_workspace_state_tx(
    conn: &Connection,
    revision: i64,
    active_history_id: Option<&str>,
    state_json: &str,
    last_op_id: Option<&str>,
) -> Result<WorkspaceState> {
    let now = unix_timestamp_secs();
    conn.execute(
        "INSERT INTO workspace_state
         (id, revision, active_history_id, state_json, updated_at, last_op_id)
         VALUES (1, ?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(id) DO UPDATE SET
             revision = excluded.revision,
             active_history_id = excluded.active_history_id,
             state_json = excluded.state_json,
             updated_at = excluded.updated_at,
             last_op_id = excluded.last_op_id",
        params![revision, active_history_id, state_json, now, last_op_id],
    )?;
    Ok(WorkspaceState {
        revision,
        active_history_id: active_history_id.map(str::to_owned),
        state_json: state_json.to_owned(),
        updated_at: now,
    })
}

fn row_to_history_summary(r: &rusqlite::Row<'_>) -> rusqlite::Result<CraftHistorySummary> {
    let ilvl_i64: i64 = r.get(7)?;
    let steps_i64: i64 = r.get(13)?;
    Ok(CraftHistorySummary {
        id: r.get(0)?,
        created_at: r.get(1)?,
        updated_at: r.get(2)?,
        title: r.get(3)?,
        item_class: r.get(4)?,
        base_name_ru: r.get(5)?,
        base_name_en: r.get(6)?,
        ilvl: u8::try_from(ilvl_i64.clamp(0, i64::from(u8::MAX))).unwrap_or(0),
        rule_profile: r.get(8)?,
        status: r.get(9)?,
        expected_cost_ex: r.get(10)?,
        expected_cost_div: r.get(11)?,
        spent_ex: r.get(12)?,
        steps_completed: u32::try_from(steps_i64.clamp(0, i64::from(u32::MAX))).unwrap_or(0),
        snapshot_id: r.get(14)?,
        catalog_sig: r.get(15)?,
        progress_revision: r.get(16)?,
    })
}

fn get_craft_history_summary_conn(
    conn: &Connection,
    id: &str,
) -> Result<Option<CraftHistorySummary>> {
    Ok(conn
        .query_row(
            "SELECT id, created_at, updated_at, title, item_class, base_name_ru, base_name_en,
                    ilvl, rule_profile, status, expected_cost_ex, expected_cost_div,
                    spent_ex, steps_completed, snapshot_id, catalog_sig, progress_revision
             FROM craft_history
             WHERE id = ?1",
            params![id],
            row_to_history_summary,
        )
        .optional()?)
}

fn get_craft_history_summary_and_op_conn(
    conn: &Connection,
    id: &str,
) -> Result<Option<(CraftHistorySummary, Option<String>)>> {
    Ok(conn
        .query_row(
            "SELECT id, created_at, updated_at, title, item_class, base_name_ru, base_name_en,
                    ilvl, rule_profile, status, expected_cost_ex, expected_cost_div,
                    spent_ex, steps_completed, snapshot_id, catalog_sig, progress_revision,
                    last_progress_op_id
             FROM craft_history
             WHERE id = ?1",
            params![id],
            |r| Ok((row_to_history_summary(r)?, r.get(17)?)),
        )
        .optional()?)
}

fn insert_craft_history_row_tx(
    conn: &Connection,
    input: &NewCraftHistoryInput<'_>,
    create_op_id: Option<&str>,
    now: i64,
) -> Result<CraftHistorySummary> {
    conn.execute(
        "INSERT INTO craft_history (
             id, created_at, updated_at, title, item_class, base_name_ru, base_name_en,
             ilvl, rule_profile, status, expected_cost_ex, expected_cost_div,
             spent_ex, steps_completed, snapshot_id, catalog_sig, plan_json, progress_json,
             progress_revision, last_progress_op_id
         ) VALUES (
             ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18,
             1, ?19
         )",
        params![
            input.id,
            now,
            now,
            input.title,
            input.item_class,
            input.base_name_ru,
            input.base_name_en,
            i64::from(input.ilvl),
            input.rule_profile,
            input.status,
            input.expected_cost_ex,
            input.expected_cost_div,
            input.spent_ex,
            i64::from(input.steps_completed),
            input.snapshot_id,
            input.catalog_sig,
            input.plan_json,
            input.progress_json,
            create_op_id,
        ],
    )?;
    Ok(CraftHistorySummary {
        id: input.id.to_owned(),
        created_at: now,
        updated_at: now,
        title: input.title.to_owned(),
        item_class: input.item_class.to_owned(),
        base_name_ru: input.base_name_ru.to_owned(),
        base_name_en: input.base_name_en.to_owned(),
        ilvl: input.ilvl,
        rule_profile: input.rule_profile.to_owned(),
        status: input.status.to_owned(),
        expected_cost_ex: input.expected_cost_ex,
        expected_cost_div: input.expected_cost_div,
        spent_ex: input.spent_ex,
        steps_completed: input.steps_completed,
        snapshot_id: input.snapshot_id,
        catalog_sig: input.catalog_sig.to_owned(),
        progress_revision: 1,
    })
}

fn prune_craft_history_tx(conn: &Connection, max_entries: usize, protected_id: &str) -> Result<()> {
    let keep_other = i64::try_from(max_entries.saturating_sub(1)).unwrap_or(99);
    conn.execute(
        "DELETE FROM craft_history
         WHERE id != ?1
           AND id NOT IN (
               SELECT id FROM craft_history
               WHERE id != ?1
               ORDER BY updated_at DESC, created_at DESC, id DESC
               LIMIT ?2
           )",
        params![protected_id, keep_other],
    )?;
    Ok(())
}

fn unix_timestamp_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs().cast_signed())
}

fn unix_timestamp_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::too_many_lines)]
mod tests {
    use super::*;
    use crate::fallback::{build_fallback_wand_catalog, default_wand_weight_overlay};
    use crate::weights::{ResolvedWeight, resolve_effective_weight};

    struct TempDirGuard(PathBuf);
    impl TempDirGuard {
        fn new(tag: &str) -> Self {
            let base =
                std::env::var_os("POE2_TEST_TMP").map_or_else(std::env::temp_dir, PathBuf::from);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let dir = base.join(format!(
                "poe2-data-snap-{tag}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn atomic_snapshot_promotion_rollback_and_fk_validation() {
        let dir = TempDirGuard::new("atomic");
        let mut store = CatalogStore::open(&dir.0).unwrap();
        let cat1 = build_fallback_wand_catalog();

        let id1 = store
            .publish_snapshot("fp-v1", "fallback", "0.4", &cat1)
            .unwrap();
        assert_eq!(store.active_snapshot_meta().unwrap().unwrap().id, id1);

        // Broken base_item referencing missing item_class MUST be rejected before commit.
        let mut broken = cat1.clone();
        broken.base_items[0].item_class_id = "NonExistentClass".to_owned();
        assert!(
            store
                .publish_snapshot("fp-bad", "test", "0.4", &broken)
                .is_err()
        );

        // Simulated failure before promotion MUST roll back cleanly.
        let mut cat2 = cat1.clone();
        cat2.schema_revision = "v2-broken".to_owned();
        let err = store.publish_snapshot_with_hook("fp-v2", "steam", "0.4.1", &cat2, |_| {
            Err(DataError::Validation(
                "simulated mid-import failure".to_owned(),
            ))
        });
        assert!(err.is_err());

        let (active_meta, loaded) = store.load_active_catalog().unwrap().unwrap();
        assert_eq!(active_meta.id, id1);
        assert_eq!(active_meta.fingerprint, "fp-v1");
        assert_eq!(loaded.mods.len(), cat1.mods.len());
        assert_eq!(store.list_snapshots().unwrap().len(), 1);

        // Fallback-if-empty MUST NOT overwrite an existing active snapshot.
        let overlay = default_wand_weight_overlay();
        assert!(
            !store
                .publish_fallback_if_empty("fp-fb", "fallback", "0.4", &cat1, &overlay)
                .unwrap()
        );
        assert_eq!(store.active_snapshot_meta().unwrap().unwrap().id, id1);

        // Successful v2 promotion atomically switches active snapshot.
        let id2 = store
            .publish_snapshot("fp-v2", "steam", "0.4.1", &cat2)
            .unwrap();
        assert_ne!(id1, id2);
        assert_eq!(store.active_snapshot_meta().unwrap().unwrap().id, id2);
        assert_eq!(store.list_snapshots().unwrap().len(), 2);
    }

    #[test]
    fn weight_overlay_replacement_prunes_stale_entries_and_preserves_manual_overrides() {
        let dir = TempDirGuard::new("weights");
        let cat = build_fallback_wand_catalog();
        let overlay = default_wand_weight_overlay();

        {
            let mut store = CatalogStore::open(&dir.0).unwrap();
            // Reject manual_override=true inside community overlay.
            let mut invalid_overlay = overlay.clone();
            invalid_overlay.entries[0].manual_override = true;
            assert!(store.replace_weight_overlay(&invalid_overlay).is_err());

            let inserted = store.replace_weight_overlay(&overlay).unwrap();
            assert_eq!(inserted, overlay.entries.len());
            store
                .set_manual_weight_override("SpellDamageOnWeapon8_", "wand", 777.0, "0.4")
                .unwrap();

            // Replace community overlay with a smaller v2 overlay: stale community entries MUST be
            // pruned while the manual override remains untouched!
            let smaller = WeightOverlay {
                source: "community_v2".to_owned(),
                patch: "0.4.1".to_owned(),
                entries: vec![WeightEntry {
                    mod_id: "SpellDamageOnWeapon8_".to_owned(),
                    base_tag: "wand".to_owned(),
                    weight: 333.0,
                    source: "community_v2".to_owned(),
                    patch: "0.4.1".to_owned(),
                    confidence: WeightConfidence::CommunityMeasured,
                    manual_override: false,
                }],
            };
            store
                .merge_weight_overlay(&smaller, &[("sync", "42".to_owned())])
                .unwrap();
            let merged = store.load_weights(None).unwrap();
            assert_eq!(merged.len(), inserted + 1);
            assert!(
                merged
                    .iter()
                    .any(|e| e.manual_override && (e.weight - 777.0).abs() < f64::EPSILON)
            );
            assert!(
                merged
                    .iter()
                    .any(|e| e.source == "community_v2" && (e.weight - 333.0).abs() < f64::EPSILON)
            );
            assert_eq!(
                store.get_app_setting("sync").unwrap().as_deref(),
                Some("42")
            );
            store.replace_weight_overlay(&smaller).unwrap();
            store.set_app_setting("locale", r#""ru""#).unwrap();
            store.set_wallet_balance("divine", 12.5).unwrap();
            store.save_goal("g1", "Spark Wand", r#"{"k":3}"#).unwrap();
            store
                .put_market_cache("Standard", "divine", r#"{"exalt":120}"#)
                .unwrap();
        }

        let mut reopened = CatalogStore::open(&dir.0).unwrap();
        let weights = reopened.load_weights(Some("wand")).unwrap();
        // Exactly 2 rows remain: 1 community_v2 row + 1 manual override row (stale v1 rows pruned!).
        assert_eq!(weights.len(), 2);

        let target_mod = cat
            .mods
            .iter()
            .find(|m| m.id == "SpellDamageOnWeapon8_")
            .unwrap();
        let resolved = resolve_effective_weight(target_mod, &["wand".to_owned()], &weights);
        assert!(matches!(
            resolved,
            ResolvedWeight::Known {
                weight,
                manual_override: true,
                ..
            } if (weight - 777.0).abs() < 1e-9
        ));

        // Clearing manual override reverts cleanly to community_v2 weight (333.0).
        assert!(
            reopened
                .clear_manual_weight_override("SpellDamageOnWeapon8_", "wand")
                .unwrap()
        );
        let weights_after = reopened.load_weights(Some("wand")).unwrap();
        let resolved_after =
            resolve_effective_weight(target_mod, &["wand".to_owned()], &weights_after);
        assert!(matches!(
            resolved_after,
            ResolvedWeight::Known {
                weight,
                manual_override: false,
                ..
            } if (weight - 333.0).abs() < 1e-9
        ));
        assert_eq!(
            reopened.get_app_setting("locale").unwrap().as_deref(),
            Some(r#""ru""#)
        );
    }

    #[test]
    fn workspace_revision_and_craft_history_atomicity_and_prune_protection() {
        let dir = TempDirGuard::new("ws_history");
        let mut store = CatalogStore::open(&dir.0).unwrap();
        assert!(store.load_workspace_state().unwrap().is_none());

        // 1. Initial save bumps revision to 1; stale revision 0 returns Conflict without overwriting.
        let WorkspaceSaveOutcome::Saved(ws1) = store
            .save_workspace_state(Some(0), None, r#"{"activeTab":"craft"}"#, None)
            .unwrap()
        else {
            panic!("expected initial save");
        };
        assert_eq!(ws1.revision, 1);

        let WorkspaceSaveOutcome::Conflict(latest) = store
            .save_workspace_state(Some(0), None, r#"{"activeTab":"stale"}"#, None)
            .unwrap()
        else {
            panic!("expected conflict on stale revision");
        };
        assert_eq!(latest.revision, 1);
        assert_eq!(latest.state_json, r#"{"activeTab":"craft"}"#);

        // 2. Create craft history atomically with workspace update; update progress cleanly.
        let make_input = |id: &'static str, title: &'static str| NewCraftHistoryInput {
            id,
            op_id: None,
            title,
            item_class: "Wand",
            base_name_ru: "Увядший жезл",
            base_name_en: "Withered Wand",
            ilvl: 81,
            rule_profile: "Patch05",
            status: "planned",
            expected_cost_ex: 1500.0,
            expected_cost_div: 1.5,
            spent_ex: 0.0,
            steps_completed: 0,
            snapshot_id: 2,
            catalog_sig: "sig-v1",
            plan_json: r#"{"plan":1}"#,
            progress_json: r#"{"step":0}"#,
        };

        let HistoryCreateOutcome::Created {
            summary: s1,
            workspace: Some(ws2),
        } = store
            .create_craft_history(
                &make_input("h1", "Wand 1"),
                Some(WorkspaceUpdateInput {
                    expected_revision: Some(1),
                    state_json: r#"{"activeTab":"craft","v":2}"#,
                    client_op: None,
                }),
                2,
            )
            .unwrap()
        else {
            panic!("expected created h1");
        };
        assert_eq!(s1.id, "h1");
        assert_eq!(s1.progress_revision, 1);
        assert_eq!(ws2.revision, 2);
        assert_eq!(ws2.active_history_id.as_deref(), Some("h1"));

        // Progress update with stale workspace revision returns Conflict; with revision 2 succeeds.
        let prog = CraftHistoryProgressInput {
            status: "in_progress",
            spent_ex: 45.0,
            steps_completed: 2,
            progress_json: r#"{"step":2}"#,
        };
        assert!(matches!(
            store
                .update_craft_history_progress(
                    "h1",
                    &prog,
                    Some(1),
                    None,
                    Some(WorkspaceUpdateInput {
                        expected_revision: Some(1),
                        state_json: r#"{"stale":true}"#,
                        client_op: None,
                    }),
                )
                .unwrap(),
            HistoryProgressOutcome::Conflict {
                workspace: Some(w),
                current_progress_revision: 1,
            } if w.revision == 2
        ));
        let HistoryProgressOutcome::Updated {
            summary: s1_upd,
            workspace: Some(ws3),
        } = store
            .update_craft_history_progress(
                "h1",
                &prog,
                Some(1),
                None,
                Some(WorkspaceUpdateInput {
                    expected_revision: Some(2),
                    state_json: r#"{"step":2}"#,
                    client_op: None,
                }),
            )
            .unwrap()
        else {
            panic!("expected updated h1");
        };
        assert_eq!(s1_upd.status, "in_progress");
        assert_eq!(s1_upd.steps_completed, 2);
        assert_eq!(s1_upd.progress_revision, 2);
        assert_eq!(ws3.revision, 3);

        // 3. Prune beyond max_entries = 2 protects the active `h1` row even when older!
        let _ = store
            .create_craft_history(&make_input("h2", "Wand 2"), None, 2)
            .unwrap();
        let _ = store
            .create_craft_history(&make_input("h3", "Wand 3"), None, 2)
            .unwrap();
        let list = store.list_craft_history(10).unwrap();
        assert_eq!(list.len(), 2);
        assert!(
            list.iter().any(|r| r.id == "h1"),
            "active_history_id h1 must be protected from pruning"
        );

        // 4. Deleting active `h1` clears `workspace_state.active_history_id` atomically & bumps rev,
        //    and a late progress update NEVER resurrects `h1` (returns NotFound).
        let (deleted, ws_after_del) = store.delete_craft_history("h1").unwrap();
        assert!(deleted);
        let ws_after_del = ws_after_del.unwrap();
        assert_eq!(ws_after_del.active_history_id, None);
        assert_eq!(ws_after_del.revision, 4);

        assert!(matches!(
            store
                .update_craft_history_progress("h1", &prog, Some(2), None, None)
                .unwrap(),
            HistoryProgressOutcome::NotFound
        ));
    }

    #[test]
    fn causal_op_id_idempotency_progress_revision_and_cross_tab_conflict() {
        let dir = TempDirGuard::new("ws_causal_ops");
        let mut store = CatalogStore::open(&dir.0).unwrap();

        let op = |id: &str, parent: Option<&str>| ClientOpMeta {
            op_id: id.to_owned(),
            parent_op_id: parent.map(str::to_owned),
        };

        // Initial workspace save (rev 0 -> 1, op ws-1).
        let ws1_op = op("ws-1", None);
        let WorkspaceSaveOutcome::Saved(ws1) = store
            .save_workspace_state(Some(0), None, r#"{"step":0}"#, Some(&ws1_op))
            .unwrap()
        else {
            panic!("expected initial save");
        };
        assert_eq!(ws1.revision, 1);

        // Create history h1 (progress_revision = 1) atomically with workspace (rev 1 -> 2, op ws-2).
        let h1_input = NewCraftHistoryInput {
            id: "h1",
            op_id: None,
            title: "Wand A",
            item_class: "Wand",
            base_name_ru: "Жезл",
            base_name_en: "Wand",
            ilvl: 82,
            rule_profile: "Patch05",
            status: "planned",
            expected_cost_ex: 100.0,
            expected_cost_div: 1.0,
            spent_ex: 0.0,
            steps_completed: 0,
            snapshot_id: 1,
            catalog_sig: "sig-1",
            plan_json: r#"{"p":1}"#,
            progress_json: r#"{"step":0}"#,
        };
        let ws2_op = op("ws-2", Some("ws-1"));
        let HistoryCreateOutcome::Created {
            summary: h1_sum,
            workspace: Some(ws2),
        } = store
            .create_craft_history(
                &h1_input,
                Some(WorkspaceUpdateInput {
                    expected_revision: Some(1),
                    state_json: r#"{"v":2}"#,
                    client_op: Some(&ws2_op),
                }),
                10,
            )
            .unwrap()
        else {
            panic!("expected created h1");
        };
        assert_eq!(h1_sum.progress_revision, 1);
        assert_eq!(ws2.revision, 2);

        // (a) Independent workspace PUT advances workspace (rev 2 -> 3, op ws-3), then a queued
        //     detached history PATCH (workspace=None, expected_progress_revision=1) MUST still commit!
        let ws3_op = op("ws-3", Some("ws-2"));
        let WorkspaceSaveOutcome::Saved(ws3) = store
            .save_workspace_state(Some(2), Some("h1"), r#"{"tab":"trade"}"#, Some(&ws3_op))
            .unwrap()
        else {
            panic!("expected workspace put");
        };
        assert_eq!(ws3.revision, 3);

        let step1 = CraftHistoryProgressInput {
            status: "in_progress",
            spent_ex: 10.0,
            steps_completed: 1,
            progress_json: r#"{"step":1}"#,
        };
        let p1_op = op("prog-1", None);
        let HistoryProgressOutcome::Updated {
            summary: s1_sum,
            workspace: None,
        } = store
            .update_craft_history_progress("h1", &step1, Some(1), Some(&p1_op), None)
            .unwrap()
        else {
            panic!("expected detached progress patch after workspace PUT");
        };
        assert_eq!(s1_sum.progress_revision, 2);
        assert_eq!(s1_sum.steps_completed, 1);

        // (b) PATCH without workspace MUST enforce expected_progress_revision!
        //     Stale expected_progress_revision=1 with missing/different parent_op_id -> Conflict!
        let stale_tab_b_op = op("prog-tab-b-stale", None);
        assert!(matches!(
            store
                .update_craft_history_progress("h1", &step1, Some(1), Some(&stale_tab_b_op), None)
                .unwrap(),
            HistoryProgressOutcome::Conflict {
                current_progress_revision: 2,
                ..
            }
        ));

        // (c) Same-op duplicate (prog-1 already in applied_client_ops) -> idempotent OK without clobbering.
        let clobber_step = CraftHistoryProgressInput {
            status: "in_progress",
            spent_ex: 999.0,
            steps_completed: 99,
            progress_json: r#"{"clobber":true}"#,
        };
        let HistoryProgressOutcome::Updated {
            summary: dup_sum,
            workspace: None,
        } = store
            .update_craft_history_progress("h1", &clobber_step, Some(1), Some(&p1_op), None)
            .unwrap()
        else {
            panic!("expected idempotent OK for duplicate progress op_id");
        };
        assert_eq!(dup_sum.progress_revision, 2);
        assert_eq!(dup_sum.steps_completed, 1);

        // (d) Causal chain: step2 has parent_op_id == prog-1 (and ws parent == ws-3) with stale
        //     expected revisions -> advances cleanly when step1 already committed!
        let step2 = CraftHistoryProgressInput {
            status: "in_progress",
            spent_ex: 25.0,
            steps_completed: 2,
            progress_json: r#"{"step":2}"#,
        };
        let p2_op = op("prog-2", Some("prog-1"));
        let ws4_op = op("ws-4", Some("ws-3"));
        let HistoryProgressOutcome::Updated {
            summary: s2_sum,
            workspace: Some(ws4),
        } = store
            .update_craft_history_progress(
                "h1",
                &step2,
                Some(1), // stale! allowed because parent_op_id == prog-1
                Some(&p2_op),
                Some(WorkspaceUpdateInput {
                    expected_revision: Some(2), // stale! allowed because parent_op_id == ws-3
                    state_json: r#"{"s":2}"#,
                    client_op: Some(&ws4_op),
                }),
            )
            .unwrap()
        else {
            panic!("expected causal chain advancement for step2");
        };
        assert_eq!(s2_sum.progress_revision, 3);
        assert_eq!(s2_sum.steps_completed, 2);
        assert_eq!(ws4.revision, 4);

        // Another tab with different parent_op_id & stale revisions gets strict Conflict!
        let tab_b_prog = op("prog-tab-b-2", Some("other-parent"));
        let tab_b_ws = op("ws-tab-b-2", Some("other-ws-parent"));
        assert!(matches!(
            store
                .update_craft_history_progress(
                    "h1",
                    &step1,
                    Some(2),
                    Some(&tab_b_prog),
                    Some(WorkspaceUpdateInput {
                        expected_revision: Some(3),
                        state_json: r#"{"from":"tab-b"}"#,
                        client_op: Some(&tab_b_ws),
                    }),
                )
                .unwrap(),
            HistoryProgressOutcome::Conflict {
                workspace: Some(w),
                current_progress_revision: 3,
            } if w.revision == 4
        ));

        // Duplicate replay of ws-4 returns idempotent Saved without modifying DB.
        let WorkspaceSaveOutcome::Saved(ws4_dup) = store
            .save_workspace_state(Some(2), Some("h1"), r#"{"clobber":true}"#, Some(&ws4_op))
            .unwrap()
        else {
            panic!("expected idempotent workspace replay");
        };
        assert_eq!(ws4_dup.revision, 4);
        assert_eq!(ws4_dup.state_json, r#"{"s":2}"#);
    }

    #[test]
    fn additive_migration_adds_causal_op_columns_to_legacy_db() {
        let dir = TempDirGuard::new("ws_legacy_migrate");
        let db_path = dir.0.join("poe2-craft.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE workspace_state (
                     id INTEGER PRIMARY KEY CHECK (id = 1),
                     revision INTEGER NOT NULL,
                     active_history_id TEXT,
                     state_json TEXT NOT NULL,
                     updated_at INTEGER NOT NULL
                 );
                 INSERT INTO workspace_state (id, revision, active_history_id, state_json, updated_at)
                 VALUES (1, 7, NULL, '{\"legacy\":true}', 100);
                 CREATE TABLE craft_history (
                     id TEXT PRIMARY KEY,
                     created_at INTEGER NOT NULL,
                     updated_at INTEGER NOT NULL,
                     title TEXT NOT NULL,
                     item_class TEXT NOT NULL,
                     base_name_ru TEXT NOT NULL,
                     base_name_en TEXT NOT NULL,
                     ilvl INTEGER NOT NULL,
                     rule_profile TEXT NOT NULL,
                     status TEXT NOT NULL,
                     expected_cost_ex REAL NOT NULL,
                     expected_cost_div REAL NOT NULL,
                     spent_ex REAL NOT NULL,
                     steps_completed INTEGER NOT NULL,
                     snapshot_id INTEGER NOT NULL,
                     catalog_sig TEXT NOT NULL,
                     plan_json TEXT NOT NULL,
                     progress_json TEXT NOT NULL
                 );
                 INSERT INTO craft_history (
                     id, created_at, updated_at, title, item_class, base_name_ru, base_name_en,
                     ilvl, rule_profile, status, expected_cost_ex, expected_cost_div,
                     spent_ex, steps_completed, snapshot_id, catalog_sig, plan_json, progress_json
                 ) VALUES (
                     'legacy-h1', 100, 100, 'Legacy', 'Wand', 'Жезл', 'Wand',
                     82, 'Patch05', 'planned', 10.0, 1.0, 0.0, 0, 1, 'sig', '{}', '{}'
                 );",
            )
            .unwrap();
        }
        let mut store = CatalogStore::open(&dir.0).unwrap();
        let loaded = store.load_workspace_state().unwrap().unwrap();
        assert_eq!(loaded.revision, 7);
        let hist = store.get_craft_history("legacy-h1").unwrap().unwrap();
        assert_eq!(hist.summary.progress_revision, 1);

        let mig_op = ClientOpMeta {
            op_id: "mig-ws-1".to_owned(),
            parent_op_id: None,
        };
        let WorkspaceSaveOutcome::Saved(ws8) = store
            .save_workspace_state(
                Some(7),
                Some("legacy-h1"),
                r#"{"migrated":true}"#,
                Some(&mig_op),
            )
            .unwrap()
        else {
            panic!("expected save after legacy migration");
        };
        assert_eq!(ws8.revision, 8);
    }

    #[test]
    fn open_db_file_readonly_opens_exact_file_and_rejects_missing() {
        let dir = TempDirGuard::new("exact_db_readonly");
        let missing = dir.0.join("does_not_exist.db");
        assert!(CatalogStore::open_db_file_readonly(&missing).is_err());
        assert!(
            !missing.exists(),
            "open_db_file_readonly must never create missing file"
        );
        assert!(
            !dir.0.join("poe2-craft.db").exists(),
            "open_db_file_readonly must never create sibling poe2-craft.db"
        );

        // Create a real snapshot DB, rename it to a custom filename, and open it directly.
        let expected_bases = {
            let mut writer = CatalogStore::open(&dir.0).unwrap();
            let cat = build_fallback_wand_catalog();
            writer
                .publish_snapshot("fp-custom", "test", "0.5", &cat)
                .unwrap();
            cat.base_items.len()
        };
        let custom_path = dir.0.join("custom_snapshot.db");
        fs::rename(dir.0.join("poe2-craft.db"), &custom_path).unwrap();

        let mut reader = CatalogStore::open_db_file_readonly(&custom_path).unwrap();
        assert_eq!(reader.db_path(), custom_path.as_path());
        let (meta, loaded) = reader.load_active_catalog().unwrap().unwrap();
        assert_eq!(meta.fingerprint, "fp-custom");
        assert_eq!(loaded.base_items.len(), expected_bases);
        assert!(
            !dir.0.join("poe2-craft.db").exists(),
            "opening custom_snapshot.db must not recreate poe2-craft.db"
        );
    }

    #[test]
    fn mod_stat_descriptions_roundtrip_and_legacy_snapshot_compat() {
        use crate::stat_descriptions::{ModDisplayInfo, StatDisplayTransform};

        let dir = TempDirGuard::new("mod_stat_desc_roundtrip");
        let mut store = CatalogStore::open(&dir.0).unwrap();

        // 1. Roundtrip populated `mod_descriptions`.
        let mut cat = build_fallback_wand_catalog();
        cat.mod_descriptions.insert(
            "SpellDamageOnWeapon8_".to_owned(),
            ModDisplayInfo {
                template_en: "#% increased Spell Damage".to_owned(),
                template_ru: "#% увеличение урона от чар".to_owned(),
                text_en: "105–119% increased Spell Damage".to_owned(),
                text_ru: "105–119% увеличение урона от чар".to_owned(),
                roll_summary: "105–119%".to_owned(),
                stats_display: vec![StatDisplayTransform {
                    stat_id: "spell_damage_+%".to_owned(),
                    scale_num: 1,
                    scale_den: 1,
                    offset: 0,
                    divisor: 1.0,
                    negated: false,
                    unit: "%".to_owned(),
                    is_flag: false,
                }],
                is_fallback: false,
            },
        );
        store
            .publish_snapshot("fp-csd-v1", "test", "0.5", &cat)
            .unwrap();
        let (_, loaded) = store.load_active_catalog().unwrap().unwrap();
        assert_eq!(loaded.mod_descriptions, cat.mod_descriptions);

        // 2. Legacy snapshot with 0 rows in `mod_stat_descriptions` loads cleanly with empty map.
        let legacy_cat = build_fallback_wand_catalog();
        assert!(legacy_cat.mod_descriptions.is_empty());
        store
            .publish_snapshot("fp-legacy-empty", "test", "0.4", &legacy_cat)
            .unwrap();
        let (_, loaded_empty) = store.load_active_catalog().unwrap().unwrap();
        assert!(loaded_empty.mod_descriptions.is_empty());

        // 3. Legacy DB file opened read-only WITHOUT `mod_stat_descriptions` table loads cleanly.
        drop(store);
        {
            let conn = Connection::open(dir.0.join("poe2-craft.db")).unwrap();
            conn.execute("DROP TABLE mod_stat_descriptions", [])
                .unwrap();
        }
        let mut ro = CatalogStore::open_db_file_readonly(&dir.0.join("poe2-craft.db")).unwrap();
        let (_, loaded_ro) = ro.load_active_catalog().unwrap().unwrap();
        assert!(loaded_ro.mod_descriptions.is_empty());
    }

    #[test]
    fn load_localized_item_aliases_returns_active_snapshot_ru_en_pairs() {
        let dir = TempDirGuard::new("localized_item_aliases");
        let mut store = CatalogStore::open(&dir.0).unwrap();
        assert_eq!(store.load_localized_item_aliases().unwrap().len(), 0);

        let mut cat = build_fallback_wand_catalog();
        let class_id = cat.item_classes[0].id.clone();
        cat.base_items.push(BaseItemRecord {
            id: "Metadata/Items/SoulCores/RuneUpgrade".to_owned(),
            item_class_id: class_id.clone(),
            name_en: "Masterwork Rune".to_owned(),
            name_ru: Some("Мастерская руна".to_owned()),
            inherits_from: String::new(),
            drop_level: 1,
            mod_domain: 0,
            tags: Vec::new(),
            dds_icon: None,
            implicit_mods_en: Vec::new(),
            implicit_mods_ru: Vec::new(),
        });
        cat.base_items.push(BaseItemRecord {
            id: "Metadata/Items/SoulCores/BlankRu".to_owned(),
            item_class_id: class_id,
            name_en: "Unlocalized Item".to_owned(),
            name_ru: Some("   ".to_owned()),
            inherits_from: String::new(),
            drop_level: 1,
            mod_domain: 0,
            tags: Vec::new(),
            dds_icon: None,
            implicit_mods_en: Vec::new(),
            implicit_mods_ru: Vec::new(),
        });
        store
            .publish_snapshot("fp-aliases", "test", "0.5", &cat)
            .unwrap();

        let ro = CatalogStore::open_db_file_readonly(&dir.0.join("poe2-craft.db")).unwrap();
        let aliases = ro.load_localized_item_aliases().unwrap();
        assert!(aliases.contains(&("Мастерская руна".to_owned(), "Masterwork Rune".to_owned())));
        assert!(!aliases.iter().any(|(_, en)| en == "Unlocalized Item"));
    }

    #[test]
    fn load_runeforged_gems_filters_active_snapshot_exact_tag_and_deduplicates() {
        let dir = TempDirGuard::new("runeforged_gems");
        let mut store = CatalogStore::open(&dir.0).unwrap();
        assert_eq!(store.load_runeforged_gems().unwrap(), Vec::new());

        let make_gem_item =
            |id: &str, class_id: &str, name_en: &str, name_ru: Option<&str>, tags: &[&str]| {
                BaseItemRecord {
                    id: id.to_owned(),
                    item_class_id: class_id.to_owned(),
                    name_en: name_en.to_owned(),
                    name_ru: name_ru.map(str::to_owned),
                    inherits_from: String::new(),
                    drop_level: 1,
                    mod_domain: 0,
                    tags: tags.iter().map(|t| (*t).to_owned()).collect(),
                    dds_icon: None,
                    implicit_mods_en: Vec::new(),
                    implicit_mods_ru: Vec::new(),
                }
            };

        let add_gem_classes = |cat: &mut CatalogData| {
            for cls in ["Active Skill Gem", "Meta Skill Gem", "Support Skill Gem"] {
                if !cat.item_classes.iter().any(|c| c.id == cls) {
                    cat.item_classes.push(ItemClassRecord {
                        id: cls.to_owned(),
                        name_en: cls.to_owned(),
                        name_ru: None,
                    });
                }
            }
        };

        // Snapshot 1 (will become inactive) with an old Runeforged gem.
        let mut snap1 = build_fallback_wand_catalog();
        add_gem_classes(&mut snap1);
        snap1.base_items.push(make_gem_item(
            "Metadata/Items/Gems/OldRuneforged",
            "Active Skill Gem",
            "Legacy Runeforged Gem",
            Some("Старый камень"),
            &["gem", "runeforged"],
        ));
        store
            .publish_snapshot("fp-rf-1", "test", "0.4", &snap1)
            .unwrap();

        // Snapshot 2 (active) with Active, Meta, Support, duplicate, non-runeforged, substring tag,
        // and non-gem equipment with "runeforged" tag.
        let mut snap2 = build_fallback_wand_catalog();
        add_gem_classes(&mut snap2);
        let wand_class = snap2.item_classes[0].id.clone();
        snap2.base_items.extend([
            make_gem_item(
                "Metadata/Items/Gems/ConductiveRunes1",
                "Active Skill Gem",
                "Conductive Runes",
                None,
                &["gem", "runeforged"],
            ),
            make_gem_item(
                "Metadata/Items/Gems/ConductiveRunes2",
                "Meta Skill Gem",
                "Conductive Runes",
                Some("Проводящие руны"),
                &["runeforged"],
            ),
            make_gem_item(
                "Metadata/Items/Gems/FragmentsOfThePast",
                "Meta Skill Gem",
                "Fragments of the Past",
                Some("Осколки прошлого"),
                &["meta_gem", "runeforged"],
            ),
            make_gem_item(
                "Metadata/Items/Gems/ConcussiveRunes",
                "Support Skill Gem",
                "Concussive Runes",
                Some("Оглушающие руны"),
                &["support", "runeforged"],
            ),
            make_gem_item(
                "Metadata/Items/Gems/RegularSkill",
                "Active Skill Gem",
                "Lightning Arrow",
                Some("Молниеносная стрела"),
                &["gem", "lightning"],
            ),
            make_gem_item(
                "Metadata/Items/Gems/SubstringTagGem",
                "Active Skill Gem",
                "False Positive Gem",
                None,
                &["gem", "runeforged_variant", "not_runeforged"],
            ),
            make_gem_item(
                "Metadata/Items/Weapons/RuneforgedWand",
                &wand_class,
                "Runeforged Wand",
                Some("Рунный жезл"),
                &["wand", "runeforged"],
            ),
        ]);
        store
            .publish_snapshot("fp-rf-2", "test", "0.5", &snap2)
            .unwrap();

        let gems = store.load_runeforged_gems().unwrap();
        assert_eq!(
            gems,
            vec![
                RuneforgedGemDef {
                    name_en: "Concussive Runes".to_owned(),
                    name_ru: Some("Оглушающие руны".to_owned()),
                    is_support: true,
                },
                RuneforgedGemDef {
                    name_en: "Conductive Runes".to_owned(),
                    name_ru: Some("Проводящие руны".to_owned()),
                    is_support: false,
                },
                RuneforgedGemDef {
                    name_en: "Fragments of the Past".to_owned(),
                    name_ru: Some("Осколки прошлого".to_owned()),
                    is_support: false,
                },
            ]
        );
    }

    #[test]
    fn list_market_cache_prefix_filters_exact_league_and_prefix() {
        let dir = TempDirGuard::new("list_market_cache_prefix");
        let mut store = CatalogStore::open(&dir.0).unwrap();
        store
            .put_market_cache(
                "LeagueA",
                "gem_trade2:v1:skill:conductive runes:lvl20",
                r#"{"kind":"no_listings"}"#,
            )
            .unwrap();
        store
            .put_market_cache(
                "LeagueA",
                "gem_trade2:v1:support:concussive runes:any",
                r#"{"kind":"insufficient_sellers"}"#,
            )
            .unwrap();
        store
            .put_market_cache("LeagueA", "other_prefix:foo", r#"{"x":1}"#)
            .unwrap();
        store
            .put_market_cache(
                "LeagueB",
                "gem_trade2:v1:skill:conductive runes:lvl20",
                r#"{"kind":"no_listings"}"#,
            )
            .unwrap();

        let rows = store
            .list_market_cache_prefix("LeagueA", "gem_trade2:v1:")
            .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[0].item_key,
            "gem_trade2:v1:skill:conductive runes:lvl20"
        );
        assert_eq!(
            rows[1].item_key,
            "gem_trade2:v1:support:concussive runes:any"
        );
    }
}
