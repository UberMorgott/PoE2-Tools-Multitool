use std::cmp::Ordering;

use crate::graph::Outcome;

/// Pre-allocated zero-allocation workspace for exact `O(M^2)` Plackett-Luce Desecration evaluation.
#[derive(Clone, Debug, Default)]
pub struct DesecrationScratch {
    indices: Vec<usize>,
    weights: Vec<f64>,
    prefix_sum: Vec<f64>,
    suffix_sum: Vec<f64>,
    probs: Vec<f64>,
}

impl DesecrationScratch {
    /// Allocates buffers sized for up to `max_outcomes` candidates per Desecration action.
    #[must_use]
    pub fn with_capacity(max_outcomes: usize) -> Self {
        Self {
            indices: vec![0; max_outcomes],
            weights: vec![0.0; max_outcomes],
            prefix_sum: vec![0.0; max_outcomes],
            suffix_sum: vec![0.0; max_outcomes],
            probs: vec![0.0; max_outcomes],
        }
    }

    #[must_use]
    pub fn capacity(&self) -> usize {
        self.indices.len()
    }

    /// Winner probabilities computed by the most recent [`desecration_winner_probs`] call,
    /// indexed by original outcome index `0..outcomes.len()`.
    #[must_use]
    pub fn probs(&self, len: usize) -> &[f64] {
        &self.probs[..len]
    }

    /// Positive-weight outcome indices sorted worst-to-best from the most recent evaluation.
    #[must_use]
    pub(crate) fn sorted_indices(&self, positive_count: usize) -> &[usize] {
        &self.indices[..positive_count]
    }
}

/// Deterministic comparison for minimization: smaller value wins; ties break by smaller rank, then index.
#[inline]
#[must_use]
pub fn is_better_min_ranked(
    v_a: f64,
    rank_a: u32,
    idx_a: usize,
    v_b: f64,
    rank_b: u32,
    idx_b: usize,
) -> bool {
    match v_a.total_cmp(&v_b) {
        Ordering::Less => true,
        Ordering::Greater => false,
        Ordering::Equal => match rank_a.cmp(&rank_b) {
            Ordering::Less => true,
            Ordering::Greater => false,
            Ordering::Equal => idx_a < idx_b,
        },
    }
}

/// Deterministic comparison for minimization: smaller value is better; ties break by smaller index.
#[inline]
#[must_use]
pub fn is_better_min(v_a: f64, idx_a: usize, v_b: f64, idx_b: usize) -> bool {
    is_better_min_ranked(v_a, 0, idx_a, v_b, 0, idx_b)
}

/// Deterministic comparison for maximization: larger value is better; ties break by smaller index.
#[inline]
#[must_use]
pub fn is_better_max(v_a: f64, idx_a: usize, v_b: f64, idx_b: usize) -> bool {
    match v_a.total_cmp(&v_b) {
        Ordering::Greater => true,
        Ordering::Less => false,
        Ordering::Equal => idx_a < idx_b,
    }
}

/// Computes exact Plackett-Luce winner probabilities with optional state tie-break ranks
/// (e.g. hop distance to `GOAL`, smaller preferred on equal value) in `O(M^2)` time and
/// **0 heap allocations**.
///
/// Uses exclusively disjoint positive sums and suffix-scaled recurrences (`B_m in [0, 1]`) so
/// intermediate values never overflow or cancel even on extreme weight ratios (`1e-310..1e16`).
pub fn desecration_winner_probs_ranked(
    outcomes: &[Outcome],
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    maximize: bool,
    scratch: &mut DesecrationScratch,
) -> (f64, usize) {
    let m = outcomes.len();
    debug_assert!(
        m <= scratch.capacity(),
        "DesecrationScratch capacity exceeded"
    );

    if m == 0 || m > scratch.capacity() {
        return (if maximize { 0.0 } else { f64::INFINITY }, 0);
    }

    scratch.probs[..m].fill(0.0);

    let mut k = 0usize;
    let mut max_w = 0.0f64;
    for (idx, o) in outcomes.iter().enumerate() {
        if o.weight > 0.0 && o.weight.is_finite() {
            scratch.indices[k] = idx;
            k += 1;
            if o.weight > max_w {
                max_w = o.weight;
            }
        }
    }

    if k == 0 || max_w <= 0.0 {
        return (if maximize { 0.0 } else { f64::INFINITY }, 0);
    }

    // Sort positive-weight outcomes WORST-to-BEST in-place (zero heap allocations).
    let indices = &mut scratch.indices[..k];
    indices.sort_unstable_by(|&a, &b| {
        if a == b {
            return Ordering::Equal;
        }
        let sa = outcomes[a].next_state as usize;
        let sb = outcomes[b].next_state as usize;
        let va = values[sa];
        let vb = values[sb];
        let b_beats_a = if maximize {
            is_better_max(vb, b, va, a)
        } else {
            let ra = tie_ranks.map_or(0, |r| r[sa]);
            let rb = tie_ranks.map_or(0, |r| r[sb]);
            is_better_min_ranked(vb, rb, b, va, ra, a)
        };
        if b_beats_a {
            Ordering::Less
        } else {
            Ordering::Greater
        }
    });

    if k <= 3 {
        let best_orig = scratch.indices[k - 1];
        scratch.probs[best_orig] = 1.0;
        return (values[outcomes[best_orig].next_state as usize], k);
    }

    // Divide directly by `max_w` (never `1.0 / max_w`, which overflows for subnormal `max_w`).
    let mut running = 0.0f64;
    for pos in 0..k {
        let w = outcomes[scratch.indices[pos]].weight / max_w;
        scratch.weights[pos] = w;
        scratch.prefix_sum[pos] = running;
        running += w;
    }
    let total_w = running;

    let mut suffix = 0.0f64;
    for pos in (0..k).rev() {
        scratch.suffix_sum[pos] = suffix;
        suffix += scratch.weights[pos];
    }

    (
        plackett_luce_sweep(outcomes, values, k, total_w, scratch),
        k,
    )
}

/// Computes exact Plackett-Luce winner probabilities in `O(M^2)` time and **0 heap allocations**.
pub fn desecration_winner_probs(
    outcomes: &[Outcome],
    values: &[f64],
    maximize: bool,
    scratch: &mut DesecrationScratch,
) -> (f64, usize) {
    desecration_winner_probs_ranked(outcomes, values, None, maximize, scratch)
}

fn plackett_luce_sweep(
    outcomes: &[Outcome],
    values: &[f64],
    k: usize,
    total_w: f64,
    scratch: &mut DesecrationScratch,
) -> f64 {
    // Suffix-scaled recurrence:
    //   B_pos = S_rem(pos) * A_pos = P(draws 1 & 2 in S_pos, draw 3 in {pos..k}) in [0, 1].
    // Every intermediate ratio and accumulator stays strictly bounded in [0, 1].
    let mut b_scaled = 0.0f64;
    let mut expected = 0.0f64;
    let mut saw_pos_inf = false;
    let mut saw_neg_inf = false;

    for pos in 0..k {
        let wm = scratch.weights[pos];
        let suffix_m = scratch.suffix_sum[pos];
        let rem_from_m = wm + suffix_m;
        let rem_without_m = scratch.prefix_sum[pos] + suffix_m;
        let ratio_m = wm / total_w;

        let prob_third = if rem_from_m > 0.0 {
            (wm / rem_from_m) * b_scaled
        } else {
            0.0
        };

        let mut sum_p12 = 0.0f64;
        let mut delta_b = 0.0f64;
        let mut mid_sum = 0.0f64;

        for i in (0..pos).rev() {
            let wi = scratch.weights[i];
            let prefix_without_i = scratch.prefix_sum[i] + mid_sum;
            let rem_without_i = scratch.prefix_sum[i] + scratch.suffix_sum[i];
            let rem_without_i_and_m = prefix_without_i + suffix_m;

            // Both r1 and r2 are joint probabilities of an ordered pair, bounded in [0, 1].
            let r1 = ratio_m * (wi / rem_without_m);
            let r2 = (wi / total_w) * (wm / rem_without_i);
            let pair_p = r1 + r2;

            if rem_without_i_and_m > 0.0 {
                sum_p12 += pair_p * (prefix_without_i / rem_without_i_and_m);
                delta_b += pair_p * (suffix_m / rem_without_i_and_m);
            }
            mid_sum += wi;
        }

        let prob_pos = sum_p12 + prob_third;
        let orig_idx = scratch.indices[pos];
        scratch.probs[orig_idx] = prob_pos;

        b_scaled = if rem_from_m > 0.0 {
            b_scaled * (suffix_m / rem_from_m) + delta_b
        } else {
            0.0
        };

        if prob_pos > 0.0 {
            let v = values[outcomes[orig_idx].next_state as usize];
            if v.is_nan() {
                return f64::NAN;
            }
            if v == f64::INFINITY {
                saw_pos_inf = true;
            } else if v == f64::NEG_INFINITY {
                saw_neg_inf = true;
            } else {
                expected += prob_pos * v;
            }
        }
    }

    match (saw_pos_inf, saw_neg_inf) {
        (true, true) => f64::NAN,
        (true, false) => f64::INFINITY,
        (false, true) => f64::NEG_INFINITY,
        (false, false) => expected,
    }
}

/// Exact `O(M^2)` expected minimum value over a sequential draw of 3 distinct outcomes
/// without replacement (Plackett-Luce model). Performs **0 heap allocations**.
#[must_use]
pub fn desecration_expected_min(
    outcomes: &[Outcome],
    values: &[f64],
    scratch: &mut DesecrationScratch,
) -> f64 {
    desecration_winner_probs(outcomes, values, false, scratch).0
}

/// Exact `O(M^2)` expected maximum value over a sequential draw of 3 distinct outcomes
/// without replacement (used by budget-risk DP). Performs **0 heap allocations**.
#[must_use]
pub fn desecration_expected_max(
    outcomes: &[Outcome],
    values: &[f64],
    scratch: &mut DesecrationScratch,
) -> f64 {
    desecration_winner_probs(outcomes, values, true, scratch).0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn brute_force_expected_min(outcomes: &[Outcome], values: &[f64]) -> f64 {
        let pos: Vec<&Outcome> = outcomes.iter().filter(|o| o.weight > 0.0).collect();
        let m = pos.len();
        if m == 0 {
            return f64::INFINITY;
        }
        if m <= 3 {
            return pos
                .iter()
                .map(|o| values[o.next_state as usize])
                .fold(f64::INFINITY, f64::min);
        }

        let total: f64 = pos.iter().map(|o| o.weight).sum();
        let mut expected = 0.0f64;
        for a in 0..m {
            let wa = pos[a].weight;
            let pa = wa / total;
            let rem_a: f64 = pos
                .iter()
                .enumerate()
                .filter(|&(i, _)| i != a)
                .map(|(_, o)| o.weight)
                .sum();
            for b in 0..m {
                if b == a {
                    continue;
                }
                let wb = pos[b].weight;
                let pb = wb / rem_a;
                let rem_ab: f64 = pos
                    .iter()
                    .enumerate()
                    .filter(|&(i, _)| i != a && i != b)
                    .map(|(_, o)| o.weight)
                    .sum();
                for c in 0..m {
                    if c == a || c == b {
                        continue;
                    }
                    let wc = pos[c].weight;
                    let pc = wc / rem_ab;
                    let v = values[pos[a].next_state as usize]
                        .min(values[pos[b].next_state as usize])
                        .min(values[pos[c].next_state as usize]);
                    expected += pa * pb * pc * v;
                }
            }
        }
        expected
    }

    struct SplitMix64(u64);
    impl SplitMix64 {
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }
        fn next_f64(&mut self) -> f64 {
            (self.next_u64() >> 11) as f64 * (1.0 / ((1u64 << 53) as f64))
        }
    }

    #[test]
    fn matches_brute_force_on_250_random_unequal_weight_sets() {
        let mut rng = SplitMix64(0xDEAD_BEEF_CAFE_1234);
        let mut scratch = DesecrationScratch::with_capacity(24);
        let mut outcomes = Vec::with_capacity(24);
        let mut values = Vec::with_capacity(24);

        for case in 0..250 {
            let m = 1 + (rng.next_u64() as usize % 14);
            outcomes.clear();
            values.clear();
            for i in 0..m {
                let w = if case % 7 == 0 && i == 0 {
                    10_000.0
                } else {
                    1.0 + (rng.next_f64() * 999.0).floor()
                };
                let v = if case % 5 == 0 {
                    (rng.next_u64() % 4) as f64 * 12.5 - 5.0
                } else {
                    rng.next_f64() * 500.0 - 50.0
                };
                outcomes.push(Outcome {
                    next_state: i as u32,
                    weight: w,
                });
                values.push(v);
            }

            let fast = desecration_expected_min(&outcomes, &values, &mut scratch);
            let exact = brute_force_expected_min(&outcomes, &values);
            let err = (fast - exact).abs();
            assert!(
                err < 1e-11,
                "case {case} (m={m}): fast={fast} exact={exact} err={err}"
            );

            let prob_sum: f64 = scratch.probs(m).iter().sum();
            assert!(
                (prob_sum - 1.0).abs() < 1e-12,
                "case {case}: prob_sum={prob_sum}"
            );
        }
    }

    #[test]
    fn extreme_weight_ratios_1e16_and_subnormal_1e_310_never_overflow() {
        let mut scratch = DesecrationScratch::with_capacity(4);

        // 1e16 vs 1
        let outcomes = [
            Outcome {
                next_state: 0,
                weight: 1e16,
            },
            Outcome {
                next_state: 1,
                weight: 1.0,
            },
            Outcome {
                next_state: 2,
                weight: 1.0,
            },
            Outcome {
                next_state: 3,
                weight: 1.0,
            },
        ];
        let values = [100.0, 30.0, 20.0, 10.0];
        let fast = desecration_expected_min(&outcomes, &values, &mut scratch);
        let exact = brute_force_expected_min(&outcomes, &values);
        let prob_sum: f64 = scratch.probs(4).iter().sum();
        assert!((prob_sum - 1.0).abs() < 1e-12, "prob_sum={prob_sum}");
        assert!((fast - exact).abs() < 1e-11, "fast={fast}, exact={exact}");

        // Subnormal 1e-310 mixed with 1.0 (both orderings)
        let sub_a = [
            Outcome {
                next_state: 0,
                weight: 1e-310,
            },
            Outcome {
                next_state: 1,
                weight: 1e-310,
            },
            Outcome {
                next_state: 2,
                weight: 1.0,
            },
            Outcome {
                next_state: 3,
                weight: 1.0,
            },
        ];
        let ones = [1.0, 1.0, 1.0, 1.0];
        let res_a = desecration_expected_min(&sub_a, &ones, &mut scratch);
        assert!(
            res_a.is_finite() && (res_a - 1.0).abs() < 1e-12,
            "res_a={res_a}"
        );

        let sub_b = [
            Outcome {
                next_state: 0,
                weight: 1.0,
            },
            Outcome {
                next_state: 1,
                weight: 1.0,
            },
            Outcome {
                next_state: 2,
                weight: 1e-310,
            },
            Outcome {
                next_state: 3,
                weight: 1e-310,
            },
        ];
        let res_b = desecration_expected_min(&sub_b, &ones, &mut scratch);
        assert!(
            res_b.is_finite() && (res_b - 1.0).abs() < 1e-12,
            "res_b={res_b}"
        );

        // All subnormal weights (max_w = 1e-310 -> 1.0 / max_w would overflow!)
        let all_sub = [
            Outcome {
                next_state: 0,
                weight: 1e-310,
            },
            Outcome {
                next_state: 1,
                weight: 2e-310,
            },
            Outcome {
                next_state: 2,
                weight: 3e-310,
            },
            Outcome {
                next_state: 3,
                weight: 4e-310,
            },
        ];
        let res_sub = desecration_expected_min(&all_sub, &ones, &mut scratch);
        assert!(
            res_sub.is_finite() && (res_sub - 1.0).abs() < 1e-12,
            "res_sub={res_sub}"
        );
    }

    #[test]
    fn handles_small_m_and_zero_weights() {
        let outcomes = [
            Outcome {
                next_state: 0,
                weight: 0.0,
            },
            Outcome {
                next_state: 1,
                weight: 5.0,
            },
            Outcome {
                next_state: 2,
                weight: 10.0,
            },
        ];
        let values = [1.0, 40.0, 25.0];
        let mut scratch = DesecrationScratch::with_capacity(4);

        let min_v = desecration_expected_min(&outcomes, &values, &mut scratch);
        assert!((min_v - 25.0).abs() < 1e-12);
        assert!((scratch.probs(3)[2] - 1.0).abs() < 1e-12);
        assert!((scratch.probs(3)[0] - 0.0).abs() < 1e-12);

        let max_v = desecration_expected_max(&outcomes, &values, &mut scratch);
        assert!((max_v - 40.0).abs() < 1e-12);
    }
}
