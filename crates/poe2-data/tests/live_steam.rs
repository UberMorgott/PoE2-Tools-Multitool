#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use poe2_data::{
    CatalogStore, ResolvedWeight, default_wand_weight_overlay, ensure_catalog_or_fallback,
    filter_overlay_to_catalog, import_from_steam_client, resolve_effective_weight,
};

const DEFAULT_STEAM_GAME_DIR: &str = r"D:\Steam\steamapps\common\Path of Exile 2";

struct TempTestDir(PathBuf);

impl TempTestDir {
    fn new(name: &str) -> Self {
        let base = std::env::var_os("POE2_TEST_TMP").map_or_else(std::env::temp_dir, PathBuf::from);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = base.join(format!("poe2-data-{name}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn steam_game_root() -> PathBuf {
    std::env::var_os("POE2_STEAM_DIR")
        .map_or_else(|| PathBuf::from(DEFAULT_STEAM_GAME_DIR), PathBuf::from)
}

#[test]
fn fallback_bootstrap_works_without_steam_install() {
    let dir = TempTestDir::new("fallback");
    let (meta, cat) = ensure_catalog_or_fallback(&dir.0).unwrap();
    assert!(meta.is_active);
    assert!(cat.base_items.iter().any(|b| b.item_class_id == "Wand"));
    assert!(cat.mods.len() >= 20);
    assert_eq!(cat.tiered_currencies.len(), 10);
    assert!(cat.omens.len() >= 10);
}

#[test]
#[allow(clippy::too_many_lines)]
fn live_steam_client_full_extraction_and_asset_pipeline() {
    let game_root = steam_game_root();
    if !game_root.join("Bundles2").join("_.index.bin").is_file() {
        eprintln!(
            "Skipping live Steam integration test: {} not present",
            game_root.display()
        );
        return;
    }

    let tmp = TempTestDir::new("live-steam");

    // First import without assets, then second import requesting assets without force:
    // MUST reuse snapshot AND extract missing assets cleanly!
    let report_no_assets = import_from_steam_client(&game_root, &tmp.0, false, false).unwrap();
    assert!(!report_no_assets.reused_existing_snapshot);
    assert_eq!(report_no_assets.assets.icons_extracted, 0);

    let report = import_from_steam_client(&game_root, &tmp.0, true, false).unwrap();
    assert!(report.reused_existing_snapshot);
    assert_eq!(report.snapshot_id, report_no_assets.snapshot_id);

    println!(
        "LIVE STEAM DUMP: snapshot_id={} fp={} item_classes={} base_items={} wands={} tags={} mods={} currencies={} tiered={} essences={} essence_mods={} omens={} fonts={} icons={} (skipped={})",
        report.snapshot_id,
        report.fingerprint,
        report.item_classes,
        report.base_items,
        report.wand_bases,
        report.tags,
        report.mods,
        report.currencies,
        report.tiered_currencies,
        report.essences,
        report.essence_mods,
        report.omens,
        report.assets.fonts_extracted,
        report.assets.icons_extracted,
        report.assets.icons_skipped,
    );

    assert!(report.item_classes > 0);
    assert!(report.base_items > 0);
    assert!(report.wand_bases > 0, "expected real PoE 2 Wand base items");
    assert!(report.tags > 0);
    assert!(report.mods > 10_000);
    assert!(report.currencies > 0);
    assert!(report.tiered_currencies > 0);
    assert!(report.essences > 0);
    assert!(report.essence_mods > 0);
    assert!(report.omens > 0, "expected real PoE 2 Omens");
    assert!(
        report.assets.fonts_extracted > 0,
        "expected extracted game fonts"
    );
    assert!(
        report.assets.icons_extracted > 0,
        "expected decoded PNG icons"
    );

    // Verify fonts and PNG icons exist on disk and have valid headers.
    let fonts_dir = tmp.0.join("assets").join("fonts");
    let first_font = fs::read(fonts_dir.join(&report.assets.font_files[0])).unwrap();
    assert!(first_font.len() > 1024);

    let icons_dir = tmp.0.join("assets").join("icons");
    let first_icon = fs::read(icons_dir.join(&report.assets.icon_files[0])).unwrap();
    assert_eq!(&first_icon[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);

    // Verify SQLite roundtrip, RU localization, `.it` inherited tags, and calibrated overlay overlap.
    let mut store = CatalogStore::open(&tmp.0).unwrap();
    let (meta, loaded) = store.load_active_catalog().unwrap().unwrap();
    assert_eq!(meta.id, report.snapshot_id);
    assert_eq!(loaded.base_items.len(), report.base_items);
    assert_eq!(loaded.mods.len(), report.mods);

    let ru_wands = loaded
        .base_items
        .iter()
        .filter(|b| b.item_class_id.eq_ignore_ascii_case("Wand") && b.name_ru.is_some())
        .count();
    let ru_mods = loaded.mods.iter().filter(|m| m.name_ru.is_some()).count();
    assert!(ru_wands > 0, "expected Russian Wand base names");
    assert!(ru_mods > 0, "expected Russian Mod names");
    assert!(
        loaded
            .tiered_currencies
            .iter()
            .any(|t| t.minimum_mod_level > 0),
        "expected positive TieredCurrency.MinimumModLevel"
    );

    // Regression #1 & #2: Bone Wand (`FourWand2`) inherits `wand` tag from `AbstractWand.it`,
    // makes `IncreasedMana1` eligible (not forbidden!), and forbids `LightningDamagePrefixOnWeapon8`
    // even when community Wand overlay is loaded!
    let bone_wand = loaded
        .base_items
        .iter()
        .find(|b| b.id == "Metadata/Items/Weapons/OneHandWeapons/Wands/FourWand2")
        .unwrap();
    assert!(
        bone_wand.tags.iter().any(|t| t == "wand"),
        "Bone Wand must inherit `wand` tag from AbstractWand.it; got {:?}",
        bone_wand.tags
    );
    assert!(
        bone_wand
            .implicit_mods_en
            .iter()
            .any(|s| s.contains("Bone Blast")),
        "Bone Wand must resolve inherent skill from ItemInherentSkills; got {:?}",
        bone_wand.implicit_mods_en
    );
    assert!(
        bone_wand
            .implicit_mods_ru
            .iter()
            .any(|s| s.contains("Костяной взрыв")),
        "Bone Wand must resolve Russian inherent skill; got {:?}",
        bone_wand.implicit_mods_ru
    );
    let attuned_wand = loaded
        .base_items
        .iter()
        .find(|b| b.id == "Metadata/Items/Weapons/OneHandWeapons/Wands/FourWand3")
        .unwrap();
    assert!(attuned_wand.tags.iter().any(|t| t == "wand"));
    assert!(
        attuned_wand
            .implicit_mods_en
            .iter()
            .any(|s| s.contains("Mana Drain")),
        "Attuned Wand must resolve Mana Drain; got {:?}",
        attuned_wand.implicit_mods_en
    );
    assert!(
        !loaded
            .mods
            .iter()
            .any(|m| m.name_ru.as_deref().is_some_and(|s| s.contains("<if:"))),
        "all Russian mod names must be cleaned of <if:...> grammar chains"
    );

    let weights = store.load_weights(Some("wand")).unwrap();
    let default_overlay = default_wand_weight_overlay();
    let overlap = filter_overlay_to_catalog(&default_overlay, &loaded);
    assert_eq!(
        overlap.entries.len(),
        default_overlay.entries.len(),
        "all calibrated fallback Wand mod IDs must match real live Steam mod IDs"
    );
    assert_eq!(weights.len(), default_overlay.entries.len());

    let inc_mana = loaded
        .mods
        .iter()
        .find(|m| m.id == "IncreasedMana1")
        .unwrap();
    let mana_res = resolve_effective_weight(inc_mana, &bone_wand.tags, &weights);
    assert!(
        mana_res.is_eligible(),
        "IncreasedMana1 must be eligible on Bone Wand, got {mana_res:?}"
    );
    assert!(matches!(
        mana_res,
        ResolvedWeight::EligibleUnknownWeight { .. }
    ));

    let lightning_t1 = loaded
        .mods
        .iter()
        .find(|m| m.id == "LightningDamagePrefixOnWeapon8")
        .unwrap();
    assert!(matches!(
        resolve_effective_weight(lightning_t1, &bone_wand.tags, &weights),
        ResolvedWeight::Forbidden { .. }
    ));
    assert!(matches!(
        resolve_effective_weight(lightning_t1, &attuned_wand.tags, &weights),
        ResolvedWeight::Known { weight, .. } if (weight - 300.0).abs() < 1e-9
    ));

    // Third import with assets already extracted must reuse both snapshot and assets.
    let report3 = import_from_steam_client(&game_root, &tmp.0, true, false).unwrap();
    assert!(report3.reused_existing_snapshot);
    assert_eq!(report3.assets.icons_extracted, 0);
}
