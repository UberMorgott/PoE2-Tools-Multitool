use std::collections::{BTreeMap, HashSet};

use crate::dat64::{
    BaseItemRecord, CatalogData, CurrencyRecord, EssenceModRecord, EssenceRecord, ItemClassRecord,
    ModRecord, ModStatBound, OmenRecord, SpawnWeightRule, TagRecord, TieredCurrencyRecord,
};
use crate::weights::{WeightConfidence, WeightEntry, WeightOverlay};

pub const FALLBACK_PATCH: &str = "poe2-0.4-fallback";
pub const FALLBACK_SOURCE: &str = "builtin_wand_fallback";

/// Builds a self-contained calibrated `PoE` 2 Wand crafting catalog aligned to verified live
/// `PoE` 2 IDs (bases, Sorceress Wand prefixes/suffixes, Desecrated/Abyssal mods, and 0.3/0.4
/// crafting currencies/tiered orbs/essences/omens/bones) for offline use without Steam.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn build_fallback_wand_catalog() -> CatalogData {
    let item_classes = vec![
        ItemClassRecord {
            id: "Wand".to_owned(),
            name_en: "Wands".to_owned(),
            name_ru: Some("Жезлы".to_owned()),
        },
        ItemClassRecord {
            id: "StackableCurrency".to_owned(),
            name_en: "Currency".to_owned(),
            name_ru: Some("Валюта".to_owned()),
        },
        ItemClassRecord {
            id: "Omen".to_owned(),
            name_en: "Omens".to_owned(),
            name_ru: Some("Предзнаменования".to_owned()),
        },
    ];

    let tags = [
        ("wand", "Wand", "Жезл"),
        ("onehand", "One Hand", "Одноручное"),
        ("weapon", "Weapon", "Оружие"),
        ("no_fire_spell_mods", "No Fire Spell Mods", "Без огня"),
        ("no_cold_spell_mods", "No Cold Spell Mods", "Без холода"),
        (
            "no_lightning_spell_mods",
            "No Lightning Spell Mods",
            "Без молнии",
        ),
        (
            "no_physical_spell_mods",
            "No Physical Spell Mods",
            "Без физ. чар",
        ),
        ("no_chaos_spell_mods", "No Chaos Spell Mods", "Без хаоса"),
        ("caster", "Caster", "Чары"),
        ("damage", "Damage", "Урон"),
        ("elemental", "Elemental", "Стихии"),
        ("lightning", "Lightning", "Молния"),
        ("cold", "Cold", "Холод"),
        ("fire", "Fire", "Огонь"),
        ("chaos", "Chaos", "Хаос"),
        ("speed", "Speed", "Скорость"),
        ("critical", "Critical", "Крит"),
        ("mana", "Mana", "Мана"),
        ("attribute", "Attribute", "Характеристики"),
        ("gem", "Gem", "Камни"),
        ("desecrated", "Desecrated", "Осквернённый"),
        ("default", "Default", "По умолчанию"),
    ]
    .into_iter()
    .map(|(id, en, ru)| TagRecord {
        id: id.to_owned(),
        display_en: en.to_owned(),
        display_ru: Some(ru.to_owned()),
    })
    .collect();

    let mut base_items = vec![
        wand_base(
            "Metadata/Items/Weapons/OneHandWeapons/Wands/FourWand1",
            "Withered Wand",
            "Увядший жезл",
            1,
            &[
                "no_fire_spell_mods",
                "no_cold_spell_mods",
                "no_lightning_spell_mods",
                "no_physical_spell_mods",
            ],
            &["Grants Skill: Chaos Bolt"],
            &["Дарует умение: Снаряд хаоса"],
        ),
        wand_base(
            "Metadata/Items/Weapons/OneHandWeapons/Wands/FourWand2",
            "Bone Wand",
            "Костяной жезл",
            2,
            &[
                "no_fire_spell_mods",
                "no_cold_spell_mods",
                "no_lightning_spell_mods",
                "no_chaos_spell_mods",
            ],
            &["Grants Skill: Bone Blast"],
            &["Дарует умение: Костяной взрыв"],
        ),
        wand_base(
            "Metadata/Items/Weapons/OneHandWeapons/Wands/FourWand3",
            "Attuned Wand",
            "Вытягивающий жезл",
            2,
            &[],
            &["Grants Skill: Mana Drain"],
            &["Дарует умение: Вытягивание маны"],
        ),
        wand_base(
            "Metadata/Items/Weapons/OneHandWeapons/Wands/FourWand4",
            "Siphoning Wand",
            "Переливающий жезл",
            11,
            &[],
            &["Grants Skill: Power Siphon"],
            &["Дарует умение: Перелив энергии"],
        ),
        wand_base(
            "Metadata/Items/Weapons/OneHandWeapons/Wands/FourWand5",
            "Volatile Wand",
            "Нестабильный жезл",
            16,
            &[
                "no_cold_spell_mods",
                "no_lightning_spell_mods",
                "no_chaos_spell_mods",
                "no_physical_spell_mods",
            ],
            &["Grants Skill: Volatile Dead"],
            &["Дарует умение: Нестабильный труп"],
        ),
        wand_base(
            "Metadata/Items/Weapons/OneHandWeapons/Wands/FourWand6",
            "Galvanic Wand",
            "Электризующий жезл",
            25,
            &[
                "no_fire_spell_mods",
                "no_cold_spell_mods",
                "no_chaos_spell_mods",
                "no_physical_spell_mods",
            ],
            &["Grants Skill: Galvanic Field"],
            &["Дарует умение: Электризующее поле"],
        ),
        wand_base(
            "Metadata/Items/Weapons/OneHandWeapons/Wands/FourWand13",
            "Dueling Wand",
            "Дуэльный жезл",
            65,
            &[],
            &["Grants Skill: Spellslinger"],
            &["Дарует умение: Чароплёт"],
        ),
    ];

    // Real verified live PoE 2 Wand mod IDs, domains, generation types, levels, and stat bounds.
    let mods = vec![
        // --- Prefixes (domain = 1, generation_type = 1) ---
        wand_mod(
            "SpellDamageOnWeapon8_",
            "Runic",
            "Рунический",
            1,
            1,
            80,
            "WeaponCasterDamagePrefix",
            &["caster", "damage"],
            &[("spell_damage_+%", 105, 119)],
            None,
            false,
        ),
        wand_mod(
            "SpellDamageOnWeapon7",
            "Glyphic",
            "Глифический",
            1,
            1,
            70,
            "WeaponCasterDamagePrefix",
            &["caster", "damage"],
            &[("spell_damage_+%", 90, 104)],
            None,
            false,
        ),
        wand_mod(
            "SpellDamageOnWeapon6",
            "Incanter's",
            "Чернокнижный",
            1,
            1,
            60,
            "WeaponCasterDamagePrefix",
            &["caster", "damage"],
            &[("spell_damage_+%", 75, 89)],
            None,
            false,
        ),
        wand_mod(
            "SpellDamageAndManaOnWeapon7",
            "Lich's",
            "Магистерский",
            1,
            1,
            80,
            "SpellDamageAndMana",
            &["caster", "damage", "mana"],
            &[("spell_damage_+%", 45, 49), ("base_maximum_mana", 42, 45)],
            None,
            false,
        ),
        wand_mod(
            "SpellDamageAndManaOnWeapon6",
            "Archmage's",
            "Архимагический",
            1,
            1,
            60,
            "SpellDamageAndMana",
            &["caster", "damage", "mana"],
            &[("spell_damage_+%", 40, 44), ("base_maximum_mana", 38, 41)],
            None,
            false,
        ),
        wand_mod(
            "LightningDamagePrefixOnWeapon8",
            "Electromancer's",
            "Громящий",
            1,
            1,
            81,
            "WeaponDamageTypePrefix",
            &["damage", "elemental", "lightning"],
            &[("lightning_damage_+%", 105, 119)],
            Some("no_lightning_spell_mods"),
            false,
        ),
        wand_mod(
            "LightningDamagePrefixOnWeapon7",
            "Ionising",
            "Ионизирующий",
            1,
            1,
            70,
            "WeaponDamageTypePrefix",
            &["damage", "elemental", "lightning"],
            &[("lightning_damage_+%", 90, 104)],
            Some("no_lightning_spell_mods"),
            false,
        ),
        wand_mod(
            "ColdDamagePrefixOnWeapon8",
            "Cryomancer's",
            "Заковывающий",
            1,
            1,
            81,
            "WeaponDamageTypePrefix",
            &["damage", "elemental", "cold"],
            &[("cold_damage_+%", 105, 119)],
            Some("no_cold_spell_mods"),
            false,
        ),
        wand_mod(
            "FireDamagePrefixOnWeapon8_",
            "Pyromancer's",
            "Пиромантический",
            1,
            1,
            81,
            "WeaponDamageTypePrefix",
            &["damage", "elemental", "fire"],
            &[("fire_damage_+%", 105, 119)],
            Some("no_fire_spell_mods"),
            false,
        ),
        wand_mod(
            "ChaosDamagePrefixOnWeapon8",
            "Malevolent",
            "Зловредный",
            1,
            1,
            81,
            "WeaponDamageTypePrefix",
            &["damage", "chaos"],
            &[("chaos_damage_+%", 105, 119)],
            Some("no_chaos_spell_mods"),
            false,
        ),
        wand_mod(
            "IncreasedMana11",
            "Blue",
            "Синеватый",
            1,
            1,
            70,
            "IncreasedMana",
            &["mana"],
            &[("base_maximum_mana", 150, 164)],
            None,
            false,
        ),
        wand_mod(
            "IncreasedMana10",
            "Mazarine",
            "Сизый",
            1,
            1,
            65,
            "IncreasedMana",
            &["mana"],
            &[("base_maximum_mana", 125, 149)],
            None,
            false,
        ),
        // --- Suffixes (domain = 1, generation_type = 2) ---
        wand_mod(
            "GlobalSpellGemsLevelWeapon4",
            "of the Wizard",
            "колдуна",
            1,
            2,
            78,
            "IncreaseSocketedGemLevel",
            &["caster", "gem"],
            &[("spell_skill_gem_level_+", 4, 4)],
            None,
            false,
        ),
        wand_mod(
            "GlobalLightningSpellGemsLevelWeapon5",
            "of Thunder",
            "грома",
            1,
            2,
            81,
            "IncreaseSocketedGemLevel",
            &["caster", "lightning", "gem"],
            &[("lightning_spell_skill_gem_level_+", 5, 5)],
            Some("no_lightning_spell_mods"),
            false,
        ),
        wand_mod(
            "GlobalColdSpellGemsLevelWeapon5",
            "of Frostbite",
            "обморожения",
            1,
            2,
            81,
            "IncreaseSocketedGemLevel",
            &["caster", "cold", "gem"],
            &[("cold_spell_skill_gem_level_+", 5, 5)],
            Some("no_cold_spell_mods"),
            false,
        ),
        wand_mod(
            "GlobalFireSpellGemsLevelWeapon5",
            "of Inferno",
            "пожарища",
            1,
            2,
            81,
            "IncreaseSocketedGemLevel",
            &["caster", "fire", "gem"],
            &[("fire_spell_skill_gem_level_+", 5, 5)],
            Some("no_fire_spell_mods"),
            false,
        ),
        wand_mod(
            "IncreasedCastSpeed5",
            "of Legerdemain",
            "боевого мага",
            1,
            2,
            60,
            "IncreasedCastSpeed",
            &["caster", "speed"],
            &[("base_cast_speed_+%", 25, 28)],
            None,
            false,
        ),
        wand_mod(
            "IncreasedCastSpeed4",
            "of Sortilege",
            "таланта",
            1,
            2,
            45,
            "IncreasedCastSpeed",
            &["caster", "speed"],
            &[("base_cast_speed_+%", 21, 24)],
            None,
            false,
        ),
        wand_mod(
            "IncreasedCastSpeed3",
            "of Expertise",
            "умения",
            1,
            2,
            30,
            "IncreasedCastSpeed",
            &["caster", "speed"],
            &[("base_cast_speed_+%", 17, 20)],
            None,
            false,
        ),
        wand_mod(
            "SpellCriticalStrikeChance4",
            "of Ruin",
            "погибели",
            1,
            2,
            72,
            "SpellCriticalStrikeChance",
            &["caster", "critical"],
            &[("spell_critical_strike_chance_+%", 80, 99)],
            None,
            false,
        ),
        wand_mod(
            "ManaRegeneration6",
            "of Nirvana",
            "нирваны",
            1,
            2,
            79,
            "ManaRegeneration",
            &["mana"],
            &[("mana_regeneration_rate_+%", 60, 69)],
            None,
            false,
        ),
        wand_mod(
            "Intelligence8",
            "of the Virtuoso",
            "виртуоза",
            1,
            2,
            74,
            "Intelligence",
            &["attribute"],
            &[("additional_intelligence", 31, 33)],
            None,
            false,
        ),
        // --- Essence-exclusive Wand mod ---
        wand_mod(
            "EssenceSpellSkillLevel1H1",
            "of the Essence",
            "сущности",
            1,
            2,
            75,
            "IncreaseSocketedGemLevel",
            &["caster", "gem"],
            &[("spell_skill_gem_level_+", 4, 4)],
            None,
            true,
        ),
        // --- Desecrated / Abyssal Wand mods (domain = 28 = UNVEILED) ---
        wand_mod(
            "AbyssModWandAmanamuPrefixIncreasedElementalDamage",
            "Amanamu's",
            "Усиленный Аманаму",
            28,
            1,
            65,
            "WeaponDamageTypePrefix",
            &["damage", "elemental", "desecrated"],
            &[("elemental_damage_+%", 74, 89)],
            None,
            false,
        ),
        wand_mod(
            "AbyssModWandKurgalPrefixInvocatedSpellDamage",
            "Kurgal's",
            "Усиленный Каргалом",
            28,
            1,
            65,
            "WeaponCasterDamagePrefix",
            &["caster", "damage", "desecrated"],
            &[("invocation_spell_damage_+%", 75, 89)],
            None,
            false,
        ),
        wand_mod(
            "AbyssModWandKurgalSuffixCastSpeedPerDifferentSpellCastRecently",
            "of Kurgal",
            "Каргала",
            28,
            2,
            65,
            "IncreasedCastSpeed",
            &["caster", "speed", "desecrated"],
            &[("cast_speed_+%_per_num_unique_spells_cast_recently", 3, 5)],
            None,
            false,
        ),
        wand_mod(
            "AbyssModWandAmanamuSuffixSpellAreaOfEffect",
            "of Amanamu",
            "Аманаму",
            28,
            2,
            65,
            "SpellAreaOfEffect",
            &["caster", "desecrated"],
            &[("spell_area_of_effect_+%", 8, 16)],
            None,
            false,
        ),
    ];

    let currency_specs = [
        (
            "Metadata/Items/Currency/CurrencyUpgradeToMagic",
            "Orb of Transmutation",
            "Сфера превращения",
            40,
            "Upgrades a Normal item to a Magic item",
        ),
        (
            "Metadata/Items/Currency/CurrencyUpgradeToMagic2",
            "Greater Orb of Transmutation",
            "Великая сфера превращения",
            40,
            "Upgrades a Normal item to Magic with minimum modifier level 44",
        ),
        (
            "Metadata/Items/Currency/CurrencyUpgradeToMagic3",
            "Perfect Orb of Transmutation",
            "Совершенная сфера превращения",
            40,
            "Upgrades a Normal item to Magic with minimum modifier level 70",
        ),
        (
            "Metadata/Items/Currency/CurrencyAddModToMagic",
            "Orb of Augmentation",
            "Сфера усиления",
            40,
            "Enchants a Magic item with a new modifier",
        ),
        (
            "Metadata/Items/Currency/CurrencyAddModToMagic2",
            "Greater Orb of Augmentation",
            "Великая сфера усиления",
            40,
            "Adds a modifier to a Magic item with minimum modifier level 44",
        ),
        (
            "Metadata/Items/Currency/CurrencyAddModToMagic3",
            "Perfect Orb of Augmentation",
            "Совершенная сфера усиления",
            40,
            "Adds a modifier to a Magic item with minimum modifier level 70",
        ),
        (
            "Metadata/Items/Currency/CurrencyUpgradeMagicToRare",
            "Regal Orb",
            "Сфера царей",
            20,
            "Upgrades a Magic item to a Rare item",
        ),
        (
            "Metadata/Items/Currency/CurrencyUpgradeMagicToRare2",
            "Greater Regal Orb",
            "Великая сфера царей",
            20,
            "Upgrades a Magic item to Rare with minimum modifier level 35",
        ),
        (
            "Metadata/Items/Currency/CurrencyUpgradeMagicToRare3",
            "Perfect Regal Orb",
            "Совершенная сфера царей",
            20,
            "Upgrades a Magic item to Rare with minimum modifier level 50",
        ),
        (
            "Metadata/Items/Currency/CurrencyUpgradeToRare",
            "Orb of Alchemy",
            "Сфера алхимии",
            20,
            "Upgrades a Normal item to a Rare item",
        ),
        (
            "Metadata/Items/Currency/CurrencyAddModToRare",
            "Exalted Orb",
            "Сфера возвышения",
            20,
            "Augments a Rare item with a new modifier",
        ),
        (
            "Metadata/Items/Currency/CurrencyAddModToRare2",
            "Greater Exalted Orb",
            "Великая сфера возвышения",
            20,
            "Adds a modifier to a Rare item with minimum modifier level 35",
        ),
        (
            "Metadata/Items/Currency/CurrencyAddModToRare3",
            "Perfect Exalted Orb",
            "Совершенная сфера возвышения",
            20,
            "Adds a modifier to a Rare item with minimum modifier level 50",
        ),
        (
            "Metadata/Items/Currency/CurrencyRerollRare",
            "Chaos Orb",
            "Сфера хаоса",
            20,
            "Removes a random modifier and augments a Rare item with a new modifier",
        ),
        (
            "Metadata/Items/Currency/CurrencyRerollRare2",
            "Greater Chaos Orb",
            "Великая сфера хаоса",
            20,
            "Replaces a modifier on a Rare item with minimum modifier level 35",
        ),
        (
            "Metadata/Items/Currency/CurrencyRerollRare3",
            "Perfect Chaos Orb",
            "Совершенная сфера хаоса",
            20,
            "Replaces a modifier on a Rare item with minimum modifier level 50",
        ),
        (
            "Metadata/Items/Currency/CurrencyRemoveMod",
            "Orb of Annulment",
            "Сфера отмены",
            20,
            "Removes a random modifier from an item",
        ),
        (
            "Metadata/Items/Currency/CurrencyModValues",
            "Divine Orb",
            "Божественная сфера",
            20,
            "Randomises the numeric values of modifiers on an item",
        ),
        (
            "Metadata/Items/Currency/CurrencyFracture",
            "Fracturing Orb",
            "Раскалывающая сфера",
            20,
            "Fractures a random modifier on a Rare item with at least 4 modifiers",
        ),
        (
            "Metadata/Items/Currency/CurrencyCorrupt",
            "Vaal Orb",
            "Сфера ваал",
            20,
            "Corrupts an item, modifying it unpredictably",
        ),
        (
            "Metadata/Items/Currency/Abyss/GnawedJawbone",
            "Gnawed Jawbone",
            "Обглоданная челюсть",
            20,
            "Desecrates a Weapon up to item level 64",
        ),
        (
            "Metadata/Items/Currency/Abyss/PreservedJawbone",
            "Preserved Jawbone",
            "Сохранившаяся челюсть",
            20,
            "Desecrates a Weapon with an Abyssal modifier",
        ),
        (
            "Metadata/Items/Currency/Abyss/AncientJawbone",
            "Ancient Jawbone",
            "Древняя челюсть",
            20,
            "Desecrates a Weapon with minimum modifier level 40",
        ),
    ];

    let mut currencies = Vec::with_capacity(currency_specs.len());
    for (id, en, ru, stack, desc) in currency_specs {
        base_items.push(BaseItemRecord {
            id: id.to_owned(),
            item_class_id: "StackableCurrency".to_owned(),
            name_en: en.to_owned(),
            name_ru: Some(ru.to_owned()),
            inherits_from: "Metadata/Items/Currency/AbstractCurrency".to_owned(),
            drop_level: 1,
            mod_domain: 0,
            tags: vec!["default".to_owned()],
            dds_icon: None,
            implicit_mods_en: Vec::new(),
            implicit_mods_ru: Vec::new(),
        });
        currencies.push(CurrencyRecord {
            base_item_id: id.to_owned(),
            name_en: en.to_owned(),
            name_ru: Some(ru.to_owned()),
            stack_size: stack,
            use_type: 0,
            action: String::new(),
            directions_en: desc.to_owned(),
            directions_ru: None,
            description_en: desc.to_owned(),
            description_ru: None,
            is_gold: false,
            dds_icon: None,
        });
    }

    let tiered_currencies = vec![
        TieredCurrencyRecord {
            base_item_id: "Metadata/Items/Currency/CurrencyUpgradeToMagic2".to_owned(),
            tier: 2,
            minimum_mod_level: 44,
            lower_tier_base_item_id: Some(
                "Metadata/Items/Currency/CurrencyUpgradeToMagic".to_owned(),
            ),
        },
        TieredCurrencyRecord {
            base_item_id: "Metadata/Items/Currency/CurrencyUpgradeToMagic3".to_owned(),
            tier: 3,
            minimum_mod_level: 70,
            lower_tier_base_item_id: Some(
                "Metadata/Items/Currency/CurrencyUpgradeToMagic2".to_owned(),
            ),
        },
        TieredCurrencyRecord {
            base_item_id: "Metadata/Items/Currency/CurrencyAddModToMagic2".to_owned(),
            tier: 2,
            minimum_mod_level: 44,
            lower_tier_base_item_id: Some(
                "Metadata/Items/Currency/CurrencyAddModToMagic".to_owned(),
            ),
        },
        TieredCurrencyRecord {
            base_item_id: "Metadata/Items/Currency/CurrencyAddModToMagic3".to_owned(),
            tier: 3,
            minimum_mod_level: 70,
            lower_tier_base_item_id: Some(
                "Metadata/Items/Currency/CurrencyAddModToMagic2".to_owned(),
            ),
        },
        TieredCurrencyRecord {
            base_item_id: "Metadata/Items/Currency/CurrencyUpgradeMagicToRare2".to_owned(),
            tier: 2,
            minimum_mod_level: 35,
            lower_tier_base_item_id: Some(
                "Metadata/Items/Currency/CurrencyUpgradeMagicToRare".to_owned(),
            ),
        },
        TieredCurrencyRecord {
            base_item_id: "Metadata/Items/Currency/CurrencyUpgradeMagicToRare3".to_owned(),
            tier: 3,
            minimum_mod_level: 50,
            lower_tier_base_item_id: Some(
                "Metadata/Items/Currency/CurrencyUpgradeMagicToRare2".to_owned(),
            ),
        },
        TieredCurrencyRecord {
            base_item_id: "Metadata/Items/Currency/CurrencyAddModToRare2".to_owned(),
            tier: 2,
            minimum_mod_level: 35,
            lower_tier_base_item_id: Some(
                "Metadata/Items/Currency/CurrencyAddModToRare".to_owned(),
            ),
        },
        TieredCurrencyRecord {
            base_item_id: "Metadata/Items/Currency/CurrencyAddModToRare3".to_owned(),
            tier: 3,
            minimum_mod_level: 50,
            lower_tier_base_item_id: Some(
                "Metadata/Items/Currency/CurrencyAddModToRare2".to_owned(),
            ),
        },
        TieredCurrencyRecord {
            base_item_id: "Metadata/Items/Currency/CurrencyRerollRare2".to_owned(),
            tier: 2,
            minimum_mod_level: 35,
            lower_tier_base_item_id: Some("Metadata/Items/Currency/CurrencyRerollRare".to_owned()),
        },
        TieredCurrencyRecord {
            base_item_id: "Metadata/Items/Currency/CurrencyRerollRare3".to_owned(),
            tier: 3,
            minimum_mod_level: 50,
            lower_tier_base_item_id: Some("Metadata/Items/Currency/CurrencyRerollRare2".to_owned()),
        },
    ];

    let essences = vec![
        EssenceRecord {
            base_item_id: "Metadata/Items/Currency/CurrencyGreaterEssenceCaster".to_owned(),
            name_en: "Greater Essence of Sorcery".to_owned(),
            name_ru: Some("Великая сущность колдовства".to_owned()),
            tier: 3,
            is_perfect: false,
            dds_icon: None,
        },
        EssenceRecord {
            base_item_id: "Metadata/Items/Currency/CurrencyPerfectEssenceCaster".to_owned(),
            name_en: "Perfect Essence of Sorcery".to_owned(),
            name_ru: Some("Совершенная сущность колдовства".to_owned()),
            tier: 4,
            is_perfect: true,
            dds_icon: None,
        },
        EssenceRecord {
            base_item_id: "Metadata/Items/Currency/CurrencyGreaterEssenceSpeedCaster".to_owned(),
            name_en: "Greater Essence of Haste".to_owned(),
            name_ru: Some("Великая сущность спешки".to_owned()),
            tier: 3,
            is_perfect: false,
            dds_icon: None,
        },
        EssenceRecord {
            base_item_id: "Metadata/Items/Currency/CurrencyGreaterEssenceCritical".to_owned(),
            name_en: "Greater Essence of Seeking".to_owned(),
            name_ru: Some("Великая сущность поиска".to_owned()),
            tier: 3,
            is_perfect: false,
            dds_icon: None,
        },
    ];

    for e in &essences {
        base_items.push(BaseItemRecord {
            id: e.base_item_id.clone(),
            item_class_id: "StackableCurrency".to_owned(),
            name_en: e.name_en.clone(),
            name_ru: e.name_ru.clone(),
            inherits_from: "Metadata/Items/Currency/AbstractCurrency".to_owned(),
            drop_level: 1,
            mod_domain: 0,
            tags: vec!["default".to_owned()],
            dds_icon: None,
            implicit_mods_en: Vec::new(),
            implicit_mods_ru: Vec::new(),
        });
    }

    let essence_mods = vec![
        EssenceModRecord {
            essence_base_item_id: "Metadata/Items/Currency/CurrencyGreaterEssenceCaster".to_owned(),
            target_category_id: "FocusWand".to_owned(),
            target_item_classes: vec!["Wand".to_owned()],
            mod_id: Some("SpellDamageOnWeapon6".to_owned()),
            display_mod_id: Some("SpellDamageOnWeapon6".to_owned()),
            text_en: "Guarantees Spell Damage on a Wand".to_owned(),
            text_ru: Some("Гарантирует урон от чар на жезле".to_owned()),
            outcome_mod_ids: vec![],
            outcome_mod_weights: Some(vec![]),
        },
        EssenceModRecord {
            essence_base_item_id: "Metadata/Items/Currency/CurrencyPerfectEssenceCaster".to_owned(),
            target_category_id: "Wand".to_owned(),
            target_item_classes: vec!["Wand".to_owned()],
            mod_id: Some("EssenceSpellSkillLevel1H1".to_owned()),
            display_mod_id: Some("EssenceSpellSkillLevel1H1".to_owned()),
            text_en: "Guarantees +Level of Spell Skills on a Wand".to_owned(),
            text_ru: Some("Гарантирует +уровень камней чар на жезле".to_owned()),
            outcome_mod_ids: vec![],
            outcome_mod_weights: Some(vec![]),
        },
        EssenceModRecord {
            essence_base_item_id: "Metadata/Items/Currency/CurrencyGreaterEssenceSpeedCaster"
                .to_owned(),
            target_category_id: "FocusWand".to_owned(),
            target_item_classes: vec!["Wand".to_owned()],
            mod_id: Some("IncreasedCastSpeed5".to_owned()),
            display_mod_id: Some("IncreasedCastSpeed5".to_owned()),
            text_en: "Guarantees Cast Speed on a Wand".to_owned(),
            text_ru: Some("Гарантирует скорость сотворения чар на жезле".to_owned()),
            outcome_mod_ids: vec![],
            outcome_mod_weights: Some(vec![]),
        },
        EssenceModRecord {
            essence_base_item_id: "Metadata/Items/Currency/CurrencyGreaterEssenceCritical"
                .to_owned(),
            target_category_id: "FocusWand".to_owned(),
            target_item_classes: vec!["Wand".to_owned()],
            mod_id: Some("SpellCriticalStrikeChance4".to_owned()),
            display_mod_id: Some("SpellCriticalStrikeChance4".to_owned()),
            text_en: "Guarantees Spell Critical Hit Chance on a Wand".to_owned(),
            text_ru: Some("Гарантирует шанс критического удара чарами на жезле".to_owned()),
            outcome_mod_ids: vec![],
            outcome_mod_weights: Some(vec![]),
        },
    ];

    let omen_specs = [
        (
            "Metadata/Items/Currency/OmenWhittling",
            "Omen of Whittling",
            "Предзнаменование стачивания",
            "Next Chaos Orb removes the lowest-level modifier",
        ),
        (
            "Metadata/Items/Currency/OmenDextralErasure",
            "Omen of Dextral Erasure",
            "Предзнаменование правого стирания",
            "Next Chaos Orb removes only a Suffix modifier",
        ),
        (
            "Metadata/Items/Currency/OmenSinistralErasure",
            "Omen of Sinistral Erasure",
            "Предзнаменование левого стирания",
            "Next Chaos Orb removes only a Prefix modifier",
        ),
        (
            "Metadata/Items/Currency/OmenDextralExaltation",
            "Omen of Dextral Exaltation",
            "Предзнаменование правого возвышения",
            "Next Exalted Orb adds only a Suffix modifier",
        ),
        (
            "Metadata/Items/Currency/OmenSinistralExaltation",
            "Omen of Sinistral Exaltation",
            "Предзнаменование левого возвышения",
            "Next Exalted Orb adds only a Prefix modifier",
        ),
        (
            "Metadata/Items/Currency/OmenGreaterExaltation",
            "Omen of Greater Exaltation",
            "Предзнаменование великого возвышения",
            "Next Exalted Orb adds two modifiers",
        ),
        (
            "Metadata/Items/Currency/OmenHomogenisingExaltation",
            "Omen of Homogenising Exaltation",
            "Предзнаменование однородного возвышения",
            "Next Exalted Orb adds a modifier matching an existing modifier tag",
        ),
        (
            "Metadata/Items/Currency/OmenAbyssalEchoes",
            "Omen of Abyssal Echoes",
            "Предзнаменование эха Бездны",
            "Allows rerolling Desecrated options once at the Well of Souls",
        ),
        (
            "Metadata/Items/Currency/OmenSinistralNecromancy",
            "Omen of Sinistral Necromancy",
            "Предзнаменование левой некромантии",
            "Next Desecration adds a Prefix modifier",
        ),
        (
            "Metadata/Items/Currency/OmenDextralNecromancy",
            "Omen of Dextral Necromancy",
            "Предзнаменование правой некромантии",
            "Next Desecration adds a Suffix modifier",
        ),
        (
            "Metadata/Items/Currency/OmenLight",
            "Omen of Light",
            "Предзнаменование света",
            "Next Orb of Annulment removes only a Desecrated modifier",
        ),
        (
            "Metadata/Items/Currency/OmenSinistralCoronation",
            "Omen of Sinistral Coronation",
            "Предзнаменование левой коронации",
            "Next Regal Orb adds only a Prefix modifier",
        ),
        (
            "Metadata/Items/Currency/OmenDextralCoronation",
            "Omen of Dextral Coronation",
            "Предзнаменование правой коронации",
            "Next Regal Orb adds only a Suffix modifier",
        ),
        (
            "Metadata/Items/Currency/OmenHomogenisingCoronation",
            "Omen of Homogenising Coronation",
            "Предзнаменование однородной коронации",
            "Next Regal Orb adds a modifier matching an existing modifier tag",
        ),
        (
            "Metadata/Items/Currency/OmenSinistralCrystallisation",
            "Omen of Sinistral Crystallisation",
            "Предзнаменование левой кристаллизации",
            "Next Perfect Essence removes only a Prefix modifier",
        ),
        (
            "Metadata/Items/Currency/OmenDextralCrystallisation",
            "Omen of Dextral Crystallisation",
            "Предзнаменование правой кристаллизации",
            "Next Perfect Essence removes only a Suffix modifier",
        ),
        (
            "Metadata/Items/Currency/OmenSinistralAnnulment",
            "Omen of Sinistral Annulment",
            "Предзнаменование левой отмены",
            "Next Orb of Annulment removes only a Prefix modifier",
        ),
        (
            "Metadata/Items/Currency/OmenDextralAnnulment",
            "Omen of Dextral Annulment",
            "Предзнаменование правой отмены",
            "Next Orb of Annulment removes only a Suffix modifier",
        ),
    ];

    let mut omens = Vec::with_capacity(omen_specs.len());
    for (id, en, ru, desc) in omen_specs {
        base_items.push(BaseItemRecord {
            id: id.to_owned(),
            item_class_id: "Omen".to_owned(),
            name_en: en.to_owned(),
            name_ru: Some(ru.to_owned()),
            inherits_from: "Metadata/Items/Currency/AbstractOmen".to_owned(),
            drop_level: 1,
            mod_domain: 0,
            tags: vec!["default".to_owned()],
            dds_icon: None,
            implicit_mods_en: Vec::new(),
            implicit_mods_ru: Vec::new(),
        });
        omens.push(OmenRecord {
            base_item_id: id.to_owned(),
            name_en: en.to_owned(),
            name_ru: Some(ru.to_owned()),
            description_en: desc.to_owned(),
            description_ru: None,
            has_known_effect: true,
            dds_icon: None,
        });
    }

    CatalogData {
        schema_revision: FALLBACK_PATCH.to_owned(),
        item_classes,
        tags,
        base_items,
        mods,
        currencies,
        tiered_currencies,
        essences,
        essence_mods,
        omens,
        mod_descriptions: BTreeMap::new(),
    }
}

/// Calibrated community weight estimates keyed by verified live `PoE` 2 Wand mod IDs.
const CALIBRATED_WAND_WEIGHTS: &[(&str, f64)] = &[
    ("SpellDamageOnWeapon8_", 300.0),
    ("SpellDamageOnWeapon7", 500.0),
    ("SpellDamageOnWeapon6", 750.0),
    ("SpellDamageAndManaOnWeapon7", 350.0),
    ("SpellDamageAndManaOnWeapon6", 550.0),
    ("LightningDamagePrefixOnWeapon8", 300.0),
    ("LightningDamagePrefixOnWeapon7", 500.0),
    ("ColdDamagePrefixOnWeapon8", 300.0),
    ("FireDamagePrefixOnWeapon8_", 300.0),
    ("ChaosDamagePrefixOnWeapon8", 300.0),
    ("IncreasedMana11", 600.0),
    ("IncreasedMana10", 800.0),
    ("GlobalSpellGemsLevelWeapon4", 100.0),
    ("GlobalLightningSpellGemsLevelWeapon5", 100.0),
    ("GlobalColdSpellGemsLevelWeapon5", 100.0),
    ("GlobalFireSpellGemsLevelWeapon5", 100.0),
    ("IncreasedCastSpeed5", 350.0),
    ("IncreasedCastSpeed4", 600.0),
    ("IncreasedCastSpeed3", 850.0),
    ("SpellCriticalStrikeChance4", 400.0),
    ("ManaRegeneration6", 600.0),
    ("Intelligence8", 500.0),
    ("EssenceSpellSkillLevel1H1", 0.0),
    ("AbyssModWandAmanamuPrefixIncreasedElementalDamage", 350.0),
    ("AbyssModWandKurgalPrefixInvocatedSpellDamage", 350.0),
    (
        "AbyssModWandKurgalSuffixCastSpeedPerDifferentSpellCastRecently",
        350.0,
    ),
    ("AbyssModWandAmanamuSuffixSpellAreaOfEffect", 350.0),
];

/// Returns the built-in calibrated Wand spawn-weight overlay matching live `PoE` 2 Wand mod IDs.
#[must_use]
pub fn default_wand_weight_overlay() -> WeightOverlay {
    let entries = CALIBRATED_WAND_WEIGHTS
        .iter()
        .map(|&(mod_id, weight)| WeightEntry {
            mod_id: mod_id.to_owned(),
            base_tag: "wand".to_owned(),
            weight,
            source: FALLBACK_SOURCE.to_owned(),
            patch: FALLBACK_PATCH.to_owned(),
            confidence: WeightConfidence::CalibratedEstimate,
            manual_override: false,
        })
        .collect();
    WeightOverlay {
        source: FALLBACK_SOURCE.to_owned(),
        patch: FALLBACK_PATCH.to_owned(),
        entries,
    }
}

/// Filters `overlay` to only entries whose `mod_id` exists in `catalog`, preventing stale or
/// unmatched mod IDs from polluting the persisted weight table.
#[must_use]
pub fn filter_overlay_to_catalog(overlay: &WeightOverlay, catalog: &CatalogData) -> WeightOverlay {
    let valid_ids: HashSet<&str> = catalog.mods.iter().map(|m| m.id.as_str()).collect();
    let entries = overlay
        .entries
        .iter()
        .filter(|e| valid_ids.contains(e.mod_id.as_str()))
        .cloned()
        .collect();
    WeightOverlay {
        source: overlay.source.clone(),
        patch: overlay.patch.clone(),
        entries,
    }
}

fn wand_base(
    id: &str,
    name_en: &str,
    name_ru: &str,
    drop_level: i32,
    extra_tags: &[&str],
    implicit_en: &[&str],
    implicit_ru: &[&str],
) -> BaseItemRecord {
    let mut tags: Vec<String> = extra_tags.iter().map(|&t| t.to_owned()).collect();
    for inherited in ["wand", "onehand", "weapon", "default"] {
        tags.push(inherited.to_owned());
    }
    BaseItemRecord {
        id: id.to_owned(),
        item_class_id: "Wand".to_owned(),
        name_en: name_en.to_owned(),
        name_ru: Some(name_ru.to_owned()),
        inherits_from: "Metadata/Items/Wands/AbstractWand".to_owned(),
        drop_level,
        mod_domain: 1,
        tags,
        dds_icon: None,
        implicit_mods_en: implicit_en.iter().map(|&s| s.to_owned()).collect(),
        implicit_mods_ru: implicit_ru.iter().map(|&s| s.to_owned()).collect(),
    }
}

#[allow(clippy::too_many_arguments)]
fn wand_mod(
    id: &str,
    name_en: &str,
    name_ru: &str,
    domain: i32,
    generation_type: i32,
    level: i32,
    family: &str,
    tags: &[&str],
    stats: &[(&str, i32, i32)],
    forbid_tag: Option<&str>,
    is_essence_only: bool,
) -> ModRecord {
    let mut spawn_weights = Vec::new();
    if let Some(ban) = forbid_tag {
        spawn_weights.push(SpawnWeightRule {
            tag_id: ban.to_owned(),
            weight: 0,
        });
    }
    spawn_weights.push(SpawnWeightRule {
        tag_id: "wand".to_owned(),
        weight: i32::from(!is_essence_only),
    });
    spawn_weights.push(SpawnWeightRule {
        tag_id: "default".to_owned(),
        weight: 0,
    });
    ModRecord {
        id: id.to_owned(),
        name_en: name_en.to_owned(),
        name_ru: Some(name_ru.to_owned()),
        domain,
        generation_type,
        level,
        families: vec![family.to_owned()],
        tags: tags.iter().map(|&t| t.to_owned()).collect(),
        stats: stats
            .iter()
            .map(|&(stat_id, min, max)| ModStatBound {
                stat_id: stat_id.to_owned(),
                min,
                max,
            })
            .collect(),
        spawn_weights,
        is_essence_only,
        spawn_level_override: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_wand_catalog_is_complete_and_valid() {
        let cat = build_fallback_wand_catalog();
        let wand_base_count = cat
            .base_items
            .iter()
            .filter(|b| b.item_class_id == "Wand")
            .count();
        assert!(wand_base_count >= 7);
        assert!(cat.mods.iter().any(|m| m.generation_type == 1));
        assert!(cat.mods.iter().any(|m| m.generation_type == 2));
        assert!(
            cat.mods
                .iter()
                .any(|m| m.domain == 28 && m.tags.iter().any(|t| t == "desecrated"))
        );
        assert!(cat.mods.iter().any(|m| m.is_essence_only));
        // Hybrid Spell Damage + Mana preserves BOTH stats.
        let hybrid = cat
            .mods
            .iter()
            .find(|m| m.id == "SpellDamageAndManaOnWeapon7");
        assert_eq!(hybrid.map(|m| m.stats.len()), Some(2));
        assert_eq!(cat.tiered_currencies.len(), 10);
        assert!(cat.omens.len() >= 10);
        assert!(cat.essences.len() >= 4);
        assert!(cat.essence_mods.len() >= 4);

        let overlay = default_wand_weight_overlay();
        assert_eq!(overlay.entries.len(), cat.mods.len());
        assert!(overlay.validate().is_ok());
        assert_eq!(
            filter_overlay_to_catalog(&overlay, &cat).entries.len(),
            cat.mods.len()
        );
    }
}
