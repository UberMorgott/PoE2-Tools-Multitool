#![forbid(unsafe_code)]

pub mod assets;
pub mod bundles;
pub mod dat64;
pub mod error;
pub mod fallback;
pub mod snapshot;
pub mod weights;

use std::path::Path;

use serde::{Deserialize, Serialize};

pub use assets::{AssetExtractReport, dds_path_to_png_filename, extract_local_assets};
pub use bundles::{BundleIndex, IndexFingerprint};
pub use dat64::{
    BaseItemRecord, CatalogData, CurrencyRecord, EssenceModRecord, EssenceRecord, ItemClassRecord,
    ModRecord, ModStatBound, OmenRecord, SCHEMA_REVISION, SpawnWeightRule, TagRecord,
    TieredCurrencyRecord, clean_ggg_ru_text, extract_catalog_from_index,
};
pub use error::{DataError, Result};
pub use fallback::{
    build_fallback_wand_catalog, default_wand_weight_overlay, filter_overlay_to_catalog,
};
pub use snapshot::{CatalogStore, MarketCacheEntry, SavedGoal, SnapshotMeta};
pub use weights::{
    ResolvedWeight, WeightConfidence, WeightEntry, WeightOverlay, perturb_subset,
    resolve_effective_weight,
};

const ASSETS_FINGERPRINT_KEY: &str = "assets_fingerprint";

/// Result summary returned by [`import_from_steam_client`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SteamImportReport {
    pub snapshot_id: i64,
    pub fingerprint: String,
    pub reused_existing_snapshot: bool,
    pub item_classes: usize,
    pub base_items: usize,
    pub wand_bases: usize,
    pub tags: usize,
    pub mods: usize,
    pub currencies: usize,
    pub tiered_currencies: usize,
    pub essences: usize,
    pub essence_mods: usize,
    pub omens: usize,
    pub assets: AssetExtractReport,
}

fn resolve_bundles_root(path: &Path) -> std::path::PathBuf {
    if path.join("_.index.bin").is_file() {
        path.to_path_buf()
    } else {
        path.join("Bundles2")
    }
}

fn assets_ready_for_fingerprint(store: &CatalogStore, data_dir: &Path, fp: &str) -> Result<bool> {
    let saved = store.get_app_setting(ASSETS_FINGERPRINT_KEY)?;
    let expected = serde_json::to_string(fp)?;
    if saved.as_deref() != Some(expected.as_str()) {
        return Ok(false);
    }
    Ok(data_dir.join("assets").join("fonts").is_dir()
        && data_dir.join("assets").join("icons").is_dir())
}

/// Imports a verified `PoE` 2 crafting catalog and local UI assets from a Steam client directory
/// into `<data_dir>/poe2-craft.db` and `<data_dir>/assets/`.
///
/// # Errors
/// Returns an error if bundle reading, `.datc64` validation, concurrent Steam patch detection,
/// asset extraction, or atomic SQLite publication fails.
pub fn import_from_steam_client(
    game_or_bundles_root: &Path,
    data_dir: &Path,
    extract_assets: bool,
    force: bool,
) -> Result<SteamImportReport> {
    let bundles_root = resolve_bundles_root(game_or_bundles_root);
    let quick_fp = BundleIndex::fingerprint_path(&bundles_root)?.to_hex_string();
    let mut store = CatalogStore::open(data_dir)?;

    if !force
        && let Some((meta, existing)) = store.load_active_catalog()?
        && meta.fingerprint == quick_fp
        && meta.source == "steam_bundles2"
        && meta.schema_revision == SCHEMA_REVISION
    {
        let assets = if extract_assets
            && !assets_ready_for_fingerprint(&store, data_dir, &quick_fp)?
        {
            let index = BundleIndex::open(&bundles_root)?;
            let report = extract_local_assets(&index, &existing, data_dir)?;
            index.verify_unchanged()?;
            store.set_app_setting(ASSETS_FINGERPRINT_KEY, &serde_json::to_string(&quick_fp)?)?;
            report
        } else {
            AssetExtractReport::default()
        };

        let wand_bases = existing
            .base_items
            .iter()
            .filter(|b| b.item_class_id.eq_ignore_ascii_case("Wand"))
            .count();
        return Ok(SteamImportReport {
            snapshot_id: meta.id,
            fingerprint: meta.fingerprint,
            reused_existing_snapshot: true,
            item_classes: existing.item_classes.len(),
            base_items: existing.base_items.len(),
            wand_bases,
            tags: existing.tags.len(),
            mods: existing.mods.len(),
            currencies: existing.currencies.len(),
            tiered_currencies: existing.tiered_currencies.len(),
            essences: existing.essences.len(),
            essence_mods: existing.essence_mods.len(),
            omens: existing.omens.len(),
            assets,
        });
    }

    let index = BundleIndex::open(&bundles_root)?;
    let catalog = extract_catalog_from_index(&index)?;
    let fp = index.fingerprint().to_hex_string();

    // Commit catalog snapshot atomically only if index + every touched `.bundle.bin` are unchanged.
    let snapshot_id =
        store.publish_snapshot_with_hook(&fp, "steam_bundles2", "steam-live", &catalog, |_| {
            index.verify_unchanged()
        })?;

    // Seed calibrated community weights matched strictly to the live catalog (without blocking
    // on pre-existing manual overrides).
    if !store.has_community_weights()? {
        let matched = filter_overlay_to_catalog(&default_wand_weight_overlay(), &catalog);
        if !matched.entries.is_empty() {
            store.replace_weight_overlay(&matched)?;
        }
    }

    let assets = if extract_assets {
        let report = extract_local_assets(&index, &catalog, data_dir)?;
        index.verify_unchanged()?;
        store.set_app_setting(ASSETS_FINGERPRINT_KEY, &serde_json::to_string(&fp)?)?;
        report
    } else {
        AssetExtractReport::default()
    };

    let wand_bases = catalog
        .base_items
        .iter()
        .filter(|b| b.item_class_id.eq_ignore_ascii_case("Wand"))
        .count();

    Ok(SteamImportReport {
        snapshot_id,
        fingerprint: fp,
        reused_existing_snapshot: false,
        item_classes: catalog.item_classes.len(),
        base_items: catalog.base_items.len(),
        wand_bases,
        tags: catalog.tags.len(),
        mods: catalog.mods.len(),
        currencies: catalog.currencies.len(),
        tiered_currencies: catalog.tiered_currencies.len(),
        essences: catalog.essences.len(),
        essence_mods: catalog.essence_mods.len(),
        omens: catalog.omens.len(),
        assets,
    })
}

/// Loads the active catalog from `<data_dir>/poe2-craft.db`, or atomically publishes the built-in
/// calibrated Wand fallback catalog and weight overlay if no snapshot exists yet.
///
/// # Errors
/// Returns an error if SQLite initialization, reading, or fallback publication fails.
pub fn ensure_catalog_or_fallback(data_dir: &Path) -> Result<(SnapshotMeta, CatalogData)> {
    let mut store = CatalogStore::open(data_dir)?;
    if let Some(active) = store.load_active_catalog()? {
        return Ok(active);
    }

    let catalog = build_fallback_wand_catalog();
    let overlay = default_wand_weight_overlay();
    let _ = store.publish_fallback_if_empty(
        fallback::FALLBACK_PATCH,
        fallback::FALLBACK_SOURCE,
        fallback::FALLBACK_PATCH,
        &catalog,
        &overlay,
    )?;

    store.load_active_catalog()?.ok_or_else(|| {
        DataError::Validation("failed to load active catalog after fallback bootstrap".to_owned())
    })
}
