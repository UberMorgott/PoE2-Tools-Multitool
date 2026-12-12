use std::cmp::Ordering;

use crate::graph::{ActionKind, Outcome};

/// Pre-allocated zero-allocation workspace for exact `O(M^2)` Plackett-Luce, Lich & Family-First
/// Desecration evaluation.
#[derive(Clone, Debug, Default)]
pub struct DesecrationScratch {
    indices: Vec<usize>,
    weights: Vec<f64>,
    prefix_sum: Vec<f64>,
    suffix_sum: Vec<f64>,
    tmp_suffix: Vec<f64>,
    probs: Vec<f64>,
    // Family-first grouped reveal scratch buffers (pre-allocated to `max_outcomes`).
    family_ids: Vec<u32>,
    fam_total_w: Vec<f64>,
    fam_mass: Vec<f64>,
    fam_u: Vec<f64>,
    fam_q: Vec<f64>,
    fam_is_lich: Vec<bool>,
    pos_fam_idx: Vec<usize>,
    pos_rel_prob: Vec<f64>,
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
            family_ids: vec![0; max_outcomes],
            fam_total_w: vec![0.0; max_outcomes],
            fam_mass: vec![0.0; max_outcomes],
            fam_u: vec![0.0; max_outcomes],
            fam_q: vec![0.0; max_outcomes],
            fam_is_lich: vec![false; max_outcomes],
            pos_fam_idx: vec![0; max_outcomes],
            pos_rel_prob: vec![0.0; max_outcomes],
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
            self.family_ids.resize(max_outcomes, 0);
            self.fam_total_w.resize(max_outcomes, 0.0);
            self.fam_mass.resize(max_outcomes, 0.0);
            self.fam_u.resize(max_outcomes, 0.0);
            self.fam_q.resize(max_outcomes, 0.0);
            self.fam_is_lich.resize(max_outcomes, false);
            self.pos_fam_idx.resize(max_outcomes, 0);
            self.pos_rel_prob.resize(max_outcomes, 0.0);
        }
    }

    /// Winner probabilities computed by the most recent [`desecration_winner_probs`] call,
    /// indexed by original outcome index `0..outcomes.len()`.
    #[must_use]
    pub fn probs(&self, len: usize) -> &[f64] {
        &self.probs[..len]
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

    // If any two positive outcomes share a non-zero physical `family_id`, run the exact
    // `O(M log M + F * M)` zero-alloc family-first kernel (family drawn without replacement,
    // intra-family `(tier, roll_class)` realized BEFORE the player chooses).
    if let Some(exp) = try_grouped_family_winner_probs(outcomes, values, k, None, false, scratch) {
        return (exp, k);
    }

    if k <= 3 {
        let best_orig = scratch.indices[k - 1];
        scratch.probs[best_orig] = 1.0;
        return (values[outcomes[best_orig].next_state as usize], k);
    }

    // Divide directly by `max_w` (never `1.0 / max_w`, which overflows for subnormal `max_w`).
    // Delegate to the multi-scale grouped kernel whenever:
    // - any positive outcome underflows to subnormal (`< f64::MIN_POSITIVE`, losing mantissa
    //   precision on e.g. `[1e14, 1e14, 3e-310, 7e-310]`), OR
    // - any outcome has a non-finite value (`±inf` / `NaN`), so structural family reachability
    //   prevents `1e-200^3` underflow from masking a reachable `±inf`.
    let mut running = 0.0f64;
    let mut needs_grouped = false;
    for pos in 0..k {
        let orig = scratch.indices[pos];
        let w = outcomes[orig].weight / max_w;
        if w < f64::MIN_POSITIVE || !values[outcomes[orig].next_state as usize].is_finite() {
            needs_grouped = true;
            break;
        }
        scratch.weights[pos] = w;
        scratch.prefix_sum[pos] = running;
        running += w;
    }
    if needs_grouped
        && let Some(exp) = try_grouped_family_winner_probs(outcomes, values, k, None, true, scratch)
    {
        return (exp, k);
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

/// Exact `O(M log M + F * M)` zero-allocation family-first Desecration winner probability kernel.
///
/// Returns `None` when every positive outcome belongs to a distinct physical family (allowing the
/// caller to use the singleton fast-path untouched). When `>= 2` positive outcomes share a
/// non-zero `family_id`, computes the exact probability of each observable `(family, tier, roll)`
/// variant winning when:
/// 1. Up to 3 distinct physical families are drawn sequentially without replacement by total
///    family weight (`w_f = sum_{a in f} o[a].weight`; slot 1 restricted to Lich families when
///    `lich_count` is `Some`),
/// 2. Each offered family reveals one concrete variant `a` with conditional probability
///    `r_a = o[a].weight / w_f` BEFORE the player picks,
/// 3. The player deterministically selects the best revealed variant according to the sorted order
///    already present in `scratch.indices[0..k]` (worst-to-best).
///
/// Re-normalizes remaining family weights per conditioned first family `i` and isolates the
/// dominant remaining family `dom_j`, preventing catastrophic cancellation or underflow across
/// extreme weight ratios (`1e-310..1e16`). Performs **0 heap allocations**.
#[allow(clippy::too_many_lines)]
fn try_grouped_family_winner_probs(
    outcomes: &[Outcome],
    values: &[f64],
    k: usize,
    lich_count: Option<usize>,
    force_grouped: bool,
    scratch: &mut DesecrationScratch,
) -> Option<f64> {
    if !force_grouped {
        let mut any_nonzero_fid = false;
        for pos in 0..k {
            if outcomes[scratch.indices[pos]].family_id != 0 {
                any_nonzero_fid = true;
                break;
            }
        }
        if !any_nonzero_fid {
            return None;
        }
    }

    let mut num_fams = 0usize;
    for pos in 0..k {
        let orig = scratch.indices[pos];
        let fid = outcomes[orig].family_id;
        let raw_w = outcomes[orig].weight;
        let is_lich_var = lich_count.is_some_and(|lc| orig < lc);
        let fam_idx = if fid == 0 {
            let f = num_fams;
            scratch.family_ids[f] = 0;
            scratch.fam_total_w[f] = raw_w;
            scratch.fam_is_lich[f] = is_lich_var;
            num_fams += 1;
            f
        } else if let Some(existing) = scratch.family_ids[..num_fams]
            .iter()
            .position(|&x| x == fid)
        {
            scratch.fam_total_w[existing] += raw_w;
            scratch.fam_is_lich[existing] |= is_lich_var;
            existing
        } else {
            let f = num_fams;
            scratch.family_ids[f] = fid;
            scratch.fam_total_w[f] = raw_w;
            scratch.fam_is_lich[f] = is_lich_var;
            num_fams += 1;
            f
        };
        scratch.pos_fam_idx[pos] = fam_idx;
    }

    if !force_grouped && num_fams == k {
        return None;
    }

    for pos in 0..k {
        let orig = scratch.indices[pos];
        let f = scratch.pos_fam_idx[pos];
        let fw = scratch.fam_total_w[f];
        scratch.pos_rel_prob[pos] = if fw > 0.0 {
            (outcomes[orig].weight / fw).clamp(0.0, 1.0)
        } else {
            0.0
        };
    }

    match num_fams {
        0 => return Some(f64::NAN),
        1 => {
            for pos in 0..k {
                let orig = scratch.indices[pos];
                scratch.probs[orig] = scratch.pos_rel_prob[pos];
            }
        }
        2 => {
            scratch.fam_mass[0] = 0.0;
            scratch.fam_mass[1] = 0.0;
            for pos in 0..k {
                let orig = scratch.indices[pos];
                let f = scratch.pos_fam_idx[pos];
                let r = scratch.pos_rel_prob[pos];
                scratch.probs[orig] = r * scratch.fam_mass[1 - f];
                scratch.fam_mass[f] += r;
            }
        }
        3 => {
            scratch.fam_mass[0] = 0.0;
            scratch.fam_mass[1] = 0.0;
            scratch.fam_mass[2] = 0.0;
            for pos in 0..k {
                let orig = scratch.indices[pos];
                let f = scratch.pos_fam_idx[pos];
                let r = scratch.pos_rel_prob[pos];
                let o1 = usize::from(f == 0);
                let o2 = if f == 2 { 1 } else { 2 };
                scratch.probs[orig] = r * scratch.fam_mass[o1] * scratch.fam_mass[o2];
                scratch.fam_mass[f] += r;
            }
        }
        _ => {
            let mut max_first_w = 0.0f64;
            for f in 0..num_fams {
                let eligible = lich_count.is_none() || scratch.fam_is_lich[f];
                if eligible && scratch.fam_total_w[f] > max_first_w {
                    max_first_w = scratch.fam_total_w[f];
                }
            }
            if max_first_w <= 0.0 {
                return Some(f64::INFINITY);
            }
            let mut sum_first_w = 0.0f64;
            for f in 0..num_fams {
                if lich_count.is_none() || scratch.fam_is_lich[f] {
                    sum_first_w += scratch.fam_total_w[f] / max_first_w;
                }
            }

            for i in 0..num_fams {
                if lich_count.is_some() && !scratch.fam_is_lich[i] {
                    continue;
                }
                let pi_i = (scratch.fam_total_w[i] / max_first_w) / sum_first_w;
                if pi_i <= 0.0 {
                    continue;
                }

                let mut max_other_w = 0.0f64;
                let mut dom_j = usize::MAX;
                for (f, &fw) in scratch.fam_total_w.iter().enumerate().take(num_fams) {
                    if f != i && fw > max_other_w {
                        max_other_w = fw;
                        dom_j = f;
                    }
                }
                if max_other_w <= 0.0 || dom_j == usize::MAX {
                    continue;
                }

                // Multi-scale normalization for slot-2 (`u[f] = w[f] / max_other_w`) and slot-3
                // conditional on `dom_j` (`q[f] = w[f] / sum_{k != i, dom_j} w[k]`), computed
                // through `max_non_dom_w` so every intermediate ratio lies strictly in `[0, 1]`
                // with full 53-bit precision across `5e-324..1e308` (no overflow, no subnormal div).
                let mut max_non_dom_w = 0.0f64;
                for (f, &fw) in scratch.fam_total_w.iter().enumerate().take(num_fams) {
                    if f != i && f != dom_j && fw > max_non_dom_w {
                        max_non_dom_w = fw;
                    }
                }
                if max_non_dom_w <= 0.0 {
                    continue;
                }

                let mut sum_non_dom = 0.0f64;
                let mut sum_q_scaled = 0.0f64;
                for f in 0..num_fams {
                    if f == i {
                        scratch.fam_u[f] = 0.0;
                        scratch.fam_q[f] = 0.0;
                    } else {
                        let u = scratch.fam_total_w[f] / max_other_w;
                        scratch.fam_u[f] = u;
                        if f == dom_j {
                            scratch.fam_q[f] = 0.0;
                        } else {
                            sum_non_dom += u;
                            let qs = scratch.fam_total_w[f] / max_non_dom_w;
                            scratch.fam_q[f] = qs;
                            sum_q_scaled += qs;
                        }
                    }
                }
                if sum_q_scaled <= 0.0 {
                    continue;
                }
                for (f, q) in scratch.fam_q.iter_mut().enumerate().take(num_fams) {
                    if f != i && f != dom_j {
                        *q /= sum_q_scaled;
                    }
                }

                let u_dom = scratch.fam_u[dom_j]; // == 1.0
                let d_total = u_dom + sum_non_dom;
                let dom_share = u_dom / d_total;
                scratch.fam_mass[..num_fams].fill(0.0);

                // Strict `O(1)`-per-variant cancellation-free accumulators:
                // Isolate the single largest seen non-dom family (`top_fam`) from the sum of all
                // other seen non-dom families (`a_rest_excl_top`, `b_rest_excl_top`).
                // - When `j == top_fam`: `a_ex_j = a_rest_excl_top`, `b_ex_j = b_rest_excl_top`
                //   with ZERO subtraction (full 53-bit precision even for `1e-20` / `1e-310`).
                // - When `j != top_fam`: `top_a >= u_j * x_j` dominates so `top_a + (a_rest - ...)`
                //   never suffers catastrophic cancellation. Total complexity stays strictly `O(F*M)`.
                let mut q_non_dom_done = 0.0f64;
                let mut top_fam = usize::MAX;
                let mut a_rest_excl_top = 0.0f64;
                let mut b_rest_excl_top = 0.0f64;
                let mut c_done = 0.0f64;
                let mut seen_non_i_fams = 0usize;
                let mut seen_non_dom_fams = 0usize;

                for pos in 0..k {
                    let orig = scratch.indices[pos];
                    let j = scratch.pos_fam_idx[pos];
                    let r = scratch.pos_rel_prob[pos];

                    if j == i {
                        if seen_non_i_fams >= 2 && c_done > 0.0 {
                            scratch.probs[orig] += pi_i * r * c_done;
                        }
                        scratch.fam_mass[i] += r;
                    } else if j == dom_j {
                        let was_unseen = scratch.fam_mass[dom_j] == 0.0;
                        if seen_non_dom_fams >= 1 {
                            let top_b = if top_fam == usize::MAX {
                                0.0
                            } else {
                                let ut = scratch.fam_u[top_fam];
                                let dt = u_dom + (sum_non_dom - ut).max(0.0);
                                (ut / dt) * scratch.fam_mass[top_fam]
                            };
                            let b_non_dom = top_b + b_rest_excl_top;
                            let delta = r * dom_share * (q_non_dom_done + b_non_dom);
                            if delta > 0.0 {
                                if scratch.fam_mass[i] > 0.0 {
                                    scratch.probs[orig] += pi_i * delta * scratch.fam_mass[i];
                                }
                                c_done += delta;
                            }
                        }
                        scratch.fam_mass[dom_j] += r;
                        if was_unseen {
                            seen_non_i_fams += 1;
                        }
                    } else {
                        let uj = scratch.fam_u[j];
                        let qj = scratch.fam_q[j];
                        let x_j = scratch.fam_mass[j];
                        let was_unseen = x_j == 0.0;
                        let x_dom = scratch.fam_mass[dom_j];
                        let d_minus_j = u_dom + (sum_non_dom - uj).max(0.0);
                        let term_dom = if x_dom > 0.0 {
                            dom_share * x_dom * ((uj / d_minus_j) + qj)
                        } else {
                            0.0
                        };
                        let other_non_dom = seen_non_dom_fams - usize::from(!was_unseen);
                        let term_non_dom = if other_non_dom >= 1 && uj > 0.0 {
                            let (a_ex_j, b_ex_j) = if j == top_fam {
                                (a_rest_excl_top, b_rest_excl_top)
                            } else if top_fam != usize::MAX {
                                let ut = scratch.fam_u[top_fam];
                                let xt = scratch.fam_mass[top_fam];
                                let dt = u_dom + (sum_non_dom - ut).max(0.0);
                                let top_a = ut * xt;
                                let top_b = (ut / dt) * xt;
                                let b_j_prev = (uj / d_minus_j) * x_j;
                                (
                                    top_a + (a_rest_excl_top - uj * x_j).max(0.0),
                                    top_b + (b_rest_excl_top - b_j_prev).max(0.0),
                                )
                            } else {
                                (0.0, 0.0)
                            };
                            (uj / d_total) * (a_ex_j / d_minus_j + b_ex_j)
                        } else {
                            0.0
                        };
                        let delta = r * (term_dom + term_non_dom);
                        if delta > 0.0 {
                            if scratch.fam_mass[i] > 0.0 {
                                scratch.probs[orig] += pi_i * delta * scratch.fam_mass[i];
                            }
                            c_done += delta;
                        }
                        q_non_dom_done += qj * r;
                        let x_j_new = x_j + r;
                        scratch.fam_mass[j] = x_j_new;
                        if top_fam == usize::MAX {
                            top_fam = j;
                        } else if j != top_fam {
                            let ut = scratch.fam_u[top_fam];
                            let xt = scratch.fam_mass[top_fam];
                            let top_a = ut * xt;
                            if uj * x_j_new > top_a {
                                let dt = u_dom + (sum_non_dom - ut).max(0.0);
                                let top_b = (ut / dt) * xt;
                                let b_j_prev = (uj / d_minus_j) * x_j;
                                a_rest_excl_top = (a_rest_excl_top - uj * x_j).max(0.0) + top_a;
                                b_rest_excl_top = (b_rest_excl_top - b_j_prev).max(0.0) + top_b;
                                top_fam = j;
                            } else {
                                a_rest_excl_top += uj * r;
                                b_rest_excl_top += (uj / d_minus_j) * r;
                            }
                        }
                        if was_unseen {
                            seen_non_i_fams += 1;
                            seen_non_dom_fams += 1;
                        }
                    }
                }
            }
        }
    }

    // Track structural family reachability (independent of `f64` underflow on e.g. `1e-310 / 1e16`)
    // so an actually reachable `±inf` variant can never be masked by intra-family underflow.
    let mut expected = 0.0f64;
    let mut saw_pos_inf = false;
    let mut saw_neg_inf = false;
    let mut seen_any_fams = 0usize;
    let mut seen_lich_fams = 0usize;
    scratch.fam_mass[..num_fams].fill(0.0);
    for pos in 0..k {
        let orig = scratch.indices[pos];
        let f = scratch.pos_fam_idx[pos];
        let already_seen = scratch.fam_mass[f] > 0.0;
        let earlier_other_fams = seen_any_fams - usize::from(already_seen);
        let earlier_other_lich =
            seen_lich_fams - usize::from(already_seen && scratch.fam_is_lich[f]);
        let structurally_reachable = match num_fams {
            0 => false,
            1 => lich_count.is_none() || scratch.fam_is_lich[f],
            2 => {
                earlier_other_fams >= 1
                    && (lich_count.is_none() || scratch.fam_is_lich[f] || earlier_other_lich >= 1)
            }
            _ => {
                earlier_other_fams >= 2
                    && (lich_count.is_none() || scratch.fam_is_lich[f] || earlier_other_lich >= 1)
            }
        };
        let p = scratch.probs[orig];
        let v = values[outcomes[orig].next_state as usize];
        if p > 0.0 || (structurally_reachable && !v.is_finite()) {
            if v.is_nan() {
                return Some(f64::NAN);
            }
            if v == f64::INFINITY {
                saw_pos_inf = true;
            } else if v == f64::NEG_INFINITY {
                saw_neg_inf = true;
            } else if p > 0.0 {
                expected += p * v;
            }
        }
        if !already_seen {
            scratch.fam_mass[f] = 1.0;
            seen_any_fams += 1;
            if scratch.fam_is_lich[f] {
                seen_lich_fams += 1;
            }
        }
    }

    Some(match (saw_pos_inf, saw_neg_inf) {
        (true, true) => f64::NAN,
        (true, false) => f64::INFINITY,
        (false, true) => f64::NEG_INFINITY,
        (false, false) => expected,
    })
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

    // Exact `O(M log M + |L| * M)` zero-alloc family-first Lich kernel whenever >=2 positive
    // outcomes share a physical `family_id > 0`.
    if let Some(exp) =
        try_grouped_family_winner_probs(outcomes, values, k, Some(lich_count), false, scratch)
    {
        return (exp, k);
    }

    if k <= 3 {
        let best_orig = scratch.indices[k - 1];
        scratch.probs[best_orig] = 1.0;
        return (values[outcomes[best_orig].next_state as usize], k);
    }

    let mut running = 0.0f64;
    let mut total_lich_w = 0.0f64;
    let mut needs_grouped = false;
    for pos in 0..k {
        let orig = scratch.indices[pos];
        let raw_w = outcomes[orig].weight;
        let w = raw_w / max_w;
        if w < f64::MIN_POSITIVE || !values[outcomes[orig].next_state as usize].is_finite() {
            needs_grouped = true;
            break;
        }
        scratch.weights[pos] = w;
        scratch.prefix_sum[pos] = running;
        running += w;
        if orig < lich_count {
            total_lich_w += raw_w / max_lich_w;
        }
    }
    if needs_grouped
        && let Some(exp) =
            try_grouped_family_winner_probs(outcomes, values, k, Some(lich_count), true, scratch)
    {
        return (exp, k);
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
                    family_id: 0,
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
    #[allow(clippy::too_many_lines)]
    fn extreme_weight_ratios_1e16_and_subnormal_1e_310_never_overflow() {
        let mut scratch = DesecrationScratch::with_capacity(4);

        // 1e16 vs 1
        let outcomes = [
            Outcome {
                next_state: 0,
                family_id: 0,
                weight: 1e16,
            },
            Outcome {
                next_state: 1,
                family_id: 0,
                weight: 1.0,
            },
            Outcome {
                next_state: 2,
                family_id: 0,
                weight: 1.0,
            },
            Outcome {
                next_state: 3,
                family_id: 0,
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
                family_id: 0,
                weight: 1e-310,
            },
            Outcome {
                next_state: 1,
                family_id: 0,
                weight: 1e-310,
            },
            Outcome {
                next_state: 2,
                family_id: 0,
                weight: 1.0,
            },
            Outcome {
                next_state: 3,
                family_id: 0,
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
                family_id: 0,
                weight: 1.0,
            },
            Outcome {
                next_state: 1,
                family_id: 0,
                weight: 1.0,
            },
            Outcome {
                next_state: 2,
                family_id: 0,
                weight: 1e-310,
            },
            Outcome {
                next_state: 3,
                family_id: 0,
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
                family_id: 0,
                weight: 1e-310,
            },
            Outcome {
                next_state: 1,
                family_id: 0,
                weight: 2e-310,
            },
            Outcome {
                next_state: 2,
                family_id: 0,
                weight: 3e-310,
            },
            Outcome {
                next_state: 3,
                family_id: 0,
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
                family_id: 0,
                weight: 0.0,
            },
            Outcome {
                next_state: 1,
                family_id: 0,
                weight: 5.0,
            },
            Outcome {
                next_state: 2,
                family_id: 0,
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
                    family_id: 0,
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
                    family_id: 0,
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
                    family_id: 0,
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

    #[test]
    #[allow(clippy::too_many_lines)]
    fn family_first_grouped_matches_brute_force_plain_lich_echo_and_extremes() {
        // 1. Canonical counterexample: Family A has A1(v=0) and A2(v=100) with equal weights
        //    (50/50); Family B has B(v=10); Family C has C(v=20).
        //    Exact P(A1)=0.5, P(B)=0.5, E=5.0!
        {
            let outcomes = vec![
                Outcome::with_family(0, 1, 100.0),
                Outcome::with_family(1, 1, 100.0),
                Outcome::with_family(2, 2, 200.0),
                Outcome::with_family(3, 3, 200.0),
            ];
            let values = [0.0, 100.0, 10.0, 20.0];
            let mut scratch = DesecrationScratch::with_capacity(8);
            let (exp, k) =
                desecration_winner_probs_ranked(&outcomes, &values, None, false, &mut scratch);
            assert_eq!(k, 4);
            assert!((exp - 5.0).abs() < 1e-12, "expected 5.0, got {exp}");
            let probs = scratch.probs(4);
            assert!((probs[0] - 0.5).abs() < 1e-12, "P(A1)={}", probs[0]);
            assert!(probs[1].abs() < 1e-12, "P(A2)={}", probs[1]);
            assert!((probs[2] - 0.5).abs() < 1e-12, "P(B)={}", probs[2]);
            assert!(probs[3].abs() < 1e-12, "P(C)={}", probs[3]);
        }

        // 2. Exhaustive brute-force verification across 120 random multi-variant family pools
        //    (F in 1..=6, 1..=3 variants per family, both plain & Lich, both minimize & maximize).
        let mut seed = 0xD35E_C001_CAFE_BEEFu64;
        let mut next_u64 = || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            seed
        };

        for trial in 0..120usize {
            let num_fams = 1 + (next_u64() as usize % 6);
            let lich_fams = if trial % 2 == 1 {
                Some(1 + (next_u64() as usize % num_fams))
            } else {
                None
            };
            let maximize = trial % 3 == 0;

            let mut outcomes = Vec::new();
            let mut values = Vec::new();
            let mut fam_ranges: Vec<(usize, usize, f64)> = Vec::new();
            let mut lich_outcome_count = 0usize;

            for f in 0..num_fams {
                let n_vars = 1 + (next_u64() as usize % 3);
                let start = outcomes.len();
                let mut fw = 0.0f64;
                for _ in 0..n_vars {
                    let w = 1.0 + ((next_u64() % 500) as f64);
                    let v = ((next_u64() % 1000) as f64) * 0.5;
                    let s = outcomes.len() as u32;
                    outcomes.push(Outcome::with_family(s, (f + 1) as u32, w));
                    values.push(v);
                    fw += w;
                }
                let end = outcomes.len();
                fam_ranges.push((start, end, fw));
                if lich_fams.is_some_and(|lf| f < lf) {
                    lich_outcome_count = end;
                }
            }

            let mut bf_probs = vec![0.0f64; outcomes.len()];
            let total_w: f64 = fam_ranges.iter().map(|x| x.2).sum();
            let first_pool: Vec<usize> = match lich_fams {
                Some(lf) => (0..lf).collect(),
                None => (0..num_fams).collect(),
            };
            let first_w: f64 = first_pool.iter().map(|&f| fam_ranges[f].2).sum();
            let better = |a: usize, b: usize| -> bool {
                if maximize {
                    is_better_max(values[a], a, values[b], b)
                } else {
                    is_better_min(values[a], a, values[b], b)
                }
            };

            if num_fams == 1 {
                let (s, e, fw) = fam_ranges[0];
                for a in s..e {
                    bf_probs[a] += outcomes[a].weight / fw;
                }
            } else if num_fams == 2 {
                let (s0, e0, w0) = fam_ranges[0];
                let (s1, e1, w1) = fam_ranges[1];
                for a in s0..e0 {
                    for b in s1..e1 {
                        let p = (outcomes[a].weight / w0) * (outcomes[b].weight / w1);
                        let win = if better(a, b) { a } else { b };
                        bf_probs[win] += p;
                    }
                }
            } else {
                for &f1 in &first_pool {
                    let (s1, e1, w1) = fam_ranges[f1];
                    let p1 = w1 / first_w;
                    let rem1 = total_w - w1;
                    for f2 in 0..num_fams {
                        if f2 == f1 {
                            continue;
                        }
                        let (s2, e2, w2) = fam_ranges[f2];
                        let p2 = w2 / rem1;
                        let rem2 = rem1 - w2;
                        for (f3, &(s3, e3, w3)) in fam_ranges.iter().enumerate().take(num_fams) {
                            if f3 == f1 || f3 == f2 {
                                continue;
                            }
                            let p3 = w3 / rem2;
                            let p_fams = p1 * p2 * p3;
                            for a in s1..e1 {
                                let pa = outcomes[a].weight / w1;
                                for b in s2..e2 {
                                    let pb = outcomes[b].weight / w2;
                                    let ab = if better(a, b) { a } else { b };
                                    for (c, oc) in outcomes.iter().enumerate().take(e3).skip(s3) {
                                        let pc = oc.weight / w3;
                                        let win = if better(ab, c) { ab } else { c };
                                        bf_probs[win] += p_fams * pa * pb * pc;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let bf_exp: f64 = bf_probs
                .iter()
                .enumerate()
                .map(|(i, &p)| p * values[i])
                .sum();

            let mut scratch = DesecrationScratch::with_capacity(outcomes.len());
            let (got_exp, _) = match lich_fams {
                Some(_) => desecration_lich_winner_probs_ranked(
                    &outcomes,
                    lich_outcome_count,
                    &values,
                    None,
                    maximize,
                    &mut scratch,
                ),
                None => desecration_winner_probs_ranked(
                    &outcomes,
                    &values,
                    None,
                    maximize,
                    &mut scratch,
                ),
            };
            assert!(
                (got_exp - bf_exp).abs() < 1e-10 * bf_exp.abs().max(1.0),
                "trial {trial} (F={num_fams}, lich={lich_fams:?}, max={maximize}): got={got_exp}, bf={bf_exp}"
            );
            let got_probs = scratch.probs(outcomes.len());
            for (i, (&gp, &bp)) in got_probs.iter().zip(bf_probs.iter()).enumerate() {
                assert!(
                    (gp - bp).abs() < 1e-11,
                    "trial {trial} idx {i}: got_p={gp} vs bf_p={bp}"
                );
            }
        }

        // 3. Extreme weight ratios (`1e16` vs `1e-310`) with multi-variant families must stay
        //    finite, normalized (`sum == 1.0`), and non-negative.
        let extreme = vec![
            Outcome::with_family(0, 1, 5e15),
            Outcome::with_family(1, 1, 5e15),
            Outcome::with_family(2, 2, 1e16),
            Outcome::with_family(3, 3, 5e-311),
            Outcome::with_family(4, 3, 5e-311),
            Outcome::with_family(5, 4, 1e-310),
        ];
        let ext_vals = [1.0, 50.0, 10.0, 2.0, 80.0, 30.0];
        let mut scratch = DesecrationScratch::with_capacity(8);
        let (v_plain, _) =
            desecration_winner_probs_ranked(&extreme, &ext_vals, None, false, &mut scratch);
        assert!(v_plain.is_finite(), "extreme grouped plain gave {v_plain}");
        let sum_p: f64 = scratch.probs(extreme.len()).iter().sum();
        assert!((sum_p - 1.0).abs() < 1e-11, "extreme grouped sum={sum_p}");
        assert!(
            scratch
                .probs(extreme.len())
                .iter()
                .all(|p| p.is_finite() && *p >= 0.0)
        );

        // Regression 1 (P1 #2): subnormal `sum_non_dom` must never overflow `u_dom / d_minus_dom`.
        for ws in [
            [0.5, 0.5, 1.0, 1e-310, 1e-310],
            [0.5, 0.5, 1e16, 1e-310, 5e-308],
        ] {
            let outs = [
                Outcome::with_family(0, 1, ws[0]),
                Outcome::with_family(1, 1, ws[1]),
                Outcome::with_family(2, 2, ws[2]),
                Outcome::with_family(3, 0, ws[3]),
                Outcome::with_family(4, 0, ws[4]),
            ];
            let vals = [5.0, 4.0, 3.0, 2.0, 1.0];
            let (exp, _) = desecration_winner_probs_ranked(&outs, &vals, None, false, &mut scratch);
            assert!(
                exp.is_finite(),
                "subnormal grouped plain gave {exp} for {ws:?}"
            );
            let ps = scratch.probs(outs.len());
            let s: f64 = ps.iter().sum();
            assert!(
                ps.iter().all(|p| p.is_finite() && *p >= 0.0) && (s - 1.0).abs() < 1e-11,
                "subnormal grouped probs invalid for {ws:?}: {ps:?} (sum={s})"
            );
        }

        // Regression 2 (P1 #3): structural family counters must prevent cancellation phantom probs
        // on impossible `inf` outcomes when only 2 physical families contain `inf`.
        let inf_outs = [
            Outcome::with_family(0, 0, 1.0),
            Outcome::with_family(1, 1, 1.0),
            Outcome::with_family(2, 1, 4.0),
            Outcome::with_family(3, 1, 1.0),
            Outcome::with_family(4, 0, 50.0),
            Outcome::with_family(5, 0, 1.0),
        ];
        let inf_vals = [
            f64::INFINITY,
            f64::INFINITY,
            f64::INFINITY,
            f64::INFINITY,
            1.0,
            2.0,
        ];
        let (exp_plain, _) =
            desecration_winner_probs_ranked(&inf_outs, &inf_vals, None, false, &mut scratch);
        assert!(
            exp_plain.is_finite(),
            "impossible inf outcomes must have strictly 0.0 prob (plain got {exp_plain})"
        );
        assert!(
            scratch.probs(inf_outs.len())[..4].iter().all(|&p| p == 0.0),
            "phantom prob on impossible inf outcomes (plain): {:?}",
            scratch.probs(inf_outs.len())
        );
        let (exp_lich, _) = desecration_lich_winner_probs_ranked(
            &inf_outs,
            1,
            &inf_vals,
            None,
            false,
            &mut scratch,
        );
        assert!(
            exp_lich.is_finite(),
            "impossible inf outcomes must have strictly 0.0 prob (lich got {exp_lich})"
        );
        assert!(
            scratch.probs(inf_outs.len())[..4].iter().all(|&p| p == 0.0),
            "phantom prob on impossible inf outcomes (lich): {:?}",
            scratch.probs(inf_outs.len())
        );

        // Regression 3 (P2 #3 + R2 P1 #1): singleton fast-path extreme ratios including partial
        // subnormal underflow (`[1e14, 1e14, 3e-310, 7e-310]` -> exact 30/70, `E = 2.30`) must
        // delegate to multi-scale kernel and sum strictly to `1.0`.
        let ext_single = [
            Outcome::new(0, 1e16),
            Outcome::new(1, 1e16),
            Outcome::new(2, 1e-310),
            Outcome::new(3, 1e-310),
        ];
        let ext_s_vals = [100.0, 50.0, 10.0, 1.0];
        let (exp_s, _) =
            desecration_winner_probs_ranked(&ext_single, &ext_s_vals, None, false, &mut scratch);
        let ps_s = scratch.probs(ext_single.len());
        let sum_s: f64 = ps_s.iter().sum();
        assert!(
            exp_s.is_finite() && (sum_s - 1.0).abs() < 1e-11 && (exp_s - 5.5).abs() < 1e-9,
            "singleton extreme ratio failed: exp={exp_s}, probs={ps_s:?}, sum={sum_s}"
        );

        let sub_single = [
            Outcome::new(0, 1e14),
            Outcome::new(1, 1e14),
            Outcome::new(2, 3e-310),
            Outcome::new(3, 7e-310),
        ];
        let sub_vals = [5.0, 4.0, 3.0, 2.0];
        let (exp_sub_plain, _) =
            desecration_winner_probs_ranked(&sub_single, &sub_vals, None, false, &mut scratch);
        assert!(
            (exp_sub_plain - 2.30).abs() < 1e-12,
            "partial subnormal singleton plain expected 2.30, got {exp_sub_plain}"
        );
        let (exp_sub_lich, _) = desecration_lich_winner_probs_ranked(
            &sub_single,
            1,
            &sub_vals,
            None,
            false,
            &mut scratch,
        );
        assert!(
            (exp_sub_lich - 2.30).abs() < 1e-12,
            "partial subnormal singleton lich expected 2.30, got {exp_sub_lich}"
        );

        // Regression 4 (R2 P2 #4): tiny non-dom family (`1e-18`) next to unit non-dom family must
        // never cancel to `0.0` in `a_non_dom - uj * x_j` / `b_non_dom - b_j_prev`.
        let cancel_outs = [
            Outcome::with_family(0, 0, 1.0),
            Outcome::with_family(1, 0, 1e-18),
            Outcome::with_family(2, 1, 1.0),
            Outcome::with_family(3, 1, 1.0),
            Outcome::with_family(4, 0, 3.0),
        ];
        let cancel_vals = [5.0, 4.0, 3.0, 2.0, 1.0];
        let _ = desecration_lich_winner_probs_ranked(
            &cancel_outs,
            1,
            &cancel_vals,
            None,
            false,
            &mut scratch,
        );
        let ps_c = scratch.probs(cancel_outs.len());
        assert!(
            ps_c[2] > 0.0 && ps_c[3] > 0.0 && (ps_c[2] - ps_c[3]).abs() <= 1e-12 * ps_c[2],
            "tiny non-dom family cancellation wiped equal variant prob: {ps_c:?}"
        );

        // Regression 5 (R2 P2 #5 + R3 P2.1): intra-family AND singleton product underflow
        // (`1e-310 / 1e16 == 0.0` and `1e-200^3 == 0.0`) must NOT mask a structurally reachable
        // `+inf` outcome in Plain, Lich, Echo, or LichEcho.
        let inf_fam = [
            Outcome::with_family(0, 1, 1e16),
            Outcome::with_family(1, 1, 1e-310),
        ];
        let inf_fam_vals = [1.0, f64::INFINITY];
        let (exp_inf_fam, _) =
            desecration_winner_probs_ranked(&inf_fam, &inf_fam_vals, None, false, &mut scratch);
        assert!(
            exp_inf_fam.is_infinite() && exp_inf_fam.is_sign_positive(),
            "reachable intra-family subnormal +inf must return +inf, got {exp_inf_fam}"
        );

        let inf_single = [
            Outcome::new(0, 1e-200),
            Outcome::new(1, 1e-200),
            Outcome::new(2, 1e-200),
            Outcome::new(3, 1.0),
        ];
        let inf_single_vals = [f64::INFINITY, f64::INFINITY, f64::INFINITY, 1.0];
        for kind in [
            ActionKind::DesecrationChoose3,
            ActionKind::DesecrationChoose3Echo,
            ActionKind::DesecrationChoose3Lich { lich_count: 1 },
            ActionKind::DesecrationChoose3LichEcho { lich_count: 1 },
        ] {
            let (exp_inf_s, _) = desecration_action_probs_ranked(
                kind,
                &inf_single,
                &inf_single_vals,
                None,
                false,
                &mut scratch,
            );
            assert!(
                exp_inf_s.is_infinite() && exp_inf_s.is_sign_positive(),
                "reachable singleton product-underflow +inf must return +inf for {kind:?}, got {exp_inf_s}"
            );
        }
    }
}
