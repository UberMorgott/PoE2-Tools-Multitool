#![forbid(unsafe_code)]

pub mod assets;
pub mod bundles;
pub mod dat64;
pub mod error;
pub mod fallback;
pub mod snapshot;
pub mod stat_descriptions;
pub mod weights;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

pub use assets::{
    AssetExtractReport, CRAFTABLE_ITEM_CLASSES, UI_ASSET_SPECS, UiAssetSpec,
    dds_path_to_png_filename, extract_local_assets, is_craftable_base_item,
    is_craftable_item_class,
};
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
pub use snapshot::{
    CatalogStore, ClientOpMeta, CraftHistoryEntry, CraftHistoryProgressInput, CraftHistorySummary,
    HistoryCreateOutcome, HistoryProgressOutcome, MarketCacheEntry, NewCraftHistoryInput,
    RuneforgedGemDef, SavedGoal, SnapshotMeta, WorkspaceSaveOutcome, WorkspaceState,
    WorkspaceUpdateInput,
};
pub use stat_descriptions::{
    ModDisplayInfo, STAT_DESCRIPTIONS_VPATH, StatDescriptionCatalog, StatDisplayTransform,
    strip_link_markup,
};
pub use weights::{
    CRAFT_OF_EXILE_POE2_URL, POE2DB_WEIGHT_PAGES, ResolvedWeight, WEIGHT_PACK_VERSION,
    WeightConfidence, WeightEntry, WeightOverlay, WeightPackDto, WeightPackEntryDto,
    build_merged_community_weight_overlay, calibrated_tier_weight, compare_mod_tier_strength,
    is_negative_primary_series, parse_craft_of_exile_weights, parse_poe2db_mods_view_weights,
    perturb_subset, resolve_effective_weight, sort_series_best_first,
};

const ASSETS_FINGERPRINT_KEY: &str = "assets_fingerprint";
const ASSETS_REVISION: &str = "v5-r1-currency-icons";

#[derive(Clone, Debug, Serialize, Deserialize)]
struct AssetsMarker {
    revision: String,
    fingerprint: String,
    ui_files: Vec<String>,
}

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

/// Resolves verified UI assets (`role -> filename`) for the active snapshot by intersecting the
/// recorded assets marker for `active_fingerprint` with known [`UI_ASSET_SPECS`] and existing
/// files on disk. Returns `None` if no matching marker is stored for `active_fingerprint`.
///
/// # Errors
/// Returns an error if SQLite settings cannot be read.
pub fn verified_ui_assets_for_fingerprint(
    store: &CatalogStore,
    data_dir: &Path,
    active_fingerprint: &str,
) -> Result<Option<BTreeMap<String, String>>> {
    let Some(saved) = store.get_app_setting(ASSETS_FINGERPRINT_KEY)? else {
        return Ok(None);
    };
    let Ok(marker) = serde_json::from_str::<AssetsMarker>(&saved) else {
        return Ok(None);
    };
    if marker.revision != ASSETS_REVISION || marker.fingerprint != active_fingerprint {
        return Ok(None);
    }
    let recorded: BTreeSet<&str> = marker.ui_files.iter().map(String::as_str).collect();
    let ui_dir = data_dir.join("assets").join("ui");
    let mut out = BTreeMap::new();
    for spec in UI_ASSET_SPECS {
        if recorded.contains(spec.filename) && ui_dir.join(spec.filename).is_file() {
            out.insert(spec.role.to_owned(), spec.filename.to_owned());
        }
    }
    Ok(Some(out))
}

fn save_assets_marker(
    store: &mut CatalogStore,
    fp: &str,
    report: &AssetExtractReport,
) -> Result<()> {
    let marker = AssetsMarker {
        revision: ASSETS_REVISION.to_owned(),
        fingerprint: fp.to_owned(),
        ui_files: report.ui_assets.values().cloned().collect(),
    };
    store.set_app_setting(ASSETS_FINGERPRINT_KEY, &serde_json::to_string(&marker)?)
}

fn assets_ready_for_fingerprint(store: &CatalogStore, data_dir: &Path, fp: &str) -> Result<bool> {
    let Some(saved) = store.get_app_setting(ASSETS_FINGERPRINT_KEY)? else {
        return Ok(false);
    };
    let Ok(marker) = serde_json::from_str::<AssetsMarker>(&saved) else {
        return Ok(false);
    };
    if marker.revision != ASSETS_REVISION || marker.fingerprint != fp {
        return Ok(false);
    }
    let assets_dir = data_dir.join("assets");
    let ui_dir = assets_dir.join("ui");
    if !assets_dir.join("fonts").is_dir() || !assets_dir.join("icons").is_dir() || !ui_dir.is_dir()
    {
        return Ok(false);
    }
    Ok(marker.ui_files.iter().all(|f| ui_dir.join(f).is_file()))
}

/// Fast check (without deserializing the full catalog) whether `<data_dir>` already has an
/// up-to-date active Steam snapshot and extracted assets for `game_or_bundles_root`.
///
/// # Errors
/// Returns an error if the bundle index cannot be fingerprinted or SQLite cannot be read.
pub fn steam_import_is_up_to_date(
    game_or_bundles_root: &Path,
    data_dir: &Path,
    extract_assets: bool,
) -> Result<bool> {
    let bundles_root = resolve_bundles_root(game_or_bundles_root);
    let quick_fp = BundleIndex::fingerprint_path(&bundles_root)?.to_hex_string();
    let store = CatalogStore::open(data_dir)?;
    let Some(meta) = store.active_snapshot_meta()? else {
        return Ok(false);
    };
    if meta.fingerprint != quick_fp
        || meta.source != "steam_bundles2"
        || meta.schema_revision != SCHEMA_REVISION
    {
        return Ok(false);
    }
    if extract_assets && !assets_ready_for_fingerprint(&store, data_dir, &quick_fp)? {
        return Ok(false);
    }
    Ok(true)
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
        let assets =
            if extract_assets && !assets_ready_for_fingerprint(&store, data_dir, &quick_fp)? {
                let index = BundleIndex::open(&bundles_root)?;
                if index.fingerprint().to_hex_string() != quick_fp {
                    return Err(DataError::Validation(
                        "Steam Bundles2 changed during asset extraction; retry import".to_owned(),
                    ));
                }
                let report = extract_local_assets(&index, &existing, data_dir)?;
                index.verify_unchanged()?;
                save_assets_marker(&mut store, &quick_fp, &report)?;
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
        save_assets_marker(&mut store, &fp, &report)?;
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
