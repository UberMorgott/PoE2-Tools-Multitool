use std::fmt;

use poe2_core::{CurrencyId, ItemKey};

/// Sentinel in [`CraftGraph::salvage_value`] indicating salvaging/restarting is disallowed.
pub const NO_SALVAGE: f64 = f64::NEG_INFINITY;

/// Sentinel policy action index indicating "salvage current item and restart at `start_state`".
pub const ACTION_SALVAGE: u32 = u32::MAX;

/// Sentinel policy action index indicating no action (goal or unreachable state).
pub const ACTION_NONE: u32 = u32::MAX - 1;

/// Transition semantics for a crafting action.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub enum ActionKind {
    /// Standard weighted stochastic transition (outcome weights sum to `1.0`).
    Stochastic,
    /// Desecration unveil: draw 3 distinct outcomes sequentially without replacement
    /// proportional to positive weights, then pick the optimal outcome.
    DesecrationChoose3,
    /// Desecration unveil with Omen of Abyssal Echoes: draw 3 distinct outcomes without
    /// replacement; keep if better than or equal to expected second reveal, else reroll once
    /// from an independent fresh draw of 3 without replacement.
    DesecrationChoose3Echo,
    /// Desecration unveil with a Lich Omen (`Sovereign` / `Liege` / `Blackblooded`):
    /// outcomes `0..lich_count` belong to the guaranteed Lich sub-pool (`>= 1` offered),
    /// and the remaining 2 choices are drawn without replacement from the rest of the pool.
    DesecrationChoose3Lich { lich_count: u16 },
    /// Desecration unveil combining a Lich Omen with `Omen of Abyssal Echoes`.
    DesecrationChoose3LichEcho { lich_count: u16 },
}

impl ActionKind {
    /// Returns `true` for any Desecration unveil action (`Choose3`, `Echo`, `Lich`, `LichEcho`).
    #[inline]
    #[must_use]
    pub const fn is_desecration(self) -> bool {
        matches!(
            self,
            Self::DesecrationChoose3
                | Self::DesecrationChoose3Echo
                | Self::DesecrationChoose3Lich { .. }
                | Self::DesecrationChoose3LichEcho { .. }
        )
    }

    /// Returns `true` for `Omen of Abyssal Echoes` unveil actions (`Echo` and `LichEcho`).
    #[inline]
    #[must_use]
    pub const fn is_desecration_echo(self) -> bool {
        matches!(
            self,
            Self::DesecrationChoose3Echo | Self::DesecrationChoose3LichEcho { .. }
        )
    }

    /// Returns the guaranteed Lich sub-pool prefix length (`0..lich_count`), if this is a Lich unveil.
    #[inline]
    #[must_use]
    pub const fn desecration_lich_count(self) -> Option<usize> {
        match self {
            Self::DesecrationChoose3Lich { lich_count }
            | Self::DesecrationChoose3LichEcho { lich_count } => Some(lich_count as usize),
            Self::Stochastic | Self::DesecrationChoose3 | Self::DesecrationChoose3Echo => None,
        }
    }
}

/// Single weighted transition outcome in flat CSR storage.
///
/// `family_id` occupies the existing 4-byte alignment padding before `weight: f64`, keeping
/// `size_of::<Outcome>() == 16` (zero extra memory across 32M+ outcomes).
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct Outcome {
    pub next_state: u32,
    /// Physical family group ID for family-first `DesecrationChoose3*` actions (`0` = singleton
    /// unique family; `> 0` = intra-family `(tier, roll_class)` variants sharing one physical
    /// family drawn without replacement before the player chooses).
    pub family_id: u32,
    pub weight: f64,
}

const _: () = assert!(core::mem::size_of::<Outcome>() == 16);

impl Outcome {
    /// Constructs a singleton outcome (`family_id = 0`).
    #[inline]
    #[must_use]
    pub const fn new(next_state: u32, weight: f64) -> Self {
        Self {
            next_state,
            family_id: 0,
            weight,
        }
    }

    /// Constructs an outcome tagged with physical Desecration `family_id`.
    #[inline]
    #[must_use]
    pub const fn with_family(next_state: u32, family_id: u32, weight: f64) -> Self {
        Self {
            next_state,
            family_id,
            weight,
        }
    }
}

/// Single crafting action available at a state in flat CSR storage.
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct Action {
    pub kind: ActionKind,
    pub currency_id: CurrencyId,
    pub currency_qty: f64,
    pub outcome_start: u32,
    pub outcome_end: u32,
}

/// Flat CSR representation of a finite crafting Markov Decision Process.
#[derive(Clone, Debug)]
pub struct CraftGraph {
    pub states: Vec<ItemKey>,
    pub is_goal: Vec<bool>,
    /// Net value recovered upon abandoning a state and restarting at `start_state`
    /// (`sell_value - fresh_base_cost`). Use [`NO_SALVAGE`] (`f64::NEG_INFINITY`) if disallowed.
    pub salvage_value: Vec<f64>,
    /// CSR offsets into `actions`: state `s` has actions `offsets[s]..offsets[s + 1]`.
    pub state_action_offsets: Vec<u32>,
    pub actions: Vec<Action>,
    pub outcomes: Vec<Outcome>,
    /// Market price per unit of each [`CurrencyId`].
    pub currency_costs: Vec<f64>,
    pub start_state: u32,
    pub goal_state: u32,
}

/// Errors returned by solver routines.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum SolverError {
    InvalidGraph(&'static str),
    InvalidInput(&'static str),
    ScratchTooSmall,
    GoalUnreachable,
    SearchLimitReached,
    UnboundedSalvageCycle,
    ImproperPolicy,
    NonConverged,
}

impl fmt::Display for SolverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidGraph(msg) => write!(f, "invalid craft graph: {msg}"),
            Self::InvalidInput(msg) => write!(f, "invalid solver input: {msg}"),
            Self::ScratchTooSmall => write!(f, "pre-allocated scratch buffer is too small"),
            Self::GoalUnreachable => write!(f, "goal state is unreachable with probability 1"),
            Self::SearchLimitReached => {
                write!(
                    f,
                    "graph search limit reached before finding a path to goal; increase max_states"
                )
            }
            Self::UnboundedSalvageCycle => {
                write!(f, "unbounded negative-cost salvage/restart cycle detected")
            }
            Self::ImproperPolicy => write!(f, "policy does not reach goal with probability 1"),
            Self::NonConverged => write!(f, "iterative solver did not converge within max_iters"),
        }
    }
}

impl std::error::Error for SolverError {}

impl CraftGraph {
    #[must_use]
    pub fn num_states(&self) -> usize {
        self.states.len()
    }

    #[must_use]
    pub fn num_currencies(&self) -> usize {
        self.currency_costs.len()
    }

    #[inline]
    #[must_use]
    pub fn state_actions(&self, state: usize) -> &[Action] {
        let start = self.state_action_offsets[state] as usize;
        let end = self.state_action_offsets[state + 1] as usize;
        &self.actions[start..end]
    }

    #[inline]
    #[must_use]
    pub fn state_action_range(&self, state: usize) -> (u32, u32) {
        (
            self.state_action_offsets[state],
            self.state_action_offsets[state + 1],
        )
    }

    #[inline]
    #[must_use]
    pub fn action_outcomes(&self, action: &Action) -> &[Outcome] {
        &self.outcomes[action.outcome_start as usize..action.outcome_end as usize]
    }

    #[inline]
    #[must_use]
    pub fn action_cost(&self, action: &Action) -> f64 {
        self.currency_costs[action.currency_id.as_usize()] * action.currency_qty
    }

    /// Maximum number of outcomes on any single action in the graph.
    #[must_use]
    pub fn max_outcomes_per_action(&self) -> usize {
        let mut max_len = 0usize;
        for a in &self.actions {
            let len = (a.outcome_end.saturating_sub(a.outcome_start)) as usize;
            if len > max_len {
                max_len = len;
            }
        }
        max_len
    }

    /// Maximum number of outcomes on any Desecration unveil action in the graph.
    #[must_use]
    pub fn max_desecration_outcomes(&self) -> usize {
        let mut max_len = 0usize;
        for a in &self.actions {
            if a.kind.is_desecration() {
                let len = (a.outcome_end.saturating_sub(a.outcome_start)) as usize;
                if len > max_len {
                    max_len = len;
                }
            }
        }
        max_len
    }

    /// Clears all CSR buffers while retaining allocated capacities for zero-realloc reuse.
    pub fn clear(&mut self) {
        self.states.clear();
        self.is_goal.clear();
        self.salvage_value.clear();
        self.state_action_offsets.clear();
        self.actions.clear();
        self.outcomes.clear();
        self.currency_costs.clear();
        self.start_state = 0;
        self.goal_state = 0;
    }

    /// Zero-allocation structural validation of the CSR graph.
    ///
    /// # Errors
    /// Returns [`SolverError::InvalidGraph`] if any invariant is violated.
    #[allow(clippy::too_many_lines)]
    pub fn validate(&self) -> Result<(), SolverError> {
        let n = self.states.len();
        if n == 0 {
            return Err(SolverError::InvalidGraph("graph has zero states"));
        }
        if self.is_goal.len() != n {
            return Err(SolverError::InvalidGraph("is_goal length mismatch"));
        }
        if self.salvage_value.len() != n {
            return Err(SolverError::InvalidGraph("salvage_value length mismatch"));
        }
        if self.state_action_offsets.len() != n + 1 {
            return Err(SolverError::InvalidGraph(
                "state_action_offsets length must be num_states + 1",
            ));
        }
        if (self.start_state as usize) >= n {
            return Err(SolverError::InvalidGraph("start_state out of bounds"));
        }
        if (self.goal_state as usize) >= n {
            return Err(SolverError::InvalidGraph("goal_state out of bounds"));
        }
        if !self.is_goal[self.goal_state as usize] {
            return Err(SolverError::InvalidGraph(
                "goal_state is not marked as goal",
            ));
        }

        for &sv in &self.salvage_value {
            if sv.is_nan() || sv == f64::INFINITY {
                return Err(SolverError::InvalidGraph(
                    "salvage_value must be finite or NO_SALVAGE (-inf)",
                ));
            }
        }

        for &c in &self.currency_costs {
            if !c.is_finite() {
                return Err(SolverError::InvalidGraph("currency cost must be finite"));
            }
        }

        if self.state_action_offsets[0] != 0 {
            return Err(SolverError::InvalidGraph("first action offset must be 0"));
        }
        if self.state_action_offsets[n] as usize != self.actions.len() {
            return Err(SolverError::InvalidGraph(
                "last action offset must equal actions.len()",
            ));
        }
        for w in self.state_action_offsets.windows(2) {
            if w[0] > w[1] {
                return Err(SolverError::InvalidGraph(
                    "state_action_offsets must be non-decreasing",
                ));
            }
        }

        for a in &self.actions {
            if a.currency_id.as_usize() >= self.currency_costs.len() {
                return Err(SolverError::InvalidGraph(
                    "action currency_id out of bounds",
                ));
            }
            if !a.currency_qty.is_finite() || a.currency_qty < 0.0 {
                return Err(SolverError::InvalidGraph(
                    "action currency_qty must be finite and non-negative",
                ));
            }
            if a.outcome_start > a.outcome_end || (a.outcome_end as usize) > self.outcomes.len() {
                return Err(SolverError::InvalidGraph("action outcome range invalid"));
            }
            let outcomes = self.action_outcomes(a);
            if outcomes.is_empty() {
                return Err(SolverError::InvalidGraph("action has zero outcomes"));
            }
            let mut sum_w = 0.0f64;
            for o in outcomes {
                if (o.next_state as usize) >= n {
                    return Err(SolverError::InvalidGraph(
                        "outcome next_state out of bounds",
                    ));
                }
                if !o.weight.is_finite() || o.weight < 0.0 {
                    return Err(SolverError::InvalidGraph(
                        "outcome weight must be finite and non-negative",
                    ));
                }
                sum_w += o.weight;
            }
            if sum_w <= 0.0 || !sum_w.is_finite() {
                return Err(SolverError::InvalidGraph(
                    "action must have positive total outcome weight",
                ));
            }
            if a.kind == ActionKind::Stochastic && (sum_w - 1.0).abs() > 1e-5 {
                return Err(SolverError::InvalidGraph(
                    "stochastic action outcome weights must sum to 1.0",
                ));
            }
            if let Some(lich_count) = a.kind.desecration_lich_count() {
                if lich_count == 0 || lich_count > outcomes.len() {
                    return Err(SolverError::InvalidGraph(
                        "lich desecration lich_count out of bounds",
                    ));
                }
                let lich_w: f64 = outcomes[..lich_count].iter().map(|o| o.weight).sum();
                if lich_w <= 0.0 || !lich_w.is_finite() {
                    return Err(SolverError::InvalidGraph(
                        "lich desecration sub-pool must have positive weight",
                    ));
                }
                for lo in &outcomes[..lich_count] {
                    if lo.family_id != 0
                        && outcomes[lich_count..]
                            .iter()
                            .any(|ro| ro.family_id == lo.family_id)
                    {
                        return Err(SolverError::InvalidGraph(
                            "lich desecration family_id cannot straddle lich_count boundary",
                        ));
                    }
                }
            }
        }

        Ok(())
    }
}
