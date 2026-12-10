use std::cmp::Ordering;

use crate::graph::{ActionKind, Outcome};

/// Pre-allocated zero-allocation workspace for exact `O(M^2)` Plackett-Luce & Lich Desecration evaluation.
#[derive(Clone, Debug, Default)]
pub struct DesecrationScratch {
    indices: Vec<usize>,
    weights: Vec<f64>,
    prefix_sum: Vec<f64>,
    suffix_sum: Vec<f64>,
    tmp_suffix: Vec<f64>,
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
            tmp_suffix: vec![0.0; max_outcomes],
            probs: vec![0.0; max_outcomes],
        }
    }

    #[must_use]
    pub fn capacity(&self) -> usize {
        self.indices.len()
    }

    /// Grows internal scratch buffers if needed so they can hold `max_outcomes` candidates.
    pub fn ensure_capacity(&mut self, max_outcomes: usize) {
        if self.indices.len() < max_outcomes {
            self.indices.resize(max_outcomes, 0);
            self.weights.resize(max_outcomes, 0.0);
            self.prefix_sum.resize(max_outcomes, 0.0);
            self.suffix_sum.resize(max_outcomes, 0.0);
            self.tmp_suffix.resize(max_outcomes, 0.0);
            self.probs.resize(max_outcomes, 0.0);
        }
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

/// Computes exact Lich-guaranteed winner probabilities (`X_1 ~ L`, `(X_2, X_3)` drawn without
/// replacement from `Pool \ {X_1}`) in `O(M log M + |L| * M)` time and **0 heap allocations**.
///
/// Outcomes `0..lich_count` form the guaranteed Lich sub-pool `L`; outcomes `lich_count..m` are
/// the rest of the Desecration pool. Uses strictly disjoint positive prefix/suffix sums and
/// bounded `B in [0, 1]` so extreme weight ratios (`1e-310..1e16`) never cancel or overflow.
#[allow(clippy::too_many_lines)]
pub fn desecration_lich_winner_probs_ranked(
    outcomes: &[Outcome],
    lich_count: usize,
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

    if m == 0 || m > scratch.capacity() || lich_count == 0 || lich_count > m {
        return (if maximize { 0.0 } else { f64::INFINITY }, 0);
    }

    scratch.probs[..m].fill(0.0);

    let mut k = 0usize;
    let mut max_w = 0.0f64;
    let mut max_w_idx = usize::MAX;
    let mut max_w_count = 0usize;
    let mut second_max_w = 0.0f64;
    let mut max_lich_w = 0.0f64;
    for (idx, o) in outcomes.iter().enumerate() {
        if o.weight > 0.0 && o.weight.is_finite() {
            scratch.indices[k] = idx;
            k += 1;
            if o.weight > max_w {
                second_max_w = max_w;
                max_w = o.weight;
                max_w_idx = idx;
                max_w_count = 1;
            } else if o.weight.to_bits() == max_w.to_bits() {
                max_w_count += 1;
            } else if o.weight > second_max_w {
                second_max_w = o.weight;
            }
            if idx < lich_count && o.weight > max_lich_w {
                max_lich_w = o.weight;
            }
        }
    }

    // Must verify positive-weight Lich membership BEFORE the `k <= 3` shortcut.
    if k == 0 || max_w <= 0.0 || max_lich_w <= 0.0 {
        return (if maximize { 0.0 } else { f64::INFINITY }, 0);
    }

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

    let mut running = 0.0f64;
    let mut total_lich_w = 0.0f64;
    for pos in 0..k {
        let orig = scratch.indices[pos];
        let raw_w = outcomes[orig].weight;
        let w = raw_w / max_w;
        scratch.weights[pos] = w;
        scratch.prefix_sum[pos] = running;
        running += w;
        if orig < lich_count {
            total_lich_w += raw_w / max_lich_w;
        }
    }
    if total_lich_w <= 0.0 {
        return (if maximize { 0.0 } else { f64::INFINITY }, 0);
    }

    let mut suffix = 0.0f64;
    for pos in (0..k).rev() {
        scratch.suffix_sum[pos] = suffix;
        suffix += scratch.weights[pos];
    }

    // For each Lich draw `l`, compute exact distribution of `max(X_2, X_3)` drawn without
    // replacement from `Pool \ {l}` and accumulate into `winner = max(l, m)`.
    for l in 0..k {
        let orig_l = scratch.indices[l];
        if orig_l >= lich_count {
            continue;
        }
        let p_l = (outcomes[orig_l].weight / max_lich_w) / total_lich_w;
        if p_l <= 0.0 {
            continue;
        }

        // If `l` is the unique dominant weight (e.g. `1e16` vs `1e-310`), rescale `Pool \ {l}`
        // by `second_max_w` so remaining weights never underflow to 0.
        let need_rescale = orig_l == max_w_idx
            && max_w_count == 1
            && second_max_w > 0.0
            && (scratch.prefix_sum[l] + scratch.suffix_sum[l]) <= 0.0;

        let r_total = if need_rescale {
            let mut run_after = 0.0f64;
            for i in (0..k).rev() {
                if i == l {
                    scratch.tmp_suffix[i] = run_after;
                } else {
                    scratch.tmp_suffix[i] = run_after;
                    run_after += outcomes[scratch.indices[i]].weight / second_max_w;
                }
            }
            run_after
        } else {
            let rt = scratch.prefix_sum[l] + scratch.suffix_sum[l];
            if rt <= 0.0 {
                continue;
            }
            // Disjoint positive suffix sums excluding `l` for positions `0..l`.
            let mut run_after = scratch.suffix_sum[l];
            for i in (0..l).rev() {
                scratch.tmp_suffix[i] = run_after;
                run_after += scratch.weights[i];
            }
            rt
        };
        if r_total <= 0.0 {
            continue;
        }

        let mut p_worse = 0.0f64;
        let mut b_scaled = 0.0f64;
        for pos in 0..k {
            if pos == l {
                continue;
            }
            let wm = if need_rescale {
                outcomes[scratch.indices[pos]].weight / second_max_w
            } else {
                scratch.weights[pos]
            };
            let t_better = if need_rescale || pos < l {
                scratch.tmp_suffix[pos]
            } else {
                scratch.suffix_sum[pos]
            };
            let s_from_m = wm + t_better;
            let rem_no_m = p_worse + t_better;

            let term1 = if rem_no_m > 0.0 {
                (wm / r_total) * (p_worse / rem_no_m)
            } else {
                0.0
            };
            let term2 = if s_from_m > 0.0 {
                (wm / s_from_m) * b_scaled
            } else {
                0.0
            };
            let p_m = term1 + term2;
            let winner_pos = if pos > l { pos } else { l };
            scratch.probs[scratch.indices[winner_pos]] += p_l * p_m;

            let b_carry = if s_from_m > 0.0 {
                b_scaled * (t_better / s_from_m)
            } else {
                0.0
            };
            let b_add = if rem_no_m > 0.0 {
                (wm / r_total) * (t_better / rem_no_m)
            } else {
                0.0
            };
            b_scaled = b_carry + b_add;
            p_worse += wm;
        }
    }

    let mut expected = 0.0f64;
    let mut saw_pos_inf = false;
    let mut saw_neg_inf = false;
    for pos in 0..k {
        let orig_idx = scratch.indices[pos];
        let prob_pos = scratch.probs[orig_idx];
        if prob_pos > 0.0 {
            let v = values[outcomes[orig_idx].next_state as usize];
            if v.is_nan() {
                return (f64::NAN, k);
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

    let out_val = match (saw_pos_inf, saw_neg_inf) {
        (true, true) => f64::NAN,
        (true, false) => f64::INFINITY,
        (false, true) => f64::NEG_INFINITY,
        (false, false) => expected,
    };
    (out_val, k)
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

fn apply_echo_linear(
    outcomes: &[Outcome],
    values: &[f64],
    mu2: f64,
    k: usize,
    maximize: bool,
    scratch: &mut DesecrationScratch,
) -> (f64, usize) {
    if k == 0 || !mu2.is_finite() {
        return (mu2, k);
    }

    let m = outcomes.len();
    let mut q_reroll = 0.0f64;
    for (idx, o) in outcomes.iter().enumerate().take(m) {
        let p = scratch.probs[idx];
        if p <= 0.0 {
            continue;
        }
        let v = values[o.next_state as usize];
        let should_reroll = if maximize { v < mu2 } else { v > mu2 };
        if should_reroll {
            q_reroll += p;
        }
    }

    let mut expected = 0.0f64;
    let mut saw_pos_inf = false;
    let mut saw_neg_inf = false;
    for (idx, o) in outcomes.iter().enumerate().take(m) {
        let p = scratch.probs[idx];
        if p <= 0.0 {
            continue;
        }
        let v = values[o.next_state as usize];
        let should_reroll = if maximize { v < mu2 } else { v > mu2 };
        let p_echo = if should_reroll {
            p * q_reroll
        } else {
            p * (1.0 + q_reroll)
        };
        scratch.probs[idx] = p_echo;
        if p_echo > 0.0 {
            if v.is_nan() {
                return (f64::NAN, k);
            }
            if v == f64::INFINITY {
                saw_pos_inf = true;
            } else if v == f64::NEG_INFINITY {
                saw_neg_inf = true;
            } else {
                expected += p_echo * v;
            }
        }
    }

    let out_val = match (saw_pos_inf, saw_neg_inf) {
        (true, true) => f64::NAN,
        (true, false) => f64::INFINITY,
        (false, true) => f64::NEG_INFINITY,
        (false, false) => expected,
    };
    (out_val, k)
}

fn apply_echo_entropic(
    outcomes: &[Outcome],
    values: &[f64],
    mu2_lin: f64,
    k: usize,
    theta: f64,
    scratch: &mut DesecrationScratch,
) -> (f64, usize) {
    if k == 0 || !mu2_lin.is_finite() {
        return (mu2_lin, k);
    }

    let m = outcomes.len();
    let mut m_all = f64::NEG_INFINITY;
    let mut total_p = 0.0f64;
    for (idx, o) in outcomes.iter().enumerate().take(m) {
        let p = scratch.probs[idx];
        if p <= 0.0 {
            continue;
        }
        let v = values[o.next_state as usize];
        if !v.is_finite() {
            return (v, k);
        }
        total_p += p;
        if v > m_all {
            m_all = v;
        }
    }
    if total_p <= 0.0 {
        return (f64::INFINITY, k);
    }

    let mut delta = 0.0f64;
    for (idx, o) in outcomes.iter().enumerate().take(m) {
        let p = scratch.probs[idx];
        if p > 0.0 {
            let z = theta * (values[o.next_state as usize] - m_all);
            delta += (p / total_p) * z.exp_m1();
        }
    }
    let ln_cond = if delta > -0.5 && delta.is_finite() {
        delta.ln_1p()
    } else {
        let mut cond_sum = 0.0f64;
        for (idx, o) in outcomes.iter().enumerate().take(m) {
            let p = scratch.probs[idx];
            if p > 0.0 {
                let z = theta * (values[o.next_state as usize] - m_all);
                cond_sum += (p / total_p) * z.exp();
            }
        }
        cond_sum.ln()
    };
    let j_reroll = m_all + ln_cond / theta;
    if !j_reroll.is_finite() {
        return (j_reroll, k);
    }

    let mut q_reroll = 0.0f64;
    for (idx, o) in outcomes.iter().enumerate().take(m) {
        let p = scratch.probs[idx];
        if p > 0.0 && values[o.next_state as usize] > j_reroll {
            q_reroll += p;
        }
    }
    for (idx, o) in outcomes.iter().enumerate().take(m) {
        let p = scratch.probs[idx];
        if p <= 0.0 {
            continue;
        }
        scratch.probs[idx] = if values[o.next_state as usize] > j_reroll {
            p * q_reroll
        } else {
            p * (1.0 + q_reroll)
        };
    }

    (j_reroll, k)
}

/// Computes exact `O(M^2)` optimal-stopping winner probabilities for `Omen of Abyssal Echoes`
/// (`DesecrationChoose3Echo`) with **0 heap allocations**:
///
/// Reveal #1 yields best-of-3 `X` with distribution `p_i` and second-reveal expectation `mu2 = E[X]`.
/// Keep reveal #1 iff it is at least as good as `mu2` (`v <= mu2` for minimize, `v >= mu2` for
/// maximize); otherwise reroll once independently. The exact total transition probability is:
/// `p_echo[i] = p_i * (1_keep(i) + q_reroll)`, satisfying `sum p_echo = 1` and
/// `sum p_echo[i] * v_i = E[min(X, mu2)]` (or `E[max(X, mu2)]` when `maximize == true`).
pub fn desecration_echo_winner_probs_ranked(
    outcomes: &[Outcome],
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    maximize: bool,
    scratch: &mut DesecrationScratch,
) -> (f64, usize) {
    let (mu2, k) = desecration_winner_probs_ranked(outcomes, values, tie_ranks, maximize, scratch);
    apply_echo_linear(outcomes, values, mu2, k, maximize, scratch)
}

/// Computes exact `O(M^2)` entropic optimal-stopping threshold `J_reroll` and effective transition
/// probabilities `p_echo[i]` for `Omen of Abyssal Echoes` under risk-aversion `theta > 0`
/// with **0 heap allocations**.
///
/// Keep reveal #1 iff `J[s_i] <= J_reroll` where `J_reroll = (1/theta) * ln(E[exp(theta * J(X))])`.
pub fn desecration_echo_entropic_probs_ranked(
    outcomes: &[Outcome],
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    theta: f64,
    scratch: &mut DesecrationScratch,
) -> (f64, usize) {
    let (mu2_lin, k) = desecration_winner_probs_ranked(outcomes, values, tie_ranks, false, scratch);
    apply_echo_entropic(outcomes, values, mu2_lin, k, theta, scratch)
}

/// Dispatches exact winner probabilities for any Desecration `ActionKind` (`Choose3`, `Echo`,
/// `Lich`, or `LichEcho`) with **0 heap allocations**.
pub fn desecration_action_probs_ranked(
    kind: ActionKind,
    outcomes: &[Outcome],
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    maximize: bool,
    scratch: &mut DesecrationScratch,
) -> (f64, usize) {
    match kind {
        ActionKind::DesecrationChoose3Echo => {
            desecration_echo_winner_probs_ranked(outcomes, values, tie_ranks, maximize, scratch)
        }
        ActionKind::DesecrationChoose3Lich { lich_count } => desecration_lich_winner_probs_ranked(
            outcomes,
            usize::from(lich_count),
            values,
            tie_ranks,
            maximize,
            scratch,
        ),
        ActionKind::DesecrationChoose3LichEcho { lich_count } => {
            let (mu2, k) = desecration_lich_winner_probs_ranked(
                outcomes,
                usize::from(lich_count),
                values,
                tie_ranks,
                maximize,
                scratch,
            );
            apply_echo_linear(outcomes, values, mu2, k, maximize, scratch)
        }
        ActionKind::DesecrationChoose3 | ActionKind::Stochastic => {
            desecration_winner_probs_ranked(outcomes, values, tie_ranks, maximize, scratch)
        }
    }
}

/// Dispatches exact entropic Echo stopping threshold `J_reroll` and effective probabilities for
/// `DesecrationChoose3Echo` or `DesecrationChoose3LichEcho` with **0 heap allocations**.
pub fn desecration_action_entropic_probs_ranked(
    kind: ActionKind,
    outcomes: &[Outcome],
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    theta: f64,
    scratch: &mut DesecrationScratch,
) -> (f64, usize) {
    match kind {
        ActionKind::DesecrationChoose3Echo => {
            desecration_echo_entropic_probs_ranked(outcomes, values, tie_ranks, theta, scratch)
        }
        ActionKind::DesecrationChoose3LichEcho { lich_count } => {
            let (mu2_lin, k) = desecration_lich_winner_probs_ranked(
                outcomes,
                usize::from(lich_count),
                values,
                tie_ranks,
                false,
                scratch,
            );
            apply_echo_entropic(outcomes, values, mu2_lin, k, theta, scratch)
        }
        ActionKind::DesecrationChoose3Lich { lich_count } => desecration_lich_winner_probs_ranked(
            outcomes,
            usize::from(lich_count),
            values,
            tie_ranks,
            false,
            scratch,
        ),
        ActionKind::DesecrationChoose3 | ActionKind::Stochastic => {
            desecration_winner_probs_ranked(outcomes, values, tie_ranks, false, scratch)
        }
    }
}

/// Exact `O(M^2)` expected maximum value for `DesecrationChoose3` or `DesecrationChoose3Echo`
/// (used by budget-risk DP). Performs **0 heap allocations**.
#[must_use]
pub fn desecration_action_expected_max(
    kind: ActionKind,
    outcomes: &[Outcome],
    values: &[f64],
    scratch: &mut DesecrationScratch,
) -> f64 {
    desecration_action_probs_ranked(kind, outcomes, values, None, true, scratch).0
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

    #[test]
    fn echo_min_max_and_entropic_match_exact_two_reveal_enumeration() {
        let mut rng = SplitMix64(0x1357_2468_ABCD_EF01);
        let mut scratch = DesecrationScratch::with_capacity(16);
        let mut outcomes = Vec::with_capacity(16);
        let mut values = Vec::with_capacity(16);

        for case in 0..80 {
            let m = 4 + (rng.next_u64() as usize % 8);
            outcomes.clear();
            values.clear();
            for i in 0..m {
                outcomes.push(Outcome {
                    next_state: i as u32,
                    weight: 1.0 + (rng.next_f64() * 500.0).floor(),
                });
                values.push(rng.next_f64() * 200.0 + 1.0);
            }

            // 1. Minimization: exact E[min(X, E[X])].
            let (mu2, _) = desecration_winner_probs(&outcomes, &values, false, &mut scratch);
            let p_single: Vec<f64> = scratch.probs(m).to_vec();
            let exact_min: f64 = p_single
                .iter()
                .enumerate()
                .map(|(i, &p)| p * values[i].min(mu2))
                .sum();
            let (echo_min, _) =
                desecration_echo_winner_probs_ranked(&outcomes, &values, None, false, &mut scratch);
            let p_echo: Vec<f64> = scratch.probs(m).to_vec();
            let prob_sum: f64 = p_echo.iter().sum();
            let check_dot: f64 = p_echo.iter().enumerate().map(|(i, &p)| p * values[i]).sum();
            assert!(
                (prob_sum - 1.0).abs() < 1e-12,
                "case {case} prob_sum={prob_sum}"
            );
            assert!(
                (echo_min - exact_min).abs() < 1e-11,
                "case {case}: echo_min={echo_min} exact_min={exact_min}"
            );
            assert!((check_dot - exact_min).abs() < 1e-11);
            assert!(echo_min <= mu2 + 1e-11);

            // 2. Maximization (Budget DP): exact E[max(X, E[X])].
            let (mu2_max, _) = desecration_winner_probs(&outcomes, &values, true, &mut scratch);
            let p_single_max: Vec<f64> = scratch.probs(m).to_vec();
            let exact_max: f64 = p_single_max
                .iter()
                .enumerate()
                .map(|(i, &p)| p * values[i].max(mu2_max))
                .sum();
            let (echo_max, _) =
                desecration_echo_winner_probs_ranked(&outcomes, &values, None, true, &mut scratch);
            assert!(
                (echo_max - exact_max).abs() < 1e-11,
                "case {case}: echo_max={echo_max} exact_max={exact_max}"
            );
            assert!(echo_max >= mu2_max - 1e-11);

            // 3. Entropic risk-aversion theta > 0: exact E[min(exp(theta*X), E[exp(theta*X)])].
            let theta = 0.01;
            let m_all = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            let eu2: f64 = p_single
                .iter()
                .enumerate()
                .map(|(i, &p)| p * (theta * (values[i] - m_all)).exp())
                .sum();
            let exact_j_reroll = m_all + eu2.ln() / theta;
            let exact_eu_echo: f64 = p_single
                .iter()
                .enumerate()
                .map(|(i, &p)| p * ((theta * (values[i] - m_all)).exp()).min(eu2))
                .sum();
            let exact_j_echo = m_all + exact_eu_echo.ln() / theta;
            let (j_reroll, _) = desecration_echo_entropic_probs_ranked(
                &outcomes,
                &values,
                None,
                theta,
                &mut scratch,
            );
            let p_ent = scratch.probs(m);
            let eu_from_probs: f64 = p_ent
                .iter()
                .enumerate()
                .map(|(i, &p)| p * (theta * (values[i] - m_all)).exp())
                .sum();
            let j_echo = m_all + eu_from_probs.ln() / theta;
            assert!(
                (j_reroll - exact_j_reroll).abs() < 1e-10,
                "case {case}: j_reroll={j_reroll} exact={exact_j_reroll}"
            );
            assert!(
                (j_echo - exact_j_echo).abs() < 1e-10,
                "case {case}: j_echo={j_echo} exact={exact_j_echo}"
            );
        }
    }

    fn brute_force_lich(
        outcomes: &[Outcome],
        lich_count: usize,
        values: &[f64],
        maximize: bool,
    ) -> (f64, Vec<f64>) {
        let m = outcomes.len();
        let active: Vec<usize> = (0..m)
            .filter(|&i| outcomes[i].weight > 0.0 && outcomes[i].weight.is_finite())
            .collect();
        let active_lich: Vec<usize> = active.iter().copied().filter(|&i| i < lich_count).collect();
        let mut probs = vec![0.0f64; m];
        if active.is_empty() || active_lich.is_empty() {
            return (if maximize { 0.0 } else { f64::INFINITY }, probs);
        }
        if active.len() <= 3 {
            let best = active
                .iter()
                .copied()
                .min_by(|&a, &b| {
                    let va = values[outcomes[a].next_state as usize];
                    let vb = values[outcomes[b].next_state as usize];
                    let a_better = if maximize {
                        is_better_max(va, a, vb, b)
                    } else {
                        is_better_min_ranked(va, 0, a, vb, 0, b)
                    };
                    if a_better {
                        Ordering::Less
                    } else {
                        Ordering::Greater
                    }
                })
                .unwrap_or(active[0]);
            probs[best] = 1.0;
            return (values[outcomes[best].next_state as usize], probs);
        }

        let total_l: f64 = active_lich.iter().map(|&i| outcomes[i].weight).sum();
        let total_all: f64 = active.iter().map(|&i| outcomes[i].weight).sum();
        let pick_best = |a: usize, b: usize| -> usize {
            let va = values[outcomes[a].next_state as usize];
            let vb = values[outcomes[b].next_state as usize];
            let a_better = if maximize {
                is_better_max(va, a, vb, b)
            } else {
                is_better_min_ranked(va, 0, a, vb, 0, b)
            };
            if a_better { a } else { b }
        };

        for &l in &active_lich {
            let p_l = outcomes[l].weight / total_l;
            let rem1 = total_all - outcomes[l].weight;
            for &i in &active {
                if i == l {
                    continue;
                }
                let p_i = outcomes[i].weight / rem1;
                let rem2 = rem1 - outcomes[i].weight;
                for &j in &active {
                    if j == l || j == i {
                        continue;
                    }
                    let p_j = outcomes[j].weight / rem2;
                    let w = pick_best(pick_best(l, i), j);
                    probs[w] += p_l * p_i * p_j;
                }
            }
        }
        let exp: f64 = probs
            .iter()
            .enumerate()
            .map(|(i, &p)| p * values[outcomes[i].next_state as usize])
            .sum();
        (exp, probs)
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn lich_omen_matches_brute_force_across_150_cases_and_extreme_ratios() {
        let mut rng = 0x9E37_79B9_7F4A_7C15u64;
        let mut next_u64 = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };

        let mut scratch = DesecrationScratch::with_capacity(16);
        for case in 0..150usize {
            let m = 1 + (next_u64() as usize % 8);
            let lich_count = 1 + (next_u64() as usize % m);
            let mut outcomes = Vec::with_capacity(m);
            let mut values = Vec::with_capacity(m);
            for i in 0..m {
                let w = if next_u64() % 11 == 0 {
                    0.0
                } else {
                    1.0 + (next_u64() % 500) as f64
                };
                outcomes.push(Outcome {
                    next_state: i as u32,
                    weight: w,
                });
                values.push((next_u64() % 60) as f64);
            }
            // Ensure at least 1 positive Lich weight on most cases, and test 0-Lich edge cases too!
            if case % 15 != 0 && outcomes[..lich_count].iter().all(|o| o.weight == 0.0) {
                outcomes[0].weight = 50.0;
            }

            for maximize in [false, true] {
                let (bf_val, bf_probs) = brute_force_lich(&outcomes, lich_count, &values, maximize);
                let (fast_val, _) = desecration_lich_winner_probs_ranked(
                    &outcomes,
                    lich_count,
                    &values,
                    None,
                    maximize,
                    &mut scratch,
                );
                if !bf_val.is_finite() {
                    assert_eq!(fast_val, bf_val, "case {case} maximize={maximize}");
                    continue;
                }
                assert!(
                    (fast_val - bf_val).abs() < 1e-11,
                    "case {case} m={m} lc={lich_count} max={maximize}: fast={fast_val} bf={bf_val}"
                );
                let fast_probs = scratch.probs(m);
                for i in 0..m {
                    assert!(
                        (fast_probs[i] - bf_probs[i]).abs() < 1e-11,
                        "case {case} idx={i}: fast={} bf={}",
                        fast_probs[i],
                        bf_probs[i]
                    );
                }
            }

            // Also test Lich + Echo (risk-neutral & entropic).
            let (bf_min, bf_p) = brute_force_lich(&outcomes, lich_count, &values, false);
            if bf_min.is_finite() {
                let exact_echo: f64 = bf_p
                    .iter()
                    .enumerate()
                    .map(|(i, &p)| p * values[i].min(bf_min))
                    .sum();
                let (echo_val, _) = desecration_action_probs_ranked(
                    ActionKind::DesecrationChoose3LichEcho {
                        lich_count: lich_count as u16,
                    },
                    &outcomes,
                    &values,
                    None,
                    false,
                    &mut scratch,
                );
                assert!(
                    (echo_val - exact_echo).abs() < 1e-11,
                    "LichEcho case {case}: fast={echo_val} exact={exact_echo}"
                );

                let theta = 0.02;
                let (j_reroll, _) = desecration_action_entropic_probs_ranked(
                    ActionKind::DesecrationChoose3LichEcho {
                        lich_count: lich_count as u16,
                    },
                    &outcomes,
                    &values,
                    None,
                    theta,
                    &mut scratch,
                );
                assert!(j_reroll.is_finite());
                let p_sum: f64 = scratch.probs(m).iter().sum();
                assert!((p_sum - 1.0).abs() < 1e-11);
            }
        }

        // Extreme ratios: `1e16 : 1`, subnormal `1e-310`, AND mixed `[1e-310, 1e16, ...]` /
        // `[1e16, 1e-310, ...]` must NEVER underflow, cancel, NaN, or overflow.
        for (lc, extreme) in [
            (2usize, vec![1e16, 1.0, 1.0, 1.0, 1e8]),
            (2, vec![1.0, 1e16, 1.0, 1.0, 1e16]),
            (2, vec![1e-310, 1e-310, 1e-310, 1e-310]),
            (1, vec![1e-310, 1e16, 1e16, 1e16]),
            (1, vec![1e16, 1e-310, 1e-310, 1e-310]),
        ] {
            let outcomes: Vec<Outcome> = extreme
                .iter()
                .enumerate()
                .map(|(i, &w)| Outcome {
                    next_state: i as u32,
                    weight: w,
                })
                .collect();
            let values: Vec<f64> = (0..extreme.len())
                .map(|i| (i as f64 + 1.0) * 10.0)
                .collect();
            let (val, _) = desecration_lich_winner_probs_ranked(
                &outcomes,
                lc,
                &values,
                None,
                false,
                &mut scratch,
            );
            assert!(val.is_finite(), "extreme Lich ratio produced {val}");
            let probs = scratch.probs(outcomes.len());
            let sum: f64 = probs.iter().sum();
            assert!((sum - 1.0).abs() < 1e-11, "sum={sum}");
            assert!(probs.iter().all(|p| p.is_finite() && *p >= 0.0));
        }
    }
}
