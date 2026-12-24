export type ModLangMode = 'ru' | 'en' | 'both';
export type AffixSlot = 'Prefix' | 'Suffix';
export type Provenance = 'Normal' | 'Essence' | 'Fractured' | 'Desecrated';
export type Rarity = 'Normal' | 'Magic' | 'Rare' | 'Unique';
export type RuleProfile = 'Patch05' | 'Patch10';
export type CraftSafetyMode = 'economic' | 'safe' | 'deterministic';
export type StrategyKind = 'Cheapest' | 'Balanced' | 'Fastest' | 'RiskAverse' | 'BudgetSafe';
export type TradeStatusOption = 'available' | 'securable' | 'online' | 'any';

export type CatalystKind =
  | 'attack'
  | 'attribute'
  | 'caster'
  | 'chaos'
  | 'cold'
  | 'defences'
  | 'fire'
  | 'life'
  | 'lightning'
  | 'mana'
  | 'minion'
  | 'physical'
  | 'speed';

export interface CatalystOption {
  id: CatalystKind;
  slug: string;
  nameEn: string;
  nameRu: string;
  shortNameEn: string;
  shortNameRu: string;
  tagEn: string;
  tagRu: string;
  clipboardEn: string;
  clipboardRu: string;
}

export const CATALYST_OPTIONS: readonly CatalystOption[] = [
  {
    id: 'attack',
    slug: 'reaver-catalyst',
    nameEn: 'Reaver Catalyst',
    nameRu: 'Разбойничий катализатор',
    shortNameEn: 'Reaver',
    shortNameRu: 'Разбойничий',
    tagEn: 'Attack',
    tagRu: 'Атака',
    clipboardEn: 'Attack Modifiers',
    clipboardRu: 'свойства атак',
  },
  {
    id: 'attribute',
    slug: 'adaptive-catalyst',
    nameEn: 'Adaptive Catalyst',
    nameRu: 'Адаптивный катализатор',
    shortNameEn: 'Adaptive',
    shortNameRu: 'Адаптивный',
    tagEn: 'Attribute',
    tagRu: 'Атрибуты',
    clipboardEn: 'Attribute Modifiers',
    clipboardRu: 'свойства характеристик',
  },
  {
    id: 'caster',
    slug: 'sibilant-catalyst',
    nameEn: 'Sibilant Catalyst',
    nameRu: 'Свистящий катализатор',
    shortNameEn: 'Sibilant',
    shortNameRu: 'Свистящий',
    tagEn: 'Caster',
    tagRu: 'Чары',
    clipboardEn: 'Caster Modifiers',
    clipboardRu: 'чародейские свойства',
  },
  {
    id: 'chaos',
    slug: 'chayulas-catalyst',
    nameEn: "Chayula's Catalyst",
    nameRu: 'Катализатор Чаюлы',
    shortNameEn: "Chayula's",
    shortNameRu: 'Чаюлы',
    tagEn: 'Chaos',
    tagRu: 'Хаос',
    clipboardEn: 'Chaos Modifiers',
    clipboardRu: 'свойства урона хаосом',
  },
  {
    id: 'cold',
    slug: 'tuls-catalyst',
    nameEn: "Tul's Catalyst",
    nameRu: 'Катализатор Тул',
    shortNameEn: "Tul's",
    shortNameRu: 'Тул',
    tagEn: 'Cold',
    tagRu: 'Холод',
    clipboardEn: 'Cold Modifiers',
    clipboardRu: 'свойства урона от холода',
  },
  {
    id: 'defences',
    slug: 'carapace-catalyst',
    nameEn: 'Carapace Catalyst',
    nameRu: 'Панцирный катализатор',
    shortNameEn: 'Carapace',
    shortNameRu: 'Панцирный',
    tagEn: 'Defences',
    tagRu: 'Защита',
    clipboardEn: 'Defence Modifiers',
    clipboardRu: 'защитные свойства',
  },
  {
    id: 'fire',
    slug: 'xophs-catalyst',
    nameEn: "Xoph's Catalyst",
    nameRu: 'Катализатор Ксофа',
    shortNameEn: "Xoph's",
    shortNameRu: 'Ксофа',
    tagEn: 'Fire',
    tagRu: 'Огонь',
    clipboardEn: 'Fire Modifiers',
    clipboardRu: 'свойства урона от огня',
  },
  {
    id: 'life',
    slug: 'flesh-catalyst',
    nameEn: 'Flesh Catalyst',
    nameRu: 'Плотский катализатор',
    shortNameEn: 'Flesh',
    shortNameRu: 'Плотский',
    tagEn: 'Life',
    tagRu: 'Здоровье',
    clipboardEn: 'Life Modifiers',
    clipboardRu: 'свойства здоровья',
  },
  {
    id: 'lightning',
    slug: 'eshs-catalyst',
    nameEn: "Esh's Catalyst",
    nameRu: 'Катализатор Иш',
    shortNameEn: "Esh's",
    shortNameRu: 'Иш',
    tagEn: 'Lightning',
    tagRu: 'Молния',
    clipboardEn: 'Lightning Modifiers',
    clipboardRu: 'свойства урона от молнии',
  },
  {
    id: 'mana',
    slug: 'neural-catalyst',
    nameEn: 'Neural Catalyst',
    nameRu: 'Невральный катализатор',
    shortNameEn: 'Neural',
    shortNameRu: 'Невральный',
    tagEn: 'Mana',
    tagRu: 'Мана',
    clipboardEn: 'Mana Modifiers',
    clipboardRu: 'свойства маны',
  },
  {
    id: 'minion',
    slug: 'necrotic-catalyst',
    nameEn: 'Necrotic Catalyst',
    nameRu: 'Некротический катализатор',
    shortNameEn: 'Necrotic',
    shortNameRu: 'Некротический',
    tagEn: 'Minion',
    tagRu: 'Приспешники',
    clipboardEn: 'Minion Modifiers',
    clipboardRu: 'свойства приспешников',
  },
  {
    id: 'physical',
    slug: 'uul-netols-catalyst',
    nameEn: "Uul-Netol's Catalyst",
    nameRu: 'Катализатор Уул-Нетол',
    shortNameEn: "Uul-Netol's",
    shortNameRu: 'Уул-Нетол',
    tagEn: 'Physical',
    tagRu: 'Физ.',
    clipboardEn: 'Physical Modifiers',
    clipboardRu: 'физические свойства',
  },
  {
    id: 'speed',
    slug: 'skittering-catalyst',
    nameEn: 'Skittering Catalyst',
    nameRu: 'Шуршащий катализатор',
    shortNameEn: 'Skittering',
    shortNameRu: 'Шуршащий',
    tagEn: 'Speed',
    tagRu: 'Скорость',
    clipboardEn: 'Speed Modifiers',
    clipboardRu: 'свойства скорости',
  },
] as const;

const CATALYST_BY_ID = new Map<string, CatalystOption>(
  CATALYST_OPTIONS.map((opt) => [opt.id, opt]),
);

export function isCatalystKind(val: unknown): val is CatalystKind {
  return typeof val === 'string' && CATALYST_BY_ID.has(val);
}

export function getCatalystOption(kind: CatalystKind | null | undefined): CatalystOption | undefined {
  return kind ? CATALYST_BY_ID.get(kind) : undefined;
}

/** Piecewise linear Omen of Catalysing Exaltation weight multiplier (×5.0 @ 20%, ×7.4 @ 40%, ×8.0 @ 45%). */
export function catalystWeightMultiplier(quality: number): number {
  if (!Number.isFinite(quality) || quality <= 0) return 1.0;
  const q = Math.max(0, quality);
  return 1 + 0.2 * Math.min(q, 20) + 0.12 * Math.max(q - 20, 0);
}

export function getBaseMaxQuality(
  base: WandBaseDto | null | undefined,
  classId?: string | null,
): number {
  if (classId === 'Belt' || classId === 'Quiver') return 0;
  if (
    base &&
    typeof base.max_quality === 'number' &&
    Number.isFinite(base.max_quality) &&
    base.max_quality >= 0
  ) {
    return Math.round(base.max_quality);
  }
  if (base?.implicit_mods_en?.length) {
    for (const line of base.implicit_mods_en) {
      const m = line.match(/\+(\d+)%\s*to\s*Maximum\s*Quality/i);
      if (m) {
        const bonus = Number(m[1]);
        if (Number.isFinite(bonus) && bonus >= 0) {
          return 20 + Math.round(bonus);
        }
      }
    }
  }
  return 20;
}

const CATALYST_TAG_BIT: Record<CatalystKind, number> = {
  caster: 1 << 0,
  lightning: 1 << 3,
  cold: 1 << 4,
  fire: 1 << 5,
  chaos: 1 << 6,
  speed: 1 << 7,
  mana: 1 << 9,
  attribute: 1 << 10,
  physical: 1 << 12,
  minion: 1 << 13,
  life: 1 << 14,
  defences: 1 << 15,
  attack: 1 << 16,
};

/** Mirrors backend `infer_stat_tag_mask` (`catalog_bridge.rs`) for catalyst tag matching. */
function inferFamilyTagMask(fam: WandModFamilyDto): number {
  let mask = 0;
  for (const t of fam.tags ?? []) {
    switch (t) {
      case 'caster':
        mask |= 1 << 0;
        break;
      case 'damage':
        mask |= 1 << 1;
        break;
      case 'elemental':
        mask |= 1 << 2;
        break;
      case 'lightning':
        mask |= 1 << 3;
        break;
      case 'cold':
        mask |= 1 << 4;
        break;
      case 'fire':
        mask |= 1 << 5;
        break;
      case 'chaos':
        mask |= 1 << 6;
        break;
      case 'speed':
        mask |= 1 << 7;
        break;
      case 'critical':
        mask |= 1 << 8;
        break;
      case 'mana':
        mask |= 1 << 9;
        break;
      case 'attribute':
        mask |= 1 << 10;
        break;
      case 'gem':
        mask |= 1 << 11;
        break;
      case 'physical':
        mask |= 1 << 12;
        break;
      case 'minion':
        mask |= 1 << 13;
        break;
      case 'life':
        mask |= 1 << 14;
        break;
      case 'defences':
        mask |= 1 << 15;
        break;
      case 'attack':
        mask |= 1 << 16;
        break;
    }
  }
  const scanStr = (raw: string | undefined) => {
    if (!raw) return;
    const s = raw.toLowerCase();
    if (s.includes('spell_') || s.includes('cast_speed') || s.includes('curse_effect')) {
      mask |= 1 << 0;
    }
    if (
      s.includes('_damage') ||
      s.includes('damage_') ||
      s.includes('decay_inflicted') ||
      s.includes('withered_magnitude') ||
      s.includes('ailment_effect') ||
      s.includes('impale_magnitude')
    ) {
      mask |= 1 << 1;
    }
    if (s.includes('all_elements') || s.includes('elemental_') || s.includes('exposure_effect')) {
      mask |= (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5);
    }
    if (s.includes('lightning')) mask |= (1 << 2) | (1 << 3);
    if (s.includes('cold')) mask |= (1 << 2) | (1 << 4);
    const isProjectileFireVerb =
      s.includes('to_fire_') ||
      s.includes('_fire_1_additional') ||
      s.includes('_fire_2_additional') ||
      s.includes('_fire_additional');
    if (s.includes('fire') && !isProjectileFireVerb) mask |= (1 << 2) | (1 << 5);
    if (s.includes('chaos') || s.includes('withered') || s.includes('decay_inflicted')) {
      mask |= 1 << 6;
    }
    if (
      s.includes('_speed') ||
      s.includes('attack_speed') ||
      s.includes('cast_speed') ||
      s.includes('movement_velocity') ||
      s.includes('skill_speed')
    ) {
      mask |= 1 << 7;
    }
    if (s.includes('critical_strike') || s.includes('crit_')) mask |= 1 << 8;
    if (s.includes('_mana') || s.includes('mana_')) mask |= 1 << 9;
    if (
      s.includes('strength') ||
      s.includes('dexterity') ||
      s.includes('intelligence') ||
      s.includes('all_attributes')
    ) {
      mask |= 1 << 10;
    }
    if (s.includes('skill_gem_level') || s.includes('gem_level')) mask |= 1 << 11;
    if (s.includes('physical')) mask |= 1 << 12;
    if (s.includes('minion')) mask |= 1 << 13;
    if (s.includes('_life') || s.includes('life_')) mask |= 1 << 14;
    if (
      s.includes('armour') ||
      s.includes('evasion') ||
      s.includes('energy_shield') ||
      s.includes('physical_damage_reduction')
    ) {
      mask |= 1 << 15;
    }
    if (s.includes('attack_') || s.includes('accuracy_rating') || s.includes('leech')) {
      mask |= 1 << 16;
    }
  };
  scanStr(fam.primary_stat_id);
  const firstTier = fam.tiers?.[0];
  if (firstTier?.stats) {
    for (const st of firstTier.stats) scanStr(st.stat_id);
  }
  return mask;
}

export function familyMatchesCatalyst(
  fam: WandModFamilyDto | null | undefined,
  catalyst: CatalystKind | null | undefined,
): boolean {
  if (!fam || !catalyst || !isCatalystKind(catalyst)) return false;
  return (inferFamilyTagMask(fam) & CATALYST_TAG_BIT[catalyst]) !== 0;
}

// Rust `f64::round` rounds half away from zero (JS `Math.round` rounds half up).
function roundHalfAwayFromZero(x: number): number {
  return Math.sign(x) * Math.round(Math.abs(x));
}

/**
 * Mirrors backend `validate_current_item_roll_bounds` (`catalog_bridge.rs`):
 * widens base tier `[min, max]` by Sanctification (`×0.78..×1.22` when corrupted & not fractured)
 * and by active Breach Catalyst quality (`×(1 + quality/100)` with `±1` rounding tolerance)
 * whenever the family matches `item.catalyst_type`.
 */
export function getEffectiveAffixRollBounds(
  tier: WandModTierDto,
  fam: WandModFamilyDto | null | undefined,
  item: Pick<CurrentItemInput, 'corrupted' | 'quality' | 'catalyst_type'> | null | undefined,
  provenance: Provenance = 'Normal',
): [number, number] {
  const hasPrimary =
    Number.isFinite(tier.primary_roll_min) &&
    Number.isFinite(tier.primary_roll_max) &&
    (tier.primary_roll_min !== 0 || tier.primary_roll_max !== 0);
  const rawMin = hasPrimary ? tier.primary_roll_min : (tier.stats[0]?.min ?? 0);
  const rawMax = hasPrimary ? tier.primary_roll_max : (tier.stats[0]?.max ?? 0);
  let lo = Math.min(rawMin, rawMax);
  let hi = Math.max(rawMin, rawMax);

  if (item?.corrupted && provenance !== 'Fractured') {
    lo = Math.min(lo, roundHalfAwayFromZero(lo * 0.78), roundHalfAwayFromZero(lo * 1.22));
    hi = Math.max(hi, roundHalfAwayFromZero(hi * 0.78), roundHalfAwayFromZero(hi * 1.22));
  }

  const rawQ = typeof item?.quality === 'number' ? item.quality : Number(item?.quality);
  const quality = Number.isFinite(rawQ) && rawQ > 0 ? Math.min(100, Math.round(rawQ)) : 0;
  const cat = isCatalystKind(item?.catalyst_type) ? item.catalyst_type : null;
  if (quality > 0 && cat && familyMatchesCatalyst(fam, cat)) {
    const scale = 1 + quality / 100;
    const a = roundHalfAwayFromZero(lo * scale);
    const b = roundHalfAwayFromZero(hi * scale);
    lo = Math.min(lo, Math.min(a, b) - 1);
    hi = Math.max(hi, Math.max(a, b) + 1);
  }
  return [lo, hi];
}

/** Sums `+X% to Maximum Quality` bonuses from explicit affixes (e.g. `EssenceBreach` +20%). */
export function getItemAffixMaxQualityBonus(
  item: CurrentItemInput | null | undefined,
  catalog: WandCatalogDto | null | undefined,
): number {
  if (!item?.affixes?.length || !catalog?.families?.length) return 0;
  let bonus = 0;
  for (const a of item.affixes) {
    const fam = catalog.families.find((f) => f.mod_group === a.mod_group);
    if (!fam) continue;
    const tierObj = fam.tiers.find((t) => t.tier === a.tier) ?? fam.tiers[0];
    let affixBonus = 0;
    if (tierObj?.stats?.length) {
      for (let i = 0; i < tierObj.stats.length; i += 1) {
        const st = tierObj.stats[i];
        if (st.stat_id !== 'local_maximum_quality_+') continue;
        const val =
          i === 0 && a.rolled_value != null && Number.isFinite(a.rolled_value) && a.rolled_value > 0
            ? Math.round(a.rolled_value)
            : Math.round(Math.max(st.min, st.max));
        if (val > affixBonus) affixBonus = val;
      }
    }
    if (affixBonus === 0) {
      const text = tierObj?.stat_text_en || fam.label_en || '';
      const m = text.match(/\+(\d+)%\s*to\s*Maximum\s*Quality/i);
      if (m) {
        const parsed = Number(m[1]);
        if (Number.isFinite(parsed) && parsed > 0) affixBonus = Math.round(parsed);
      }
    }
    bonus += affixBonus;
  }
  return bonus;
}

export interface WeightsSyncResponse {
  synced: boolean;
  source: string;
  entries_applied: number;
  community_count: number;
  manual_count: number;
  last_sync_unix: number;
  auto_sync_interval_hours: number;
  message: string;
}

export interface LeagueOption {
  id: string;
  name: string;
  hardcore: boolean;
  indexed: boolean;
}

export interface MarketLeaguesResponse {
  leagues: LeagueOption[];
  default_league: string;
  current_league: string;
}

export interface SolveProgressDto {
  solve_id?: string | null;
  active: boolean;
  stage: string;
  stage_ru: string;
  current: number;
  total: number;
  pct: number;
  elapsed_ms: number;
}

export interface ItemClassSummaryDto {
  id: string;
  name_en: string;
  name_ru: string;
  base_count: number;
  mod_count: number;
  trade_category: string;
}

export interface WeightPackEntryDto {
  mod_id: string;
  base_tag: string;
  weight: number;
  confidence?: string;
}

export interface WeightPackDto {
  version: number;
  patch: string;
  source: string;
  entries: WeightPackEntryDto[];
}

export interface CatalogCounts {
  bases: number;
  wands: number;
  mods: number;
  currencies: number;
  fonts: number;
  icons: number;
  ui_textures: number;
}

export interface BackgroundActivity {
  dump_in_progress: boolean;
  market_sync_in_progress: boolean;
}

export interface StatusResponse {
  snapshot_id: number;
  source: string;
  fingerprint: string;
  patch_hint: string;
  schema_revision: string;
  game_path: string | null;
  steam_detected_path: string | null;
  counts: CatalogCounts;
  font_files: string[];
  ui_assets: Record<string, string>;
  dump_in_progress: boolean;
  market_sync_in_progress: boolean;
  league: string;
  price_source: 'PoeNinja' | 'Poe2Scout' | 'BuiltinFallback';
  divine_to_exalted: number;
  last_market_sync: number;
  hotkey: string;
  hotkey_active?: boolean;
  hotkey_error?: string | null;
  data_dir: string;
}

export interface HotkeySettingsResponse {
  hotkey: string;
  active: boolean;
  error: string | null;
  supported_presets: string[];
}

export interface HotkeyCapturedEvent {
  combo: string | null;
  cancelled: boolean;
  error: string | null;
}

export type DisplayCurrency = 'Auto' | 'Exalted' | 'Chaos' | 'Divine';
export type AppLanguage = 'ru' | 'en';
export type HotkeySlotKey = 'wallet_scan' | 'overlay_scan' | 'overlay_hide';
export type StackModifier = 'shift' | 'ctrl' | 'alt';

export interface HotkeyBindings {
  wallet_scan: string;
  overlay_scan: string;
  overlay_hide: string;
}

export interface OverlaySettings {
  show_unknown_badges: boolean;
  show_legend: boolean;
  hide_on_focus_loss: boolean;
  copy_overlay_screenshot: boolean;
  min_display_ex: number;
  stack_modifier: StackModifier;
  runeshape_gem_trade2_pricing: boolean;
}

export interface ModuleSettings {
  expedition: boolean;
  ritual: boolean;
  essence_vaal: boolean;
  stash_pricer: boolean;
}

export interface UpdateSettings {
  auto_check: boolean;
  auto_install: boolean;
  repo: string;
}

export interface MultitoolSettings {
  version: number;
  league: string;
  display_currency: DisplayCurrency;
  language: AppLanguage;
  hotkeys: HotkeyBindings;
  overlay: OverlaySettings;
  modules: ModuleSettings;
  updates: UpdateSettings;
}

export interface SettingsPatch {
  league?: string;
  display_currency?: DisplayCurrency;
  language?: AppLanguage;
  hotkeys?: Partial<HotkeyBindings>;
  overlay?: Partial<OverlaySettings>;
  modules?: Partial<ModuleSettings>;
  updates?: Partial<UpdateSettings>;
}

export interface HotkeySlotStatus {
  combo: string;
  active: boolean;
  error: string | null;
}

export interface HotkeyStatusMap {
  wallet_scan: HotkeySlotStatus;
  overlay_scan: HotkeySlotStatus;
  overlay_hide: HotkeySlotStatus;
}

export interface SettingsResponse {
  settings: MultitoolSettings;
  hotkey_status: HotkeyStatusMap;
  current_version: string;
}

export interface UpdateStatus {
  current_version: string;
  latest_version: string | null;
  checked_repo?: string | null;
  update_available: boolean;
  checking: boolean;
  installing: boolean;
  release_url: string | null;
  last_error: string | null;
}

export type OcrPackLang = 'ru' | 'en';

export interface OcrStatusResponse {
  available_tags: string[];
  ru_installed: boolean;
  en_installed: boolean;
  probe_error: string | null;
  installing: OcrPackLang | null;
  error: string | null;
  restart_required: boolean;
  app_restart_recommended: boolean;
}

export interface WandBaseDto {
  id: string;
  base_id: number;
  name_en: string;
  name_ru: string;
  drop_level: number;
  tags: string[];
  icon_file: string | null;
  implicit_mods_en: string[];
  implicit_mods_ru: string[];
  restrictions_en: string[];
  restrictions_ru: string[];
  max_quality?: number;
}

export interface ModStatBound {
  stat_id: string;
  min: number;
  max: number;
}

export interface StatDisplayTransform {
  stat_id: string;
  scale_num?: number;
  scale_den?: number;
  offset?: number;
  divisor: number;
  negated: boolean;
  unit: string;
  is_flag: boolean;
}

export interface WandModTierDto {
  tier: number;
  mod_id: string;
  name_en: string;
  name_ru: string;
  ilvl_req: number;
  stats: ModStatBound[];
  roll_summary: string;
  weight: number;
  weight_source: string;
  weight_confidence: string;
  manual_override: boolean;
  is_unknown_weight: boolean;
  is_desecrated: boolean;
  can_desecrate?: boolean;
  is_essence_only: boolean;
  essence_name_en: string | null;
  essence_name_ru: string | null;
  primary_base_tag: string;
  primary_roll_min: number;
  primary_roll_max: number;
  primary_stat_label_ru: string;
  primary_stat_label_en: string;
  stat_text_en?: string;
  stat_text_ru?: string;
  stats_display?: StatDisplayTransform[];
  compatible_base_ids?: number[];
}

export interface WandModFamilyDto {
  mod_group: number;
  exclusion_groups: number[];
  family_key: string;
  label_en: string;
  label_ru: string;
  slot: AffixSlot;
  tags: string[];
  is_desecrated: boolean;
  can_desecrate?: boolean;
  primary_stat_id: string;
  compatible_base_ids?: number[];
  tiers: WandModTierDto[];
}

export interface ModBlockInfo {
  kind: 'base' | 'exclusion' | 'slot_full';
  reasonShort: string;
  reasonTitle: string;
}

export type PriceStatus = 'live' | 'estimated' | 'unavailable';

export interface CatalogCurrencyDto {
  id: string;
  base_item_id: string;
  name_en: string;
  name_ru: string;
  category: string;
  icon_file: string | null;
  price_ex: number;
  price_div: number;
  price_status?: PriceStatus;
}

export interface WandCatalogDto {
  item_class_id?: string;
  item_class_name_en?: string;
  item_class_name_ru?: string;
  trade_category?: string;
  slot_cols?: number;
  slot_rows?: number;
  max_augment_sockets?: number;
  bases: WandBaseDto[];
  families: WandModFamilyDto[];
  currencies: CatalogCurrencyDto[];
  divine_to_exalted: number;
  unknown_weight_tiers: number;
}

export interface SolveModReqInput {
  mod_group: number;
  min_tier: number;
  max_tier: number;
  min_roll_value: number | null;
  allow_essence_equivalents?: boolean;
}

export interface SolveGroupReqInput {
  required_count: number;
  requirements: SolveModReqInput[];
}

export interface StartingAffixSpec {
  mod_group: number;
  tier: number;
  roll_class: number;
  provenance: Provenance;
}

export type BoneTier = 'Gnawed' | 'Preserved' | 'Ancient' | 'Putrefaction';
export type LichTarget = 'None' | 'Ulaman' | 'Amanamu' | 'Kurgal';
export type AffixSpecial =
  | 'None'
  | { PendingDesecrate: { bone: BoneTier; lich: LichTarget } }
  | 'MarkOfAbyssalLord'
  | { PendingForgemark: { kind: 0 | 1 | 2 } };

export type SandboxSocketSlot = 'Empty' | 'Astrid' | 'Occupied' | 'Unknown';

export interface CurrentAffixInput {
  mod_group: number;
  tier: number;
  roll_class: number;
  provenance: Provenance;
  rolled_value?: number | null;
  is_crafted?: boolean;
  special?: AffixSpecial;
  slot?: AffixSlot | null;
  /** Optional catalog-refresh restoration metadata (stripped before API solve calls). */
  family_key?: string | null;
  tier_mod_id?: string | null;
}

export interface CurrentItemInput {
  rarity: Rarity;
  base_id?: number | null;
  /** Optional catalog-refresh restoration metadata (stripped before API solve calls). */
  base_key?: string | null;
  ilvl?: number | null;
  quality?: number;
  catalyst_type?: CatalystKind | null;
  affixes: CurrentAffixInput[];
  corrupted: boolean;
  mirrored: boolean;
  astrid_socketed?: boolean;
  has_open_augment_socket?: boolean;
  can_add_augment_socket?: boolean;
  augment_socket_slots?: SandboxSocketSlot[];
  lock_seed?: string | number | null;
  /** Client-only unresolved import blockers for Constructor (stripped before API solve calls). */
  unidentified?: boolean;
  import_unresolved_reasons?: string[];
}

export interface CustomEntryOfferInput {
  id: string;
  name_en: string;
  name_ru: string;
  kind: 'WhiteBase' | 'PartialBase' | 'FinishedItem';
  rarity: Rarity;
  base_name?: string | null;
  ilvl?: number | null;
  affixes: CurrentAffixInput[];
  price_ex: number;
  repeatable: boolean;
  astrid_socketed?: boolean;
  has_open_augment_socket?: boolean;
  can_add_augment_socket?: boolean;
  league?: string;
}

export interface TradeStatFilter {
  stat_id: string;
  min?: number | null;
  max?: number | null;
}

export interface ExpectedTradeAffixDto {
  family_key: string;
  slot: AffixSlot;
  min_tier: number;
  max_tier: number;
  roll_min?: number | null;
  roll_max?: number | null;
  require_fractured?: boolean;
  expected_provenance?: Provenance | null;
  expected_is_crafted?: boolean;
}

export interface BreakEvenTradeFilterDto {
  trade_category?: string;
  base_name: string | null;
  rarity: string | null;
  min_ilvl: number;
  fractured_only: boolean;
  fractured_mod: string | null;
  fractured_min_value: number | null;
  stat_filters?: TradeStatFilter[];
  expected_affixes?: ExpectedTradeAffixDto[];
  require_uncorrupted?: boolean;
  max_explicit_mods?: number | null;
  exact_rarity?: string | null;
  direct_trade_url_supported?: boolean;
  max_price_divine: number | null;
}

export interface PendingTradeSearch {
  tradeCategory?: string;
  baseName?: string;
  rarity?: string;
  fracturedOnly?: boolean;
  fracturedMod?: string;
  fracturedMinValue?: number;
  statFilters?: TradeStatFilter[];
  expectedAffixes?: ExpectedTradeAffixDto[];
  requireUncorrupted?: boolean;
  maxExplicitMods?: number;
  exactRarity?: string;
  directTradeUrlSupported?: boolean;
  ilvl: number;
  breakEvenDiv: number | null;
}

export interface SolveRequest {
  item_class?: string;
  allowed_base_keys?: string[];
  allowed_base_ids: number[];
  ilvl: number;
  starting_quality?: number;
  starting_catalyst?: CatalystKind | null;
  required: SolveModReqInput[];
  groups: SolveGroupReqInput[];
  current_item: CurrentItemInput | null;
  entry_offers: CustomEntryOfferInput[];
  budget?: number | null;
  budget_unit: 'div' | 'ex';
  salvage_good_miss_ex?: number;
  white_base_price_ex?: number | null;
  trade_time_penalty: number;
  sensitivity_pct: number;
  allow_homogenising: boolean;
  allow_whittling?: boolean;
  allow_fracturing: boolean;
  allow_desecration: boolean;
  allow_essences?: boolean;
  allow_alloys?: boolean;
  rule_profile?: RuleProfile;
  allow_hinekora_lock?: boolean;
  allow_catalysing?: boolean;
  allow_legacy_omens?: boolean;
  allow_astrids_creativity?: boolean;
  allow_putrefaction?: boolean;
  allow_sanctification?: boolean;
  allow_vaal?: boolean;
  keep_base?: boolean;
  auto_ilvl?: boolean;
  auto_base?: boolean;
  check_trade_bases?: boolean;
  use_neural_guide?: boolean;
  safety_mode?: CraftSafetyMode;
  allow_forgemark_whittling?: boolean;
  mc_rollouts: number;
  max_states: number;
}

export interface CurrencyUsage {
  currency: unknown;
  name_en: string;
  name_ru: string;
  expected_qty: number;
  unit_price: number;
  expected_cost: number;
}

export interface SamplingReport {
  status: 'Running' | 'Converged' | 'Stopped' | 'Censored' | 'Memory';
  mean_error_pct: number | null;
  budget_error_pp: number | null;
}

export interface MonteCarloReport {
  sampling?: SamplingReport | null;
  rollouts_completed: number;
  rollouts_hit_step_limit: number;
  mean: number;
  p10: number;
  p50: number;
  p75: number;
  p90: number;
  p99: number;
  cvar_90: number;
  prob_within_budget: number;
}

export interface BranchSummary {
  next_state_id: number;
  probability: number;
  is_goal: boolean;
  is_restart: boolean;
  summary_en: string;
  summary_ru: string;
  diff_en?: string;
  diff_ru?: string;
  next_action_id?: string | null;
  next_action_en?: string | null;
  next_action_ru?: string | null;
}

export interface StepRiskSummary {
  progress_prob: number;
  loss_prob: number;
  recoverable_miss_prob: number;
  brick_prob: number;
}

export interface EssenceRelaxationHint {
  target_label: string;
  essence_name: string;
  essence_tier: number;
  required_tier: number;
  message: string;
}

export interface PlanStep {
  state_id: number;
  action_id: string;
  action_name_en: string;
  action_name_ru: string;
  state_summary_en: string;
  state_summary_ru: string;
  expected_visits: number;
  step_cost: number;
  branches: BranchSummary[];
  entry_offer_id?: string | null;
  trade_browser_url?: string | null;
  is_recovery?: boolean;
  risk?: StepRiskSummary | null;
}

export interface StrategyReport {
  kind: StrategyKind;
  lambda_time: number;
  expected_cost: number;
  expected_cost_with_trade_penalty: number;
  expected_steps: number;
  dp_prob_within_budget: number;
  policy_distinct?: boolean;
  same_as?: string | null;
  certainty_equivalent_cost?: number | null;
  risk_theta?: number | null;
  max_step_loss_prob?: number | null;
  total_brick_prob?: number | null;
  breakdown: CurrencyUsage[];
  monte_carlo: MonteCarloReport;
  plan_steps: PlanStep[];
}

export interface EntryBreakEven {
  offer_id: string;
  name_en: string;
  name_ru: string;
  current_offer_price: number;
  base_reachable: boolean;
  one_shot_max_price: number | null;
  repeatable_max_price: number | null;
  profitable_at_offer_price: boolean;
  is_symbolic?: boolean;
}

export interface WeightSensitivityReport {
  perturbation_pct: number;
  base_expected_cost: number;
  low_expected_cost: number;
  high_expected_cost: number;
  base_top_action: string;
  low_top_action: string;
  high_top_action: string;
  route_changed: boolean;
  truncated?: boolean;
}

export interface DiscoveredTechnique {
  id: string;
  title_ru: string;
  title_en: string;
  description_ru: string;
  description_en: string;
}

export interface HiddenSnipeBase {
  label_ru: string;
  label_en: string;
  rarity: Rarity;
  ilvl: number;
  max_buy_price_ex: number;
  finish_cost_ex: number;
  affix_labels_ru: string[];
  affix_labels_en: string[];
  is_fractured: boolean;
}

export interface NeuralGuideStats {
  enabled: boolean;
  model_version: number;
  states_scored: number;
  fringe_reranks: number;
  neural_warm_start_used: boolean;
}

export interface CraftReport {
  recovery_route?: boolean;
  explored_states: number;
  evaluated_actions: number;
  evaluated_outcomes: number;
  mc_rollouts: number;
  solve_ms: number;
  truncated: boolean;
  certified_optimal?: boolean;
  lower_bound_cost?: number | null;
  optimality_gap_pct?: number | null;
  neural_stats?: NeuralGuideStats;
  strategies: StrategyReport[];
  entry_break_evens: EntryBreakEven[];
  discovered_techniques?: DiscoveredTechnique[];
  hidden_snipe_bases?: HiddenSnipeBase[];
  sensitivity: WeightSensitivityReport;
  risk_averse_note_en?: string | null;
  risk_averse_note_ru?: string | null;
  deterministic_hints?: EssenceRelaxationHint[];
  deterministic_status?: string | null;
  truncated_mechanics?: string[];
}

export type TradeCandidateKind = 'FracturedBase' | 'FinishedItem';
export type TradeCandidateStatus = 'Found' | 'NoListings' | 'Unavailable';

export interface TradeCandidateCheckDto {
  label_ru: string;
  label_en: string;
  kind: TradeCandidateKind;
  status: TradeCandidateStatus;
  total_listings: number;
  lowest_price_ex: number | null;
  lowest_price_div: number | null;
  browser_url: string | null;
  top_listings: TradeListingPreview[];
  offer_id?: string | null;
}

export interface OfferTradePreviewDto {
  browser_url: string;
  listing: TradeListingPreview;
  kind?: TradeCandidateKind | null;
}

export interface WeightQualityDto {
  estimated_tiers: number;
  community_tiers: number;
  manual_tiers: number;
  exact_tiers: number;
  modeled_desecration: boolean;
}

export interface SolveResponse {
  solve_id?: string | null;
  report: CraftReport;
  neural_stats?: NeuralGuideStats;
  item_class_id?: string;
  best_base_id: number;
  best_base_key: string;
  best_base_name_en: string;
  best_base_name_ru: string;
  best_base_icon_file: string | null;
  auto_ilvl_chosen?: number;
  junk_tiers_cut_vs_82?: number;
  considered_bases_count?: number;
  selection_explanation_ru?: string;
  selection_explanation_en?: string;
  trade_market_checks?: TradeCandidateCheckDto[];
  step1_trade_browser_url?: string | null;
  step1_trade_listing?: TradeListingPreview | null;
  step1_offer_previews?: Record<string, OfferTradePreviewDto>;
  resolved_entry_offers?: CustomEntryOfferInput[];
  divine_to_exalted: number;
  unknown_weight_tiers: number;
  weight_quality?: WeightQualityDto | null;
  currency_icons: Record<string, string>;
  currency_slugs: Record<string, string>;
  action_icons: Record<string, string>;
  action_icon_lists?: Record<string, string[]>;
  break_even_trade_filters: Record<string, BreakEvenTradeFilterDto>;
  fallback_price_currencies?: string[];
}

export interface DesecrationOfferInput {
  mod_group: number;
  tier: number;
  rolled_value?: number | null;
}

export interface CopilotStepRequest {
  solve_request: SolveRequest;
  live_item: CurrentItemInput;
  desecration_choices?: DesecrationOfferInput[];
  cached_solve_id?: string | null;
  strategy_kind?: StrategyKind;
}

export interface CopilotOutcomeOption {
  label_en: string;
  label_ru: string;
  diff_en?: string;
  diff_ru?: string;
  probability_pct: number;
  is_goal: boolean;
  is_restart: boolean;
  next_item: CurrentItemInput | null;
  sub_outcomes?: CopilotOutcomeOption[];
  next_action_id?: string | null;
  next_action_en?: string | null;
  next_action_ru?: string | null;
  next_icon_files?: string[];
}

export interface CopilotDesecrationRank {
  mod_group: number;
  tier: number;
  label_en: string;
  label_ru: string;
  remaining_expected_cost_ex: number | null;
  remaining_expected_cost_div: number | null;
  is_goal: boolean;
  recommended: boolean;
  next_item: CurrentItemInput | null;
}

export interface CopilotStepResponse {
  done: boolean;
  message_ru: string;
  message_en: string;
  action_id: string | null;
  action_name_ru: string | null;
  action_name_en: string | null;
  icon_file: string | null;
  icon_files?: string[];
  step_cost_ex: number;
  remaining_expected_cost_ex: number;
  remaining_expected_cost_div: number;
  remaining_expected_steps: number;
  clickable_outcomes: CopilotOutcomeOption[];
  desecration_rankings: CopilotDesecrationRank[];
  divine_to_exalted: number;
  used_current_prices?: boolean;
}

export interface MatchedClipboardAffix {
  raw_text: string;
  kind: string;
  mod_group: number;
  mod_id: string;
  label_en: string;
  label_ru: string;
  slot: AffixSlot;
  tier: number;
  provenance: Provenance;
  rolled_values: number[];
}

export interface AmbiguousClipboardMod {
  raw_text: string;
  kind: string;
  candidate_labels: string[];
}

export interface ParsedClipboardItem {
  item_class: string;
  rarity: Rarity | null;
  raw_rarity: string;
  name: string | null;
  base_type: string;
  item_level: number | null;
  quality?: number;
  catalyst_type?: CatalystKind | null;
  raw_quality_type?: string | null;
  corrupted: boolean;
  mirrored: boolean;
  unidentified: boolean;
  augment_sockets?: number;
  has_socket_bound_augment?: boolean;
  has_open_augment_socket?: boolean;
}

export interface ClipboardMatchResponse {
  parsed: ParsedClipboardItem;
  is_wand: boolean;
  detected_item_class?: string | null;
  is_craftable_class?: boolean;
  matched_base_id: number | null;
  matched_base_key?: string | null;
  matched_base_name_en: string | null;
  matched_base_name_ru: string | null;
  matched_affixes: MatchedClipboardAffix[];
  unmatched_mods: string[];
  ambiguous_mods: AmbiguousClipboardMod[];
  can_use_as_start: boolean;
  block_reason: string | null;
  starting_item: CurrentItemInput | null;
  raw_text?: string | null;
}

export interface WalletScanItemDto {
  currency_id: string;
  name_en: string;
  name_ru: string;
  icon_file: string | null;
  count: number | null;
  is_approximate: boolean;
  confidence: number;
  ocr_confidence: number;
  bbox: [number, number, number, number];
}

export interface WalletResponse {
  balances: Record<string, number>;
  revision?: number;
}

export interface WalletPutRequest {
  balances: Record<string, number>;
  expected_revision?: number;
}

export interface WalletScanResponse {
  image_width: number;
  image_height: number;
  icons_loaded: number;
  items: WalletScanItemDto[];
}

export interface TradeListingPreview {
  listing_id: string;
  item_name: string;
  base_type: string;
  rarity: string;
  identified: boolean;
  ilvl: number;
  fractured: boolean;
  corrupted?: boolean;
  mirrored?: boolean;
  price: { amount: number; currency: string; price_type: string } | null;
  implicit_mods: string[];
  fractured_mods: string[];
  desecrated_mods: string[];
  enchant_mods: string[];
  rune_mods?: string[];
  crafted_mods?: string[];
  explicit_mods: string[];
  augment_sockets?: number;
  has_socket_bound_augment?: boolean;
  has_usable_augment_socket?: boolean;
  astrid_socketed?: boolean;
  granted_skills: string[];
  seller_account: string | null;
}

export interface TradePreviewResponse {
  ok: boolean;
  cached: boolean;
  search_id: string | null;
  browser_url: string;
  direct_trade_url_supported?: boolean;
  total_matches: number;
  listings: TradeListingPreview[];
  status_message: string;
}

export interface SavedGoal {
  id: string;
  name: string;
  goal_json: string;
  updated_at: number;
}

export type ResultsSubTab = 'wizard' | 'plan' | 'graph' | 'simulator';

export type TabId = 'craft' | 'history' | 'simulator' | 'trade' | 'wallet' | 'data' | 'settings';
export type CraftHistoryStatus = 'planned' | 'in_progress' | 'completed' | 'abandoned';
export type WizardPhase = 'buy_base' | 'crafting' | 'done';

export interface PersistedModRef {
  mod_group: number;
  slot: AffixSlot;
  family_key: string;
  min_tier: number;
  max_tier: number;
  min_tier_mod_id: string | null;
  max_tier_mod_id: string | null;
  min_roll_value: number | null;
  allow_essence_equivalents?: boolean;
}

export interface PersistedGroupRef {
  required_count: number;
  requirements: PersistedModRef[];
}

export interface CraftEditorDraft {
  item_class: string;
  catalog_sig: string;
  craft_mode: 'scratch' | 'continue';
  auto_base: boolean;
  auto_ilvl: boolean;
  selected_base_keys: string[];
  ilvl: number;
  starting_quality?: number;
  starting_catalyst?: CatalystKind | null;
  required: PersistedModRef[];
  groups: PersistedGroupRef[];
  check_trade_bases: boolean;
  budget?: number | null;
  budget_unit: 'div' | 'ex';
  salvage_good_miss_ex: number;
  speed_priority: number;
  allow_desecration: boolean;
  allow_fracturing: boolean;
  allow_essences?: boolean;
  allow_alloys?: boolean;
  allow_hinekora_lock: boolean;
  allow_catalysing: boolean;
  allow_whittling: boolean;
  allow_legacy: boolean;
  allow_astrids_creativity?: boolean;
  allow_putrefaction?: boolean;
  allow_sanctification?: boolean;
  allow_vaal?: boolean;
  keep_base?: boolean;
  continue_keep_base?: boolean;
  scratch_keep_base?: boolean;
  use_neural_guide?: boolean;
  safety_mode?: CraftSafetyMode;
  allow_forgemark_whittling?: boolean;
  rule_profile: RuleProfile;
  max_states_depth: number;
  results_tab: ResultsSubTab;
  selected_strategy_kind: StrategyKind;
  manual_clipboard_text: string;
  continue_source?: 'clipboard' | 'manual';
  manual_start_item?: CurrentItemInput | null;
  white_base_price_ex?: number | null;
}

export interface TradeFilterDraft {
  base_name: string;
  rarity: string;
  fractured_mod: string;
  fractured_min_value: number | null;
  min_ilvl: number | null;
  fractured_only: boolean;
  max_price_div: number | null;
  override_trade_category: string | null;
  status_option?: TradeStatusOption;
}

export interface WorkspaceStatePayload {
  version: number;
  active_tab: TabId;
  mod_lang: ModLangMode;
  selected_class_id: string;
  custom_entry_offers: CustomEntryOfferInput[];
  trade_filter: TradeFilterDraft | null;
  live_clipboard: ClipboardMatchResponse | null;
  craft: CraftEditorDraft | null;
}

export interface WizardUndoEntry {
  phase: WizardPhase;
  isRestartBuy: boolean;
  item: CurrentItemInput | null;
  spentEx: number;
  stepCount: number;
  note: string;
}

export interface WizardDesecSlotDraft {
  search: string;
  mod_group: number;
  tier: number;
  rollText: string;
}

export interface CraftHistoryPlanPayload {
  goal_draft: CraftEditorDraft;
  solve_request: SolveRequest;
  solve_response: SolveResponse;
}

export interface CraftHistoryProgressPayload {
  phase: WizardPhase;
  strategy_kind?: StrategyKind;
  is_restart_buy: boolean;
  live_item: CurrentItemInput | null;
  live_item_sig: string;
  step_resp: CopilotStepResponse | null;
  step_resp_item_sig: string;
  step_resp_strategy_kind?: StrategyKind | null;
  spent_ex: number;
  step_count: number;
  history: WizardUndoEntry[];
  auto_sync_clipboard: boolean;
  restart_base_price_input: number | null;
  desec_slots: WizardDesecSlotDraft[];
  desec_evaluated_sig?: string | null;
  force_show_desecration: boolean;
  pending_clipboard_item: ClipboardMatchResponse | null;
  session_mode: 'scratch' | 'continue';
}

export interface CraftHistorySummary {
  id: string;
  created_at: number;
  updated_at: number;
  title: string;
  item_class: string;
  base_name_ru: string;
  base_name_en: string;
  ilvl: number;
  rule_profile: string;
  status: CraftHistoryStatus;
  expected_cost_ex: number;
  expected_cost_div: number;
  spent_ex: number;
  steps_completed: number;
  snapshot_id: number;
  catalog_sig: string;
  progress_revision: number;
}

export interface CraftHistoryEntryDto extends CraftHistorySummary {
  plan: CraftHistoryPlanPayload;
  progress: CraftHistoryProgressPayload;
}

export interface WorkspaceSessionResponse {
  exists: boolean;
  revision: number;
  active_history_id: string | null;
  state: WorkspaceStatePayload | null;
  updated_at: number;
  active_history: CraftHistoryEntryDto | null;
}

export interface WorkspaceInlineUpdateInput {
  expected_revision: number | null;
  state: WorkspaceStatePayload;
  op_id?: string;
  parent_op_id?: string | null;
}

export interface PutSessionRequest {
  expected_revision: number | null;
  active_history_id: string | null;
  state: WorkspaceStatePayload;
  op_id?: string;
  parent_op_id?: string | null;
}

export interface CreateHistoryRequest {
  id?: string;
  op_id?: string;
  title: string;
  item_class: string;
  base_name_ru: string;
  base_name_en: string;
  ilvl: number;
  rule_profile: string;
  status: CraftHistoryStatus;
  expected_cost_ex: number;
  expected_cost_div: number;
  spent_ex: number;
  steps_completed: number;
  snapshot_id: number;
  catalog_sig: string;
  plan: CraftHistoryPlanPayload;
  progress: CraftHistoryProgressPayload;
  workspace?: WorkspaceInlineUpdateInput;
}

export interface PatchHistoryProgressRequest {
  status: CraftHistoryStatus;
  spent_ex: number;
  steps_completed: number;
  progress: CraftHistoryProgressPayload;
  expected_progress_revision?: number | null;
  progress_op_id?: string;
  parent_progress_op_id?: string | null;
  workspace?: WorkspaceInlineUpdateInput;
}

export interface HistoryMutationResponse {
  summary: CraftHistorySummary;
  progress_revision: number;
  workspace_revision: number | null;
  active_history_id: string | null;
}

export interface HistoryDeleteResponse {
  deleted: boolean;
  workspace_revision: number | null;
  active_history_id: string | null;
}

export interface HistoryClearResponse {
  deleted_count: number;
  workspace_revision: number | null;
  active_history_id: string | null;
}

export interface InitialCraftRestoreState {
  draft: CraftEditorDraft | null;
  activeHistory: CraftHistoryEntryDto | null;
  activeHistoryId: string | null;
}

// ---------------------------------------------------------------------------
// Interactive Craft Simulator & Strategy Auto-Tester DTOs
// ---------------------------------------------------------------------------

export interface SimActionsRequest {
  item_class?: string | null;
  base_id?: number | null;
  ilvl?: number | null;
  current_item: CurrentItemInput;
  goal_required?: SolveModReqInput[];
  goal_groups?: SolveGroupReqInput[];
  rule_profile?: RuleProfile;
  allow_legacy_omens?: boolean;
  allow_homogenising?: boolean;
  allow_astrids_creativity?: boolean;
  allow_whittling?: boolean;
  allow_forgemark_whittling?: boolean;
  allow_fracturing?: boolean;
  allow_desecration?: boolean;
  allow_essences?: boolean;
  allow_alloys?: boolean;
  allow_catalysing?: boolean;
  allow_hinekora_lock?: boolean;
  allow_putrefaction?: boolean;
  allow_sanctification?: boolean;
  allow_vaal?: boolean;
  keep_base?: boolean;
  white_base_price_ex?: number | null;
}

export interface SimActionPreviewDto {
  base_family: string;
  tier?: number;
  omen_ids?: string[];
  currency_id?: string;
  is_alloy?: boolean;
  target_mod_group?: string;
  catalyst_kind?: CatalystKind;
  target_quality?: number;
  extra_units?: number;
  side?: 'prefix' | 'suffix' | 'either';
  lich?: 'ulaman' | 'amanamu' | 'kurgal';
  needs_artificer?: boolean;
  inner_action_id?: string;
  target_affix_indices?: number[];
  target_kind?:
    | 'remove'
    | 'fracture'
    | 'reroll'
    | 'whittle'
    | 'reveal'
    | 'divine'
    | 'corrupt'
    | 'socket'
    | 'upgrade';
  add_side?: 'prefix' | 'suffix' | 'either';
  add_count_min: number;
  add_count_max: number;
  min_mod_ilvl?: number;
  pool_count?: number;
}

export interface SimActionDto {
  action_id: string;
  category_ru: string;
  name_en: string;
  name_ru: string;
  cost_ex: number;
  icon_files: string[];
  legal: boolean;
  disabled_reason: string | null;
  effect_ru?: string;
  effect_en?: string;
  detail_ru?: string;
  detail_en?: string;
  preview?: SimActionPreviewDto;
}

export interface SimAffixLine {
  source_index: number;
  mod_group: number;
  slot: AffixSlot;
  tier: number;
  label_en: string;
  label_ru: string;
  rolled_value: number | null;
  roll_min: number | null;
  roll_max: number | null;
  ilvl_req: number;
  provenance: Provenance;
  is_crafted: boolean;
  special: AffixSpecial;
  matches_goal: boolean;
}

export interface SimActionsResponse {
  item_class_id: string;
  base_id: number;
  base_name_en: string;
  base_name_ru: string;
  ilvl: number;
  divine_to_exalted: number;
  white_base_price_ex: number;
  actions: SimActionDto[];
  affix_lines: SimAffixLine[];
  goal_achieved: boolean;
}

export interface SimUnveilChoice {
  mod_group: number;
  slot: AffixSlot;
  tier: number;
  label_en: string;
  label_ru: string;
  rolled_value: number | null;
  roll_min: number | null;
  roll_max: number | null;
  ilvl_req: number;
  matches_goal: boolean;
}

export interface SimPendingUnveil {
  choices: SimUnveilChoice[];
  can_echo_reroll: boolean;
  used_echo: boolean;
  slot?: AffixSlot | null;
  bone?: string;
  lich?: string;
  offer_token: string;
}

export interface SimStepRequest {
  item_class?: string | null;
  base_id?: number | null;
  ilvl?: number | null;
  current_item: CurrentItemInput;
  action_id: string;
  goal_required?: SolveModReqInput[];
  goal_groups?: SolveGroupReqInput[];
  rule_profile?: RuleProfile;
  allow_legacy_omens?: boolean;
  allow_homogenising?: boolean;
  allow_astrids_creativity?: boolean;
  allow_whittling?: boolean;
  allow_forgemark_whittling?: boolean;
  allow_fracturing?: boolean;
  allow_desecration?: boolean;
  allow_essences?: boolean;
  allow_alloys?: boolean;
  allow_catalysing?: boolean;
  allow_hinekora_lock?: boolean;
  allow_putrefaction?: boolean;
  allow_sanctification?: boolean;
  allow_vaal?: boolean;
  keep_base?: boolean;
  white_base_price_ex?: number | null;
  seed?: string | null;
  pending_unveil?: SimPendingUnveil | null;
  unveil_choice_index?: number | null;
}

export interface SimLockPreviewDto {
  action_id: string;
  item: CurrentItemInput;
  affix_lines: SimAffixLine[];
  goal_achieved: boolean;
}

export interface SimStepResponse {
  next_item: CurrentItemInput;
  affix_lines: SimAffixLine[];
  cost_ex: number;
  icon_files: string[];
  log_line_ru: string;
  log_line_en: string;
  goal_achieved: boolean;
  pending_unveil: SimPendingUnveil | null;
  seed_used: string;
  divine_to_exalted: number;
  lock_previews?: SimLockPreviewDto[];
}

export type SimStrategyMode = 'SingleTrace' | 'Adaptive' | { Batch: { runs: number } };

export interface SimStrategyRequest {
  solve_request: SolveRequest;
  strategy_kind?: StrategyKind | null;
  mode?: SimStrategyMode;
  seed?: string | null;
  max_steps_per_run?: number | null;
  cached_solve_id?: string | null;
  keep_base?: boolean;
  allow_essences?: boolean;
  allow_alloys?: boolean;
  allow_catalysing?: boolean;
  allow_hinekora_lock?: boolean;
  allow_putrefaction?: boolean;
  allow_sanctification?: boolean;
  allow_vaal?: boolean;
}

export interface SimCurrencySpent {
  currency_id: string;
  name_en: string;
  name_ru: string;
  qty: number;
  cost_ex: number;
  icon_file: string | null;
}

export interface SimTraceStep {
  step_index: number;
  action_id: string;
  action_name_en: string;
  action_name_ru: string;
  icon_files: string[];
  step_cost_ex: number;
  cumulative_cost_ex: number;
  rarity: Rarity;
  affix_lines: SimAffixLine[];
  is_goal: boolean;
  is_restart: boolean;
  note_ru: string;
}

export interface SimSingleTraceSummary {
  goal_achieved: boolean;
  hit_step_limit: boolean;
  attempts_total: number;
  prior_reset_attempts: number;
  total_steps: number;
  total_cost_ex: number;
  trace_truncated: boolean;
  trace: SimTraceStep[];
  final_affix_lines: SimAffixLine[];
  currency_spent: SimCurrencySpent[];
}

export interface SimBatchSummary {
  sampling?: SamplingReport | null;
  total_runs: number;
  completed_runs: number;
  censored_runs: number;
  min_ex: number;
  p50_ex: number | null;
  mean_ex: number;
  p90_ex: number | null;
  max_ex: number;
  avg_steps: number;
  avg_attempts: number;
  currency_avg_spent: SimCurrencySpent[];
  luckiest_cost_ex: number | null;
  luckiest_final_affixes: SimAffixLine[];
}

export interface SimStrategyResponse {
  strategy_kind: StrategyKind;
  item_class_id: string;
  base_id: number;
  base_name_en: string;
  base_name_ru: string;
  ilvl: number;
  divine_to_exalted: number;
  seed_used: string;
  graph_states_used: number;
  graph_max_states: number;
  graph_truncated: boolean;
  theoretical_expected_ex: number | null;
  theoretical_p50_ex: number | null;
  theoretical_p90_ex: number | null;
  single_trace: SimSingleTraceSummary | null;
  batch: SimBatchSummary | null;
}
