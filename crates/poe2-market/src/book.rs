//! Live multi-source price book with multilingual aliases, OCR fuzzy lookup, and exact Uncut Gem
//! level matching.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{SystemTime, UNIX_EPOCH};

use poe2_core::{CatalogIconEntry, PriceBook, PriceConfidence, PriceQuote};

/// Minimum similarity score required for OCR fuzzy matching so wrong items never false-match.
pub const MIN_FUZZY_SIMILARITY: f64 = 0.84;

/// Note attached to quotes returned from a stale [`LivePriceBook`].
pub const STALE_SNAPSHOT_NOTE: &str = "Market snapshot stale — refresh required";

const AMBIGUITY_TIE_EPSILON: f64 = 0.01;
const MIN_FUZZY_QUERY_CHARS: usize = 4;

/// `PoE` 2 Uncut Gem categories that require exact level matching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum UncutGemKind {
    Skill,
    Spirit,
    Support,
}

/// Result of inspecting a query or catalog entry for Uncut Gem semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UncutGemQuery {
    /// Text does not refer to an Uncut Gem.
    NotUncutGem,
    /// Text refers to an Uncut Gem with both kind and exact numeric level.
    Exact { kind: UncutGemKind, level: u8 },
    /// Text refers to an Uncut Gem, but kind or level is missing/unreadable; must not guess.
    MissingLevel,
}

/// Live evaluated market price book backed by multi-source consensus quotes and CDN icon metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct LivePriceBook {
    pub league: String,
    pub fetched_at_unix: u64,
    pub max_age_secs: u64,
    pub exalted_per_divine: f64,
    pub exalted_per_chaos: Option<f64>,
    pub scout_available: bool,
    pub quotes: BTreeMap<String, PriceQuote>,
    pub icons: Vec<CatalogIconEntry>,
    expires_at_unix: Option<u64>,
    quote_expires_at: BTreeMap<String, u64>,
    display_names: BTreeMap<String, String>,
    exact_index: BTreeMap<String, String>,
    folded_index: BTreeMap<String, String>,
    known_words: BTreeSet<String>,
    uncut_gems: BTreeMap<(UncutGemKind, u8), String>,
    shared_icons: BTreeMap<String, Vec<String>>,
}

impl LivePriceBook {
    /// Creates a new [`LivePriceBook`] from evaluated quotes, display names, and icon entries,
    /// automatically registering built-in multilingual (EN/RU) currency and omen aliases for items
    /// present in `quotes`.
    #[must_use]
    pub fn new(
        league: impl Into<String>,
        fetched_at_unix: u64,
        exalted_per_divine: f64,
        quotes: BTreeMap<String, PriceQuote>,
        display_names: BTreeMap<String, String>,
        icons: Vec<CatalogIconEntry>,
    ) -> Self {
        let inferred_chaos = quotes
            .get("chaos")
            .or_else(|| quotes.get("chaos-orb"))
            .filter(|q| {
                !matches!(
                    q.confidence,
                    PriceConfidence::Suspect | PriceConfidence::Unknown
                ) && q.chaos_or_exalt_value.is_finite()
                    && q.chaos_or_exalt_value > 0.0
            })
            .map(|q| q.chaos_or_exalt_value);
        let mut book = Self {
            league: league.into(),
            fetched_at_unix,
            max_age_secs: crate::consensus::ConsensusConfig::default().max_age_secs,
            exalted_per_divine,
            exalted_per_chaos: inferred_chaos,
            scout_available: false,
            quotes,
            icons,
            expires_at_unix: None,
            quote_expires_at: BTreeMap::new(),
            display_names,
            exact_index: BTreeMap::new(),
            folded_index: BTreeMap::new(),
            known_words: BTreeSet::new(),
            uncut_gems: BTreeMap::new(),
            shared_icons: BTreeMap::new(),
        };
        book.mark_shared_icon_ambiguity();
        book.rebuild_indices();
        book.register_builtin_aliases();
        book
    }

    /// Sets the freshness window (`max_age_secs`) enforced on every lookup.
    #[must_use]
    pub const fn with_max_age_secs(mut self, max_age_secs: u64) -> Self {
        self.max_age_secs = max_age_secs;
        self
    }

    /// Caps the book's effective freshness deadline (`expires_at_unix`) so constituent feeds with
    /// earlier TTLs (such as an older closed hourly GGG digest) are never extended past their own
    /// expiry by `fetched_at_unix + max_age_secs`.
    #[must_use]
    pub const fn with_expires_at_unix(mut self, expires_at_unix: Option<u64>) -> Self {
        self.expires_at_unix = expires_at_unix;
        self
    }

    /// Attaches per-quote constituent freshness deadlines (`canonical_id -> expires_at_unix`).
    #[must_use]
    pub fn with_quote_expiries(mut self, quote_expires_at: BTreeMap<String, u64>) -> Self {
        self.quote_expires_at = quote_expires_at;
        self
    }

    /// Sets an explicit fallback Exalted-per-Chaos exchange rate when no Chaos quote is stored.
    #[must_use]
    pub const fn with_exalted_per_chaos(mut self, exalted_per_chaos: Option<f64>) -> Self {
        self.exalted_per_chaos = exalted_per_chaos;
        self
    }

    /// Records whether `poe2scout` contributed valid cross-check samples to this book.
    #[must_use]
    pub const fn with_scout_available(mut self, scout_available: bool) -> Self {
        self.scout_available = scout_available;
        self
    }

    /// Returns the trusted Exalted-per-Divine exchange rate, or `None` if untrusted/unavailable.
    #[must_use]
    pub fn exalted_per_divine(&self) -> Option<f64> {
        <Self as PriceBook>::divine_rate_ex(self)
    }

    /// Returns the trusted Exalted-per-Chaos exchange rate, or `None` if untrusted/unavailable.
    #[must_use]
    pub fn chaos_rate_ex(&self) -> Option<f64> {
        <Self as PriceBook>::chaos_rate_ex(self)
    }

    /// Merges additional normalized URL -> sibling display name groups (e.g. cross-source shared
    /// icon detections from raw feed items) and flags matching catalog icon entries as ambiguous.
    #[must_use]
    pub fn with_shared_icons(mut self, extra_shared: BTreeMap<String, Vec<String>>) -> Self {
        for (raw_url, incoming) in extra_shared {
            let norm = normalize_icon_url(&raw_url);
            if norm.is_empty() {
                continue;
            }
            let mut merged = self.shared_icons.remove(&norm).unwrap_or_default();
            merge_display_names(&mut merged, incoming);
            if merged.len() >= 2 {
                self.shared_icons.insert(norm, merged);
            }
        }
        for entry in &mut self.icons {
            let norm = normalize_icon_url(&entry.image_url);
            if self.shared_icons.contains_key(&norm)
                || is_known_tiered_shared_art(&entry.name, &entry.category)
                || is_known_tiered_shared_art(&entry.canonical_id, &entry.category)
            {
                entry.icon_ambiguous = true;
            }
        }
        self
    }

    /// Returns the effective Unix expiry timestamp of this book (capped to the earliest
    /// constituent freshness deadline when tracked).
    #[must_use]
    pub const fn expires_at_unix(&self) -> u64 {
        let default_exp = self.fetched_at_unix.saturating_add(self.max_age_secs);
        match self.expires_at_unix {
            Some(capped) if capped < default_exp => capped,
            _ => default_exp,
        }
    }

    /// Returns `true` when `now_unix` exceeds this snapshot's effective freshness deadline.
    #[must_use]
    pub const fn is_stale_at(&self, now_unix: u64) -> bool {
        now_unix > self.expires_at_unix()
    }

    /// Returns `true` when `canonical_id` (or the book as a whole) has expired at `now_unix`.
    #[must_use]
    pub fn is_quote_stale_at(&self, canonical_id: &str, now_unix: u64) -> bool {
        if self.is_stale_at(now_unix) {
            return true;
        }
        self.quote_expires_at
            .get(canonical_id)
            .is_some_and(|&exp| now_unix > exp)
    }

    /// Returns `true` when this snapshot's age against the current system clock exceeds
    /// its effective freshness deadline.
    #[must_use]
    pub fn is_stale(&self) -> bool {
        self.is_stale_at(now_unix_secs())
    }

    /// Exact/alias lookup evaluated for staleness at `now_unix`.
    #[must_use]
    pub fn lookup_at(&self, key: &str, now_unix: u64) -> Option<PriceQuote> {
        let id = self.lookup_exact_id(key)?;
        self.quotes
            .get(&id)
            .cloned()
            .map(|q| self.apply_staleness_for(&id, q, now_unix))
    }

    /// Fuzzy/normalized lookup evaluated for staleness at `now_unix`.
    #[must_use]
    pub fn lookup_fuzzy_at(&self, ocr_text: &str, now_unix: u64) -> Option<(String, PriceQuote)> {
        let (id, quote) = self.lookup_fuzzy_raw(ocr_text)?;
        let checked = self.apply_staleness_for(&id, quote, now_unix);
        Some((id, checked))
    }

    fn apply_staleness_for(
        &self,
        canonical_id: &str,
        mut quote: PriceQuote,
        now_unix: u64,
    ) -> PriceQuote {
        if self.is_quote_stale_at(canonical_id, now_unix) {
            quote.confidence = PriceConfidence::Unknown;
            quote.note = Some(STALE_SNAPSHOT_NOTE.to_owned());
            quote.diverging_range_ex = None;
        }
        quote
    }

    /// Number of priced canonical items in this book.
    #[must_use]
    pub fn len(&self) -> usize {
        self.quotes.len()
    }

    /// Returns `true` when no priced items are loaded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.quotes.is_empty()
    }

    /// Returns the human-readable display name for a canonical item key, if known.
    #[must_use]
    pub fn display_name(&self, canonical_id: &str) -> Option<&str> {
        self.display_names.get(canonical_id).map(String::as_str)
    }

    /// Returns the sorted display names of all distinct catalog items sharing the normalized
    /// `image_url` when 2 or more items collide, or an empty `Vec` if the icon is unique.
    #[must_use]
    pub fn shared_icon_names(&self, image_url: &str) -> Vec<String> {
        let norm = normalize_icon_url(image_url);
        self.shared_icons.get(&norm).cloned().unwrap_or_default()
    }

    fn mark_shared_icon_ambiguity(&mut self) {
        self.shared_icons.clear();
        let mut by_url: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
        for entry in &self.icons {
            let norm = normalize_icon_url(&entry.image_url);
            if norm.is_empty() {
                continue;
            }
            let id_key = normalize_key(&entry.canonical_id);
            let display = if entry.name.trim().is_empty() {
                entry.canonical_id.trim().to_owned()
            } else {
                entry.name.trim().to_owned()
            };
            by_url.entry(norm).or_default().insert((display, id_key));
        }

        for (norm_url, items) in by_url {
            if items.len() >= 2 {
                let mut names: Vec<String> = Vec::with_capacity(items.len());
                for (display, _) in items {
                    if !names.iter().any(|n| n.eq_ignore_ascii_case(&display)) {
                        names.push(display);
                    }
                }
                self.shared_icons.insert(norm_url, names);
            }
        }

        for entry in &mut self.icons {
            let norm = normalize_icon_url(&entry.image_url);
            if self.shared_icons.contains_key(&norm)
                || is_known_tiered_shared_art(&entry.name, &entry.category)
                || is_known_tiered_shared_art(&entry.canonical_id, &entry.category)
            {
                entry.icon_ambiguous = true;
            }
        }
    }

    /// Registers a localized display alias pointing to a canonical item key (or existing alias).
    pub fn add_alias(&mut self, localized_name: impl AsRef<str>, canonical_id: impl AsRef<str>) {
        let Some(target) = self.resolve_canonical_target(canonical_id.as_ref()) else {
            return;
        };
        self.index_term(localized_name.as_ref(), &target);
    }

    fn rebuild_indices(&mut self) {
        self.exact_index.clear();
        self.folded_index.clear();
        self.known_words.clear();
        self.uncut_gems.clear();

        let keys: Vec<String> = self.quotes.keys().cloned().collect();
        for canonical_id in keys {
            self.index_term(&canonical_id, &canonical_id);
            if let Some(name) = self.display_names.get(&canonical_id).cloned() {
                self.index_term(&name, &canonical_id);
                if let UncutGemQuery::Exact { kind, level } = parse_uncut_gem(&name) {
                    self.uncut_gems.insert((kind, level), canonical_id.clone());
                }
            }
            if let UncutGemQuery::Exact { kind, level } = parse_uncut_gem(&canonical_id) {
                self.uncut_gems
                    .entry((kind, level))
                    .or_insert_with(|| canonical_id.clone());
            }
        }
    }

    fn index_term(&mut self, raw_term: &str, canonical_id: &str) {
        let norm = normalize_lookup_text(raw_term);
        if norm.is_empty() {
            return;
        }
        self.exact_index
            .entry(norm.clone())
            .or_insert_with(|| canonical_id.to_owned());
        let folded = fold_ocr_confusions(&norm);
        if !folded.is_empty() {
            for token in folded.split_whitespace() {
                if token.chars().any(char::is_alphabetic) {
                    self.known_words.insert(token.to_owned());
                }
            }
            self.folded_index
                .entry(folded)
                .or_insert_with(|| canonical_id.to_owned());
        }
    }

    fn resolve_canonical_target(&self, raw_target: &str) -> Option<String> {
        if self.quotes.contains_key(raw_target) {
            return Some(raw_target.to_owned());
        }
        let slug = normalize_key(raw_target);
        if self.quotes.contains_key(&slug) {
            return Some(slug);
        }
        let norm = normalize_lookup_text(raw_target);
        self.exact_index.get(&norm).cloned()
    }

    fn register_builtin_aliases(&mut self) {
        for &(localized, candidates) in BUILTIN_MULTILINGUAL_ALIASES {
            for &candidate in candidates {
                if let Some(target) = self.resolve_canonical_target(candidate) {
                    self.index_term(localized, &target);
                    break;
                }
            }
        }
    }

    fn lookup_exact_id(&self, key: &str) -> Option<String> {
        match parse_uncut_gem(key) {
            UncutGemQuery::Exact { kind, level } => {
                return self.uncut_gems.get(&(kind, level)).cloned();
            }
            UncutGemQuery::MissingLevel => return None,
            UncutGemQuery::NotUncutGem => {}
        }

        if self.quotes.contains_key(key) {
            return Some(key.to_owned());
        }
        let slug = normalize_key(key);
        if self.quotes.contains_key(&slug) {
            return Some(slug);
        }
        let norm = normalize_lookup_text(key);
        self.exact_index.get(&norm).cloned()
    }

    fn lookup_fuzzy_raw(&self, ocr_text: &str) -> Option<(String, PriceQuote)> {
        // Intercept Uncut Gems first: never fuzzy-match across gem levels or missing levels.
        match parse_uncut_gem(ocr_text) {
            UncutGemQuery::Exact { kind, level } => {
                let id = self.uncut_gems.get(&(kind, level))?;
                return self.quotes.get(id).cloned().map(|q| (id.clone(), q));
            }
            UncutGemQuery::MissingLevel => return None,
            UncutGemQuery::NotUncutGem => {}
        }

        if let Some(id) = self.lookup_exact_id(ocr_text) {
            return self.quotes.get(&id).cloned().map(|q| (id, q));
        }

        let norm = normalize_lookup_text(ocr_text);
        if norm.chars().count() < MIN_FUZZY_QUERY_CHARS {
            return None;
        }
        let folded = fold_ocr_confusions(&norm);

        if let Some(id) = self.folded_index.get(&folded) {
            return self.quotes.get(id).cloned().map(|q| (id.clone(), q));
        }

        let query_numbers = extract_standalone_numbers(&norm);
        let query_tokens: Vec<&str> = folded.split_whitespace().collect();

        let mut best: Option<(f64, &str)> = None;
        let mut second_best_score: f64 = 0.0;

        for (candidate_key, canonical_id) in &self.folded_index {
            if candidate_key.chars().count() < MIN_FUZZY_QUERY_CHARS {
                continue;
            }
            let cand_numbers = extract_standalone_numbers(candidate_key);
            if query_numbers != cand_numbers {
                continue;
            }

            let Some(score) =
                aligned_token_similarity(&folded, &query_tokens, candidate_key, &self.known_words)
            else {
                continue;
            };
            if score < MIN_FUZZY_SIMILARITY {
                continue;
            }

            match best {
                Some((best_score, best_id)) if best_id == canonical_id.as_str() => {
                    if score > best_score {
                        best = Some((score, canonical_id.as_str()));
                    }
                }
                Some((best_score, _)) if score > best_score => {
                    second_best_score = best_score;
                    best = Some((score, canonical_id.as_str()));
                }
                Some(_) => {
                    if score > second_best_score {
                        second_best_score = score;
                    }
                }
                None => {
                    best = Some((score, canonical_id.as_str()));
                }
            }
        }

        let (best_score, best_id) = best?;
        if second_best_score > 0.0 && (best_score - second_best_score) < AMBIGUITY_TIE_EPSILON {
            return None;
        }
        self.quotes
            .get(best_id)
            .cloned()
            .map(|q| (best_id.to_owned(), q))
    }
}

impl PriceBook for LivePriceBook {
    fn lookup(&self, key: &str) -> Option<PriceQuote> {
        self.lookup_at(key, now_unix_secs())
    }

    fn divine_rate_ex(&self) -> Option<f64> {
        let divine_untrusted = self
            .quotes
            .get("divine")
            .or_else(|| self.quotes.get("divine-orb"))
            .is_some_and(|q| {
                matches!(
                    q.confidence,
                    PriceConfidence::Suspect | PriceConfidence::Unknown
                )
            });
        if divine_untrusted {
            return None;
        }
        (self.exalted_per_divine.is_finite() && self.exalted_per_divine > 0.0)
            .then_some(self.exalted_per_divine)
    }

    fn chaos_rate_ex(&self) -> Option<f64> {
        if let Some(q) = self
            .quotes
            .get("chaos")
            .or_else(|| self.quotes.get("chaos-orb"))
        {
            if matches!(
                q.confidence,
                PriceConfidence::Suspect | PriceConfidence::Unknown
            ) {
                return None;
            }
            if q.chaos_or_exalt_value.is_finite() && q.chaos_or_exalt_value > 0.0 {
                return Some(q.chaos_or_exalt_value);
            }
        }
        self.exalted_per_chaos.filter(|r| r.is_finite() && *r > 0.0)
    }

    fn league_name(&self) -> Option<&str> {
        let trimmed = self.league.trim();
        (!trimmed.is_empty()).then_some(trimmed)
    }

    fn lookup_fuzzy(&self, ocr_text: &str) -> Option<(String, PriceQuote)> {
        self.lookup_fuzzy_at(ocr_text, now_unix_secs())
    }

    fn is_stale(&self) -> bool {
        Self::is_stale(self)
    }

    fn scout_available(&self) -> bool {
        self.scout_available
    }

    fn is_icon_ambiguous(&self, canonical_id: &str) -> bool {
        if let Some(entry) = self
            .icons
            .iter()
            .find(|entry| entry.canonical_id == canonical_id)
        {
            return entry.icon_ambiguous;
        }
        let key = normalize_key(canonical_id);
        if let Some(entry) = self.icons.iter().find(|entry| entry.canonical_id == key) {
            return entry.icon_ambiguous;
        }
        if let Some(name) = self
            .display_names
            .get(canonical_id)
            .or_else(|| self.display_names.get(&key))
        {
            return is_known_tiered_shared_art(name, "");
        }
        is_known_tiered_shared_art(canonical_id, "")
    }
}

const KNOWN_TIERED_CURRENCY_ORBS: &[&str] = &[
    "orb of transmutation",
    "orb of augmentation",
    "regal orb",
    "exalted orb",
    "chaos orb",
];

/// Returns `true` for known `PoE` 2 item families whose tiered or leveled variants share base icon
/// art across disjoint CDNs (tiered currency orbs and all Uncut Gems).
#[must_use]
pub fn is_known_tiered_shared_art(name: &str, category: &str) -> bool {
    let cat_norm = normalize_lookup_text(category);
    if matches!(cat_norm.as_str(), "uncutgems" | "uncut gems")
        || !matches!(parse_uncut_gem(name), UncutGemQuery::NotUncutGem)
    {
        return true;
    }

    if !cat_norm.is_empty() && cat_norm != "currency" {
        return false;
    }

    let norm = normalize_lookup_text(name);
    let base = norm
        .strip_prefix("lesser ")
        .or_else(|| norm.strip_prefix("greater "))
        .or_else(|| norm.strip_prefix("perfect "))
        .unwrap_or(norm.as_str());
    KNOWN_TIERED_CURRENCY_ORBS.contains(&base)
}

/// Canonicalizes an item slug or display name into a lowercase hyphen-separated key.
#[must_use]
pub fn normalize_key(raw: &str) -> String {
    normalize_lookup_text(raw).replace(' ', "-")
}

fn merge_display_names(target: &mut Vec<String>, incoming: impl IntoIterator<Item = String>) {
    for raw in incoming {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !target.iter().any(|n| n.eq_ignore_ascii_case(trimmed)) {
            target.push(trimmed.to_owned());
        }
    }
    target.sort();
}

/// Normalizes a CDN icon URL for cross-catalog ambiguity detection: trims whitespace, strips
/// query/fragment, lowercases, and collapses consecutive slashes after the scheme/host boundary.
#[must_use]
pub(crate) fn normalize_icon_url(url: &str) -> String {
    let trimmed = url.trim();
    let without_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let lower = without_query.to_lowercase();
    let (prefix, path_part) = match lower.split_once("://") {
        Some((scheme, rest)) => (Some(scheme), rest),
        None => (None, lower.as_str()),
    };
    let mut collapsed = String::with_capacity(lower.len());
    if let Some(scheme) = prefix {
        collapsed.push_str(scheme);
        collapsed.push_str("://");
    }
    let mut prev_slash = false;
    for ch in path_part.chars() {
        if ch == '/' {
            if !prev_slash {
                collapsed.push('/');
                prev_slash = true;
            }
        } else {
            collapsed.push(ch);
            prev_slash = false;
        }
    }
    collapsed
}

/// Normalizes multilingual text for exact/alias lookup: lowercase, `ё -> е`, apostrophes stripped,
/// punctuation folded to single ASCII spaces.
#[must_use]
pub fn normalize_lookup_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_space = true;
    for ch in raw.chars() {
        if matches!(ch, '\'' | '\u{2019}' | '`' | '"' | '«' | '»') {
            continue;
        }
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                out.push(if lower == 'ё' { 'е' } else { lower });
            }
            last_space = false;
        } else if !last_space {
            out.push(' ');
            last_space = true;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Folds common OCR digit/glyph confusions (`0 -> o`, `1/| -> l`) inside words containing letters,
/// leaving pure numbers untouched.
#[must_use]
pub fn fold_ocr_confusions(normalized: &str) -> String {
    let mut out = String::with_capacity(normalized.len());
    for (idx, token) in normalized.split_whitespace().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        let has_letter = token.chars().any(char::is_alphabetic);
        if !has_letter {
            out.push_str(token);
            continue;
        }
        for ch in token.chars() {
            match ch {
                '0' => out.push('o'),
                '1' | '|' => out.push('l'),
                other => out.push(other),
            }
        }
    }
    out
}

/// Parses an English or Russian Uncut Gem string into an exact `(kind, level)` query or
/// [`UncutGemQuery::MissingLevel`] when an Uncut Gem lacks a clear integer level.
#[must_use]
pub fn parse_uncut_gem(raw: &str) -> UncutGemQuery {
    let norm = normalize_lookup_text(raw);
    if norm.is_empty() {
        return UncutGemQuery::NotUncutGem;
    }
    let folded = fold_ocr_confusions(&norm);
    let tokens: Vec<&str> = folded.split_whitespace().collect();

    let is_en_uncut = tokens.contains(&"uncut")
        && (tokens.contains(&"gem")
            || tokens.contains(&"skill")
            || tokens.contains(&"spirit")
            || tokens.contains(&"support"));
    let is_ru_uncut = tokens
        .iter()
        .any(|t| t.starts_with("неограненн") || t.starts_with("неогранинн"))
        && (tokens
            .iter()
            .any(|t| t.starts_with("камен") || t.starts_with("камн"))
            || tokens.iter().any(|t| {
                t.starts_with("умен") || t.starts_with("дух") || t.starts_with("поддержк")
            }));

    if !is_en_uncut && !is_ru_uncut {
        return UncutGemQuery::NotUncutGem;
    }

    let has_skill = tokens.contains(&"skill") || tokens.iter().any(|t| t.starts_with("умен"));
    let has_spirit = tokens.contains(&"spirit") || tokens.iter().any(|t| t.starts_with("дух"));
    let has_support =
        tokens.contains(&"support") || tokens.iter().any(|t| t.starts_with("поддержк"));

    let kind = match (has_skill, has_spirit, has_support) {
        (true, false, false) => UncutGemKind::Skill,
        (false, true, false) => UncutGemKind::Spirit,
        (false, false, true) => UncutGemKind::Support,
        _ => return UncutGemQuery::MissingLevel,
    };

    // Extract level strictly from a single unambiguous ASCII-digit token; reject garbled
    // digit+letter tokens (e.g. `2O`) or multiple numbers.
    let raw_tokens: Vec<&str> = norm.split_whitespace().collect();
    let mut numeric_positions: Vec<(usize, u8)> = Vec::new();
    for (i, token) in raw_tokens.iter().enumerate() {
        let has_digit = token.bytes().any(|b| b.is_ascii_digit());
        if !has_digit {
            continue;
        }
        if !token.bytes().all(|b| b.is_ascii_digit()) {
            return UncutGemQuery::MissingLevel;
        }
        let Ok(lvl) = token.parse::<u8>() else {
            return UncutGemQuery::MissingLevel;
        };
        if !(1..=25).contains(&lvl) {
            return UncutGemQuery::MissingLevel;
        }
        numeric_positions.push((i, lvl));
    }

    if numeric_positions.len() != 1 {
        return UncutGemQuery::MissingLevel;
    }

    let (pos, level) = numeric_positions[0];

    // If an explicit level marker appears, the level token must immediately follow it.
    let mut saw_level_marker = false;
    let mut marker_matched = false;
    for (i, &tok) in tokens.iter().enumerate() {
        if matches!(tok, "level" | "lvl" | "lv" | "ур" | "уровень" | "уровня") {
            saw_level_marker = true;
            if i + 1 == pos {
                marker_matched = true;
            }
        }
    }
    if saw_level_marker && !marker_matched {
        return UncutGemQuery::MissingLevel;
    }

    let prev_folded = pos
        .checked_sub(1)
        .and_then(|p| tokens.get(p))
        .copied()
        .unwrap_or("");
    let is_marked = saw_level_marker
        || matches!(prev_folded, "gem" | "камень")
        || prev_folded.starts_with("умен")
        || prev_folded.starts_with("дух")
        || prev_folded.starts_with("поддержк");
    let is_trailing = pos + 1 == raw_tokens.len();

    if is_marked || is_trailing {
        UncutGemQuery::Exact { kind, level }
    } else {
        UncutGemQuery::MissingLevel
    }
}

fn extract_standalone_numbers(text: &str) -> Vec<&str> {
    text.split_whitespace()
        .filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()))
        .collect()
}

/// Strict 1-to-1 positional token alignment: every token pair must match identically or be within
/// a tight edit-distance cap without ever substituting a known different catalog word.
fn aligned_token_similarity(
    query: &str,
    query_tokens: &[&str],
    candidate: &str,
    known_words: &BTreeSet<String>,
) -> Option<f64> {
    let cand_tokens: Vec<&str> = candidate.split_whitespace().collect();
    if query_tokens.is_empty() || cand_tokens.len() != query_tokens.len() {
        return None;
    }

    let mut token_score_sum = 0.0;
    for (&qt, &ct) in query_tokens.iter().zip(cand_tokens.iter()) {
        if qt == ct {
            token_score_sum += 1.0;
            continue;
        }
        // Never substitute one valid catalog word for a different word (e.g. `Divine` -> `Orb`).
        if known_words.contains(qt) {
            return None;
        }
        let max_len = qt.chars().count().max(ct.chars().count());
        let max_dist = match max_len {
            0..=3 => 0,
            4..=6 => 1,
            _ => 2,
        };
        let dist = bounded_levenshtein_distance(qt, ct, max_dist)?;
        token_score_sum += 1.0 - (dist as f64 / max_len as f64);
    }

    let char_sim = bounded_levenshtein_similarity(query, candidate, MIN_FUZZY_SIMILARITY);
    if char_sim < MIN_FUZZY_SIMILARITY {
        return None;
    }
    let avg_token_sim = token_score_sum / (query_tokens.len() as f64);
    Some(char_sim.min(avg_token_sim))
}

fn bounded_levenshtein_similarity(a: &str, b: &str, min_sim: f64) -> f64 {
    let a_len = a.chars().count();
    let b_len = b.chars().count();
    let max_len = a_len.max(b_len);
    if max_len == 0 {
        return 1.0;
    }
    let max_dist = ((1.0 - min_sim) * (max_len as f64)).floor() as usize;
    let Some(dist) = bounded_levenshtein_distance(a, b, max_dist) else {
        return 0.0;
    };
    1.0 - (dist as f64 / max_len as f64)
}

fn bounded_levenshtein_distance(a: &str, b: &str, max_dist: usize) -> Option<usize> {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    if a_chars.len().abs_diff(b_chars.len()) > max_dist {
        return None;
    }

    let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
    let mut curr: Vec<usize> = vec![0; b_chars.len() + 1];

    for (i, &ac) in a_chars.iter().enumerate() {
        curr[0] = i + 1;
        let mut row_min = curr[0];
        for (j, &bc) in b_chars.iter().enumerate() {
            let cost = usize::from(ac != bc);
            let del = prev[j + 1] + 1;
            let ins = curr[j] + 1;
            let sub = prev[j] + cost;
            let cell = del.min(ins).min(sub);
            curr[j + 1] = cell;
            if cell < row_min {
                row_min = cell;
            }
        }
        if row_min > max_dist {
            return None;
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    let dist = prev[b_chars.len()];
    (dist <= max_dist).then_some(dist)
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Built-in Russian -> canonical English `PoE` 2 currency/omen aliases.
/// Only bound when the target canonical item is present in the live price book.
const BUILTIN_MULTILINGUAL_ALIASES: &[(&str, &[&str])] = &[
    ("Божественная сфера", &["divine", "divine-orb"]),
    ("Сфера возвышения", &["exalted", "exalted-orb"]),
    ("Великая сфера возвышения", &["greater-exalted-orb"]),
    ("Большая сфера возвышения", &["greater-exalted-orb"]),
    ("Безупречная сфера возвышения", &["perfect-exalted-orb"]),
    ("Совершенная сфера возвышения", &["perfect-exalted-orb"]),
    ("Сфера хаоса", &["chaos", "chaos-orb"]),
    ("Великая сфера хаоса", &["greater-chaos-orb"]),
    ("Большая сфера хаоса", &["greater-chaos-orb"]),
    ("Безупречная сфера хаоса", &["perfect-chaos-orb"]),
    ("Совершенная сфера хаоса", &["perfect-chaos-orb"]),
    ("Сфера отмены", &["annul", "orb-of-annulment"]),
    ("Сфера царей", &["regal", "regal-orb"]),
    ("Великая сфера царей", &["greater-regal-orb"]),
    ("Большая сфера царей", &["greater-regal-orb"]),
    ("Безупречная сфера царей", &["perfect-regal-orb"]),
    ("Совершенная сфера царей", &["perfect-regal-orb"]),
    ("Сфера алхимии", &["alch", "alchemy", "orb-of-alchemy"]),
    ("Сфера перемен", &["transmute", "orb-of-transmutation"]),
    ("Сфера превращения", &["transmute", "orb-of-transmutation"]),
    (
        "Большая сфера превращения",
        &["greater-orb-of-transmutation"],
    ),
    (
        "Совершенная сфера превращения",
        &["perfect-orb-of-transmutation"],
    ),
    ("Сфера усиления", &["aug", "augment", "orb-of-augmentation"]),
    ("Большая сфера усиления", &["greater-orb-of-augmentation"]),
    (
        "Совершенная сфера усиления",
        &["perfect-orb-of-augmentation"],
    ),
    ("Сфера ваал", &["vaal", "vaal-orb"]),
    ("Сфера разлома", &["fracturing-orb"]),
    ("Сфера шанса", &["chance", "orb-of-chance"]),
    ("Сфера ремесленника", &["artificers", "artificers-orb"]),
    ("Зеркало Каландры", &["mirror", "mirror-of-kalandra"]),
    ("Замок Хинекоры", &["hinekoras-lock"]),
    ("Призма камнереза", &["gemcutters-prism"]),
    ("Точильный камень", &["blacksmiths-whetstone"]),
    ("Деталь доспеха", &["armourers-scrap"]),
    ("Малая сфера ювелира", &["lesser-jewellers-orb"]),
    ("Большая сфера ювелира", &["greater-jewellers-orb"]),
    ("Безупречная сфера ювелира", &["perfect-jewellers-orb"]),
    ("Мастерская руна", &["masterwork-rune"]),
    (
        "Руна меткости графини Сеске",
        &["countess-seskes-rune-of-archery"],
    ),
    ("Предзнаменование вырезания", &["omen-of-whittling"]),
    ("Предзнаменование стирания", &["omen-of-erasure"]),
    ("Предзнаменование осквернения", &["omen-of-corruption"]),
];
