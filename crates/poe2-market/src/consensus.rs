//! Anti-price-fixer multi-source consensus pricing and seller-deduped MAD listing estimation.

use std::collections::BTreeMap;

use poe2_core::{PriceConfidence, PriceQuote};

/// Canonical source tag for GGG's official hourly Currency Exchange CDN digest.
pub const GGG_CX_SOURCE: &str = "ggg-cx";

/// Snapshot price quote from a single market data source (e.g. `ggg-cx`, `poe.ninja`, or `poe2scout`).
#[derive(Debug, Clone, PartialEq)]
pub struct SourceSample {
    pub source: String,
    pub price_ex: f64,
    pub volume: u32,
    pub age_secs: u64,
    /// Optional per-source freshness ceiling overriding [`ConsensusConfig::max_age_secs`]
    /// (e.g. `Some(9000)` for GGG's closed hourly Currency Exchange digests).
    pub max_age_secs: Option<u64>,
}

/// Individual trade listing used for robust local estimation.
#[derive(Debug, Clone, PartialEq)]
pub struct Listing {
    pub seller: String,
    pub price_ex: f64,
}

/// Output of seller-deduped, MAD-filtered listing estimation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ListingEstimate {
    pub price_ex: f64,
    pub unique_sellers: u32,
    pub kept_sellers: u32,
    pub rejected_outliers: u32,
}

impl ListingEstimate {
    /// Converts this listing estimate into a [`SourceSample`] for multi-source consensus.
    #[must_use]
    pub fn to_sample(self, source: impl Into<String>, age_secs: u64) -> SourceSample {
        SourceSample {
            source: source.into(),
            price_ex: self.price_ex,
            volume: self.kept_sellers,
            age_secs,
            max_age_secs: None,
        }
    }
}

/// Thresholds governing freshness, divergence, liquidity, and MAD outlier rejection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ConsensusConfig {
    pub max_age_secs: u64,
    pub max_divergence_ratio: f64,
    pub min_suspect_abs_spread_ex: f64,
    pub min_solid_volume: u32,
    pub min_solid_sources: usize,
    pub min_solid_turnover_ex: f64,
    pub min_priced_turnover_ex: f64,
    pub min_priced_bypass_ex: f64,
    pub mad_z_threshold: f64,
    pub divine_rate_ex: Option<f64>,
}

impl Default for ConsensusConfig {
    fn default() -> Self {
        Self {
            max_age_secs: 1800,
            max_divergence_ratio: 1.65,
            min_suspect_abs_spread_ex: 1.5,
            min_solid_volume: 20,
            min_solid_sources: 2,
            min_solid_turnover_ex: 1000.0,
            min_priced_turnover_ex: 200.0,
            min_priced_bypass_ex: 10.0,
            mad_z_threshold: 3.5,
            divine_rate_ex: None,
        }
    }
}

/// Evaluates multi-source market samples into a single [`PriceQuote`] with confidence tier.
///
/// Stale (`age_secs > sample.max_age_secs.unwrap_or(config.max_age_secs)`), zero-volume, and
/// non-positive/non-finite samples are rejected outright rather than shown as live prices.
/// Duplicate entries from the same source collapse to the freshest observation so one feed cannot
/// masquerade as multiple independent sources.
///
/// Effective liquidity uses the maximum volume and maximum Exalted turnover across sources rather
/// than summing correlated GGG / `poe.ninja` / `poe2scout` volumes. When a fresh `ggg-cx` sample
/// meets solid liquidity thresholds on its own, its official VWAP is used directly and lagging
/// aggregators cannot demote it into [`PriceConfidence::Suspect`].
#[must_use]
pub fn evaluate_consensus(samples: &[SourceSample], config: &ConsensusConfig) -> PriceQuote {
    let (by_source, stale_count) = collect_fresh_by_source(samples, config.max_age_secs);

    if by_source.is_empty() {
        let note = if stale_count > 0 {
            format!(
                "all {stale_count} sample(s) exceeded max age {}s",
                config.max_age_secs
            )
        } else {
            "no valid market samples".to_string()
        };
        return unknown_quote(Vec::new(), note);
    }

    let fresh: Vec<&SourceSample> = by_source.values().copied().collect();
    let sources: Vec<String> = fresh.iter().map(|s| s.source.trim().to_string()).collect();

    let mut prices: Vec<f64> = fresh.iter().map(|s| s.price_ex).collect();
    prices.sort_by(f64::total_cmp);

    let min_price = prices[0];
    let max_price = prices[prices.len() - 1];
    let divergence = max_price / min_price;

    // Use max across correlated feeds (GGG / poe.ninja / poe2scout) so identical trades are never
    // double-counted toward volume or turnover gates.
    let effective_volume: u64 = fresh.iter().map(|s| u64::from(s.volume)).max().unwrap_or(0);
    let effective_turnover_ex: f64 = fresh
        .iter()
        .map(|s| s.price_ex * f64::from(s.volume))
        .fold(0.0_f64, f64::max);

    let spread_ex = max_price - min_price;
    // Ignore tiny absolute bid/ask spreads on cheap currencies unless the ratio is extreme (>= 2.5x).
    let diverging = fresh.len() >= 2
        && divergence > config.max_divergence_ratio
        && (spread_ex >= config.min_suspect_abs_spread_ex || divergence >= 2.5);

    let ggg_sample = by_source.get(GGG_CX_SOURCE).copied();
    let ggg_self_solid = ggg_sample.is_some_and(|ggg| {
        ggg.volume >= config.min_solid_volume
            && (ggg.price_ex * f64::from(ggg.volume)) >= config.min_solid_turnover_ex
    });
    let ggg_max_ratio = ggg_sample.map_or(divergence, |ggg| max_ratio_vs_ggg(&fresh, ggg.price_ex));

    let consensus_price = select_consensus_price(
        &fresh,
        &prices,
        ggg_sample,
        ggg_self_solid,
        diverging,
        effective_turnover_ex,
    );

    let to_divine = |price_ex: f64| {
        config
            .divine_rate_ex
            .filter(|rate| rate.is_finite() && *rate > 0.0)
            .map(|rate| price_ex / rate)
    };

    // Keep cheap dead-book items visible as conservative LowVol using the lowest valid source price
    // (minimizing thin-book overpricing while avoiding `?` on recognized market items).
    if effective_turnover_ex < config.min_priced_turnover_ex
        && consensus_price < config.min_priced_bypass_ex
    {
        return PriceQuote {
            chaos_or_exalt_value: min_price,
            divine_value: to_divine(min_price),
            confidence: PriceConfidence::LowVol,
            sources,
            note: Some(format!(
                "illiquid (<min turnover): {effective_turnover_ex:.0} ex turnover across {} source(s)",
                fresh.len()
            )),
            diverging_range_ex: None,
        };
    }

    let confirming_sources = count_confirming_sources(&fresh, config);
    let (confidence, note, diverging_range_ex) = classify_consensus_confidence(
        &fresh,
        config,
        min_price,
        max_price,
        divergence,
        diverging,
        ggg_self_solid,
        ggg_max_ratio,
        confirming_sources,
        effective_volume,
        effective_turnover_ex,
    );

    PriceQuote {
        chaos_or_exalt_value: consensus_price,
        divine_value: to_divine(consensus_price),
        confidence,
        sources,
        note,
        diverging_range_ex,
    }
}

#[allow(clippy::too_many_arguments)]
fn classify_consensus_confidence(
    fresh: &[&SourceSample],
    config: &ConsensusConfig,
    min_price: f64,
    max_price: f64,
    divergence: f64,
    diverging: bool,
    ggg_self_solid: bool,
    ggg_max_ratio: f64,
    confirming_sources: usize,
    effective_volume: u64,
    effective_turnover_ex: f64,
) -> (PriceConfidence, Option<String>, Option<(f64, f64)>) {
    if ggg_self_solid && ggg_max_ratio > 2.5 {
        (
            PriceConfidence::LowVol,
            Some(format!(
                "ggg-cx primary; {}",
                format_diverging_note(fresh, min_price, max_price, ggg_max_ratio)
            )),
            Some((min_price, max_price)),
        )
    } else if !ggg_self_solid && diverging {
        (
            PriceConfidence::Suspect,
            Some(format_diverging_note(
                fresh, min_price, max_price, divergence,
            )),
            Some((min_price, max_price)),
        )
    } else if confirming_sources < config.min_solid_sources
        || effective_volume < u64::from(config.min_solid_volume)
        || effective_turnover_ex < config.min_solid_turnover_ex
    {
        (
            PriceConfidence::LowVol,
            Some(format!(
                "thin market: {confirming_sources}/{} liquid source(s), volume {effective_volume}, turnover {effective_turnover_ex:.0} ex",
                fresh.len()
            )),
            None,
        )
    } else {
        (PriceConfidence::Solid, None, None)
    }
}

/// Estimates a manipulation-resistant price from raw trade listings.
///
/// Steps:
/// 1. Deduplicate by seller account (taking each seller's median listing price) so one account
///    flooding fake lowball listings gets at most one vote.
/// 2. Keep all listings on 1-2 seller markets without blindly dropping the cheapest listing.
/// 3. For 3+ unique sellers, reject statistical outliers via modified Z-score over MAD
///    (`0.6745 * |x - med| / mad > mad_z_threshold`), with a ratio guard when `mad == 0`.
#[must_use]
pub fn estimate_from_listings(
    listings: &[Listing],
    config: &ConsensusConfig,
) -> Option<ListingEstimate> {
    let mut by_seller: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for listing in listings {
        let seller = listing.seller.trim().to_ascii_lowercase();
        if seller.is_empty() || !listing.price_ex.is_finite() || listing.price_ex <= 0.0 {
            continue;
        }
        by_seller.entry(seller).or_default().push(listing.price_ex);
    }

    if by_seller.is_empty() {
        return None;
    }

    let mut seller_prices: Vec<f64> = by_seller
        .into_values()
        .map(|mut prices| {
            prices.sort_by(f64::total_cmp);
            median_sorted(&prices)
        })
        .collect();
    seller_prices.sort_by(f64::total_cmp);

    let unique_sellers = u32::try_from(seller_prices.len()).unwrap_or(u32::MAX);

    if seller_prices.len() < 3 {
        return Some(ListingEstimate {
            price_ex: median_sorted(&seller_prices),
            unique_sellers,
            kept_sellers: unique_sellers,
            rejected_outliers: 0,
        });
    }

    let med = median_sorted(&seller_prices);
    let mut abs_devs: Vec<f64> = seller_prices.iter().map(|p| (p - med).abs()).collect();
    abs_devs.sort_by(f64::total_cmp);
    let mad = median_sorted(&abs_devs);

    let mad_eps = med * 1e-6;
    let kept: Vec<f64> = seller_prices
        .iter()
        .copied()
        .filter(|&p| {
            if mad <= mad_eps {
                let ratio = (p / med).max(med / p);
                ratio <= config.max_divergence_ratio
            } else {
                let modified_z = 0.6745 * (p - med).abs() / mad;
                modified_z <= config.mad_z_threshold
            }
        })
        .collect();

    if kept.is_empty() {
        return Some(ListingEstimate {
            price_ex: med,
            unique_sellers,
            kept_sellers: unique_sellers,
            rejected_outliers: 0,
        });
    }

    let kept_sellers = u32::try_from(kept.len()).unwrap_or(u32::MAX);
    Some(ListingEstimate {
        price_ex: median_sorted(&kept),
        unique_sellers,
        kept_sellers,
        rejected_outliers: unique_sellers.saturating_sub(kept_sellers),
    })
}

fn collect_fresh_by_source(
    samples: &[SourceSample],
    default_max_age_secs: u64,
) -> (BTreeMap<String, &SourceSample>, usize) {
    let mut stale_count = 0_usize;
    let mut by_source: BTreeMap<String, &SourceSample> = BTreeMap::new();
    for sample in samples {
        let key = sample.source.trim().to_ascii_lowercase();
        if key.is_empty()
            || !sample.price_ex.is_finite()
            || sample.price_ex <= 0.0
            || sample.volume == 0
        {
            continue;
        }
        let max_age = sample.max_age_secs.unwrap_or(default_max_age_secs);
        if sample.age_secs > max_age {
            stale_count += 1;
            continue;
        }
        // Keep the freshest observation per unique source (break ties by higher volume).
        by_source
            .entry(key)
            .and_modify(|existing| {
                if sample.age_secs < existing.age_secs
                    || (sample.age_secs == existing.age_secs && sample.volume > existing.volume)
                {
                    *existing = sample;
                }
            })
            .or_insert(sample);
    }
    (by_source, stale_count)
}

fn count_confirming_sources(fresh: &[&SourceSample], config: &ConsensusConfig) -> usize {
    // Only sources with non-trivial liquidity can confirm `Solid` so a 1-unit illiquid observation
    // cannot falsely upgrade a single liquid source to `Solid`.
    let min_confirm_vol = config.min_solid_volume.clamp(1, 5);
    fresh
        .iter()
        .filter(|s| {
            s.volume >= min_confirm_vol
                || s.price_ex * f64::from(s.volume) >= config.min_priced_turnover_ex
        })
        .count()
}

fn max_ratio_vs_ggg(fresh: &[&SourceSample], ggg_price: f64) -> f64 {
    fresh
        .iter()
        .filter(|s| !s.source.trim().eq_ignore_ascii_case(GGG_CX_SOURCE))
        .map(|s| (s.price_ex / ggg_price).max(ggg_price / s.price_ex))
        .fold(1.0_f64, f64::max)
}

fn select_consensus_price(
    fresh: &[&SourceSample],
    sorted_prices: &[f64],
    ggg_sample: Option<&SourceSample>,
    ggg_self_solid: bool,
    diverging: bool,
    effective_turnover_ex: f64,
) -> f64 {
    // When liquid official GGG CX data is present, use its VWAP directly so lagging 24h
    // aggregators cannot demote it into Suspect.
    if let Some(ggg) = ggg_sample
        && ggg_self_solid
    {
        ggg.price_ex
    } else if diverging {
        median_sorted(sorted_prices)
    } else if let Some(ggg) = ggg_sample
        && (fresh.len() == 1 || ggg.price_ex * f64::from(ggg.volume) >= effective_turnover_ex)
    {
        ggg.price_ex
    } else {
        let total_volume: u64 = fresh.iter().map(|s| u64::from(s.volume)).sum();
        let total_turnover_ex: f64 = fresh.iter().map(|s| s.price_ex * f64::from(s.volume)).sum();
        total_turnover_ex / (total_volume as f64)
    }
}

fn unknown_quote(sources: Vec<String>, note: String) -> PriceQuote {
    PriceQuote {
        chaos_or_exalt_value: 0.0,
        divine_value: None,
        confidence: PriceConfidence::Unknown,
        sources,
        note: Some(note),
        diverging_range_ex: None,
    }
}

fn format_diverging_note(
    fresh: &[&SourceSample],
    min_price: f64,
    max_price: f64,
    divergence: f64,
) -> String {
    let min_s = format_ex_compact(min_price);
    let max_s = format_ex_compact(max_price);
    let breakdown = fresh
        .iter()
        .map(|s| format!("{}={}", s.source.trim(), format_ex_compact(s.price_ex)))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "diverging: {min_s}\u{2013}{max_s} Ex (source divergence {divergence:.2}x; {breakdown})"
    )
}

fn format_ex_compact(val: f64) -> String {
    if val >= 1.0 {
        format!("{val:.1}")
    } else {
        format!("{val:.2}")
    }
}

fn median_sorted(sorted: &[f64]) -> f64 {
    let mid = sorted.len() / 2;
    if sorted.len().is_multiple_of(2) {
        f64::midpoint(sorted[mid - 1], sorted[mid])
    } else {
        sorted[mid]
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn sample(source: &str, price_ex: f64, volume: u32, age_secs: u64) -> SourceSample {
        SourceSample {
            source: source.to_string(),
            price_ex,
            volume,
            age_secs,
            max_age_secs: None,
        }
    }

    fn sample_with_max_age(
        source: &str,
        price_ex: f64,
        volume: u32,
        age_secs: u64,
        max_age_secs: u64,
    ) -> SourceSample {
        SourceSample {
            source: source.to_string(),
            price_ex,
            volume,
            age_secs,
            max_age_secs: Some(max_age_secs),
        }
    }

    fn listing(seller: &str, price_ex: f64) -> Listing {
        Listing {
            seller: seller.to_string(),
            price_ex,
        }
    }

    #[test]
    fn agreeing_two_source_liquid_item_is_solid() {
        let config = ConsensusConfig {
            divine_rate_ex: Some(100.0),
            ..ConsensusConfig::default()
        };
        let samples = [
            sample("poe.ninja", 50.0, 60, 120),
            sample("poe2scout", 54.0, 40, 180),
        ];

        let quote = evaluate_consensus(&samples, &config);
        assert_eq!(quote.confidence, PriceConfidence::Solid);
        assert!((quote.chaos_or_exalt_value - 51.6).abs() < 1e-9);
        assert!((quote.divine_value.expect("divine rate set") - 0.516).abs() < 1e-9);
        assert_eq!(quote.sources.len(), 2);
        assert!(quote.note.is_none());
    }

    #[test]
    fn single_source_or_low_volume_is_low_vol() {
        let config = ConsensusConfig::default();

        // Single source even with high volume -> LowVol.
        let single = [sample("poe.ninja", 80.0, 200, 60)];
        assert_eq!(
            evaluate_consensus(&single, &config).confidence,
            PriceConfidence::LowVol
        );

        // Duplicate entries from the same source must not count as two independent sources.
        let dup_source = [
            sample("poe.ninja", 80.0, 100, 120),
            sample("POE.NINJA", 81.0, 100, 30),
        ];
        let dup_quote = evaluate_consensus(&dup_source, &config);
        assert_eq!(dup_quote.confidence, PriceConfidence::LowVol);
        assert_eq!(dup_quote.sources.len(), 1);
        assert!((dup_quote.chaos_or_exalt_value - 81.0).abs() < 1e-9);

        // Two sources with thin volume -> LowVol.
        let thin = [
            sample("poe.ninja", 80.0, 5, 60),
            sample("poe2scout", 82.0, 4, 60),
        ];
        assert_eq!(
            evaluate_consensus(&thin, &config).confidence,
            PriceConfidence::LowVol
        );
    }

    #[test]
    fn correlated_sources_do_not_double_count_volume_or_turnover() {
        let config = ConsensusConfig::default();

        // Each source has 600 Ex turnover (sum would be 1800 >= 1000, max is 600 < 1000) -> LowVol.
        let correlated_turnover = [
            sample("ggg-cx", 10.0, 60, 60),
            sample("poe.ninja", 10.0, 60, 60),
            sample("poe2scout", 10.0, 60, 60),
        ];
        let q = evaluate_consensus(&correlated_turnover, &config);
        assert_eq!(q.confidence, PriceConfidence::LowVol);
        assert!(q.note.as_deref().is_some_and(|n| n.contains("600 ex")));

        // Each source has volume 12 (sum would be 24 >= 20, max is 12 < 20) -> LowVol.
        let correlated_vol = [
            sample("poe.ninja", 200.0, 12, 60),
            sample("poe2scout", 202.0, 12, 60),
        ];
        assert_eq!(
            evaluate_consensus(&correlated_vol, &config).confidence,
            PriceConfidence::LowVol
        );

        // Cheap dead-book across 3 correlated sources each with 120 Ex (< 200 Ex) -> conservative LowVol.
        let dead_three = [
            sample("ggg-cx", 1.2, 100, 60),
            sample("poe.ninja", 1.4, 100, 60),
            sample("poe2scout", 1.5, 100, 60),
        ];
        let dead_q = evaluate_consensus(&dead_three, &config);
        assert_eq!(dead_q.confidence, PriceConfidence::LowVol);
        assert!((dead_q.chaos_or_exalt_value - 1.2).abs() < 1e-12);
        assert!(
            dead_q
                .note
                .as_deref()
                .is_some_and(|n| n.contains("illiquid"))
        );
    }

    #[test]
    fn hourly_ggg_cx_uses_per_source_max_age_and_primary_preference() {
        let config = ConsensusConfig::default(); // max_age_secs = 1800

        // Closed hourly GGG CX digest is 5400s old (1.5h) with max_age_secs = Some(9000):
        // must remain fresh while agreeing with live poe.ninja, and GGG VWAP wins directly.
        let samples = [
            sample_with_max_age("ggg-cx", 42.5, 100, 5400, 9000),
            sample("poe.ninja", 45.0, 500, 120),
            sample("poe2scout", 46.0, 400, 180),
        ];
        let q = evaluate_consensus(&samples, &config);
        assert_eq!(q.confidence, PriceConfidence::Solid);
        assert!((q.chaos_or_exalt_value - 42.5).abs() < 1e-9);
        assert_eq!(q.sources.len(), 3);

        // Once GGG CX exceeds its own 9000s window, it is rejected as stale.
        let expired = [sample_with_max_age("ggg-cx", 42.5, 100, 9001, 9000)];
        let exp_q = evaluate_consensus(&expired, &config);
        assert_eq!(exp_q.confidence, PriceConfidence::Unknown);
        assert!(exp_q.note.as_deref().is_some_and(|n| n.contains("max age")));

        // When liquid GGG CX diverges sharply (>2.5x) from lagging feeds, keep GGG VWAP as LowVol
        // instead of demoting into blank Suspect.
        let diverging = [
            sample_with_max_age("ggg-cx", 40.0, 200, 3600, 9000),
            sample("poe.ninja", 120.0, 200, 60),
        ];
        let div_q = evaluate_consensus(&diverging, &config);
        assert_eq!(div_q.confidence, PriceConfidence::LowVol);
        assert!((div_q.chaos_or_exalt_value - 40.0).abs() < 1e-9);
    }

    #[test]
    fn liquid_ggg_cx_overrides_lagging_aggregator_without_suspect_demotion() {
        let config = ConsensusConfig::default();

        // Liquid GGG CX (vol 40 >= 20, turnover 2000 >= 1000 Ex) + lagging poe2scout (2.0x higher):
        // must resolve to Solid using GGG CX price (not Suspect).
        let samples = [
            sample_with_max_age("ggg-cx", 50.0, 40, 1800, 9000),
            sample("poe2scout", 100.0, 80, 120),
        ];
        let q = evaluate_consensus(&samples, &config);
        assert_eq!(q.confidence, PriceConfidence::Solid);
        assert!((q.chaos_or_exalt_value - 50.0).abs() < 1e-9);
        assert!(q.note.is_none());

        // Extreme divergence (>2.5x) against liquid GGG CX marks LowVol (~price), never Suspect.
        let extreme = [
            sample_with_max_age("ggg-cx", 50.0, 40, 1800, 9000),
            sample("poe2scout", 150.0, 80, 120),
        ];
        let ext_q = evaluate_consensus(&extreme, &config);
        assert_eq!(ext_q.confidence, PriceConfidence::LowVol);
        assert!((ext_q.chaos_or_exalt_value - 50.0).abs() < 1e-9);

        // Illiquid GGG CX (< 20 vol / < 1000 Ex) + diverging aggregator still flags Suspect.
        let illiquid = [
            sample_with_max_age("ggg-cx", 50.0, 5, 1800, 9000),
            sample("poe2scout", 100.0, 80, 120),
        ];
        let ill_q = evaluate_consensus(&illiquid, &config);
        assert_eq!(ill_q.confidence, PriceConfidence::Suspect);
        assert!((ill_q.chaos_or_exalt_value - 75.0).abs() < 1e-9);
    }

    #[test]
    fn diverging_sources_are_flagged_suspect() {
        let config = ConsensusConfig::default();
        let samples = [
            sample("poe.ninja", 40.0, 150, 90),
            sample("poe2scout", 90.0, 10, 90),
        ];

        let quote = evaluate_consensus(&samples, &config);
        assert_eq!(quote.confidence, PriceConfidence::Suspect);
        // Diverging feeds fall back to unweighted median (65.0) rather than letting one feed win.
        assert!((quote.chaos_or_exalt_value - 65.0).abs() < 1e-9);
        assert_eq!(quote.diverging_range_ex, Some((40.0, 90.0)));
        assert!(
            quote
                .note
                .as_deref()
                .is_some_and(|n| n.contains("divergence"))
        );

        // Unrounded diverging_range_ex preserves exact fractional bounds even when note rounds to 1 decimal.
        let fractional = [
            sample("poe.ninja", 1.04, 150, 90),
            sample("poe2scout", 4.04, 150, 90),
        ];
        let frac_quote = evaluate_consensus(&fractional, &config);
        assert_eq!(frac_quote.confidence, PriceConfidence::Suspect);
        assert_eq!(frac_quote.diverging_range_ex, Some((1.04, 4.04)));
        assert!(
            frac_quote
                .note
                .as_deref()
                .is_some_and(|n| n.contains("1.0\u{2013}4.0 Ex"))
        );

        // Legacy cached JSON without `diverging_range_ex` still deserializes cleanly with `None`.
        let legacy = r#"{"chaos_or_exalt_value":2.5,"divine_value":null,"confidence":"Suspect","sources":["poe.ninja"],"note":"diverging: 1.0–4.0 Ex"}"#;
        let parsed: PriceQuote = serde_json::from_str(legacy).expect("legacy JSON");
        assert_eq!(parsed.confidence, PriceConfidence::Suspect);
        assert_eq!(parsed.diverging_range_ex, None);
    }

    #[test]
    fn cheap_spread_is_solid_while_real_or_extreme_divergence_is_suspect() {
        let config = ConsensusConfig::default();

        // Arcanist's Etcher: tiny 0.36 Ex spread (1.38x) on liquid cheap currency -> Solid.
        let etcher = [
            sample("poe.ninja", 0.95, 8_739, 90),
            sample("poe2scout", 1.31, 15_408, 90),
        ];
        let etcher_quote = evaluate_consensus(&etcher, &config);
        assert_eq!(etcher_quote.confidence, PriceConfidence::Solid);
        assert!(etcher_quote.note.is_none());

        // Cheap item above ratio threshold (1.8x) but below min_suspect_abs_spread_ex (0.40 Ex < 1.5 Ex) -> Solid.
        let tiny_spread = [
            sample("poe.ninja", 0.50, 2000, 90),
            sample("poe2scout", 0.90, 2000, 90),
        ];
        assert_eq!(
            evaluate_consensus(&tiny_spread, &config).confidence,
            PriceConfidence::Solid
        );

        // Lesser Resolve Rune: 1.75x ratio and 3.59 Ex spread -> Suspect.
        let rune = [
            sample("poe.ninja", 4.81, 100, 90),
            sample("poe2scout", 8.40, 100, 90),
        ];
        let rune_quote = evaluate_consensus(&rune, &config);
        assert_eq!(rune_quote.confidence, PriceConfidence::Suspect);
        assert!(
            rune_quote
                .note
                .as_deref()
                .is_some_and(|n| n.contains("divergence"))
        );

        // Extreme 10x error on cheap item (0.90 Ex spread < 1.5 Ex, but ratio >= 2.5x) -> Suspect.
        let extreme_cheap = [
            sample("poe.ninja", 0.10, 500, 90),
            sample("poe2scout", 1.00, 500, 90),
        ];
        assert_eq!(
            evaluate_consensus(&extreme_cheap, &config).confidence,
            PriceConfidence::Suspect
        );
    }

    #[test]
    fn stale_only_and_empty_samples_return_unknown() {
        let config = ConsensusConfig {
            max_age_secs: 600,
            ..ConsensusConfig::default()
        };

        let stale = [
            sample("poe.ninja", 120.0, 50, 601),
            sample("poe2scout", 122.0, 50, 900),
        ];
        let stale_quote = evaluate_consensus(&stale, &config);
        assert_eq!(stale_quote.confidence, PriceConfidence::Unknown);
        assert_eq!(stale_quote.sources, Vec::<String>::new());
        assert!((stale_quote.chaos_or_exalt_value - 0.0).abs() < 1e-12);
        assert!(
            stale_quote
                .note
                .as_deref()
                .is_some_and(|n| n.contains("max age"))
        );

        let empty_quote = evaluate_consensus(&[], &config);
        assert_eq!(empty_quote.confidence, PriceConfidence::Unknown);
    }

    #[test]
    fn turnover_gate_hides_cheap_dead_book_downgrades_thin_keeps_rares_and_liquid_cheap() {
        let config = ConsensusConfig::default();

        // (a) Cheap dead-book (Lesser Desert Rune-like): < 200 Ex turnover & < 10 Ex -> conservative
        // LowVol using the lowest source price (1.50 Ex) with an `illiquid` note.
        let dead_book = [
            sample("poe.ninja", 1.50, 50, 60),
            sample("poe2scout", 1.96, 40, 60),
        ];
        let dead_q = evaluate_consensus(&dead_book, &config);
        assert_eq!(dead_q.confidence, PriceConfidence::LowVol);
        assert!((dead_q.chaos_or_exalt_value - 1.50).abs() < 1e-12);
        assert_eq!(dead_q.sources.len(), 2);
        assert!(
            dead_q
                .note
                .as_deref()
                .is_some_and(|n| n.contains("illiquid"))
        );

        // (b) Cheap thin-book (Lesser Glacial Rune-like): 200..1000 Ex turnover -> LowVol even with high unit vol.
        let thin_book = [
            sample("poe.ninja", 1.87, 120, 60),
            sample("poe2scout", 2.20, 140, 60),
        ];
        let thin_q = evaluate_consensus(&thin_book, &config);
        assert_eq!(thin_q.confidence, PriceConfidence::LowVol);
        assert!(thin_q.chaos_or_exalt_value > 1.8);
        assert!(
            thin_q
                .note
                .as_deref()
                .is_some_and(|n| n.contains("turnover"))
        );

        // (c) Rare expensive low-vol item (>= 10 Ex, tiny turnover < 200 Ex) -> LowVol (not hidden).
        let rare_jackpot = [
            sample("poe.ninja", 45.0, 1, 60),
            sample("poe2scout", 47.0, 1, 60),
        ];
        let rare_q = evaluate_consensus(&rare_jackpot, &config);
        assert_eq!(rare_q.confidence, PriceConfidence::LowVol);
        assert!((rare_q.chaos_or_exalt_value - 46.0).abs() < 1e-9);

        // Exact bypass boundary (10.0 Ex, single unit -> 10 Ex turnover) stays visible as LowVol.
        let bypass_edge = [sample("poe.ninja", 10.0, 1, 60)];
        assert_eq!(
            evaluate_consensus(&bypass_edge, &config).confidence,
            PriceConfidence::LowVol
        );

        // (d) Liquid cheap currency (Transmute-like): low unit price, >= 1000 Ex max turnover -> Solid.
        let transmute = [
            sample("poe.ninja", 0.10, 12_000, 60),
            sample("poe2scout", 0.12, 12_000, 60),
        ];
        let transmute_q = evaluate_consensus(&transmute, &config);
        assert_eq!(transmute_q.confidence, PriceConfidence::Solid);
        assert!(transmute_q.note.is_none());
    }

    #[test]
    fn price_fixer_flood_from_one_account_is_deduped_and_rejected() {
        let config = ConsensusConfig::default();
        let mut listings = Vec::new();
        for _ in 0..20 {
            listings.push(listing("PriceFixer99", 1.0));
        }
        listings.extend([
            listing("legit_a", 95.0),
            listing("legit_b", 98.0),
            listing("legit_c", 100.0),
            listing("legit_d", 102.0),
            listing("legit_e", 105.0),
        ]);

        let est = estimate_from_listings(&listings, &config).expect("valid estimate");
        assert_eq!(est.unique_sellers, 6);
        assert_eq!(est.rejected_outliers, 1);
        assert_eq!(est.kept_sellers, 5);
        assert!((est.price_ex - 100.0).abs() < 1e-9);
    }

    #[test]
    fn flat_legit_cluster_still_rejects_single_fixer_without_dropping_tight_prices() {
        let config = ConsensusConfig::default();
        let with_fixer = [
            listing("fixer", 5.0),
            listing("s1", 100.0),
            listing("s2", 100.0),
            listing("s3", 100.0),
            listing("s4", 100.0),
        ];
        let est = estimate_from_listings(&with_fixer, &config).expect("valid estimate");
        assert_eq!(est.rejected_outliers, 1);
        assert!((est.price_ex - 100.0).abs() < 1e-9);

        let tight_legit = [
            listing("s1", 99.0),
            listing("s2", 100.0),
            listing("s3", 100.0),
            listing("s4", 100.0),
            listing("s5", 101.0),
        ];
        let tight_est = estimate_from_listings(&tight_legit, &config).expect("valid estimate");
        assert_eq!(tight_est.rejected_outliers, 0);
        assert_eq!(tight_est.kept_sellers, 5);
    }

    #[test]
    fn legit_two_listing_market_is_not_falsely_discarded() {
        let config = ConsensusConfig::default();
        let listings = [listing("seller_a", 40.0), listing("seller_b", 44.0)];

        let est = estimate_from_listings(&listings, &config).expect("valid estimate");
        assert_eq!(est.unique_sellers, 2);
        assert_eq!(est.kept_sellers, 2);
        assert_eq!(est.rejected_outliers, 0);
        assert!((est.price_ex - 42.0).abs() < 1e-9);
    }

    #[test]
    fn illiquid_ggg_cx_does_not_inherit_other_source_liquidity_or_confirm_solid() {
        let config = ConsensusConfig::default();

        // Illiquid 1-unit GGG CX sample at 2 Ex must NEVER inherit poe.ninja's 10,000-unit
        // liquidity to become `Solid 2 Ex`.
        let samples = [
            sample_with_max_age("ggg-cx", 2.0, 1, 3600, 10_800),
            sample("poe.ninja", 1.0, 10_000, 60),
        ];
        let q = evaluate_consensus(&samples, &config);
        assert_eq!(q.confidence, PriceConfidence::LowVol);
        assert!(
            (q.chaos_or_exalt_value - (10_002.0 / 10_001.0)).abs() < 1e-9,
            "expected volume-weighted consensus ~1.0001 Ex, got {}",
            q.chaos_or_exalt_value
        );

        // Likewise, a 1-unit illiquid secondary feed cannot confirm `Solid` for a single liquid feed.
        let one_unit_confirm = [
            sample("poe.ninja", 10.0, 200, 60),
            sample("poe2scout", 10.5, 1, 60),
        ];
        assert_eq!(
            evaluate_consensus(&one_unit_confirm, &config).confidence,
            PriceConfidence::LowVol
        );
    }

    #[test]
    fn suspect_divergence_note_includes_min_max_range_and_source_values() {
        let config = ConsensusConfig::default();
        let samples = [
            sample("poe.ninja", 1.0, 100, 60),
            sample("poe2scout", 21.0, 100, 60),
        ];
        let q = evaluate_consensus(&samples, &config);
        assert_eq!(q.confidence, PriceConfidence::Suspect);
        let note = q.note.as_deref().expect("suspect note");
        assert!(
            note.contains("diverging: 1.0\u{2013}21.0 Ex"),
            "unexpected suspect note: {note}"
        );
        assert!(note.contains("poe.ninja=1.0"), "note={note}");
        assert!(note.contains("poe2scout=21.0"), "note={note}");
    }
}
