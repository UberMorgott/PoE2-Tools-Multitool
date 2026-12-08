use std::collections::HashSet;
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
        Ok(Self { db_path, conn })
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
        };
        Ok(Some((meta, catalog)))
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
        let now = unix_timestamp_secs();
        self.conn.execute(
            "INSERT INTO app_settings (key, value_json, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
            params![key, value_json, now],
        )?;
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
        let mut stmt = self
            .conn
            .prepare("SELECT currency_id, amount FROM wallet ORDER BY currency_id ASC")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))?;
        let mut out = std::collections::BTreeMap::new();
        for row in rows {
            let (id, amount) = row?;
            out.insert(id, amount);
        }
        Ok(out)
    }

    /// Atomically replaces the entire portable `wallet` table with `balances`.
    ///
    /// # Errors
    /// Returns an error if any amount is invalid or SQLite fails.
    pub fn replace_wallet(
        &mut self,
        balances: &std::collections::BTreeMap<String, f64>,
    ) -> Result<()> {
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
        tx.commit()?;
        Ok(())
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

    Ok(snapshot_id)
}

fn replace_community_weights_in_tx(tx: &Transaction<'_>, overlay: &WeightOverlay) -> Result<usize> {
    let now = unix_timestamp_secs();
    tx.execute("DELETE FROM mod_weights WHERE manual_override = 0", [])?;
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

fn unix_timestamp_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs().cast_signed())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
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
}
