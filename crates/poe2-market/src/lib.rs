#![forbid(unsafe_code)]

pub mod book;
pub mod consensus;
pub mod economy;
pub mod error;
pub mod ggg_cx;
pub mod icons;
pub mod live_feeds;
pub mod trade2;

pub use book::{
    LivePriceBook, MIN_FUZZY_SIMILARITY, STALE_SNAPSHOT_NOTE, UncutGemKind, UncutGemQuery,
    fold_ocr_confusions, is_known_tiered_shared_art, normalize_key, normalize_lookup_text,
    parse_uncut_gem,
};
pub use consensus::{
    ConsensusConfig, GGG_CX_SOURCE, Listing, ListingEstimate, SourceSample, estimate_from_listings,
    evaluate_consensus,
};
pub use economy::{
    CurrencyPriceEntry, EconomyClient, LeagueOption, MarketPrices, PriceSource,
    PrimaryCurrencyUnit, default_fallback_leagues, default_fallback_prices,
    fallback_price_ex_for_currency, merge_poe_ninja_categories, offline_fallback_price_div,
    parse_poe_ninja_exchange_overview, parse_poe_ninja_leagues, parse_poe2scout_currency_response,
    parse_trade2_leagues,
};
pub use error::{MarketError, Result};
pub use ggg_cx::{
    CHAOS_BASE_TYPE_ID, DIVINE_BASE_TYPE_ID, EXALTED_BASE_TYPE_ID, GGG_CX_BASE_URL,
    GGG_CX_MAX_AGE_SECS, GggCxItemStats, GggCxSnapshot, ItemIdentity, closed_hour_timestamp,
    default_anchor_identities, fetch_ggg_cx_snapshot, fetch_ggg_cx_snapshot_from_base,
    identities_from_feed_items, parse_ggg_cx_snapshot,
};
pub use icons::{
    IconCache, IconFormat, IconSyncReport, validate_cdn_image_url, validate_icon_bytes,
    validate_png_bytes, validate_webp_bytes,
};
pub use live_feeds::{
    DEFAULT_CACHE_TTL, EXCHANGE_CATEGORIES, FeedItem, POE2SCOUT_CATEGORIES, STASH_ITEM_CATEGORIES,
    USER_AGENT, build_live_price_book, current_market_categories_sig, fetch_active_leagues,
    fetch_live_price_book, fetch_live_price_book_with_ttl, parse_leagues_json,
    parse_poe_ninja_stash_overview, parse_poe2scout_by_category, parse_slot_size_from_image_url,
};
pub use trade2::{
    GemEstimateOutcome, GemTradeQuote, RateLimitRule, RateLimitState, RateLimiter, Trade2Client,
    TradeListingPreview, TradeLotShapeFilter, TradePrice, TradeQuery, TradeSearchPreview,
    TradeStatCountGroup, TradeStatFilter, WandTradeFilter, build_browser_url,
    build_gem_trade_query, build_item_trade_query, build_wand_trade_query, clean_trade2_mod_markup,
    count_listing_explicit_mods, estimate_gem_trade_quote, evaluate_gem_trade_preview,
    filter_listings_by_shape, listing_matches_shape, map_explicit_mod_stats_to_trade_filters,
    map_explicit_mod_to_trade_stat, map_explicit_mod_to_trade_stats,
    map_fractured_mod_stats_to_trade_filters, map_fractured_mod_to_trade_stat,
    parse_rate_limit_header, parse_rate_limit_state_header, parse_trade2_fetch_response,
    parse_trade2_search_response, strict_trade_price_to_exalted, trade_price_to_exalted,
};

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod market_tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use poe2_core::{CatalogIconEntry, ItemSlotSize, PriceBook, PriceConfidence};

    use super::*;

    fn minimal_valid_png() -> Vec<u8> {
        let mut png = Vec::new();
        png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        png.extend_from_slice(&13_u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0]);
        png.extend_from_slice(&[0x1f, 0x15, 0xc4, 0x89]);
        png.extend_from_slice(&0_u32.to_be_bytes());
        png.extend_from_slice(b"IEND");
        png.extend_from_slice(&[0xae, 0x42, 0x60, 0x82]);
        png
    }

    fn minimal_valid_webp(chunk_fourcc: [u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(b"WEBP");
        body.extend_from_slice(&chunk_fourcc);
        body.extend_from_slice(
            &u32::try_from(payload.len())
                .expect("payload fits u32")
                .to_le_bytes(),
        );
        body.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            body.push(0);
        }
        let mut webp = Vec::new();
        webp.extend_from_slice(b"RIFF");
        webp.extend_from_slice(
            &u32::try_from(body.len())
                .expect("riff fits u32")
                .to_le_bytes(),
        );
        webp.extend_from_slice(&body);
        webp
    }

    fn current_unix_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(10_120, |d| d.as_secs())
    }

    fn test_feed_item(
        source: &str,
        canonical_id: &str,
        name: &str,
        price_ex: f64,
        volume: u32,
        image_url: Option<&str>,
    ) -> FeedItem {
        FeedItem {
            source: source.to_owned(),
            canonical_id: canonical_id.to_owned(),
            name: name.to_owned(),
            category: "Currency".to_owned(),
            price_ex,
            volume,
            image_url: image_url.map(str::to_owned),
            slot_cols: 1,
            slot_rows: 1,
            is_unique: false,
            base_item_type_id: None,
            max_age_secs: None,
            observed_at_unix: None,
        }
    }

    fn test_icon_entry(
        canonical_id: &str,
        name: &str,
        category: &str,
        image_url: &str,
    ) -> CatalogIconEntry {
        CatalogIconEntry {
            canonical_id: canonical_id.to_owned(),
            name: name.to_owned(),
            category: category.to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image_url: image_url.to_owned(),
            is_unique: false,
            icon_ambiguous: false,
        }
    }

    const UNIQUES_FIXTURE: &str = r#"{
        "lines": [
            {
                "name": "Headhunter",
                "icon": "https://web.poecdn.com/gen/image/WzI1LHsidyI6MiwiaCI6MSwic2NhbGUiOjF9XQ/hh/Headhunter.png",
                "divineValue": 20.0,
                "listingCount": 12,
                "corrupted": true
            },
            {
                "name": "Headhunter",
                "icon": "https://web.poecdn.com/gen/image/WzI1LHsidyI6MiwiaCI6MSwic2NhbGUiOjF9XQ/hh/Headhunter.png",
                "divineValue": 25.0,
                "listingCount": 40,
                "corrupted": false
            },
            {
                "name": "Headhunter",
                "icon": "https://web.poecdn.com/gen/image/WzI1LHsidyI6MiwiaCI6MSwic2NhbGUiOjF9XQ/hh/Headhunter.png",
                "divineValue": 30.0,
                "listingCount": 5,
                "corrupted": false
            },
            {
                "name": "Runemastered Astramentis",
                "icon": "https://web.poecdn.com/gen/image/WzI1LHsidyI6MiwiaCI6MSwic2NhbGUiOjF9XQ/rm/RM.png",
                "divineValue": 50.0,
                "listingCount": 30,
                "corrupted": false
            },
            {
                "name": "Runeforged Morior Invictus",
                "icon": "https://web.poecdn.com/gen/image/WzI1LHsidyI6MiwiaCI6Mywic2NhbGUiOjF9XQ/rf/RF.png",
                "divineValue": 60.0,
                "listingCount": 30,
                "corrupted": false
            },
            {
                "name": "Temporalis",
                "baseType": "Runemastered Silk Robe",
                "icon": "https://web.poecdn.com/gen/image/WzI1LHsidyI6MiwiaCI6Mywic2NhbGUiOjF9XQ/tmp/Temporalis.png",
                "divineValue": 90.0,
                "listingCount": 25,
                "corrupted": false
            },
            {
                "name": "Pragmatism",
                "baseType": "Runeforged Explorer Armour",
                "icon": "https://web.poecdn.com/gen/image/WzI1LHsidyI6MiwiaCI6Mywic2NhbGUiOjF9XQ/prg/Pragmatism.png",
                "divineValue": 40.0,
                "listingCount": 25,
                "corrupted": false
            },
            {
                "name": "Morior Invictus",
                "icon": "https://web.poecdn.com/gen/image/WzI1LHsidyI6MiwiaCI6Mywic2NhbGUiOjF9XQ/mi/Morior.png",
                "exaltedValue": 900.0,
                "listingCount": 75,
                "corrupted": false
            }
        ]
    }"#;

    fn build_fixture_book() -> LivePriceBook {
        let now = current_unix_secs();
        let currency_json = r#"{
            "core": {
                "primary": "divine",
                "items": [
                    {"id": "divine", "name": "Divine Orb", "image": "/gen/image/WzI1LHsiaSI6MiwidyI6MSwiaCI6MX1d/abc/Divine.png"},
                    {"id": "exalted", "name": "Exalted Orb", "image": "https://web.poecdn.com/gen/image/WzI1LHsiaSI6MiwidyI6MSwiaCI6MX1d/def/Exalted.png"}
                ],
                "rates": {"exalted": 150.0, "divine": 1.0}
            },
            "items": [
                {"id": "chaos", "name": "Chaos Orb", "image": "/gen/image/WzI1LHsiaSI6MiwidyI6MSwiaCI6MX1d/c/Chaos.png"},
                {"id": "greater-orb-of-augmentation", "name": "Greater Orb of Augmentation"}
            ],
            "lines": [
                {"id": "exalted", "primaryValue": 0.00666, "volumePrimaryValue": 800.0},
                {"id": "chaos", "primaryValue": 0.02, "volumePrimaryValue": 50.0},
                {"id": "greater-orb-of-augmentation", "primaryValue": 0.01, "volumePrimaryValue": 10.0}
            ]
        }"#;

        let ritual_json = r#"{
            "core": {"primary": "divine", "rates": {"exalted": 999.0}},
            "items": [
                {"id": "omen-of-whittling", "name": "Omen of Whittling", "image": "https://assets.poe.ninja/poe2/items/omen/omenonwhittling.webp"}
            ],
            "lines": [
                {"id": "omen-of-whittling", "primaryValue": 1.0, "volumePrimaryValue": 40.0}
            ]
        }"#;

        let uncut_json = r#"{
            "core": {"primary": "divine"},
            "items": [
                {"id": "uncut-skill-gem-20", "name": "Uncut Skill Gem (Level 20)"},
                {"id": "uncut-skill-gem-1", "name": "Uncut Skill Gem (Level 1)"}
            ],
            "lines": [
                {"id": "uncut-skill-gem-20", "primaryValue": 0.8, "volumePrimaryValue": 25.0},
                {"id": "uncut-skill-gem-1", "primaryValue": 0.01, "volumePrimaryValue": 5.0}
            ]
        }"#;

        let runes_json = r#"{
            "core": {"primary": "divine"},
            "items": [
                {"id": "greater-iron-rune", "name": "Greater Iron Rune", "image": "/poe2/items/rune/greaterironrune.webp"}
            ],
            "lines": [
                {"id": "greater-iron-rune", "primaryValue": 0.05, "volumePrimaryValue": 10.0}
            ]
        }"#;

        let scout_json = r#"{
            "currency": [
                {"apiId": "divine", "text": "Divine Orb", "currentPrice": 152.0, "volume": 300, "baseItemTypeId": "Metadata/Items/Currency/CurrencyModValues"},
                {"apiId": "exalted", "text": "Exalted Orb", "currentPrice": 1.0, "volume": 5000, "baseItemTypeId": "Metadata/Items/Currency/CurrencyAddModToRare"},
                {"apiId": "chaos", "text": "Chaos Orb", "currentPrice": 3.1, "volume": 400, "baseItemTypeId": "Metadata/Items/Currency/CurrencyRerollRare"}
            ],
            "ritual": [
                {"apiId": "omen-of-whittling", "text": "Omen of Whittling", "currentPrice": 320.0, "volume": 80}
            ]
        }"#;

        let (cur_items, anchored_rate) =
            live_feeds::parse_poe_ninja_exchange_overview(currency_json, "Currency", None)
                .expect("currency parse");
        let rate = anchored_rate.expect("currency anchor rate");
        assert!((rate - 150.0).abs() < 1e-9);

        let (ritual_items, _) =
            live_feeds::parse_poe_ninja_exchange_overview(ritual_json, "Ritual", Some(rate))
                .expect("ritual parse");
        let (uncut_items, _) =
            live_feeds::parse_poe_ninja_exchange_overview(uncut_json, "UncutGems", Some(rate))
                .expect("uncut parse");
        let (rune_items, _) =
            live_feeds::parse_poe_ninja_exchange_overview(runes_json, "Runes", Some(rate))
                .expect("rune parse");
        let unique_items = parse_poe_ninja_stash_overview(UNIQUES_FIXTURE, "UniqueArmours", rate)
            .expect("uniques");
        let (scout_items, scout_div) = parse_poe2scout_by_category(scout_json).expect("scout");
        assert!((scout_div.expect("scout div") - 152.0).abs() < 1e-9);

        let mut all = Vec::new();
        all.extend(cur_items);
        all.extend(ritual_items);
        all.extend(uncut_items);
        all.extend(rune_items);
        all.extend(unique_items);
        all.extend(scout_items);

        let config = ConsensusConfig::default();
        build_live_price_book(
            "Conquerors of Wraeclast",
            now.saturating_sub(120),
            now,
            rate,
            &all,
            &config,
        )
    }

    #[test]
    fn parses_ninja_exchange_uniques_and_scout_cross_check_into_live_book() {
        assert!(POE2SCOUT_CATEGORIES.contains(&"incursion"));
        assert!(POE2SCOUT_CATEGORIES.contains(&"vaal"));

        let book = build_fixture_book();
        assert_eq!(book.league_name(), Some("Conquerors of Wraeclast"));
        let empty_book =
            LivePriceBook::new("  ", 0, 0.0, BTreeMap::new(), BTreeMap::new(), Vec::new());
        assert_eq!(empty_book.league_name(), None);
        let expected_div_consensus = (150.0 * 800.0 + 152.0 * 300.0) / 1100.0;
        let div_rate = book.divine_rate_ex().expect("unified divine rate");
        assert!((div_rate - expected_div_consensus).abs() < 1e-12);
        assert_eq!(book.exalted_per_divine(), Some(div_rate));
        let divine_q = book.lookup("Divine Orb").expect("divine quote");
        assert!((divine_q.divine_value.expect("divine div value") - 1.0).abs() < 1e-12);

        let chaos = book.lookup("Chaos Orb").expect("chaos quote");
        assert_eq!(chaos.confidence, PriceConfidence::Solid);
        assert_eq!(chaos.sources, vec!["poe.ninja", "poe2scout"]);
        assert!((chaos.chaos_or_exalt_value - 3.0).abs() < 0.2);
        assert_eq!(book.chaos_rate_ex(), Some(chaos.chaos_or_exalt_value));

        let whittling = book.lookup("Omen of Whittling").expect("whittling quote");
        assert_eq!(whittling.confidence, PriceConfidence::Suspect);
        assert_eq!(whittling.sources, vec!["poe.ninja", "poe2scout"]);
        assert!((whittling.chaos_or_exalt_value - 235.0).abs() < 1e-6);

        assert!(book.lookup("Runemastered Astramentis").is_none());
        assert!(book.lookup("Runeforged Morior Invictus").is_none());
        assert!(book.lookup("Temporalis").is_none());
        assert!(book.lookup("Pragmatism").is_none());
        assert!(book.scout_available);
        assert!(!book.is_stale());

        let whittling_icon = book
            .icons
            .iter()
            .find(|i| i.canonical_id == "omen-of-whittling")
            .expect("whittling icon");
        assert_eq!(
            whittling_icon.image_url,
            "https://assets.poe.ninja/poe2/items/omen/omenonwhittling.webp"
        );
        let rune_icon = book
            .icons
            .iter()
            .find(|i| i.canonical_id == "greater-iron-rune")
            .expect("rune icon");
        assert_eq!(
            rune_icon.image_url,
            "https://assets.poe.ninja/poe2/items/rune/greaterironrune.webp"
        );
        let hh = book.lookup("Headhunter").expect("headhunter quote");
        assert_eq!(hh.confidence, PriceConfidence::LowVol);
        assert_eq!(hh.sources, vec!["poe.ninja"]);
        assert!((hh.chaos_or_exalt_value - 25.0 * 150.0).abs() < 1e-6);

        let hh_icon = book
            .icons
            .iter()
            .find(|i| i.canonical_id == "headhunter")
            .expect("headhunter icon");
        assert_eq!(hh_icon.slot_size, ItemSlotSize { cols: 2, rows: 1 });
        assert!(hh_icon.is_unique);

        let morior_icon = book
            .icons
            .iter()
            .find(|i| i.canonical_id == "morior-invictus")
            .expect("morior icon");
        assert_eq!(morior_icon.slot_size, ItemSlotSize { cols: 2, rows: 3 });

        let leagues = parse_leagues_json(
            r#"{"economyLeagues":[
                {"name":"Conquerors of Wraeclast","isPrivate":false},
                {"name":"Secret League","isPrivate":true},
                {"name":"Standard","isPrivate":false}
            ]}"#,
        )
        .expect("leagues parse");
        assert_eq!(leagues, vec!["Conquerors of Wraeclast", "Standard"]);
    }

    #[test]
    fn fuzzy_ocr_multilingual_and_exact_uncut_gem_lookup() {
        let mut book = build_fixture_book();
        book.add_alias("Göttliche Sphäre", "divine");

        let (id, q) = book.lookup_fuzzy("Exalted Orb").expect("clean EN");
        assert_eq!(id, "exalted");
        assert!((q.chaos_or_exalt_value - 1.0).abs() < 1e-9);

        let (id_ocr, _) = book.lookup_fuzzy("Exa1ted 0rb").expect("noisy OCR exalted");
        assert_eq!(id_ocr, "exalted");

        let (id_div_ocr, _) = book.lookup_fuzzy("Div1ne Orb").expect("noisy OCR divine");
        assert_eq!(id_div_ocr, "divine");

        let (id_omen_ocr, _) = book
            .lookup_fuzzy("Omen of Whitting")
            .expect("1-char typo omen");
        assert_eq!(id_omen_ocr, "omen-of-whittling");

        let (id_ru_ex, _) = book
            .lookup_fuzzy("Сфера возвышения")
            .expect("RU exalted alias");
        assert_eq!(id_ru_ex, "exalted");

        let (id_ru_div, _) = book
            .lookup_fuzzy("Божественная сфера")
            .expect("RU divine alias");
        assert_eq!(id_ru_div, "divine");

        let (id_de_div, _) = book
            .lookup_fuzzy("Göttliche Sphäre")
            .expect("custom DE alias");
        assert_eq!(id_de_div, "divine");

        assert!(book.lookup_fuzzy("Greater Orb of Transmutation").is_none());
        assert!(book.lookup_fuzzy("Totally Unknown Artifact").is_none());

        let (gem_en, gem_quote) = book
            .lookup_fuzzy("Uncut Skill Gem (Level 20)")
            .expect("EN level 20 gem");
        assert_eq!(gem_en, "uncut-skill-gem-20");
        assert!((gem_quote.chaos_or_exalt_value - 120.0).abs() < 1e-6);

        let (gem_ru, _) = book
            .lookup_fuzzy("Неогранённый камень умений (ур. 20)")
            .expect("RU level 20 gem");
        assert_eq!(gem_ru, "uncut-skill-gem-20");

        assert!(book.lookup_fuzzy("Uncut Skill Gem").is_none());
        assert!(book.lookup_fuzzy("Неогранённый камень умений").is_none());
        assert!(book.lookup_fuzzy("Uncut Skill Gem (Level 19)").is_none());
        assert!(book.lookup_fuzzy("Uncut Spirit Gem (Level 20)").is_none());

        assert!(book.lookup_fuzzy("Greater Vision Rune").is_none());
        assert!(book.lookup_fuzzy("Divine Divine").is_none());
        assert!(book.lookup_fuzzy("Uncut Skill Gem Level 2O 1").is_none());
        assert!(
            book.lookup_fuzzy("Uncut Skill Spirit Gem Level 20")
                .is_none()
        );
        assert!(book.lookup_fuzzy("Uncut Skill Gem Level 20 1").is_none());

        let (rune_id, _) = book
            .lookup_fuzzy("Greater Ir0n Rune")
            .expect("folded iron rune");
        assert_eq!(rune_id, "greater-iron-rune");
    }

    #[test]
    fn reliquary_key_and_unique_jewel_against_the_darkness_never_collide() {
        let now = current_unix_secs();
        let fragments_json = r#"{
            "core": {"primary": "divine", "rates": {"exalted": 100.0}},
            "items": [{
                "id": "against-the-darkness",
                "name": "Zarokh's Reliquary Key: Against the Darkness",
                "image": "https://assets.poe.ninja/poe2/items/vaultkey/twilightorderreliquarykeysanctum2.webp",
                "category": "Fragments",
                "detailsId": "zarokhs-reliquary-key:-against-the-darkness"
            }],
            "lines": [{
                "id": "against-the-darkness",
                "primaryValue": 33.95,
                "volumePrimaryValue": 679.0
            }]
        }"#;
        let unique_jewels_json = r#"{
            "lines": [{
                "name": "Against the Darkness",
                "baseType": "Time-Lost Diamond",
                "icon": "https://web.poecdn.com/gen/image/WzI1LDE0LHsiZiI6IjJESXRlbXMvSmV3ZWxzL1NhbmN0dW1KZXdlbCIsInciOjEsImgiOjEsInNjYWxlIjoxLCJyZWFsbSI6InBvZTIifV0/95cd807e91/SanctumJewel.png",
                "exaltedValue": 424.0,
                "listingCount": 1333,
                "corrupted": false
            }]
        }"#;

        let (frag_items, _) =
            live_feeds::parse_poe_ninja_exchange_overview(fragments_json, "Fragments", Some(100.0))
                .expect("fragments");
        let jewel_items = parse_poe_ninja_stash_overview(unique_jewels_json, "UniqueJewels", 100.0)
            .expect("jewels");
        assert_eq!(
            frag_items[0].canonical_id,
            "zarokhs-reliquary-key-against-the-darkness"
        );
        assert_eq!(frag_items[0].volume, 20);

        let mut all = Vec::new();
        all.extend(frag_items);
        all.extend(jewel_items);
        let book = build_live_price_book(
            "Conquerors of Wraeclast",
            now,
            now,
            100.0,
            &all,
            &ConsensusConfig::default(),
        );

        let jewel_q = book.lookup("Against the Darkness").expect("jewel quote");
        let key_q = book
            .lookup("Zarokh's Reliquary Key: Against the Darkness")
            .expect("reliquary key quote");
        assert!((jewel_q.chaos_or_exalt_value - 424.0).abs() < 1e-6);
        assert!((key_q.chaos_or_exalt_value - 3395.0).abs() < 1e-6);

        let jewel_icon = book
            .icons
            .iter()
            .find(|i| i.name == "Against the Darkness")
            .expect("jewel icon");
        let key_icon = book
            .icons
            .iter()
            .find(|i| i.name == "Zarokh's Reliquary Key: Against the Darkness")
            .expect("key icon");
        assert_ne!(jewel_icon.canonical_id, key_icon.canonical_id);
        assert_ne!(jewel_icon.image_url, key_icon.image_url);
        assert!(jewel_icon.is_unique);
        assert!(!key_icon.is_unique);
    }

    #[test]
    fn colliding_feed_items_across_unique_and_fragments_stay_distinct() {
        let now = current_unix_secs();
        let mut frag = test_feed_item(
            "poe.ninja",
            "against-the-darkness",
            "Zarokh's Reliquary Key: Against the Darkness",
            3395.0,
            20,
            Some(
                "https://assets.poe.ninja/poe2/items/vaultkey/twilightorderreliquarykeysanctum2.webp",
            ),
        );
        frag.category = "Fragments".to_owned();
        let mut jewel = test_feed_item(
            "poe.ninja",
            "against-the-darkness",
            "Against the Darkness",
            424.0,
            1333,
            Some("https://web.poecdn.com/gen/image/test/SanctumJewel.png"),
        );
        jewel.category = "UniqueJewels".to_owned();
        jewel.is_unique = true;

        let direct_book = build_live_price_book(
            "Conquerors of Wraeclast",
            now,
            now,
            100.0,
            &[frag, jewel],
            &ConsensusConfig::default(),
        );
        assert!(
            (direct_book
                .lookup("Against the Darkness")
                .expect("direct jewel")
                .chaos_or_exalt_value
                - 424.0)
                .abs()
                < 1e-6
        );
        assert!(
            (direct_book
                .lookup("Zarokh's Reliquary Key: Against the Darkness")
                .expect("direct key")
                .chaos_or_exalt_value
                - 3395.0)
                .abs()
                < 1e-6
        );
    }

    #[test]
    fn poe2scout_pascal_case_base_item_type_id_zero_volume_and_scout_available_flag() {
        let now = current_unix_secs();
        let scout_pascal = r#"{
            "CurrentPage": 1,
            "Pages": 1,
            "Total": 2,
            "Items": [
                {
                    "ApiId": "divine",
                    "BaseItemTypeId": "Metadata/Items/Currency/CurrencyModValues",
                    "Text": "Divine Orb",
                    "CategoryApiId": "currency",
                    "CurrentPrice": 150.0,
                    "CurrentQuantity": 420,
                    "IconUrl": "https://web.poecdn.com//gen/image/test/Divine.png",
                    "ItemMetadata": {
                        "icon": "https://web.poecdn.com/gen/image/WzI1LHsidyI6MSwiaCI6MX1d/test/Divine.png"
                    }
                },
                {
                    "ApiId": "chaos",
                    "BaseItemTypeId": "Metadata/Items/Currency/CurrencyRerollRare",
                    "Text": "Chaos Orb",
                    "CategoryApiId": "currency",
                    "CurrentPrice": 3.0
                }
            ]
        }"#;

        let (scout_items, div_rate) =
            parse_poe2scout_by_category(scout_pascal).expect("pascal scout parse");
        assert!((div_rate.expect("div rate") - 150.0).abs() < 1e-9);
        assert_eq!(scout_items.len(), 2);
        assert_eq!(scout_items[0].volume, 420);
        assert_eq!(
            scout_items[0].base_item_type_id.as_deref(),
            Some(DIVINE_BASE_TYPE_ID)
        );
        assert_eq!(scout_items[1].volume, 0);
        assert_eq!(
            scout_items[1].base_item_type_id.as_deref(),
            Some(CHAOS_BASE_TYPE_ID)
        );

        let identities = identities_from_feed_items(&scout_items);
        assert_eq!(identities[DIVINE_BASE_TYPE_ID].canonical_id, "divine");
        assert_eq!(identities[CHAOS_BASE_TYPE_ID].canonical_id, "chaos");

        let ninja_chaos = test_feed_item("poe.ninja", "chaos", "Chaos Orb", 3.0, 100, None);
        let book_with_scout = build_live_price_book(
            "Conquerors of Wraeclast",
            now,
            now,
            150.0,
            &[
                ninja_chaos.clone(),
                scout_items[0].clone(),
                scout_items[1].clone(),
            ],
            &ConsensusConfig::default(),
        );
        assert!(book_with_scout.scout_available);
        let chaos_q = book_with_scout.lookup("Chaos Orb").expect("chaos quote");
        assert_eq!(chaos_q.confidence, PriceConfidence::LowVol);
        assert_eq!(chaos_q.sources, vec!["poe.ninja"]);

        let book_ninja_only = build_live_price_book(
            "Conquerors of Wraeclast",
            now,
            now,
            150.0,
            &[ninja_chaos],
            &ConsensusConfig::default(),
        );
        assert!(!book_ninja_only.scout_available);
    }

    #[test]
    fn live_price_book_downgrades_stale_quotes_on_every_lookup() {
        let now = current_unix_secs();
        let config = ConsensusConfig {
            max_age_secs: 1800,
            ..ConsensusConfig::default()
        };

        let mut uncut = test_feed_item(
            "poe.ninja",
            "uncut-skill-gem-20",
            "Uncut Skill Gem (Level 20)",
            120.0,
            30,
            None,
        );
        uncut.category = "UncutGems".to_owned();
        let items = vec![
            test_feed_item("poe.ninja", "chaos", "Chaos Orb", 3.0, 500, None),
            test_feed_item("poe2scout", "chaos", "Chaos Orb", 3.05, 500, None),
            uncut,
        ];

        let fresh_book =
            build_live_price_book("Conquerors of Wraeclast", now, now, 150.0, &items, &config);
        assert!(!fresh_book.is_stale_at(now + 1800));
        assert!(fresh_book.is_stale_at(now + 1801));
        assert_eq!(
            fresh_book
                .lookup_at("Chaos Orb", now + 60)
                .expect("fresh lookup")
                .confidence,
            PriceConfidence::Solid
        );

        let stale_exact = fresh_book
            .lookup_at("Chaos Orb", now + 1801)
            .expect("stale exact");
        assert_eq!(stale_exact.confidence, PriceConfidence::Unknown);
        assert_eq!(stale_exact.note.as_deref(), Some(STALE_SNAPSHOT_NOTE));

        let (_, stale_fuzzy) = fresh_book
            .lookup_fuzzy_at("Cha0s Orb", now + 1801)
            .expect("stale fuzzy");
        assert_eq!(stale_fuzzy.confidence, PriceConfidence::Unknown);
        assert_eq!(stale_fuzzy.note.as_deref(), Some(STALE_SNAPSHOT_NOTE));

        let (_, stale_gem) = fresh_book
            .lookup_fuzzy_at("Uncut Skill Gem (Level 20)", now + 1801)
            .expect("stale gem");
        assert_eq!(stale_gem.confidence, PriceConfidence::Unknown);
        assert_eq!(stale_gem.note.as_deref(), Some(STALE_SNAPSHOT_NOTE));

        let old_fetched = now.saturating_sub(3600);
        let aged_book = build_live_price_book(
            "Conquerors of Wraeclast",
            old_fetched,
            old_fetched,
            150.0,
            &items,
            &config,
        );
        assert!(aged_book.is_stale());
        let aged_q = aged_book.lookup("Chaos Orb").expect("aged lookup");
        assert_eq!(aged_q.confidence, PriceConfidence::Unknown);
        assert_eq!(aged_q.note.as_deref(), Some(STALE_SNAPSHOT_NOTE));
        let (_, aged_fuzzy_q) = aged_book
            .lookup_fuzzy("Cha0s Orb")
            .expect("aged fuzzy lookup");
        assert_eq!(aged_fuzzy_q.confidence, PriceConfidence::Unknown);
        assert_eq!(aged_fuzzy_q.note.as_deref(), Some(STALE_SNAPSHOT_NOTE));
    }

    #[test]
    fn icon_url_and_image_format_validation_enforces_allowlist_and_framing() {
        assert!(validate_cdn_image_url("https://web.poecdn.com/gen/image/abc/item.png").is_ok());
        assert!(
            validate_cdn_image_url("https://assets.poe.ninja/poe2/items/omen/whittling.webp")
                .is_ok()
        );
        assert!(validate_cdn_image_url("http://web.poecdn.com/gen/image/abc/item.png").is_err());
        assert!(
            validate_cdn_image_url("http://assets.poe.ninja/poe2/items/omen/whittling.webp")
                .is_err()
        );
        assert!(validate_cdn_image_url("https://evil.example.com/item.png").is_err());
        assert!(validate_cdn_image_url("https://web.poecdn.com.evil.com/item.png").is_err());
        assert!(validate_cdn_image_url("https://assets.poe.ninja.evil.com/item.webp").is_err());
        assert!(validate_cdn_image_url("https://user@web.poecdn.com/item.png").is_err());
        assert!(validate_cdn_image_url("https://web.poecdn.com/../secret.png").is_err());
        assert!(validate_cdn_image_url("https://assets.poe.ninja/../secret.webp").is_err());

        let valid_png = minimal_valid_png();
        let webp_extended = minimal_valid_webp(*b"VP8X", &[0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let webp_lossless = minimal_valid_webp(*b"VP8L", &[0x2f, 0, 0, 0, 0]);
        let webp_lossy = minimal_valid_webp(*b"VP8 ", &[0x30, 0x01, 0x00, 0x9d, 0x01, 0x2a]);
        assert!(validate_png_bytes(&valid_png).is_ok());
        assert_eq!(validate_icon_bytes(&valid_png).ok(), Some(IconFormat::Png));
        assert!(validate_webp_bytes(&webp_extended).is_ok());
        assert!(validate_webp_bytes(&webp_lossless).is_ok());
        assert!(validate_webp_bytes(&webp_lossy).is_ok());
        assert_eq!(
            validate_icon_bytes(&webp_extended).ok(),
            Some(IconFormat::Webp)
        );
        assert!(validate_png_bytes(b"<html>not a png</html>").is_err());
        assert!(validate_png_bytes(&valid_png[..valid_png.len() - 4]).is_err());
        assert!(validate_png_bytes(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x00IEND\xaeB`\x82").is_err());
        assert!(validate_webp_bytes(&webp_extended[..webp_extended.len() - 2]).is_err());
        assert!(validate_webp_bytes(&minimal_valid_webp(*b"JUNK", &[1, 2, 3, 4])).is_err());
        assert!(validate_webp_bytes(&minimal_valid_webp(*b"VP8X", &[1, 2, 3, 4])).is_err());
        assert!(validate_icon_bytes(b"<html>bad</html>").is_err());
    }

    #[tokio::test]
    async fn icon_cache_disk_hit_rejects_bad_url_and_stops_on_rate_limit() {
        let valid_png = minimal_valid_png();
        let webp_extended = minimal_valid_webp(*b"VP8X", &[0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0]);

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let tmp_dir = std::env::temp_dir().join(format!("poe2_market_icon_test_{nonce}"));
        let cache = IconCache::with_spacing(&tmp_dir, Duration::ZERO).expect("icon cache");

        let png_entry = test_icon_entry(
            "divine",
            "Divine Orb",
            "Currency",
            "https://web.poecdn.com/gen/image/test/Divine.png",
        );
        let expected_png_path = cache.icon_path(&png_entry).expect("png icon path");
        assert_eq!(
            expected_png_path.extension().and_then(|e| e.to_str()),
            Some("png")
        );
        fs::create_dir_all(expected_png_path.parent().expect("icons dir")).expect("mkdir");
        fs::write(&expected_png_path, &valid_png).expect("seed valid png");
        assert_eq!(
            cache.ensure_icon(&png_entry).await.expect("cached png hit"),
            expected_png_path
        );

        let webp_entry = test_icon_entry(
            "omen-of-whittling",
            "Omen of Whittling",
            "Ritual",
            "https://assets.poe.ninja/poe2/items/omen/whittling.webp",
        );
        let expected_webp_path = cache.icon_path(&webp_entry).expect("webp icon path");
        assert_eq!(
            expected_webp_path.extension().and_then(|e| e.to_str()),
            Some("webp")
        );
        fs::write(&expected_webp_path, &webp_extended).expect("seed valid webp");
        assert_eq!(
            cache
                .ensure_icon(&webp_entry)
                .await
                .expect("cached webp hit"),
            expected_webp_path
        );

        let bad_entry = CatalogIconEntry {
            image_url: "http://web.poecdn.com/gen/image/test/Divine.png".to_owned(),
            ..png_entry.clone()
        };
        assert!(cache.ensure_icon(&bad_entry).await.is_err());

        let batch = vec![png_entry, webp_entry.clone(), webp_entry];
        let mut calls = 0_usize;
        let report = icons::sync_entries_with_async(&batch, 10, |_entry| {
            calls += 1;
            let call_num = calls;
            let png_path = expected_png_path.clone();
            async move {
                if call_num == 1 {
                    Ok(png_path)
                } else {
                    Err(MarketError::RateLimited {
                        retry_after_secs: 42,
                    })
                }
            }
        })
        .await;
        assert_eq!(calls, 2);
        assert_eq!(report.cached.len(), 1);
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.rate_limited_retry_after_secs, Some(42));

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn shared_icon_ambiguity_marks_all_full_catalog_siblings_before_sync_truncation() {
        let now = current_unix_secs();
        let shared_url =
            "https://assets.poe.ninja/poe2/items/stackablecurrency/currencyrerollrare.webp";
        let variant_url =
            "https://ASSETS.POE.NINJA/poe2//items/stackablecurrency/currencyrerollrare.webp?v=2";
        let unique_url = "https://web.poecdn.com/gen/image/test/Divine.png";

        let items = vec![
            test_feed_item(
                "poe.ninja",
                "chaos",
                "Chaos Orb",
                11.38,
                500,
                Some(shared_url),
            ),
            test_feed_item(
                "poe.ninja",
                "greater-chaos-orb",
                "Greater Chaos Orb",
                31.63,
                200,
                Some(shared_url),
            ),
            test_feed_item(
                "poe.ninja",
                "perfect-chaos-orb",
                "Perfect Chaos Orb",
                398.47,
                80,
                Some(variant_url),
            ),
            test_feed_item(
                "poe.ninja",
                "divine",
                "Divine Orb",
                250.0,
                400,
                Some(unique_url),
            ),
        ];

        let book = build_live_price_book(
            "Conquerors of Wraeclast",
            now,
            now,
            250.0,
            &items,
            &ConsensusConfig::default(),
        );

        for id in ["chaos", "greater-chaos-orb", "perfect-chaos-orb"] {
            let entry = book
                .icons
                .iter()
                .find(|i| i.canonical_id == id)
                .expect("chaos variant icon");
            assert!(entry.icon_ambiguous, "expected {id} to be icon_ambiguous");
        }
        let divine_entry = book
            .icons
            .iter()
            .find(|i| i.canonical_id == "divine")
            .expect("divine icon");
        assert!(!divine_entry.icon_ambiguous);

        let expected = vec!["Chaos Orb", "Greater Chaos Orb", "Perfect Chaos Orb"];
        assert_eq!(book.shared_icon_names(shared_url), expected);
        assert_eq!(book.shared_icon_names(variant_url), expected);
        assert_eq!(book.shared_icon_names(unique_url), Vec::<String>::new());

        let mut sorted_by_price = book.icons.clone();
        sorted_by_price.sort_by(|a, b| {
            let pa = book
                .lookup(&a.canonical_id)
                .map_or(0.0, |q| q.chaos_or_exalt_value);
            let pb = book
                .lookup(&b.canonical_id)
                .map_or(0.0, |q| q.chaos_or_exalt_value);
            pb.total_cmp(&pa)
        });
        assert_eq!(sorted_by_price[0].canonical_id, "perfect-chaos-orb");
        assert!(sorted_by_price[0].icon_ambiguous);
        let synced_only_one = icons::sync_entries_with_async(&sorted_by_price, 1, |entry| {
            let ambiguous = entry.icon_ambiguous;
            async move {
                assert!(ambiguous);
                Ok(std::path::PathBuf::from("dummy.webp"))
            }
        })
        .await;
        assert_eq!(synced_only_one.cached.len(), 1);
    }

    #[test]
    fn unified_divine_rate_matches_consensus_and_rejects_zero_volume_scout_rate() {
        let now = current_unix_secs();

        let zero_vol_scout = r#"{
            "Items": [
                {"ApiId": "divine", "Text": "Divine Orb", "CategoryApiId": "currency", "CurrentPrice": 999.0, "CurrentQuantity": 0},
                {"ApiId": "chaos", "Text": "Chaos Orb", "CategoryApiId": "currency", "CurrentPrice": 11.0, "CurrentQuantity": 50}
            ]
        }"#;
        let (_, zero_vol_rate) =
            parse_poe2scout_by_category(zero_vol_scout).expect("zero vol scout parse");
        assert!(zero_vol_rate.is_none());

        let items = vec![
            test_feed_item("poe.ninja", "divine", "Divine Orb", 245.8, 100, None),
            test_feed_item("poe2scout", "divine", "Divine Orb", 260.4, 100, None),
            test_feed_item("poe.ninja", "exalted", "Exalted Orb", 0.99, 1000, None),
            test_feed_item("poe.ninja", "chaos", "Chaos Orb", 12.655, 500, None),
        ];

        let book = build_live_price_book(
            "Conquerors of Wraeclast",
            now,
            now,
            245.8,
            &items,
            &ConsensusConfig::default(),
        );

        let rate = book.divine_rate_ex().expect("divine rate");
        assert!((rate - 253.1).abs() < 1e-12);

        let divine_q = book.lookup("Divine Orb").expect("divine quote");
        assert_eq!(divine_q.confidence, PriceConfidence::Solid);
        assert!((divine_q.chaos_or_exalt_value - 253.1).abs() < 1e-12);
        assert!((divine_q.divine_value.expect("divine div_value") - 1.0).abs() < 1e-12);

        let exalted_q = book.lookup("Exalted Orb").expect("exalted quote");
        assert!((exalted_q.chaos_or_exalt_value - 1.0).abs() < 1e-12);
        assert!((exalted_q.divine_value.expect("exalted div_value") - (1.0 / 253.1)).abs() < 1e-12);

        let chaos_q = book.lookup("Chaos Orb").expect("chaos quote");
        assert!((chaos_q.divine_value.expect("chaos div_value") - (12.655 / 253.1)).abs() < 1e-12);

        let diverging = vec![
            test_feed_item("poe.ninja", "divine", "Divine Orb", 200.0, 100, None),
            test_feed_item("poe2scout", "divine", "Divine Orb", 400.0, 100, None),
        ];
        let div_book = build_live_price_book(
            "Conquerors of Wraeclast",
            now,
            now,
            200.0,
            &diverging,
            &ConsensusConfig::default(),
        );
        let div_suspect = div_book.lookup("Divine Orb").expect("suspect divine");
        assert_eq!(div_suspect.confidence, PriceConfidence::Suspect);
        assert!((div_suspect.chaos_or_exalt_value - 300.0).abs() < 1e-12);
        assert!(div_book.divine_rate_ex().is_none());
        assert!(div_suspect.divine_value.is_none());
    }

    #[test]
    fn cross_source_shared_icon_ambiguity_survives_partial_source_drop() {
        let now = current_unix_secs();
        let ninja_chaos_url = "https://assets.poe.ninja/chaos.webp";
        let scout_chaos_url = "https://web.poecdn.com/chaos.png";
        let ninja_divine_url = "https://assets.poe.ninja/divine.webp";
        let scout_divine_url = "https://web.poecdn.com/divine.png";

        let items = vec![
            test_feed_item(
                "poe.ninja",
                "perfect-chaos-orb",
                "Perfect Chaos Orb",
                398.0,
                80,
                Some(ninja_chaos_url),
            ),
            test_feed_item(
                "poe2scout",
                "chaos",
                "Chaos Orb",
                11.0,
                500,
                Some(scout_chaos_url),
            ),
            test_feed_item(
                "poe2scout",
                "greater-chaos-orb",
                "Greater Chaos Orb",
                31.0,
                200,
                Some(scout_chaos_url),
            ),
            test_feed_item(
                "poe2scout",
                "perfect-chaos-orb",
                "Perfect Chaos Orb",
                402.0,
                70,
                Some(scout_chaos_url),
            ),
            test_feed_item(
                "poe.ninja",
                "divine",
                "Divine Orb",
                250.0,
                400,
                Some(ninja_divine_url),
            ),
            test_feed_item(
                "poe2scout",
                "divine",
                "Divine Orb",
                252.0,
                350,
                Some(scout_divine_url),
            ),
        ];

        let book = build_live_price_book(
            "Conquerors of Wraeclast",
            now,
            now,
            250.0,
            &items,
            &ConsensusConfig::default(),
        );

        let expected = vec!["Chaos Orb", "Greater Chaos Orb", "Perfect Chaos Orb"];
        for id in ["chaos", "greater-chaos-orb", "perfect-chaos-orb"] {
            let entry = book
                .icons
                .iter()
                .find(|i| i.canonical_id == id)
                .expect("chaos tier icon");
            assert!(entry.icon_ambiguous, "expected {id} to be icon_ambiguous");
            assert_eq!(book.shared_icon_names(&entry.image_url), expected);
        }
        assert_eq!(book.shared_icon_names(ninja_chaos_url), expected);
        assert_eq!(book.shared_icon_names(scout_chaos_url), expected);

        let divine = book
            .icons
            .iter()
            .find(|i| i.canonical_id == "divine")
            .expect("divine icon");
        assert!(!divine.icon_ambiguous);
        assert_eq!(
            book.shared_icon_names(&divine.image_url),
            Vec::<String>::new()
        );
    }

    #[test]
    fn disjoint_cdn_tiered_orbs_and_uncut_gems_are_conservatively_ambiguous() {
        let now = current_unix_secs();

        let mut items = vec![
            test_feed_item(
                "poe.ninja",
                "perfect-chaos-orb",
                "Perfect Chaos Orb",
                398.0,
                80,
                Some("https://assets.poe.ninja/chaos.webp"),
            ),
            test_feed_item(
                "poe2scout",
                "chaos",
                "Chaos Orb",
                11.0,
                500,
                Some("https://web.poecdn.com/chaos.png"),
            ),
            test_feed_item(
                "poe2scout",
                "greater-chaos-orb",
                "Greater Chaos Orb",
                31.0,
                200,
                Some("https://web.poecdn.com/chaos.png"),
            ),
            test_feed_item(
                "poe.ninja",
                "divine",
                "Divine Orb",
                250.0,
                400,
                Some("https://assets.poe.ninja/divine.webp"),
            ),
        ];

        let mut uncut = test_feed_item(
            "poe.ninja",
            "uncut-skill-gem-20",
            "Uncut Skill Gem (Level 20)",
            45.0,
            120,
            Some("https://assets.poe.ninja/uncut-skill.webp"),
        );
        uncut.category = "UncutGems".to_owned();
        let mut rune = test_feed_item(
            "poe.ninja",
            "greater-iron-rune",
            "Greater Iron Rune",
            15.0,
            150,
            Some("https://assets.poe.ninja/greater-iron-rune.webp"),
        );
        rune.category = "Runes".to_owned();
        let mut essence = test_feed_item(
            "poe.ninja",
            "perfect-essence-of-haste",
            "Perfect Essence of Haste",
            60.0,
            90,
            Some("https://assets.poe.ninja/perfect-essence-haste.webp"),
        );
        essence.category = "Essences".to_owned();
        items.extend([uncut, rune, essence]);

        let book = build_live_price_book(
            "Conquerors of Wraeclast",
            now,
            now,
            250.0,
            &items,
            &ConsensusConfig::default(),
        );

        let perfect_chaos = book
            .icons
            .iter()
            .find(|i| i.canonical_id == "perfect-chaos-orb")
            .expect("perfect-chaos-orb icon");
        assert!(perfect_chaos.icon_ambiguous);
        assert!(book.is_icon_ambiguous("perfect-chaos-orb"));
        assert!(book.is_icon_ambiguous("chaos"));
        assert!(book.is_icon_ambiguous("greater-chaos-orb"));

        let uncut_icon = book
            .icons
            .iter()
            .find(|i| i.canonical_id == "uncut-skill-gem-20")
            .expect("uncut-skill-gem-20 icon");
        assert!(uncut_icon.icon_ambiguous);
        assert!(book.is_icon_ambiguous("uncut-skill-gem-20"));

        for id in ["divine", "greater-iron-rune", "perfect-essence-of-haste"] {
            let entry = book
                .icons
                .iter()
                .find(|i| i.canonical_id == id)
                .expect("non-ambiguous icon");
            assert!(!entry.icon_ambiguous, "expected {id} to be non-ambiguous");
            assert!(
                !book.is_icon_ambiguous(id),
                "expected is_icon_ambiguous({id}) == false"
            );
        }
    }

    #[test]
    fn vaal_alchemy_and_jewellers_orbs_have_distinct_non_shared_art() {
        for distinct_orb in [
            "Vaal Orb",
            "Orb of Alchemy",
            "Lesser Jeweller's Orb",
            "Greater Jeweller's Orb",
            "Perfect Jeweller's Orb",
        ] {
            assert!(
                !is_known_tiered_shared_art(distinct_orb, "Currency"),
                "expected {distinct_orb} to have distinct non-shared art"
            );
        }
        for shared_orb in [
            "Orb of Transmutation",
            "Greater Orb of Transmutation",
            "Orb of Augmentation",
            "Regal Orb",
            "Greater Exalted Orb",
            "Perfect Chaos Orb",
            "Uncut Support Gem (Level 5)",
        ] {
            assert!(
                is_known_tiered_shared_art(shared_orb, "Currency"),
                "expected {shared_orb} to be flagged as tiered shared art"
            );
        }
    }

    #[test]
    fn suspect_divine_rate_disables_divine_conversion_for_all_quotes() {
        let now = current_unix_secs();

        let suspect_items = vec![
            test_feed_item("poe.ninja", "divine", "Divine Orb", 200.0, 100, None),
            test_feed_item("poe2scout", "divine", "Divine Orb", 400.0, 100, None),
            test_feed_item(
                "poe.ninja",
                "omen-of-light",
                "Omen of Light",
                2430.0,
                50,
                None,
            ),
            test_feed_item(
                "poe2scout",
                "omen-of-light",
                "Omen of Light",
                2430.0,
                50,
                None,
            ),
        ];
        let suspect_book = build_live_price_book(
            "Conquerors of Wraeclast",
            now,
            now,
            200.0,
            &suspect_items,
            &ConsensusConfig::default(),
        );

        assert!(suspect_book.divine_rate_ex().is_none());
        let div_q = suspect_book.lookup("Divine Orb").expect("divine quote");
        assert_eq!(div_q.confidence, PriceConfidence::Suspect);
        assert!((div_q.chaos_or_exalt_value - 300.0).abs() < 1e-12);
        assert!(div_q.divine_value.is_none());

        let omen_q = suspect_book.lookup("Omen of Light").expect("omen quote");
        assert_eq!(omen_q.confidence, PriceConfidence::Solid);
        assert!((omen_q.chaos_or_exalt_value - 2430.0).abs() < 1e-12);
        assert!(omen_q.divine_value.is_none());

        let agreeing_items = vec![
            test_feed_item("poe.ninja", "divine", "Divine Orb", 245.0, 100, None),
            test_feed_item("poe2scout", "divine", "Divine Orb", 250.0, 100, None),
            test_feed_item(
                "poe.ninja",
                "omen-of-light",
                "Omen of Light",
                2430.0,
                50,
                None,
            ),
            test_feed_item(
                "poe2scout",
                "omen-of-light",
                "Omen of Light",
                2430.0,
                50,
                None,
            ),
        ];
        let agreeing_book = build_live_price_book(
            "Conquerors of Wraeclast",
            now,
            now,
            245.0,
            &agreeing_items,
            &ConsensusConfig::default(),
        );

        let rate = agreeing_book.divine_rate_ex().expect("trusted divine rate");
        assert!((rate - 247.5).abs() < 1e-12);
        let agreeing_div = agreeing_book.lookup("Divine Orb").expect("divine quote");
        assert_eq!(agreeing_div.confidence, PriceConfidence::Solid);
        assert!((agreeing_div.divine_value.expect("divine div") - 1.0).abs() < 1e-12);

        let agreeing_omen = agreeing_book.lookup("Omen of Light").expect("omen quote");
        assert_eq!(agreeing_omen.confidence, PriceConfidence::Solid);
        assert!((agreeing_omen.divine_value.expect("omen div") - (2430.0 / 247.5)).abs() < 1e-12);
    }

    #[test]
    fn icon_path_handles_unicode_urls_without_panicking() {
        let tmp_dir = std::env::temp_dir().join("poe2_market_unicode_icon_test");
        let cache = IconCache::with_spacing(&tmp_dir, Duration::ZERO).expect("icon cache");

        let png_entry = test_icon_entry(
            "unicode-png",
            "Unicode PNG",
            "Currency",
            "https://assets.poe.ninja/я.png",
        );
        let png_path = cache.icon_path(&png_entry).expect("unicode png path");
        assert_eq!(png_path.extension().and_then(|e| e.to_str()), Some("png"));

        let webp_entry = test_icon_entry(
            "unicode-webp",
            "Unicode WebP",
            "Currency",
            "https://assets.poe.ninja/я.webp",
        );
        let webp_path = cache.icon_path(&webp_entry).expect("unicode webp path");
        assert_eq!(webp_path.extension().and_then(|e| e.to_str()), Some("webp"));

        let webp_upper_entry = CatalogIconEntry {
            image_url: "https://assets.poe.ninja/я.WEBP?v=1".to_owned(),
            ..webp_entry
        };
        let webp_upper_path = cache
            .icon_path(&webp_upper_entry)
            .expect("unicode uppercase webp path");
        assert_eq!(
            webp_upper_path.extension().and_then(|e| e.to_str()),
            Some("webp")
        );
    }

    #[tokio::test]
    async fn cache_rejects_future_timestamps_bypasses_zero_ttl_and_leagues_stops_on_429() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let tmp_dir = std::env::temp_dir().join(format!("poe2_market_cache_test_{nonce}"));
        let cache_path = tmp_dir.join("market_test.json");
        let now = 1_750_000_000_u64;

        let write_snap = |fetched_at_unix: u64| {
            live_feeds::write_snapshot_atomic(
                &cache_path,
                &live_feeds::CachedSnapshot {
                    league: "Standard".to_owned(),
                    fetched_at_unix,
                    exalted_per_divine: 200.0,
                    categories_sig: live_feeds::current_market_categories_sig(),
                    items: Vec::new(),
                },
            )
            .expect("write snapshot");
        };

        write_snap(now);
        assert!(
            live_feeds::read_fresh_cache(&cache_path, "Standard", now, Duration::from_secs(60))
                .is_some()
        );

        assert!(
            live_feeds::read_fresh_cache(&cache_path, "Standard", now, Duration::ZERO).is_none()
        );

        write_snap(now + 60);
        assert!(
            live_feeds::read_fresh_cache(&cache_path, "Standard", now, Duration::from_secs(1200))
                .is_some()
        );
        write_snap(now + 61);
        assert!(
            live_feeds::read_fresh_cache(&cache_path, "Standard", now, Duration::from_secs(1200))
                .is_none()
        );

        let _ = fs::remove_dir_all(&tmp_dir);

        let mut calls = 0_usize;
        let err = live_feeds::fetch_active_leagues_with(|_url| {
            calls += 1;
            async {
                Err(MarketError::RateLimited {
                    retry_after_secs: 30,
                })
            }
        })
        .await
        .expect_err("429 should abort immediately");
        assert_eq!(calls, 1);
        assert!(matches!(
            err,
            MarketError::RateLimited {
                retry_after_secs: 30
            }
        ));
    }

    #[tokio::test]
    async fn primary_exalted_exchange_stash_and_missing_divine_anchor_keep_processing() {
        let currency_exalted_no_div = r#"{
            "core": {
                "primary": "exalted",
                "items": [{"id": "exalted", "name": "Exalted Orb"}]
            },
            "items": [{"id": "chaos", "name": "Chaos Orb"}],
            "lines": [{"id": "chaos", "primaryValue": 12.0, "volumePrimaryValue": 2400.0}]
        }"#;
        let (cur_items, cur_rate) = live_feeds::parse_poe_ninja_exchange_overview(
            currency_exalted_no_div,
            "Currency",
            None,
        )
        .expect("exalted currency without divine");
        assert!(cur_rate.is_none());
        let chaos = cur_items
            .iter()
            .find(|i| i.canonical_id == "chaos")
            .expect("chaos parsed");
        assert!((chaos.price_ex - 12.0).abs() < 1e-9);
        assert_eq!(chaos.volume, 200);
        let exalted = cur_items
            .iter()
            .find(|i| i.canonical_id == "exalted")
            .expect("exalted anchor emitted");
        assert!((exalted.price_ex - 1.0).abs() < 1e-9);
        assert!(cur_items.iter().all(|i| i.canonical_id != "divine"));

        let stash_exalted = r#"{
            "core": {"primary": "exalted"},
            "lines": [
                {"name": "Pillar of the Caged God", "primaryValue": 25.0, "listingCount": 40, "corrupted": false},
                {"name": "Div Priced Unique", "divineValue": 2.0, "listingCount": 15, "corrupted": false}
            ]
        }"#;
        let stash_items = parse_poe_ninja_stash_overview(stash_exalted, "UniqueWeapons", 250.0)
            .expect("stash primary exalted");
        let pillar = stash_items
            .iter()
            .find(|i| i.name == "Pillar of the Caged God")
            .expect("pillar");
        assert!((pillar.price_ex - 25.0).abs() < 1e-9);
        let div_u = stash_items
            .iter()
            .find(|i| i.name == "Div Priced Unique")
            .expect("div unique");
        assert!((div_u.price_ex - 500.0).abs() < 1e-9);

        let runes_exalted = r#"{
            "core": {"primary": "exalted"},
            "items": [{"id": "greater-iron-rune", "name": "Greater Iron Rune"}],
            "lines": [{"id": "greater-iron-rune", "primaryValue": 3.5, "volumePrimaryValue": 350.0}]
        }"#;
        let mut fetched = Vec::new();
        let (rate, err) =
            live_feeds::fetch_poe_ninja_feeds_with("EarlyLeague", &mut fetched, |url| {
                let body = if url.contains("type=Currency") {
                    currency_exalted_no_div.to_owned()
                } else if url.contains("type=Runes") {
                    runes_exalted.to_owned()
                } else if url.contains("type=UniqueWeapons") {
                    stash_exalted.to_owned()
                } else {
                    r#"{"core":{"primary":"exalted"},"items":[],"lines":[]}"#.to_owned()
                };
                async move { Ok(body) }
            })
            .await;
        assert!(rate.is_none());
        assert!(err.is_none());
        assert!(fetched.iter().any(|i| i.canonical_id == "chaos"));
        assert!(
            fetched
                .iter()
                .any(|i| i.canonical_id == "greater-iron-rune" && (i.price_ex - 3.5).abs() < 1e-9)
        );
        assert!(
            fetched
                .iter()
                .any(|i| i.name == "Pillar of the Caged God" && (i.price_ex - 25.0).abs() < 1e-9)
        );
        assert!(fetched.iter().all(|i| i.name != "Div Priced Unique"));

        let mut aborted_calls = 0usize;
        let mut aborted_items = Vec::new();
        let (aborted_rate, _) =
            live_feeds::fetch_poe_ninja_feeds_with("BrokenLeague", &mut aborted_items, |_url| {
                aborted_calls += 1;
                async { Ok(r#"{"core":{"primary":"divine"},"items":[],"lines":[]}"#.to_owned()) }
            })
            .await;
        assert!(aborted_rate.is_none());
        assert_eq!(aborted_calls, 1);
    }

    #[test]
    fn build_live_price_book_scales_turnover_thresholds_with_divine_rate() {
        let now = current_unix_secs();
        let fi = |src, id, name, p, v| test_feed_item(src, id, name, p, v, None);
        let items = vec![
            fi(
                "poe.ninja",
                "lesser-desert-rune",
                "Lesser Desert Rune",
                1.56,
                91,
            ),
            fi(
                "poe2scout",
                "lesser-desert-rune",
                "Lesser Desert Rune",
                1.96,
                82,
            ),
            fi(
                "poe.ninja",
                "lesser-glacial-rune",
                "Lesser Glacial Rune",
                1.87,
                154,
            ),
            fi(
                "poe2scout",
                "lesser-glacial-rune",
                "Lesser Glacial Rune",
                2.90,
                224,
            ),
            fi(
                "poe.ninja",
                "greater-desert-rune",
                "Greater Desert Rune",
                1.11,
                1833,
            ),
            fi(
                "poe2scout",
                "greater-desert-rune",
                "Greater Desert Rune",
                1.58,
                1869,
            ),
        ];

        let high = build_live_price_book(
            "Conquerors of Wraeclast",
            now,
            now,
            246.1,
            &items,
            &ConsensusConfig::default(),
        );
        let high_desert = high.lookup("Lesser Desert Rune").unwrap();
        assert_eq!(high_desert.confidence, PriceConfidence::LowVol);
        assert!((high_desert.chaos_or_exalt_value - 1.56).abs() < 1e-9);
        assert!(
            high_desert
                .note
                .as_deref()
                .is_some_and(|n| n.contains("illiquid"))
        );
        assert_eq!(
            high.lookup("Lesser Glacial Rune").unwrap().confidence,
            PriceConfidence::LowVol
        );
        assert_eq!(
            high.lookup("Greater Desert Rune").unwrap().confidence,
            PriceConfidence::Solid
        );

        let low = build_live_price_book(
            "Fresh League",
            now,
            now,
            20.0,
            &items,
            &ConsensusConfig::default(),
        );
        let low_desert = low.lookup("Lesser Desert Rune").unwrap();
        assert_eq!(low_desert.confidence, PriceConfidence::LowVol);
        assert!(
            !low_desert
                .note
                .as_deref()
                .is_some_and(|n| n.contains("illiquid"))
        );
        assert_eq!(
            low.lookup("Lesser Glacial Rune").unwrap().confidence,
            PriceConfidence::Solid
        );
    }

    #[test]
    fn stale_ggg_divine_sample_does_not_skew_liquidity_thresholds() {
        let now = 1_800_000_000_u64;
        // Expired GGG Divine sample at 5000 Ex/Div + fresh poe.ninja/poe2scout Divine at 100 Ex/Div.
        // Passing stale 5000.0 as `exalted_per_divine` must NOT scale `min_solid_turnover_ex` to 50,000 Ex.
        let mut stale_ggg_div = test_feed_item("ggg-cx", "divine", "Divine Orb", 5000.0, 200, None);
        stale_ggg_div.observed_at_unix = Some(now - GGG_CX_MAX_AGE_SECS - 10);
        stale_ggg_div.max_age_secs = Some(GGG_CX_MAX_AGE_SECS);

        let items = vec![
            stale_ggg_div,
            test_feed_item("poe.ninja", "divine", "Divine Orb", 100.0, 200, None),
            test_feed_item("poe2scout", "divine", "Divine Orb", 102.0, 200, None),
            // Chaos turnover = 1500 Ex: >= 10 * 101 Ex (1010 Ex) -> Solid, whereas at 5000 Ex/Div
            // (50,000 Ex threshold) it would have been falsely downgraded to Unknown/LowVol.
            test_feed_item("poe.ninja", "chaos", "Chaos Orb", 5.0, 300, None),
            test_feed_item("poe2scout", "chaos", "Chaos Orb", 5.1, 300, None),
        ];

        let book = build_live_price_book(
            "Conquerors of Wraeclast",
            now,
            now,
            5000.0,
            &items,
            &ConsensusConfig::default(),
        );
        let div_rate = book.divine_rate_ex().expect("fresh divine rate");
        assert!((div_rate - 101.0).abs() < 1e-9);
        assert_eq!(
            book.lookup_at("Chaos Orb", now)
                .expect("chaos quote")
                .confidence,
            PriceConfidence::Solid
        );

        // When ALL Divine samples are expired, stale `exalted_per_divine` (5000.0) must NOT be used.
        let mut only_stale_div =
            test_feed_item("ggg-cx", "divine", "Divine Orb", 5000.0, 200, None);
        only_stale_div.observed_at_unix = Some(now - GGG_CX_MAX_AGE_SECS - 10);
        only_stale_div.max_age_secs = Some(GGG_CX_MAX_AGE_SECS);
        let expired_div_items = vec![
            only_stale_div,
            test_feed_item("poe.ninja", "chaos", "Chaos Orb", 5.0, 300, None),
            test_feed_item("poe2scout", "chaos", "Chaos Orb", 5.1, 300, None),
        ];
        let expired_div_book = build_live_price_book(
            "Conquerors of Wraeclast",
            now,
            now,
            5000.0,
            &expired_div_items,
            &ConsensusConfig::default(),
        );
        assert!(expired_div_book.divine_rate_ex().is_none());
        assert_eq!(
            expired_div_book
                .lookup_at("Chaos Orb", now)
                .expect("chaos quote with expired divine")
                .confidence,
            PriceConfidence::Solid
        );
    }

    #[test]
    fn chaos_equivalent_is_never_treated_as_divine_primary_value() {
        // Primary = "divine" (1000 Ex/Div), NO chaos rate -> `chaosEquivalent = 1.0` MUST be
        // rejected (never multiplied by 1000 to become 1000 Ex!).
        let stash_no_chaos_rate = r#"{
            "core": {"primary": "divine"},
            "lines": [
                {"name": "Legacy Chaos Only Item", "chaosEquivalent": 1.0, "listingCount": 50, "corrupted": false},
                {"name": "Valid Divine Item", "primaryValue": 2.0, "listingCount": 50, "corrupted": false}
            ]
        }"#;
        let stash_items =
            parse_poe_ninja_stash_overview(stash_no_chaos_rate, "UniqueArmours", 1000.0)
                .expect("stash parse");
        assert!(
            stash_items
                .iter()
                .all(|i| i.name != "Legacy Chaos Only Item"),
            "chaosEquivalent without chaos rate must be rejected, got {stash_items:?}"
        );
        assert!(
            stash_items
                .iter()
                .any(|i| i.name == "Valid Divine Item" && (i.price_ex - 2000.0).abs() < 1e-9)
        );

        // When `/core/rates/chaos = 100.0` (100 Chaos/Div => 10 Ex/Chaos at 1000 Ex/Div),
        // `chaosEquivalent = 1.0` converts cleanly to 10.0 Ex (never 1000 Ex!).
        let stash_with_chaos_rate = r#"{
            "core": {"primary": "divine", "rates": {"exalted": 1000.0, "chaos": 100.0}},
            "lines": [
                {"name": "Chaos Priced Unique", "chaosEquivalent": 1.0, "listingCount": 50, "corrupted": false}
            ]
        }"#;
        let stash_converted =
            parse_poe_ninja_stash_overview(stash_with_chaos_rate, "UniqueArmours", 1000.0)
                .expect("stash parse with chaos rate");
        assert_eq!(stash_converted.len(), 1);
        assert!((stash_converted[0].price_ex - 10.0).abs() < 1e-9);

        // Exchange overview with `primary = "divine"` (1000 Ex/Div) must also NEVER treat
        // `chaosEquivalent = 1.0` as `1.0 Div = 1000 Ex`.
        let exchange_no_chaos_rate = r#"{
            "core": {"primary": "divine", "rates": {"exalted": 1000.0}},
            "items": [{"id": "legacy-orb", "name": "Legacy Orb"}],
            "lines": [
                {"id": "legacy-orb", "chaosEquivalent": 1.0, "count": 50}
            ]
        }"#;
        let (ex_items, _) = live_feeds::parse_poe_ninja_exchange_overview(
            exchange_no_chaos_rate,
            "Fragments",
            Some(1000.0),
        )
        .expect("exchange parse");
        assert!(
            ex_items.is_empty(),
            "exchange chaosEquivalent without chaos rate must be rejected, got {ex_items:?}"
        );

        let exchange_with_chaos_rate = r#"{
            "core": {"primary": "divine", "rates": {"exalted": 1000.0, "chaos": 100.0}},
            "items": [{"id": "legacy-orb", "name": "Legacy Orb"}],
            "lines": [
                {"id": "legacy-orb", "chaosEquivalent": 1.0, "count": 50}
            ]
        }"#;
        let (ex_converted, _) = live_feeds::parse_poe_ninja_exchange_overview(
            exchange_with_chaos_rate,
            "Fragments",
            Some(1000.0),
        )
        .expect("exchange parse with chaos rate");
        assert_eq!(ex_converted.len(), 1);
        assert!((ex_converted[0].price_ex - 10.0).abs() < 1e-9);
    }

    #[test]
    fn quote_and_book_expiry_cap_to_earliest_constituent_ttl() {
        let now = 1_800_000_000_u64;
        let config = ConsensusConfig {
            max_age_secs: 1800,
            ..ConsensusConfig::default()
        };

        // GGG sample is 8999s old with 9000s TTL -> only 1s of freshness remains (`now + 1`).
        // poe.ninja was fetched at `now` with 1800s TTL -> expires at `now + 1800`.
        // The Solid quote MUST expire at `now + 1` and NOT stay Solid until `now + 1800`!
        let mut near_expiry_ggg = test_feed_item("ggg-cx", "chaos", "Chaos Orb", 10.0, 200, None);
        near_expiry_ggg.observed_at_unix = Some(now - 8999);
        near_expiry_ggg.max_age_secs = Some(9000);

        let fresh_ninja = test_feed_item("poe.ninja", "chaos", "Chaos Orb", 10.2, 200, None);
        let book = build_live_price_book(
            "Conquerors of Wraeclast",
            now,
            now,
            100.0,
            &[near_expiry_ggg, fresh_ninja],
            &config,
        );

        assert_eq!(book.expires_at_unix(), now + 1);
        assert!(!book.is_stale_at(now + 1));
        assert_eq!(
            book.lookup_at("Chaos Orb", now + 1)
                .expect("still valid at boundary")
                .confidence,
            PriceConfidence::Solid
        );

        assert!(book.is_stale_at(now + 2));
        let expired_q = book
            .lookup_at("Chaos Orb", now + 2)
            .expect("stale lookup past constituent ttl");
        assert_eq!(expired_q.confidence, PriceConfidence::Unknown);
        assert_eq!(expired_q.note.as_deref(), Some(STALE_SNAPSHOT_NOTE));
    }

    #[test]
    fn icon_cache_load_cached_icons_offline_reloads_valid_disk_icons_without_network() {
        let valid_png = minimal_valid_png();
        let webp_extended = minimal_valid_webp(*b"VP8X", &[0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let tmp_dir = std::env::temp_dir().join(format!("poe2_market_offline_icons_{nonce}"));
        let cache = IconCache::with_spacing(&tmp_dir, Duration::ZERO).expect("icon cache");

        let png_entry = test_icon_entry(
            "divine",
            "Divine Orb",
            "Currency",
            "https://web.poecdn.com/gen/image/test/Divine.png",
        );
        let webp_entry = test_icon_entry(
            "omen-of-whittling",
            "Omen of Whittling",
            "Ritual",
            "https://assets.poe.ninja/poe2/items/omen/whittling.webp",
        );
        let corrupt_entry = test_icon_entry(
            "corrupt-orb",
            "Corrupt Orb",
            "Currency",
            "https://web.poecdn.com/gen/image/test/Corrupt.png",
        );
        let missing_entry = test_icon_entry(
            "missing-orb",
            "Missing Orb",
            "Currency",
            "https://web.poecdn.com/gen/image/test/Missing.png",
        );

        let png_path = cache.icon_path(&png_entry).expect("png path");
        let webp_path = cache.icon_path(&webp_entry).expect("webp path");
        let corrupt_path = cache.icon_path(&corrupt_entry).expect("corrupt path");
        fs::create_dir_all(png_path.parent().expect("icons dir")).expect("mkdir");
        fs::write(&png_path, &valid_png).expect("write png");
        fs::write(&webp_path, &webp_extended).expect("write webp");
        fs::write(&corrupt_path, b"not a valid image").expect("write corrupt");

        let loaded =
            cache.load_cached_icons_offline(&[png_entry, webp_entry, corrupt_entry, missing_entry]);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded.get("divine"), Some(&png_path));
        assert_eq!(loaded.get("omen-of-whittling"), Some(&webp_path));
        assert!(!loaded.contains_key("corrupt-orb"));
        assert!(!loaded.contains_key("missing-orb"));

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[tokio::test]
    async fn sync_top_icons_applies_limit_only_to_uncached_and_stops_on_429() {
        let valid_png = minimal_valid_png();
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let tmp_dir = std::env::temp_dir().join(format!("poe2_market_sync_progress_{nonce}"));
        let cache = IconCache::with_spacing(&tmp_dir, Duration::ZERO).expect("icon cache");

        let entries: Vec<CatalogIconEntry> = (0..5)
            .map(|i| {
                test_icon_entry(
                    &format!("orb-{i}"),
                    &format!("Orb {i}"),
                    "Currency",
                    &format!("https://web.poecdn.com/gen/image/test/orb_{i}.png"),
                )
            })
            .collect();

        // Pre-seed the first 2 icons on disk so they are already cached.
        let path0 = cache.icon_path(&entries[0]).expect("path0");
        let path1 = cache.icon_path(&entries[1]).expect("path1");
        fs::create_dir_all(path0.parent().expect("icons dir")).expect("mkdir");
        fs::write(&path0, &valid_png).expect("seed 0");
        fs::write(&path1, &valid_png).expect("seed 1");

        // Run 1 with limit=2: must skip orb-0 & orb-1 (cached) and fetch orb-2 & orb-3!
        let mut fetched_ids = Vec::new();
        let report1 = cache
            .sync_top_icons_with(&entries, 2, |entry| {
                fetched_ids.push(entry.canonical_id.clone());
                let path = cache.icon_path(entry).expect("entry path");
                let bytes = valid_png.clone();
                async move {
                    fs::write(&path, &bytes).expect("write fetched");
                    Ok(path)
                }
            })
            .await;
        assert_eq!(fetched_ids, vec!["orb-2", "orb-3"]);
        assert_eq!(report1.cached.len(), 4);
        assert_eq!(report1.failed, Vec::new());
        assert_eq!(report1.rate_limited_retry_after_secs, None);

        // Run 2 with limit=2: skips orb-0..orb-3 and reaches orb-4, stopping immediately on HTTP 429.
        let mut fetched_ids_2 = Vec::new();
        let report2 = cache
            .sync_top_icons_with(&entries, 2, |entry| {
                fetched_ids_2.push(entry.canonical_id.clone());
                async {
                    Err(MarketError::RateLimited {
                        retry_after_secs: 15,
                    })
                }
            })
            .await;
        assert_eq!(fetched_ids_2, vec!["orb-4"]);
        assert_eq!(report2.cached.len(), 4);
        assert_eq!(report2.failed.len(), 1);
        assert_eq!(report2.rate_limited_retry_after_secs, Some(15));

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
