use crate::breakdown::compute_currency_breakdown_from_scratch;
use crate::graph::{CraftGraph, SolverError};
use crate::scratch::SolverScratch;
use crate::ssp::{SspConfig, solve_ssp};

/// Single non-dominated point on the `(expected_cost, expected_steps)` Pareto frontier.
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct ParetoPoint {
    pub lambda_time: f64,
    pub expected_cost: f64,
    pub expected_steps: f64,
}

/// Scalarized Pareto sweep over `lambdas`, writing deduplicated non-dominated
/// `(expected_cost, expected_steps)` points sorted by `expected_cost` ascending into `out`.
///
/// Performs **0 heap allocations** when `out.capacity() >= lambdas.len()` and `scratch` is sized
/// for `graph`.
///
/// # Errors
/// Returns [`SolverError`] if any scalarized SSP or breakdown solve fails.
pub fn solve_pareto(
    graph: &CraftGraph,
    lambdas: &[f64],
    cfg: SspConfig,
    scratch: &mut SolverScratch,
    out: &mut Vec<ParetoPoint>,
) -> Result<(), SolverError> {
    out.clear();
    if lambdas.is_empty() {
        return Ok(());
    }
    if !scratch.can_fit_graph(graph) || !scratch.can_fit_currencies(graph) {
        return Err(SolverError::ScratchTooSmall);
    }

    let mut totals_buf = core::mem::take(&mut scratch.currency_totals);
    let sweep_result = (|| -> Result<(), SolverError> {
        for &lambda in lambdas {
            solve_ssp(graph, lambda, cfg, scratch)?;
            let summary = compute_currency_breakdown_from_scratch(graph, scratch, &mut totals_buf)?;
            out.push(ParetoPoint {
                lambda_time: lambda,
                expected_cost: summary.expected_currency_cost,
                expected_steps: summary.expected_steps,
            });
        }
        Ok(())
    })();
    scratch.currency_totals = totals_buf;
    sweep_result?;

    // Sort by expected_cost ascending, then expected_steps ascending.
    out.sort_unstable_by(|a, b| {
        a.expected_cost
            .total_cmp(&b.expected_cost)
            .then_with(|| a.expected_steps.total_cmp(&b.expected_steps))
    });

    // Deduplicate identical points and keep strictly non-dominated frontier points.
    let dup_eps = 1e-10f64;
    let same_cost_eps = 1e-12f64;
    let mut write_idx = 0usize;
    let mut best_steps = f64::INFINITY;

    for read_idx in 0..out.len() {
        let p = out[read_idx];
        if write_idx > 0 {
            let prev = out[write_idx - 1];
            if (p.expected_cost - prev.expected_cost).abs() <= dup_eps
                && (p.expected_steps - prev.expected_steps).abs() <= dup_eps
            {
                continue;
            }
            if (p.expected_cost - prev.expected_cost).abs() <= same_cost_eps {
                // Essentially equal cost: since sorted by steps ascending, `prev` already dominates `p`.
                continue;
            }
        }
        if p.expected_steps < best_steps - dup_eps {
            best_steps = p.expected_steps;
            out[write_idx] = p;
            write_idx += 1;
        }
    }
    out.truncate(write_idx);

    Ok(())
}
