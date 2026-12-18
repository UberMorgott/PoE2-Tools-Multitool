use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::dat64::{ModRecord, ModStatBound, clean_ggg_ru_text};

/// Virtual path of the official `PoE` 2 stat descriptions file inside `Bundles2`.
pub const STAT_DESCRIPTIONS_VPATH: &str = "data/statdescriptions/stat_descriptions.csd";

const fn default_scale_one() -> i32 {
    1
}

const fn default_divisor_one() -> f64 {
    1.0
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(v: &bool) -> bool {
    !*v
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_zero_i32(v: &i32) -> bool {
    *v == 0
}

/// Per-stat display transform metadata derived from `stat_descriptions.csd`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StatDisplayTransform {
    #[serde(default)]
    pub stat_id: String,
    /// Numerator of linear scale (`value * scale_num / scale_den + offset`).
    #[serde(default = "default_scale_one")]
    pub scale_num: i32,
    /// Denominator of linear scale.
    #[serde(default = "default_scale_one")]
    pub scale_den: i32,
    /// Additive offset applied after scaling (e.g. `+200`, `-1`, `+1`).
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub offset: i32,
    /// Effective display divisor (`scale_den / scale_num`, e.g. `100.0` for permyriad).
    #[serde(default = "default_divisor_one")]
    pub divisor: f64,
    /// `true` when the displayed number is negated relative to the raw stat value.
    #[serde(default)]
    pub negated: bool,
    /// Display unit suffix if any (e.g. `"%"`, `"s"`, `"m"`, `""`).
    #[serde(default)]
    pub unit: String,
    /// `true` for boolean/flag/hash/lookup stats with no meaningful numeric roll.
    #[serde(default)]
    pub is_flag: bool,
}

impl Default for StatDisplayTransform {
    fn default() -> Self {
        Self {
            stat_id: String::new(),
            scale_num: 1,
            scale_den: 1,
            offset: 0,
            divisor: 1.0,
            negated: false,
            unit: String::new(),
            is_flag: false,
        }
    }
}

/// Compact per-mod display metadata derived from `data/statdescriptions/stat_descriptions.csd`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
pub struct ModDisplayInfo {
    /// Clean family-level EN template with `#` placeholders and stripped `[Key|Text]` markup.
    #[serde(default)]
    pub template_en: String,
    /// Clean family-level RU template with `#` placeholders and stripped `[Key|Text]` markup.
    #[serde(default)]
    pub template_ru: String,
    /// Formatted per-tier EN stat description with actual rolled values/ranges.
    #[serde(default)]
    pub text_en: String,
    /// Formatted per-tier RU stat description with actual rolled values/ranges.
    #[serde(default)]
    pub text_ru: String,
    /// Compact transformed roll summary (e.g. `"20–25%"`, `"6–6.9%"`, `"1–2 → 33–40"`, `""` for flags).
    #[serde(default)]
    pub roll_summary: String,
    /// Per-stat display transforms aligned with the mod's stats.
    #[serde(default)]
    pub stats_display: Vec<StatDisplayTransform>,
    /// `true` when a matched `.csd` rule contained an unknown numeric modifier and fell back
    /// instead of emitting unscaled raw integers.
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_fallback: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Condition {
    Any,
    NotEqual(i32),
    Range(Option<i32>, Option<i32>),
}

impl Condition {
    fn parse(tok: &str) -> Option<Self> {
        if tok == "#" {
            return Some(Self::Any);
        }
        if let Some(rest) = tok.strip_prefix('!') {
            return rest.parse::<i32>().ok().map(Self::NotEqual);
        }
        if let Some((lo_s, hi_s)) = tok.split_once('|') {
            let lo = if lo_s == "#" {
                None
            } else {
                Some(lo_s.parse::<i32>().ok()?)
            };
            let hi = if hi_s == "#" {
                None
            } else {
                Some(hi_s.parse::<i32>().ok()?)
            };
            return Some(Self::Range(lo, hi));
        }
        tok.parse::<i32>()
            .ok()
            .map(|v| Self::Range(Some(v), Some(v)))
    }

    const fn matches_value(self, v: i32) -> bool {
        match self {
            Self::Any => true,
            Self::NotEqual(x) => v != x,
            Self::Range(lo, hi) => {
                let ge = match lo {
                    Some(l) => v >= l,
                    None => true,
                };
                let le = match hi {
                    Some(h) => v <= h,
                    None => true,
                };
                ge && le
            }
        }
    }

    const fn matches_interval(self, min: i32, max: i32) -> bool {
        let (lo, hi) = if min <= max { (min, max) } else { (max, min) };
        match self {
            Self::Any => true,
            Self::NotEqual(x) => lo > x || hi < x,
            Self::Range(c_lo, c_hi) => {
                let ge = match c_lo {
                    Some(l) => lo >= l,
                    None => true,
                };
                let le = match c_hi {
                    Some(h) => hi <= h,
                    None => true,
                };
                ge && le
            }
        }
    }

    const fn is_exact_zero(self) -> bool {
        matches!(self, Self::Range(Some(0), Some(0)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Precision {
    UpTo(u8),
    Fixed(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatModifierOp {
    Negate,
    Double,
    NegateAndDouble,
    TimesTwenty,
    TimesOnePointFive,
    AddOne,
    SubtractOne,
    PlusTwoHundred,
    Divide { den: i32, prec: Precision },
    DivideByOneHundredAndNegate,
    DivideByTwentyThenDouble0dp,
    ScaleRatio { num: i32, den: i32, prec: Precision },
    LookupIndex,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StatModifier {
    /// 0-based stat index within the block's stat tuple.
    stat_idx: usize,
    op: StatModifierOp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StatDescRule {
    conditions: Vec<Condition>,
    format: String,
    modifiers: Vec<StatModifier>,
    is_table_only: bool,
    is_gem_quality: bool,
    has_unknown_modifier: bool,
}

#[derive(Clone, Debug, Default)]
struct StatDescBlock {
    stats: Vec<String>,
    en_rules: Vec<StatDescRule>,
    ru_rules: Vec<StatDescRule>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LangTarget {
    English,
    Russian,
    Skip,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParseState {
    TopLevel,
    ExpectStatHeader,
    ExpectRuleCount {
        block_idx: Option<usize>,
        lang: LangTarget,
    },
    ReadingRules {
        block_idx: Option<usize>,
        lang: LangTarget,
        remaining: usize,
    },
}

struct ZeroDefaultMatch {
    block_idx: usize,
    mapping: Vec<Option<usize>>,
    zero_positions: Vec<usize>,
}

/// Parsed subset of `data/statdescriptions/stat_descriptions.csd` filtered to relevant stats.
#[derive(Clone, Debug, Default)]
pub struct StatDescriptionCatalog {
    blocks: Vec<StatDescBlock>,
    /// Index from `stat_id` -> block indices in `blocks` containing that stat.
    by_stat: HashMap<String, Vec<usize>>,
    no_description: HashSet<String>,
}

impl StatDescriptionCatalog {
    /// Streams UTF-16LE (or UTF-8) bytes of `stat_descriptions.csd` line-by-line without creating
    /// a full-file UTF-8 copy, keeping only `no_description` entries and `description` blocks that
    /// intersect `needed_stats`. Skips all non-EN/non-Russian `lang "..."` sections without
    /// allocating rule objects.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn parse_filtered(raw: &[u8], needed_stats: &HashSet<&str>) -> Self {
        let mut blocks: Vec<StatDescBlock> = Vec::new();
        let mut tuple_to_block: HashMap<Vec<String>, usize> = HashMap::new();
        let mut no_description: HashSet<String> = HashSet::new();

        let mut state = ParseState::TopLevel;
        let mut current_block: Option<usize> = None;

        for_each_csd_line(raw, |line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return;
            }

            if let ParseState::ReadingRules {
                block_idx,
                lang,
                remaining,
            } = state
            {
                if let Some(b_idx) = block_idx
                    && lang != LangTarget::Skip
                {
                    let n_stats = blocks[b_idx].stats.len();
                    if let Some(rule) = parse_rule_line(trimmed, n_stats) {
                        let target_list = match lang {
                            LangTarget::English => &mut blocks[b_idx].en_rules,
                            LangTarget::Russian => &mut blocks[b_idx].ru_rules,
                            LangTarget::Skip => unreachable!(),
                        };
                        push_merged_rule(target_list, rule);
                    }
                }
                if remaining <= 1 {
                    state = ParseState::TopLevel;
                } else {
                    state = ParseState::ReadingRules {
                        block_idx,
                        lang,
                        remaining: remaining - 1,
                    };
                }
                return;
            }

            if let ParseState::ExpectRuleCount { block_idx, lang } = state {
                if let Ok(count) = trimmed.parse::<usize>() {
                    if count == 0 {
                        state = ParseState::TopLevel;
                    } else {
                        state = ParseState::ReadingRules {
                            block_idx,
                            lang,
                            remaining: count,
                        };
                    }
                    return;
                }
                // Malformed or empty rule section: fall through to normal directive handling.
                state = ParseState::TopLevel;
            }

            if state == ParseState::ExpectStatHeader {
                let mut parts = trimmed.split_ascii_whitespace();
                let count_ok = parts.next().and_then(|s| s.parse::<usize>().ok());
                if let Some(n) = count_ok
                    && n > 0
                {
                    let mut intersects = false;
                    let mut stat_count = 0usize;
                    for tok in trimmed.split_ascii_whitespace().skip(1) {
                        stat_count += 1;
                        if needed_stats.contains(tok) {
                            intersects = true;
                        }
                    }
                    if intersects && stat_count == n {
                        let stat_vec: Vec<String> = trimmed
                            .split_ascii_whitespace()
                            .skip(1)
                            .map(str::to_owned)
                            .collect();
                        let b_idx = if let Some(&existing) = tuple_to_block.get(&stat_vec) {
                            existing
                        } else {
                            let idx = blocks.len();
                            tuple_to_block.insert(stat_vec.clone(), idx);
                            blocks.push(StatDescBlock {
                                stats: stat_vec,
                                en_rules: Vec::new(),
                                ru_rules: Vec::new(),
                            });
                            idx
                        };
                        current_block = Some(b_idx);
                        state = ParseState::ExpectRuleCount {
                            block_idx: Some(b_idx),
                            lang: LangTarget::English,
                        };
                    } else {
                        current_block = None;
                        state = ParseState::ExpectRuleCount {
                            block_idx: None,
                            lang: LangTarget::Skip,
                        };
                    }
                    return;
                }
                current_block = None;
                state = ParseState::TopLevel;
            }

            // Top-level directives.
            if let Some(rest) = trimmed.strip_prefix("lang ") {
                let lang_name = extract_first_quoted(rest.trim()).unwrap_or("");
                let lang = if current_block.is_some() && lang_name == "Russian" {
                    LangTarget::Russian
                } else {
                    LangTarget::Skip
                };
                state = ParseState::ExpectRuleCount {
                    block_idx: current_block,
                    lang,
                };
                return;
            }

            if trimmed == "description" || trimmed.starts_with("description ") {
                current_block = None;
                state = ParseState::ExpectStatHeader;
                return;
            }

            if let Some(rest) = trimmed.strip_prefix("no_description ") {
                current_block = None;
                let stat_id = rest.trim();
                if needed_stats.contains(stat_id) {
                    no_description.insert(stat_id.to_owned());
                }
                state = ParseState::TopLevel;
                return;
            }

            // Ignore `include "..."` or other non-description directives.
            current_block = None;
            state = ParseState::TopLevel;
        });

        let mut by_stat: HashMap<String, Vec<usize>> = HashMap::new();
        for (idx, block) in blocks.iter().enumerate() {
            for stat in &block.stats {
                by_stat.entry(stat.clone()).or_default().push(idx);
            }
        }

        Self {
            blocks,
            by_stat,
            no_description,
        }
    }

    /// Formats a single [`ModRecord`] into [`ModDisplayInfo`], returning `None` if none of its
    /// stats matched any parsed `.csd` block.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub fn format_mod(&self, mod_record: &ModRecord) -> Option<ModDisplayInfo> {
        if mod_record.stats.is_empty() {
            return None;
        }

        let n_mod_stats = mod_record.stats.len();
        let mut consumed = vec![false; n_mod_stats];
        let mut parts: Vec<FormattedPart> = Vec::new();
        let mut transforms_by_mod_idx: Vec<Option<StatDisplayTransform>> = vec![None; n_mod_stats];
        let mut any_fallback = false;

        // Pass 1: Greedy multi-stat exact matches (all block stats present on the mod, largest arity first).
        let mut rejected_multi: HashSet<usize> = HashSet::new();
        loop {
            let best =
                self.find_best_full_multi_match(&mod_record.stats, &consumed, &rejected_multi);
            let Some((block_idx, stat_mapping)) = best else {
                break;
            };
            let block = &self.blocks[block_idx];
            let bounds: Vec<(i32, i32)> = stat_mapping
                .iter()
                .map(|&m_idx| (mod_record.stats[m_idx].min, mod_record.stats[m_idx].max))
                .collect();
            if let Some(rendered) = format_block_for_bounds(block, &bounds, &[]) {
                for &m_idx in &stat_mapping {
                    consumed[m_idx] = true;
                }
                for (b_pos, &m_idx) in stat_mapping.iter().enumerate() {
                    if let Some(tr) = rendered.transforms.get(b_pos) {
                        transforms_by_mod_idx[m_idx] = Some(tr.clone());
                    }
                }
                any_fallback |= rendered.is_fallback;
                parts.push(rendered.part);
            } else {
                rejected_multi.insert(block_idx);
            }
        }

        // Pass 2: Remaining unmatched stats in mod order — prefer exact 1-stat blocks first, then
        // multi-stat blocks with zero-defaulted service flags (e.g. `local_weapon_no_physical_damage`).
        for m_idx in 0..n_mod_stats {
            if consumed[m_idx] {
                continue;
            }
            let st = &mod_record.stats[m_idx];
            if self.no_description.contains(&st.stat_id) {
                consumed[m_idx] = true;
                continue;
            }

            // 2a: Exact 1-stat block match.
            if let Some(block_idx) = self.find_single_stat_block(&st.stat_id) {
                let block = &self.blocks[block_idx];
                if let Some(rendered) = format_block_for_bounds(block, &[(st.min, st.max)], &[]) {
                    consumed[m_idx] = true;
                    if let Some(tr) = rendered.transforms.into_iter().next() {
                        transforms_by_mod_idx[m_idx] = Some(tr);
                    }
                    any_fallback |= rendered.is_fallback;
                    parts.push(rendered.part);
                    continue;
                }
            }

            // 2b: Multi-stat block where missing stats are strictly zero-defaultable service flags.
            if let Some(ZeroDefaultMatch {
                block_idx,
                mapping,
                zero_positions,
            }) = self.find_zero_default_service_match(&mod_record.stats, &consumed, m_idx)
            {
                let block = &self.blocks[block_idx];
                let bounds: Vec<(i32, i32)> = mapping
                    .iter()
                    .map(|opt_idx| match opt_idx {
                        Some(idx) => (mod_record.stats[*idx].min, mod_record.stats[*idx].max),
                        None => (0, 0),
                    })
                    .collect();
                if let Some(rendered) = format_block_for_bounds(block, &bounds, &zero_positions) {
                    for (b_pos, opt_idx) in mapping.iter().enumerate() {
                        if let Some(idx) = *opt_idx {
                            consumed[idx] = true;
                            if let Some(tr) = rendered.transforms.get(b_pos) {
                                transforms_by_mod_idx[idx] = Some(tr.clone());
                            }
                        }
                    }
                    any_fallback |= rendered.is_fallback;
                    parts.push(rendered.part);
                }
            }
        }

        if parts.is_empty() {
            return None;
        }

        // Preserve original mod stat order for `stats_display`, marking hidden (`no_description`)
        // or unrendered service-flag stats with `is_flag: true` so callers skip them cleanly.
        let mut stats_display = Vec::with_capacity(n_mod_stats);
        for (m_idx, st) in mod_record.stats.iter().enumerate() {
            if self.no_description.contains(&st.stat_id) {
                stats_display.push(StatDisplayTransform {
                    stat_id: st.stat_id.clone(),
                    is_flag: true,
                    ..StatDisplayTransform::default()
                });
                continue;
            }
            if let Some(tr) = transforms_by_mod_idx[m_idx].take() {
                stats_display.push(tr);
            } else {
                stats_display.push(StatDisplayTransform {
                    stat_id: st.stat_id.clone(),
                    is_flag: true,
                    ..StatDisplayTransform::default()
                });
            }
        }

        let template_en = join_non_empty(parts.iter().map(|p| p.template_en.as_str()), " / ");
        let template_ru = join_non_empty(parts.iter().map(|p| p.template_ru.as_str()), " / ");
        let text_en = join_non_empty(parts.iter().map(|p| p.text_en.as_str()), " / ");
        let text_ru = join_non_empty(parts.iter().map(|p| p.text_ru.as_str()), " / ");
        let roll_summary = join_non_empty(parts.iter().map(|p| p.roll_summary.as_str()), " / ");

        Some(ModDisplayInfo {
            template_en,
            template_ru,
            text_en,
            text_ru,
            roll_summary,
            stats_display,
            is_fallback: any_fallback,
        })
    }

    /// Builds a `mod_id -> ModDisplayInfo` map for all mods in `mods` that match at least one
    /// `.csd` rule.
    #[must_use]
    pub fn build_mod_descriptions(&self, mods: &[ModRecord]) -> BTreeMap<String, ModDisplayInfo> {
        let mut out = BTreeMap::new();
        for m in mods {
            if let Some(info) = self.format_mod(m) {
                out.insert(m.id.clone(), info);
            }
        }
        out
    }

    /// Convenience entrypoint: parses `raw` filtered to the stats referenced by `mods` and builds
    /// the complete `mod_id -> ModDisplayInfo` map.
    #[must_use]
    pub fn parse_and_build_for_mods(
        raw: &[u8],
        mods: &[ModRecord],
    ) -> BTreeMap<String, ModDisplayInfo> {
        let needed: HashSet<&str> = mods
            .iter()
            .flat_map(|m| m.stats.iter().map(|s| s.stat_id.as_str()))
            .collect();
        if needed.is_empty() {
            return BTreeMap::new();
        }
        let catalog = Self::parse_filtered(raw, &needed);
        catalog.build_mod_descriptions(mods)
    }

    fn find_single_stat_block(&self, stat_id: &str) -> Option<usize> {
        self.by_stat
            .get(stat_id)?
            .iter()
            .copied()
            .find(|&b_idx| self.blocks[b_idx].stats.len() == 1)
    }

    fn find_best_full_multi_match(
        &self,
        mod_stats: &[ModStatBound],
        consumed: &[bool],
        rejected_blocks: &HashSet<usize>,
    ) -> Option<(usize, Vec<usize>)> {
        let mut best: Option<(usize, usize, Vec<usize>)> = None;
        let mut seen_blocks: HashSet<usize> = HashSet::new();

        for (m_idx, st) in mod_stats.iter().enumerate() {
            if consumed[m_idx] {
                continue;
            }
            let Some(candidates) = self.by_stat.get(&st.stat_id) else {
                continue;
            };
            for &b_idx in candidates {
                if rejected_blocks.contains(&b_idx) || !seen_blocks.insert(b_idx) {
                    continue;
                }
                let block = &self.blocks[b_idx];
                let arity = block.stats.len();
                if arity < 2 {
                    continue;
                }
                if let Some((best_arity, _, _)) = best
                    && arity <= best_arity
                {
                    continue;
                }
                // Check whether every stat in `block.stats` is present and unconsumed in `mod_stats`.
                let mut mapping = Vec::with_capacity(arity);
                let mut used_local = vec![false; mod_stats.len()];
                let mut all_found = true;
                for b_stat in &block.stats {
                    if let Some(pos) = mod_stats.iter().enumerate().position(|(idx, ms)| {
                        !consumed[idx] && !used_local[idx] && ms.stat_id == *b_stat
                    }) {
                        used_local[pos] = true;
                        mapping.push(pos);
                    } else {
                        all_found = false;
                        break;
                    }
                }
                if all_found {
                    best = Some((arity, b_idx, mapping));
                }
            }
        }
        best.map(|(_, b_idx, mapping)| (b_idx, mapping))
    }

    fn find_zero_default_service_match(
        &self,
        mod_stats: &[ModStatBound],
        consumed: &[bool],
        anchor_m_idx: usize,
    ) -> Option<ZeroDefaultMatch> {
        let anchor_stat = &mod_stats[anchor_m_idx].stat_id;
        let candidates = self.by_stat.get(anchor_stat)?;
        let mut best: Option<(usize, ZeroDefaultMatch)> = None;

        for &b_idx in candidates {
            let block = &self.blocks[b_idx];
            if block.stats.len() < 2 {
                continue;
            }
            let mut mapping: Vec<Option<usize>> = Vec::with_capacity(block.stats.len());
            let mut zero_positions: Vec<usize> = Vec::new();
            let mut used_local = vec![false; mod_stats.len()];
            let mut present_count = 0usize;
            let mut valid = true;

            for (b_pos, b_stat) in block.stats.iter().enumerate() {
                if let Some(pos) = mod_stats.iter().enumerate().position(|(idx, ms)| {
                    !consumed[idx] && !used_local[idx] && ms.stat_id == *b_stat
                }) {
                    used_local[pos] = true;
                    mapping.push(Some(pos));
                    present_count += 1;
                } else if can_zero_default_missing_stat(block, b_pos, b_stat) {
                    mapping.push(None);
                    zero_positions.push(b_pos);
                } else {
                    valid = false;
                    break;
                }
            }

            if valid && present_count > 0 && !zero_positions.is_empty() {
                let better = match &best {
                    None => true,
                    Some((best_present, prev)) => {
                        present_count > *best_present
                            || (present_count == *best_present
                                && zero_positions.len() < prev.zero_positions.len())
                    }
                };
                if better {
                    best = Some((
                        present_count,
                        ZeroDefaultMatch {
                            block_idx: b_idx,
                            mapping,
                            zero_positions,
                        },
                    ));
                }
            }
        }

        best.map(|(_, matched)| matched)
    }
}

/// Returns `true` ONLY when a missing stat in a multi-stat `.csd` block is a legitimate
/// zero-defaulted service/boolean flag (such as `local_weapon_no_physical_damage`, `always_freeze`,
/// or `quality_display_*_is_gem`), NEVER a missing value stat like `maximum_*_damage` or
/// `*_maximum_stacks`.
fn can_zero_default_missing_stat(block: &StatDescBlock, b_pos: usize, stat_id: &str) -> bool {
    let is_named_service_flag = stat_id.contains("_no_")
        || stat_id.starts_with("no_")
        || stat_id.ends_with("_no")
        || stat_id.starts_with("always_")
        || stat_id.starts_with("quality_display_")
        || stat_id.ends_with("_is_gem")
        || stat_id.ends_with("_is_disabled")
        || stat_id.starts_with("display_")
        || stat_id.ends_with("_flag");

    let has_zero_toggle_rule = block
        .en_rules
        .iter()
        .any(|r| r.conditions.get(b_pos).is_some_and(|c| c.is_exact_zero()))
        && block.en_rules.iter().any(|r| {
            r.conditions
                .get(b_pos)
                .is_some_and(|c| !c.matches_value(0) && !matches!(c, Condition::Any))
        });

    if !is_named_service_flag && !has_zero_toggle_rule {
        return false;
    }

    // Never zero-default a stat that is actually formatted by a `{b_pos}` placeholder in the rules
    // that match `0` at `b_pos`.
    block.en_rules.iter().any(|r| {
        !r.is_table_only
            && r.conditions.get(b_pos).is_some_and(|c| c.matches_value(0))
            && !format_references_stat(&r.format, b_pos)
    })
}

struct FormattedPart {
    template_en: String,
    template_ru: String,
    text_en: String,
    text_ru: String,
    roll_summary: String,
}

struct RenderedBlock {
    part: FormattedPart,
    transforms: Vec<StatDisplayTransform>,
    is_fallback: bool,
}

fn format_block_for_bounds(
    block: &StatDescBlock,
    bounds: &[(i32, i32)],
    zero_positions: &[usize],
) -> Option<RenderedBlock> {
    let en_rule = select_rule(&block.en_rules, bounds, zero_positions)?;
    let ru_rule = select_rule(&block.ru_rules, bounds, zero_positions);

    let is_fallback =
        en_rule.has_unknown_modifier || ru_rule.is_some_and(|r| r.has_unknown_modifier);

    let (template_en, text_en, transforms, roll_summary) =
        render_en_rule(block, en_rule, bounds, zero_positions, is_fallback);

    let (template_ru, text_ru) = if let Some(rr) = ru_rule {
        render_ru_rule(rr, bounds, is_fallback)
    } else {
        (template_en.clone(), text_en.clone())
    };

    Some(RenderedBlock {
        part: FormattedPart {
            template_en,
            template_ru,
            text_en,
            text_ru,
            roll_summary,
        },
        transforms,
        is_fallback,
    })
}

fn select_rule<'a>(
    rules: &'a [StatDescRule],
    bounds: &[(i32, i32)],
    zero_positions: &[usize],
) -> Option<&'a StatDescRule> {
    let matches_zero_safety = |r: &StatDescRule| -> bool {
        zero_positions
            .iter()
            .all(|&pos| !format_references_stat(&r.format, pos))
    };

    // Pass 1: Non-table/non-gem_quality rules where full [min, max] interval matches every condition.
    if let Some(r) = rules.iter().find(|r| {
        !r.is_table_only
            && !r.is_gem_quality
            && matches_zero_safety(r)
            && rule_matches_interval(r, bounds)
    }) {
        return Some(r);
    }

    // Pass 2: Non-table/non-gem_quality rules where representative endpoint (max if non-zero else min)
    // matches (handles ranges straddling singular/plural thresholds like 1..2 vs `1` / `2|#`).
    if let Some(r) = rules.iter().find(|r| {
        !r.is_table_only
            && !r.is_gem_quality
            && matches_zero_safety(r)
            && rule_matches_representative(r, bounds)
    }) {
        return Some(r);
    }

    // Pass 3: Fall back to gem_quality rules (still avoiding table_only `@` format).
    rules.iter().find(|r| {
        !r.is_table_only
            && matches_zero_safety(r)
            && (rule_matches_interval(r, bounds) || rule_matches_representative(r, bounds))
    })
}

fn rule_matches_interval(rule: &StatDescRule, bounds: &[(i32, i32)]) -> bool {
    rule.conditions.len() == bounds.len()
        && rule
            .conditions
            .iter()
            .zip(bounds)
            .all(|(cond, &(min, max))| cond.matches_interval(min, max))
}

fn rule_matches_representative(rule: &StatDescRule, bounds: &[(i32, i32)]) -> bool {
    rule.conditions.len() == bounds.len()
        && rule
            .conditions
            .iter()
            .zip(bounds)
            .all(|(cond, &(min, max))| {
                let rep = if max != 0 { max } else { min };
                cond.matches_value(rep)
            })
}

#[derive(Clone, Copy, Debug)]
struct EffectiveStatTransform {
    scale_num: i32,
    scale_den: i32,
    offset: i32,
    negated: bool,
    prec: Precision,
    is_lookup: bool,
    div_20_then_double: bool,
}

impl Default for EffectiveStatTransform {
    fn default() -> Self {
        Self {
            scale_num: 1,
            scale_den: 1,
            offset: 0,
            negated: false,
            prec: Precision::UpTo(2),
            is_lookup: false,
            div_20_then_double: false,
        }
    }
}

impl EffectiveStatTransform {
    fn from_modifiers(modifiers: &[StatModifier], stat_idx: usize) -> Self {
        let mut t = Self::default();
        for m in modifiers {
            if m.stat_idx != stat_idx {
                continue;
            }
            match m.op {
                StatModifierOp::Negate => t.negated = !t.negated,
                StatModifierOp::Double => t.scale_num = t.scale_num.saturating_mul(2),
                StatModifierOp::NegateAndDouble => {
                    t.negated = !t.negated;
                    t.scale_num = t.scale_num.saturating_mul(2);
                }
                StatModifierOp::TimesTwenty => t.scale_num = t.scale_num.saturating_mul(20),
                StatModifierOp::TimesOnePointFive => {
                    t.scale_num = t.scale_num.saturating_mul(3);
                    t.scale_den = t.scale_den.saturating_mul(2);
                }
                StatModifierOp::AddOne => t.offset = t.offset.saturating_add(1),
                StatModifierOp::SubtractOne => t.offset = t.offset.saturating_sub(1),
                StatModifierOp::PlusTwoHundred => t.offset = t.offset.saturating_add(200),
                StatModifierOp::Divide { den, prec } => {
                    t.scale_den = t.scale_den.saturating_mul(den);
                    t.prec = prec;
                }
                StatModifierOp::DivideByOneHundredAndNegate => {
                    t.scale_den = t.scale_den.saturating_mul(100);
                    t.negated = !t.negated;
                    t.prec = Precision::UpTo(2);
                }
                StatModifierOp::DivideByTwentyThenDouble0dp => {
                    t.scale_num = t.scale_num.saturating_mul(2);
                    t.scale_den = t.scale_den.saturating_mul(20);
                    t.prec = Precision::Fixed(0);
                    t.div_20_then_double = true;
                }
                StatModifierOp::ScaleRatio { num, den, prec } => {
                    t.scale_num = t.scale_num.saturating_mul(num);
                    t.scale_den = t.scale_den.saturating_mul(den);
                    t.prec = prec;
                }
                StatModifierOp::LookupIndex => {
                    t.is_lookup = true;
                }
            }
        }
        t
    }

    fn apply(self, raw: i32) -> f64 {
        let mut val = if self.div_20_then_double {
            f64::from((raw / 20) * 2)
        } else {
            f64::from(raw) * f64::from(self.scale_num) / f64::from(self.scale_den)
        };
        if self.negated {
            val = -val;
        }
        val += f64::from(self.offset);
        if val == 0.0 { 0.0 } else { val }
    }

    fn divisor(self) -> f64 {
        if self.scale_num == 0 {
            1.0
        } else {
            f64::from(self.scale_den) / f64::from(self.scale_num)
        }
    }
}

fn render_en_rule(
    block: &StatDescBlock,
    rule: &StatDescRule,
    bounds: &[(i32, i32)],
    zero_positions: &[usize],
    is_fallback: bool,
) -> (String, String, Vec<StatDisplayTransform>, String) {
    let n = block.stats.len();
    let eff: Vec<EffectiveStatTransform> = (0..n)
        .map(|i| EffectiveStatTransform::from_modifiers(&rule.modifiers, i))
        .collect();

    let (raw_template, raw_text, stat_meta) =
        render_format_string(&rule.format, bounds, &eff, is_fallback);

    let template_en = normalize_display_text(&strip_link_markup(&raw_template));
    let text_en = normalize_display_text(&strip_link_markup(&raw_text));

    let mut transforms = Vec::with_capacity(n);
    let mut roll_pieces: Vec<(usize, String)> = Vec::new();
    for i in 0..n {
        let meta = stat_meta.get(i).copied().unwrap_or_default();
        let is_flag = is_fallback || eff[i].is_lookup || !meta.referenced;
        let unit = meta.unit.to_owned();

        transforms.push(StatDisplayTransform {
            stat_id: block.stats[i].clone(),
            scale_num: eff[i].scale_num,
            scale_den: eff[i].scale_den,
            offset: eff[i].offset,
            divisor: eff[i].divisor(),
            negated: eff[i].negated,
            unit: unit.clone(),
            is_flag,
        });

        if !is_flag && !zero_positions.contains(&i) {
            let (raw_min, raw_max) = bounds[i];
            let mut piece = format_range_value(raw_min, raw_max, eff[i], meta.has_plus);
            if !unit.is_empty() {
                piece.push_str(&unit);
            }
            roll_pieces.push((i, piece));
        }
    }

    let roll_summary = if roll_pieces.len() == 2
        && is_min_max_stat_pair(
            &block.stats[roll_pieces[0].0],
            &block.stats[roll_pieces[1].0],
        ) {
        format!("{} → {}", roll_pieces[0].1, roll_pieces[1].1)
    } else {
        join_non_empty(roll_pieces.iter().map(|(_, s)| s.as_str()), " / ")
    };

    (template_en, text_en, transforms, roll_summary)
}

fn render_ru_rule(
    rule: &StatDescRule,
    bounds: &[(i32, i32)],
    is_fallback: bool,
) -> (String, String) {
    let eff: Vec<EffectiveStatTransform> = (0..bounds.len())
        .map(|i| EffectiveStatTransform::from_modifiers(&rule.modifiers, i))
        .collect();
    let (raw_template, raw_text, _) = render_format_string(&rule.format, bounds, &eff, is_fallback);
    let clean_tpl = clean_ggg_ru_text(&strip_link_markup(&raw_template));
    let clean_txt = clean_ggg_ru_text(&strip_link_markup(&raw_text));
    (
        normalize_display_text(&clean_tpl),
        normalize_display_text(&clean_txt),
    )
}

#[derive(Clone, Copy, Debug, Default)]
struct PlaceholderStatMeta {
    referenced: bool,
    has_plus: bool,
    unit: &'static str,
}

fn render_format_string(
    fmt: &str,
    bounds: &[(i32, i32)],
    eff: &[EffectiveStatTransform],
    is_fallback: bool,
) -> (String, String, Vec<PlaceholderStatMeta>) {
    let mut tpl = String::with_capacity(fmt.len());
    let mut txt = String::with_capacity(fmt.len() + 16);
    let mut meta = vec![PlaceholderStatMeta::default(); bounds.len()];
    let mut next_implicit_idx = 0usize;

    let bytes = fmt.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'{'
            && let Some(rel_end) = fmt[i + 1..].find('}')
        {
            let spec = &fmt[i + 1..i + 1 + rel_end];
            if let Some(ph) = parse_placeholder(spec, next_implicit_idx) {
                if spec.is_empty() || spec.starts_with(':') {
                    next_implicit_idx += 1;
                }
                let after = &fmt[i + 2 + rel_end..];
                let prev_is_plus = fmt[..i].ends_with('+');

                if ph.stat_idx < bounds.len() {
                    let entry = &mut meta[ph.stat_idx];
                    entry.referenced = true;
                    entry.has_plus = entry.has_plus || ph.force_plus || prev_is_plus;
                    if entry.unit.is_empty() {
                        entry.unit = detect_unit(ph.append_percent, after);
                    }

                    // Template output (`+#`, `+#%`, `#`, `#%`).
                    if ph.force_plus && !prev_is_plus {
                        tpl.push('+');
                    }
                    tpl.push('#');
                    if ph.append_percent {
                        tpl.push('%');
                    }

                    // Value text output.
                    if is_fallback || eff[ph.stat_idx].is_lookup {
                        if ph.force_plus && !prev_is_plus {
                            txt.push('+');
                        }
                        txt.push('#');
                        if ph.append_percent {
                            txt.push('%');
                        }
                    } else {
                        let (raw_min, raw_max) = bounds[ph.stat_idx];
                        let formatted = format_range_value(
                            raw_min,
                            raw_max,
                            eff[ph.stat_idx],
                            ph.force_plus && !prev_is_plus,
                        );
                        txt.push_str(&formatted);
                        if ph.append_percent {
                            txt.push('%');
                        }
                    }
                } else {
                    tpl.push('#');
                    txt.push('#');
                }
                i += rel_end + 2;
                continue;
            }
        }
        let ch = fmt[i..].chars().next().unwrap_or(' ');
        tpl.push(ch);
        txt.push(ch);
        i += ch.len_utf8();
    }

    (tpl, txt, meta)
}

#[derive(Clone, Copy, Debug)]
struct ParsedPlaceholder {
    stat_idx: usize,
    force_plus: bool,
    append_percent: bool,
}

fn parse_placeholder(spec: &str, implicit_idx: usize) -> Option<ParsedPlaceholder> {
    let (idx_part, fmt_part) = match spec.split_once(':') {
        Some((a, b)) => (a, b),
        None => (spec, ""),
    };
    let stat_idx = if idx_part.is_empty() {
        implicit_idx
    } else {
        idx_part.parse::<usize>().ok()?
    };
    let force_plus = fmt_part.contains('+');
    let append_percent = fmt_part.contains('%');
    // Validate remaining format chars so stray `{foo}` isn't treated as a placeholder.
    if !fmt_part
        .bytes()
        .all(|b| matches!(b, b'+' | b'-' | b'd' | b'%' | b'f' | b'.' | b'0'..=b'9'))
    {
        return None;
    }
    Some(ParsedPlaceholder {
        stat_idx,
        force_plus,
        append_percent,
    })
}

fn format_references_stat(fmt: &str, target_idx: usize) -> bool {
    let mut next_implicit = 0usize;
    let bytes = fmt.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'{'
            && let Some(rel_end) = fmt[i + 1..].find('}')
        {
            let spec = &fmt[i + 1..i + 1 + rel_end];
            if let Some(ph) = parse_placeholder(spec, next_implicit) {
                if spec.is_empty() || spec.starts_with(':') {
                    next_implicit += 1;
                }
                if ph.stat_idx == target_idx {
                    return true;
                }
                i += rel_end + 2;
                continue;
            }
        }
        i += 1;
    }
    false
}

fn detect_unit(append_percent: bool, after: &str) -> &'static str {
    if append_percent || after.starts_with('%') {
        return "%";
    }
    if after.starts_with(" second")
        || after.starts_with("s ")
        || after == "s"
        || after.starts_with("s,")
        || after.starts_with("s.")
    {
        return "s";
    }
    if after.starts_with(" metre")
        || after.starts_with(" meter")
        || after.starts_with("m ")
        || after == "m"
    {
        return "m";
    }
    ""
}

fn format_range_value(
    raw_min: i32,
    raw_max: i32,
    eff: EffectiveStatTransform,
    force_plus: bool,
) -> String {
    let v1 = eff.apply(raw_min);
    let v2 = eff.apply(raw_max);
    let (lo, hi) = if v1 <= v2 { (v1, v2) } else { (v2, v1) };
    let lo_s = format_number(lo, eff.prec);
    let hi_s = format_number(hi, eff.prec);

    if lo_s == hi_s {
        if force_plus && lo > 0.0 {
            format!("+{lo_s}")
        } else {
            lo_s
        }
    } else if force_plus {
        if lo >= 0.0 {
            format!("+{lo_s}–{hi_s}")
        } else if hi > 0.0 {
            format!("{lo_s}–+{hi_s}")
        } else {
            format!("{lo_s}–{hi_s}")
        }
    } else {
        format!("{lo_s}–{hi_s}")
    }
}

fn format_number(val: f64, prec: Precision) -> String {
    let clean = if val.abs() < 1e-9 { 0.0 } else { val };
    match prec {
        Precision::Fixed(0) => {
            let rounded = clean.round();
            let zeroed = if rounded.abs() < 0.5 { 0.0 } else { rounded };
            format!("{zeroed:.0}")
        }
        Precision::Fixed(dp) => {
            let mut s = String::new();
            let _ = write!(s, "{clean:.*}", usize::from(dp));
            if s == "-0" || s == "-0.0" || s == "-0.00" {
                s.remove(0);
            }
            s
        }
        Precision::UpTo(max_dp) => {
            let mut s = String::new();
            let _ = write!(s, "{clean:.*}", usize::from(max_dp));
            if s.contains('.') {
                while s.ends_with('0') {
                    s.pop();
                }
                if s.ends_with('.') {
                    s.pop();
                }
            }
            if s == "-0" {
                return "0".to_owned();
            }
            s
        }
    }
}

fn is_min_max_stat_pair(s0: &str, s1: &str) -> bool {
    s0.contains("minimum") && s1.contains("maximum")
}

/// Strips `PoE` 2 inline link markup (`[Key|Display Text]` -> `Display Text`, `[Key]` -> `Key`).
#[must_use]
pub fn strip_link_markup(input: &str) -> String {
    if !input.contains('[') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find(']') else {
            out.push('[');
            rest = after_open;
            continue;
        };
        let inner = &after_open[..close];
        if let Some((_, display)) = inner.split_once('|') {
            out.push_str(display);
        } else {
            out.push_str(inner);
        }
        rest = &after_open[close + 1..];
    }
    out.push_str(rest);
    out
}

fn normalize_display_text(input: &str) -> String {
    let mut segments: Vec<String> = Vec::new();
    for raw_seg in input.split('\n') {
        let mut clean = String::with_capacity(raw_seg.len());
        let mut prev_space = false;
        for ch in raw_seg.trim().chars() {
            if ch.is_whitespace() {
                if !prev_space {
                    clean.push(' ');
                    prev_space = true;
                }
            } else {
                clean.push(ch);
                prev_space = false;
            }
        }
        if !clean.is_empty() {
            segments.push(clean);
        }
    }
    segments.join(" / ")
}

fn join_non_empty<'a>(iter: impl Iterator<Item = &'a str>, sep: &str) -> String {
    let mut out = String::new();
    for s in iter {
        if s.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push_str(sep);
        }
        out.push_str(s);
    }
    out
}

fn push_merged_rule(list: &mut Vec<StatDescRule>, incoming: StatDescRule) {
    // Deduplicate duplicate `.csd` blocks while preserving rule order.
    let duplicate = list.iter().any(|existing| {
        existing.conditions == incoming.conditions
            && existing.is_table_only == incoming.is_table_only
            && existing.is_gem_quality == incoming.is_gem_quality
    });
    if !duplicate {
        list.push(incoming);
    }
}

fn parse_rule_line(line: &str, n_stats: usize) -> Option<StatDescRule> {
    let open_q = line.find('"')?;
    let before = line[..open_q].trim();

    let mut is_table_only = false;
    let mut is_gem_quality = false;
    let mut conditions = Vec::with_capacity(n_stats);
    for tok in before.split_ascii_whitespace() {
        match tok {
            "table_only" => is_table_only = true,
            "gem_quality" => is_gem_quality = true,
            _ => {
                conditions.push(Condition::parse(tok)?);
            }
        }
    }
    if conditions.len() != n_stats {
        return None;
    }

    let (format, after) = parse_quoted_string(&line[open_q + 1..])?;
    let (modifiers, has_unknown_modifier) = parse_rule_modifiers(after.trim(), n_stats);

    Some(StatDescRule {
        conditions,
        format,
        modifiers,
        is_table_only,
        is_gem_quality,
        has_unknown_modifier,
    })
}

fn parse_quoted_string(after_open_quote: &str) -> Option<(String, &str)> {
    let mut out = String::with_capacity(after_open_quote.len().min(128));
    let mut chars = after_open_quote.char_indices();
    while let Some((idx, ch)) = chars.next() {
        if ch == '\\' {
            if let Some((_, esc)) = chars.next() {
                match esc {
                    'n' => out.push('\n'),
                    'r' => {}
                    't' => out.push('\t'),
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
            }
            continue;
        }
        if ch == '"' {
            return Some((out, &after_open_quote[idx + 1..]));
        }
        out.push(ch);
    }
    None
}

fn parse_rule_modifiers(after: &str, n_stats: usize) -> (Vec<StatModifier>, bool) {
    if after.is_empty() {
        return (Vec::new(), false);
    }
    let toks: Vec<&str> = after.split_ascii_whitespace().collect();
    let mut modifiers = Vec::new();
    let mut has_unknown = false;
    let mut i = 0usize;

    while i < toks.len() {
        let tok = toks[i];
        i += 1;

        // Non-transform metadata tokens.
        match tok {
            "canonical_line" | "no_text" => continue,
            "canonical_stat" | "reminderstring" => {
                if i < toks.len() {
                    i += 1;
                }
                continue;
            }
            _ => {}
        }

        if let Some(op) = classify_modifier_op(tok) {
            let stat_idx_1based = toks
                .get(i)
                .and_then(|s| s.parse::<usize>().ok())
                .inspect(|_| {
                    i += 1;
                })
                .unwrap_or(1);
            if stat_idx_1based >= 1 && stat_idx_1based <= n_stats {
                modifiers.push(StatModifier {
                    stat_idx: stat_idx_1based - 1,
                    op,
                });
            }
        } else {
            // Unknown numeric/value modifier: explicitly flag fallback and consume optional index arg.
            has_unknown = true;
            if toks.get(i).and_then(|s| s.parse::<usize>().ok()).is_some() {
                i += 1;
            }
        }
    }

    (modifiers, has_unknown)
}

#[allow(clippy::too_many_lines)]
fn classify_modifier_op(tok: &str) -> Option<StatModifierOp> {
    Some(match tok {
        "negate" => StatModifierOp::Negate,
        "double" => StatModifierOp::Double,
        "negate_and_double" => StatModifierOp::NegateAndDouble,
        "times_twenty" => StatModifierOp::TimesTwenty,
        "times_one_point_five" => StatModifierOp::TimesOnePointFive,
        "add_one" => StatModifierOp::AddOne,
        "subtract_one" => StatModifierOp::SubtractOne,
        "plus_two_hundred" => StatModifierOp::PlusTwoHundred,
        "divide_by_two_0dp" => StatModifierOp::Divide {
            den: 2,
            prec: Precision::Fixed(0),
        },
        "divide_by_three" => StatModifierOp::Divide {
            den: 3,
            prec: Precision::UpTo(2),
        },
        "divide_by_four" => StatModifierOp::Divide {
            den: 4,
            prec: Precision::UpTo(2),
        },
        "divide_by_five" | "old_leech_percent" => StatModifierOp::Divide {
            den: 5,
            prec: Precision::UpTo(2),
        },
        "divide_by_six" => StatModifierOp::Divide {
            den: 6,
            prec: Precision::UpTo(2),
        },
        "divide_by_ten"
        | "divide_by_ten_1dp_if_required"
        | "deciseconds_to_seconds"
        | "locations_to_metres" => StatModifierOp::Divide {
            den: 10,
            prec: Precision::UpTo(1),
        },
        "divide_by_ten_0dp" => StatModifierOp::Divide {
            den: 10,
            prec: Precision::Fixed(0),
        },
        "divide_by_ten_1dp" => StatModifierOp::Divide {
            den: 10,
            prec: Precision::Fixed(1),
        },
        "divide_by_fifteen_0dp" => StatModifierOp::Divide {
            den: 15,
            prec: Precision::Fixed(0),
        },
        "divide_by_twenty" => StatModifierOp::Divide {
            den: 20,
            prec: Precision::UpTo(2),
        },
        "divide_by_twenty_then_double_0dp" => StatModifierOp::DivideByTwentyThenDouble0dp,
        "divide_by_fifty" => StatModifierOp::Divide {
            den: 50,
            prec: Precision::UpTo(2),
        },
        "divide_by_one_hundred" | "divide_by_one_hundred_2dp_if_required" => {
            StatModifierOp::Divide {
                den: 100,
                prec: Precision::UpTo(2),
            }
        }
        "divide_by_one_hundred_0dp" => StatModifierOp::Divide {
            den: 100,
            prec: Precision::Fixed(0),
        },
        "divide_by_one_hundred_1dp" => StatModifierOp::Divide {
            den: 100,
            prec: Precision::Fixed(1),
        },
        "divide_by_one_hundred_2dp" => StatModifierOp::Divide {
            den: 100,
            prec: Precision::Fixed(2),
        },
        "divide_by_one_hundred_and_negate" => StatModifierOp::DivideByOneHundredAndNegate,
        "divide_by_one_thousand"
        | "milliseconds_to_seconds"
        | "milliseconds_to_seconds_2dp_if_required" => StatModifierOp::Divide {
            den: 1000,
            prec: Precision::UpTo(2),
        },
        "milliseconds_to_seconds_0dp" => StatModifierOp::Divide {
            den: 1000,
            prec: Precision::Fixed(0),
        },
        "milliseconds_to_seconds_1dp" => StatModifierOp::Divide {
            den: 1000,
            prec: Precision::Fixed(1),
        },
        "milliseconds_to_seconds_2dp" => StatModifierOp::Divide {
            den: 1000,
            prec: Precision::Fixed(2),
        },
        "per_minute_to_per_second" | "per_minute_to_per_second_2dp_if_required" => {
            StatModifierOp::Divide {
                den: 60,
                prec: Precision::UpTo(2),
            }
        }
        "per_minute_to_per_second_0dp" => StatModifierOp::Divide {
            den: 60,
            prec: Precision::Fixed(0),
        },
        "per_minute_to_per_second_1dp" => StatModifierOp::Divide {
            den: 60,
            prec: Precision::Fixed(1),
        },
        "per_minute_to_per_second_2dp" => StatModifierOp::Divide {
            den: 60,
            prec: Precision::Fixed(2),
        },
        "60%_of_value" => StatModifierOp::ScaleRatio {
            num: 3,
            den: 5,
            prec: Precision::UpTo(2),
        },
        "30%_of_value" => StatModifierOp::ScaleRatio {
            num: 3,
            den: 10,
            prec: Precision::UpTo(2),
        },
        "old_leech_permyriad" => StatModifierOp::Divide {
            den: 500,
            prec: Precision::UpTo(2),
        },
        "passive_hash"
        | "passive_keystone_index"
        | "headhunter_indexable_monster_mod_name"
        | "mages_legacy_index"
        | "soul_entrapment_soul_name"
        | "affliction_reward_type"
        | "conquerors_reforge_currency_hash_index"
        | "display_indexable_support"
        | "greater_affinity"
        | "medium_affinity"
        | "lesser_affinity"
        | "mod_value_to_item_class"
        | "specific_skill"
        | "tree_expansion_jewel_passive"
        | "ultimatum_wager_type_hash"
        | "indexable_skill" => StatModifierOp::LookupIndex,
        _ => return None,
    })
}

fn extract_first_quoted(s: &str) -> Option<&str> {
    let start = s.find('"')? + 1;
    let end = s[start..].find('"')?;
    Some(&s[start..start + end])
}

/// Streams UTF-16LE (with `0xFF 0xFE` BOM) or UTF-8 bytes line-by-line into `on_line`, reusing a
/// small line `String` buffer without allocating a full-file UTF-8 copy.
fn for_each_csd_line(raw: &[u8], mut on_line: impl FnMut(&str)) {
    if let Some(body) = raw.strip_prefix(&[0xFF, 0xFE]) {
        let mut line = String::with_capacity(512);
        let mut pending_hi: Option<u16> = None;
        for &chunk in body.as_chunks::<2>().0 {
            let unit = u16::from_le_bytes(chunk);
            if let Some(hi) = pending_hi.take() {
                if (0xDC00..=0xDFFF).contains(&unit) {
                    let cp =
                        0x10000 + (((u32::from(hi) - 0xD800) << 10) | (u32::from(unit) - 0xDC00));
                    line.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
                    continue;
                }
                line.push('\u{FFFD}');
            }
            if (0xD800..=0xDBFF).contains(&unit) {
                pending_hi = Some(unit);
                continue;
            }
            if unit == 0x000A {
                if line.ends_with('\r') {
                    line.pop();
                }
                on_line(&line);
                line.clear();
            } else {
                line.push(char::from_u32(u32::from(unit)).unwrap_or('\u{FFFD}'));
            }
        }
        if pending_hi.is_some() {
            line.push('\u{FFFD}');
        }
        if !line.is_empty() {
            if line.ends_with('\r') {
                line.pop();
            }
            on_line(&line);
        }
        return;
    }

    let body = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
    for slice in body.split(|&b| b == b'\n') {
        let trimmed = slice.strip_suffix(b"\r").unwrap_or(slice);
        if let Ok(s) = std::str::from_utf8(trimmed) {
            on_line(s);
        } else {
            let owned = String::from_utf8_lossy(trimmed);
            on_line(&owned);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn utf16le_with_bom(text: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(2 + text.len() * 2);
        out.extend_from_slice(&[0xFF, 0xFE]);
        for u in text.encode_utf16() {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out
    }

    fn make_mod(id: &str, stats: &[(&str, i32, i32)]) -> ModRecord {
        ModRecord {
            id: id.to_owned(),
            name_en: String::new(),
            name_ru: None,
            domain: 1,
            generation_type: 1,
            level: 1,
            families: Vec::new(),
            tags: Vec::new(),
            stats: stats
                .iter()
                .map(|&(stat_id, min, max)| ModStatBound {
                    stat_id: stat_id.to_owned(),
                    min,
                    max,
                })
                .collect(),
            spawn_weights: Vec::new(),
            is_essence_only: false,
            spawn_level_override: 0,
        }
    }

    const SAMPLE_CSD: &str = r#"
no_description hidden_internal_stat

description
	1 charm_charges_used_+%
	2
		1|# "{0}% increased [Charm] Charges used"
		#|-1 "{0}% reduced [Charm] Charges used" negate 1 canonical_line
	lang "German"
	2
		1|# "{0}% erhöhte genutzte Talisman-Ladungen"
		#|-1 "{0}% verringerte genutzte Talisman-Ladungen" negate 1
	lang "Russian"
	2
		1|# "{0}% увеличение количества используемых зарядов [Charm|оберегов]"
		#|-1 "{0}% снижение количества используемых зарядов [Charm|оберегов]" negate 1 canonical_line

description
	1 base_life_leech_from_physical_attack_damage_permyriad
	1
		1|# "[LifeLeech|Leech] {0}% of [Physical] [Attack] Damage as Life" divide_by_one_hundred 1
	lang "Russian"
	1
		1|# "{0}% [Physical|физического] урона от [Attack|атак] [LifeLeech|похищается] в виде здоровья" divide_by_one_hundred 1

description
	2 attack_minimum_added_lightning_damage attack_maximum_added_lightning_damage
	1
		# # "Adds {0} to {1} [Lightning] damage to [Attack|Attacks]"
	lang "Russian"
	1
		# # "Добавляет от {0} до {1} урона молнией к [Attack|атакам]"

description
	2 local_physical_damage_+% local_weapon_no_physical_damage
	5
		# 1|# "No [Physical] Damage"
		# #|-1 "No [Physical] Damage"
		#|-100 # "No [Physical] Damage"
		1|# 0 "{0}% increased [Physical] Damage" canonical_line
		-99|-1 0 "{0}% reduced [Physical] Damage" negate 1
	lang "Russian"
	5
		# 1|# "Не наносит [Physical|физический] урон"
		# #|-1 "Не наносит [Physical|физический] урон"
		#|-100 # "Не наносит [Physical|физический] урон"
		1|# 0 "{0}% увеличение [Physical|физического] урона" canonical_line
		-99|-1 0 "{0}% уменьшение [Physical|физического] урона" negate 1

description
	1 energy_shield_recharge_rate_+%
	2
		1|# "{0}% increased [ESRechargeRate|Energy Shield Recharge Rate]"
		#|-1 "{0}% reduced [ESRechargeRate|Energy Shield Recharge Rate]" negate 1
	lang "Russian"
	2
		1|# "{0}% повышение скорости перезарядки [EnergyShield|энергетического щита]"
		#|-1 "{0}% снижение скорости перезарядки [EnergyShield|энергетического щита]" negate 1

description
	1 offering_spells_effect_+%
	2
		1|# "[Offering] Skills have {0}% increased [Buff] effect"
		#|-1 "[Offering] Skills have {0}% reduced [Buff] effect" negate 1
	lang "Russian"
	2
		1|# "{0}% усиление [Buff|эффекта] [Offering|Подношений]"
		#|-1 "{0}% ослабление [Buff|эффекта] [Offering|Подношений]" negate 1

description
	1 offering_spells_effect_+%
	2
		1|# "[Offering] Skills have {0}% increased [Buff] effect"
		#|-1 "[Offering] Skills have {0}% reduced [Buff] effect" negate 1
	lang "Russian"
	2
		1|# "{0}% усиление [Buff|эффекта] [Offering|Подношений]"
		#|-1 "{0}% ослабление [Buff|эффекта] [Offering|Подношений]" negate 1

description
	1 essence_abyss_guaranteed_pick
	1
		1|# "Bears the [MarkofAbyssalLord|Mark of the Abyssal Lord]"
	lang "Russian"
	1
		1|# "Носит [MarkofAbyssalLord|Метку Владыки Бездны]"

description
	1 self_bleed_duration_+%
	2
		1|# "{0}% increased Duration of [Bleeding] on You"
		#|-1 "{0}% reduced Duration of [Bleeding] on You" negate 1
	lang "Russian"
	2
		1|# "{0}% увеличение длительности [Bleeding|кровотечения] на вас"
		#|-1 "{0}% уменьшение длительности [Bleeding|кровотечения] на вас" negate 1

description
	1 local_historic_jewel_override_1_conquored_notable_to_passive_hash_1
	1
		# "One Conquered Notable Passive Skill becomes {0}" passive_hash 1
	lang "Russian"
	1
		# "Одно завоёванное значимое пассивное умение становится {0}" passive_hash 1

description
	1 mystery_scaled_stat
	1
		1|# "{0}% mystery effect" unknown_exotic_scale 1
	lang "Russian"
	1
		1|# "{0}% загадочный эффект" unknown_exotic_scale 1

description
	2 minimum_physical_damage_to_reflect_to_self_on_attack maximum_physical_damage_to_reflect_to_self_on_attack
	1
		# # "Reflects {0} to {1} Physical Damage to self"
	lang "Russian"
	1
		# # "Отражает от {0} до {1} физического урона себе"
"#;

    #[test]
    #[allow(clippy::too_many_lines)]
    fn parses_utf16le_and_formats_all_target_mods() {
        let raw = utf16le_with_bom(SAMPLE_CSD);
        let mods = vec![
            make_mod(
                "BeltReducedCharmChargesUsed6",
                &[("charm_charges_used_+%", -25, -23)],
            ),
            make_mod(
                "LifeLeech2",
                &[(
                    "base_life_leech_from_physical_attack_damage_permyriad",
                    600,
                    690,
                )],
            ),
            make_mod(
                "AddedLightningDamage5",
                &[
                    ("attack_minimum_added_lightning_damage", 1, 2),
                    ("attack_maximum_added_lightning_damage", 33, 40),
                ],
            ),
            make_mod(
                "LocalIncreasedPhysicalDamagePercent1",
                &[("local_physical_damage_+%", 40, 49)],
            ),
            make_mod(
                "BodyArmourImplicitEnergyShieldRate1",
                &[("energy_shield_recharge_rate_+%", 20, 25)],
            ),
            make_mod(
                "BodyArmourImplicitOfferingEffect1",
                &[("offering_spells_effect_+%", 20, 30)],
            ),
            make_mod(
                "EssenceAbyssPrefix",
                &[("essence_abyss_guaranteed_pick", 1, 1)],
            ),
            make_mod(
                "ReducedBleedDuration5",
                &[("self_bleed_duration_+%", -60, -56)],
            ),
            make_mod(
                "HistoricPassiveHash",
                &[(
                    "local_historic_jewel_override_1_conquored_notable_to_passive_hash_1",
                    12345,
                    12345,
                )],
            ),
            make_mod("MysteryScaledMod", &[("mystery_scaled_stat", 600, 690)]),
            make_mod(
                "IncompleteReflectMod",
                &[(
                    "minimum_physical_damage_to_reflect_to_self_on_attack",
                    10,
                    20,
                )],
            ),
        ];

        let map = StatDescriptionCatalog::parse_and_build_for_mods(&raw, &mods);

        // 1. BeltReducedCharmChargesUsed6: negate 1 normalizes -25..-23 -> 23–25%.
        let charm = map.get("BeltReducedCharmChargesUsed6").unwrap();
        assert!(!charm.is_fallback);
        assert_eq!(charm.template_en, "#% reduced Charm Charges used");
        assert_eq!(
            charm.template_ru,
            "#% снижение количества используемых зарядов оберегов"
        );
        assert_eq!(charm.text_en, "23–25% reduced Charm Charges used");
        assert_eq!(
            charm.text_ru,
            "23–25% снижение количества используемых зарядов оберегов"
        );
        assert_eq!(charm.roll_summary, "23–25%");
        assert_eq!(charm.stats_display.len(), 1);
        assert!(charm.stats_display[0].negated);
        assert_eq!(charm.stats_display[0].unit, "%");
        assert!(!charm.stats_display[0].is_flag);

        // 2. LifeLeech2: divide_by_one_hundred 1 -> 6–6.9%.
        let leech = map.get("LifeLeech2").unwrap();
        assert!(!leech.is_fallback);
        assert_eq!(
            leech.text_en,
            "Leech 6–6.9% of Physical Attack Damage as Life"
        );
        assert_eq!(
            leech.text_ru,
            "6–6.9% физического урона от атак похищается в виде здоровья"
        );
        assert_eq!(leech.roll_summary, "6–6.9%");
        assert!((leech.stats_display[0].divisor - 100.0).abs() < 1e-9);
        assert_eq!(leech.stats_display[0].scale_num, 1);
        assert_eq!(leech.stats_display[0].scale_den, 100);

        // 3. AddedLightningDamage5: 2-stat min/max pair.
        let light = map.get("AddedLightningDamage5").unwrap();
        assert_eq!(light.template_en, "Adds # to # Lightning damage to Attacks");
        assert_eq!(
            light.text_ru,
            "Добавляет от 1–2 до 33–40 урона молнией к атакам"
        );
        assert_eq!(light.roll_summary, "1–2 → 33–40");

        // 4. LocalIncreasedPhysicalDamagePercent1: missing `local_weapon_no_physical_damage` defaults to 0.
        let phys = map.get("LocalIncreasedPhysicalDamagePercent1").unwrap();
        assert_eq!(phys.text_en, "40–49% increased Physical Damage");
        assert_eq!(phys.text_ru, "40–49% увеличение физического урона");
        assert_eq!(phys.roll_summary, "40–49%");
        assert_eq!(phys.stats_display.len(), 1);
        assert_eq!(phys.stats_display[0].stat_id, "local_physical_damage_+%");

        // 5. Energy shield recharge rate.
        let es = map.get("BodyArmourImplicitEnergyShieldRate1").unwrap();
        assert_eq!(
            es.text_ru,
            "20–25% повышение скорости перезарядки энергетического щита"
        );
        assert_eq!(es.roll_summary, "20–25%");

        // 6. Duplicate `.csd` blocks (`offering_spells_effect_+%`) merged without duplicating lines.
        let off = map.get("BodyArmourImplicitOfferingEffect1").unwrap();
        assert_eq!(
            off.text_en,
            "Offering Skills have 20–30% increased Buff effect"
        );
        assert_eq!(off.text_ru, "20–30% усиление эффекта Подношений");
        assert_eq!(off.roll_summary, "20–30%");

        // 7. Flag mod (`essence_abyss_guaranteed_pick`): empty roll_summary, is_flag = true.
        let abyss = map.get("EssenceAbyssPrefix").unwrap();
        assert_eq!(abyss.text_en, "Bears the Mark of the Abyssal Lord");
        assert_eq!(abyss.text_ru, "Носит Метку Владыки Бездны");
        assert_eq!(abyss.roll_summary, "");
        assert!(abyss.stats_display[0].is_flag);

        // 8. `self_bleed_duration_+%` (`negate 1`).
        let bleed = map.get("ReducedBleedDuration5").unwrap();
        assert_eq!(bleed.text_en, "56–60% reduced Duration of Bleeding on You");
        assert_eq!(
            bleed.text_ru,
            "56–60% уменьшение длительности кровотечения на вас"
        );
        assert_eq!(bleed.roll_summary, "56–60%");
        assert!(bleed.stats_display[0].negated);

        // 9. `passive_hash` lookup mod: empty roll_summary, no raw hash int leaked.
        let hash = map.get("HistoricPassiveHash").unwrap();
        assert!(!hash.is_fallback);
        assert_eq!(hash.roll_summary, "");
        assert!(!hash.text_en.contains("12345"));
        assert!(hash.stats_display[0].is_flag);

        // 10. Unknown modifier explicitly marks fallback and never emits unscaled raw ints.
        let unknown = map.get("MysteryScaledMod").unwrap();
        assert!(unknown.is_fallback);
        assert_eq!(unknown.roll_summary, "");
        assert!(!unknown.text_en.contains("600"));
        assert!(!unknown.text_ru.contains("600"));

        // 11. Missing non-flag value stat (`maximum_physical_damage_to_reflect...`) is NOT zero-defaulted.
        assert!(!map.contains_key("IncompleteReflectMod"));
    }

    #[test]
    fn hybrid_mod_joins_multiple_blocks_cleanly() {
        let raw = SAMPLE_CSD.as_bytes();
        let hybrid = make_mod(
            "HybridEsAndPhys",
            &[
                ("local_physical_damage_+%", 50, 60),
                ("energy_shield_recharge_rate_+%", 10, 15),
                ("hidden_internal_stat", 1, 1),
            ],
        );
        let map = StatDescriptionCatalog::parse_and_build_for_mods(raw, &[hybrid]);
        let info = map.get("HybridEsAndPhys").unwrap();
        assert_eq!(
            info.template_en,
            "#% increased Physical Damage / #% increased Energy Shield Recharge Rate"
        );
        assert_eq!(
            info.text_en,
            "50–60% increased Physical Damage / 10–15% increased Energy Shield Recharge Rate"
        );
        assert_eq!(info.roll_summary, "50–60% / 10–15%");
        assert_eq!(info.stats_display.len(), 3);
        assert!(!info.stats_display[0].is_flag);
        assert!(!info.stats_display[1].is_flag);
        assert_eq!(info.stats_display[2].stat_id, "hidden_internal_stat");
        assert!(info.stats_display[2].is_flag);
    }

    #[test]
    fn hybrid_mod_marks_unrendered_service_flag_stat_as_is_flag() {
        let raw = SAMPLE_CSD.as_bytes();
        let hybrid = make_mod(
            "HybridWithUnlistedServiceStat",
            &[
                ("local_physical_damage_+%", 50, 60),
                ("unlisted_internal_service_flag", 1, 1),
                ("hidden_internal_stat", 1, 1),
            ],
        );
        let map = StatDescriptionCatalog::parse_and_build_for_mods(raw, &[hybrid]);
        let info = map.get("HybridWithUnlistedServiceStat").unwrap();
        assert_eq!(info.roll_summary, "50–60%");
        assert_eq!(info.stats_display.len(), 3);
        assert_eq!(info.stats_display[0].stat_id, "local_physical_damage_+%");
        assert!(!info.stats_display[0].is_flag);
        assert_eq!(
            info.stats_display[1].stat_id,
            "unlisted_internal_service_flag"
        );
        assert!(info.stats_display[1].is_flag);
        assert_eq!(info.stats_display[2].stat_id, "hidden_internal_stat");
        assert!(info.stats_display[2].is_flag);
    }
}
