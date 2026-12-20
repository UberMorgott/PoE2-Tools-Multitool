use std::sync::OnceLock;

use rayon::prelude::*;
use serde::{Deserialize, Serialize};

/// Binary magic header for serialized [`CraftNet`] models (`"P2CN"`).
pub const CRAFT_NET_MAGIC: [u8; 4] = *b"P2CN";
/// Current serialized [`CraftNet`] format version.
pub const CRAFT_NET_VERSION: u32 = 2;
/// Input feature dimension for [`CraftNet`].
pub const CRAFT_NET_INPUT_DIM: usize = 96;
/// Hidden layer width for [`CraftNet`].
pub const CRAFT_NET_HIDDEN_DIM: usize = 128;
/// Output action-family head width for [`CraftNet`].
pub const CRAFT_NET_ACTION_FAMILIES: usize = 27;

const W1_LEN: usize = CRAFT_NET_HIDDEN_DIM * CRAFT_NET_INPUT_DIM;
const B1_LEN: usize = CRAFT_NET_HIDDEN_DIM;
const W2_LEN: usize = CRAFT_NET_HIDDEN_DIM * CRAFT_NET_HIDDEN_DIM;
const B2_LEN: usize = CRAFT_NET_HIDDEN_DIM;
const WV_LEN: usize = CRAFT_NET_HIDDEN_DIM;
const WP_LEN: usize = CRAFT_NET_ACTION_FAMILIES * CRAFT_NET_HIDDEN_DIM;
const BP_LEN: usize = CRAFT_NET_ACTION_FAMILIES;

/// Total scalar `f32` parameter count of [`CraftNet`].
pub const CRAFT_NET_PARAM_COUNT: usize =
    W1_LEN + B1_LEN + W2_LEN + B2_LEN + WV_LEN + 1 + WP_LEN + BP_LEN;
const HEADER_BYTES: usize = 28;
const TOTAL_SERIALIZED_BYTES: usize = HEADER_BYTES + CRAFT_NET_PARAM_COUNT * 4;

const EMBEDDED_CRAFT_NET_BYTES: &[u8] = include_bytes!("../assets/craft_net_v2.bin");
static EMBEDDED_CRAFT_NET: OnceLock<Option<CraftNet>> = OnceLock::new();
static RUNTIME_CRAFT_NET: OnceLock<CraftNet> = OnceLock::new();

/// Coarse crafting action family predicted by [`CraftNet`]'s policy head (`v2`: 27 families).
#[repr(u8)]
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Serialize, Deserialize)]
pub enum NeuralActionFamily {
    RestartOrBuy = 0,
    MagicUpgrade = 1,
    Exalt = 2,
    SideExalt = 3,
    GreaterExalt = 4,
    GreaterSideExalt = 5,
    CatalysingExalt = 6,
    Homogenising = 7,
    Chaos = 8,
    SideErasure = 9,
    Whittling = 10,
    WhittlingSide = 11,
    Annul = 12,
    SideAnnul = 13,
    LightAnnul = 14,
    Essence = 15,
    Crystallisation = 16,
    Desecrate = 17,
    LichDesecrate = 18,
    RevealWell = 19,
    Putrefaction = 20,
    Fracture = 21,
    LockPreview = 22,
    AstridSocket = 23,
    Divine = 24,
    Sanctify = 25,
    Vaal = 26,
}

impl NeuralActionFamily {
    /// All 27 action families in index order (`0..CRAFT_NET_ACTION_FAMILIES`).
    pub const ALL: [Self; CRAFT_NET_ACTION_FAMILIES] = [
        Self::RestartOrBuy,
        Self::MagicUpgrade,
        Self::Exalt,
        Self::SideExalt,
        Self::GreaterExalt,
        Self::GreaterSideExalt,
        Self::CatalysingExalt,
        Self::Homogenising,
        Self::Chaos,
        Self::SideErasure,
        Self::Whittling,
        Self::WhittlingSide,
        Self::Annul,
        Self::SideAnnul,
        Self::LightAnnul,
        Self::Essence,
        Self::Crystallisation,
        Self::Desecrate,
        Self::LichDesecrate,
        Self::RevealWell,
        Self::Putrefaction,
        Self::Fracture,
        Self::LockPreview,
        Self::AstridSocket,
        Self::Divine,
        Self::Sanctify,
        Self::Vaal,
    ];

    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::RestartOrBuy => "RestartOrBuy",
            Self::MagicUpgrade => "MagicUpgrade",
            Self::Exalt => "Exalt",
            Self::SideExalt => "SideExalt",
            Self::GreaterExalt => "GreaterExalt",
            Self::GreaterSideExalt => "GreaterSideExalt",
            Self::CatalysingExalt => "CatalysingExalt",
            Self::Homogenising => "Homogenising",
            Self::Chaos => "Chaos",
            Self::SideErasure => "SideErasure",
            Self::Whittling => "Whittling",
            Self::WhittlingSide => "WhittlingSide",
            Self::Annul => "Annul",
            Self::SideAnnul => "SideAnnul",
            Self::LightAnnul => "LightAnnul",
            Self::Essence => "Essence",
            Self::Crystallisation => "Crystallisation",
            Self::Desecrate => "Desecrate",
            Self::LichDesecrate => "LichDesecrate",
            Self::RevealWell => "RevealWell",
            Self::Putrefaction => "Putrefaction",
            Self::Fracture => "Fracture",
            Self::LockPreview => "LockPreview",
            Self::AstridSocket => "AstridSocket",
            Self::Divine => "Divine",
            Self::Sanctify => "Sanctify",
            Self::Vaal => "Vaal",
        }
    }
}

/// Maps any `wand_craft.rs` action identifier to its [`NeuralActionFamily`].
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn classify_action_id(action_id: &str) -> NeuralActionFamily {
    if matches!(
        action_id,
        "restart" | "sell_and_restart" | "enter_market" | "continue_current"
    ) || action_id.starts_with("buy_")
    {
        return NeuralActionFamily::RestartOrBuy;
    }

    // Check Lock previews first since locked target IDs contain arbitrary inner action suffixes.
    if action_id.starts_with("hinekora_lock_")
        || action_id.starts_with("lock_joint_")
        || action_id.starts_with("lock_accept_")
        || action_id.starts_with("lock_reject_")
    {
        return NeuralActionFamily::LockPreview;
    }

    if action_id.starts_with("socket_astrid") {
        return NeuralActionFamily::AstridSocket;
    }

    if action_id == "fracturing_orb"
        || action_id == "reforge_forgemark"
        || crate::wand_craft::CraftCurrency::parse_forgemark_action_id(action_id).is_some()
    {
        return NeuralActionFamily::Fracture;
    }

    if action_id == "sanctify_divine" {
        return NeuralActionFamily::Sanctify;
    }

    if matches!(action_id, "vaal_orb" | "corruption_vaal_orb") {
        return NeuralActionFamily::Vaal;
    }

    if action_id == "divine" {
        return NeuralActionFamily::Divine;
    }

    if action_id == "putrefaction_desecrate" {
        return NeuralActionFamily::Putrefaction;
    }

    if action_id.starts_with("reveal_well_")
        || action_id.starts_with("abyssal_echoes_reveal_")
        || action_id == "resolve_desecration_roll"
    {
        return NeuralActionFamily::RevealWell;
    }

    if action_id.contains("sovereign_")
        || action_id.contains("liege_")
        || action_id.contains("blackblooded_")
    {
        return NeuralActionFamily::LichDesecrate;
    }

    if action_id.starts_with("sinistral_necromancy_")
        || action_id.starts_with("dextral_necromancy_")
        || action_id.contains("_bone")
    {
        return NeuralActionFamily::Desecrate;
    }

    if action_id == "light_annul" {
        return NeuralActionFamily::LightAnnul;
    }

    if matches!(
        action_id,
        "sinistral_annul" | "dextral_annul" | "greater_sinistral_annul" | "greater_dextral_annul"
    ) {
        return NeuralActionFamily::SideAnnul;
    }

    if matches!(action_id, "annul" | "greater_annul") {
        return NeuralActionFamily::Annul;
    }

    if action_id.starts_with("sinistral_crystallisation_")
        || action_id.starts_with("dextral_crystallisation_")
    {
        return NeuralActionFamily::Crystallisation;
    }

    if action_id.starts_with("essence_") {
        return NeuralActionFamily::Essence;
    }

    if action_id.starts_with("whittling_sinistral_") || action_id.starts_with("whittling_dextral_")
    {
        return NeuralActionFamily::WhittlingSide;
    }

    if action_id.starts_with("whittling_") {
        return NeuralActionFamily::Whittling;
    }

    if action_id.starts_with("sinistral_erasure_") || action_id.starts_with("dextral_erasure_") {
        return NeuralActionFamily::SideErasure;
    }

    if matches!(action_id, "chaos" | "greater_chaos" | "perfect_chaos") {
        return NeuralActionFamily::Chaos;
    }

    if action_id.starts_with("catalysing_") {
        return NeuralActionFamily::CatalysingExalt;
    }

    if action_id.starts_with("homogenising_") {
        return NeuralActionFamily::Homogenising;
    }

    if action_id.starts_with("greater_sinistral_") || action_id.starts_with("greater_dextral_") {
        return NeuralActionFamily::GreaterSideExalt;
    }

    if action_id.starts_with("greater_omen_") || action_id.starts_with("greater_exaltation_") {
        return NeuralActionFamily::GreaterExalt;
    }

    if matches!(
        action_id,
        "transmute"
            | "greater_transmute"
            | "perfect_transmute"
            | "augment"
            | "greater_augment"
            | "perfect_augment"
            | "regal"
            | "greater_regal"
            | "perfect_regal"
            | "alchemy"
            | "alchemy_magic"
            | "sinistral_alchemy"
            | "dextral_alchemy"
            | "sinistral_alchemy_magic"
            | "dextral_alchemy_magic"
    ) || action_id.starts_with("sinistral_coronation_")
        || action_id.starts_with("dextral_coronation_")
    {
        return NeuralActionFamily::MagicUpgrade;
    }

    if matches!(action_id, "exalt" | "greater_exalt" | "perfect_exalt") {
        return NeuralActionFamily::Exalt;
    }

    if action_id.starts_with("sinistral_") || action_id.starts_with("dextral_") {
        return NeuralActionFamily::SideExalt;
    }

    NeuralActionFamily::RestartOrBuy
}

/// Output of a single zero-allocation [`CraftNet::infer`] forward pass.
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct CraftNetOutput {
    /// Predicted log-scaled cost-to-go `ln_1p(V*(s) / price_scale)`, sanitized to `[0.0, 30.0]`.
    pub v_log: f32,
    /// Unnormalized action-family prior logits over [`NeuralActionFamily`].
    pub action_logits: [f32; CRAFT_NET_ACTION_FAMILIES],
}

/// Pure-Rust zero-allocation Residual `SiLU` MLP (`96 -> 128 -> Res128 -> Value + 27 Action Logits`).
#[derive(Clone, Debug)]
pub struct CraftNet {
    w1: Box<[f32]>,
    b1: Box<[f32]>,
    w2: Box<[f32]>,
    b2: Box<[f32]>,
    wv: Box<[f32]>,
    bv: f32,
    wp: Box<[f32]>,
    bp: Box<[f32]>,
}

#[inline]
fn sigmoid_f32(z: f32) -> f32 {
    let clamped = z.clamp(-80.0, 80.0);
    1.0 / (1.0 + (-clamped).exp())
}

#[inline]
fn silu_f32(z: f32) -> f32 {
    z * sigmoid_f32(z)
}

#[inline]
fn silu_deriv_from_sig(z: f32, sig: f32) -> f32 {
    sig * (1.0 + z * (1.0 - sig))
}

#[inline]
fn dot_input(weights: &[f32], input: &[f32; CRAFT_NET_INPUT_DIM]) -> f32 {
    let w = &weights[..CRAFT_NET_INPUT_DIM];
    let mut a0 = 0.0f32;
    let mut a1 = 0.0f32;
    let mut a2 = 0.0f32;
    let mut a3 = 0.0f32;
    let mut i = 0usize;
    while i < CRAFT_NET_INPUT_DIM {
        a0 += w[i] * input[i];
        a1 += w[i + 1] * input[i + 1];
        a2 += w[i + 2] * input[i + 2];
        a3 += w[i + 3] * input[i + 3];
        i += 4;
    }
    (a0 + a1) + (a2 + a3)
}

#[inline]
fn dot128(weights: &[f32], hidden: &[f32; CRAFT_NET_HIDDEN_DIM]) -> f32 {
    let w = &weights[..CRAFT_NET_HIDDEN_DIM];
    let mut a0 = 0.0f32;
    let mut a1 = 0.0f32;
    let mut a2 = 0.0f32;
    let mut a3 = 0.0f32;
    let mut i = 0usize;
    while i < CRAFT_NET_HIDDEN_DIM {
        a0 += w[i] * hidden[i];
        a1 += w[i + 1] * hidden[i + 1];
        a2 += w[i + 2] * hidden[i + 2];
        a3 += w[i + 3] * hidden[i + 3];
        i += 4;
    }
    (a0 + a1) + (a2 + a3)
}

#[inline]
fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

#[inline]
const fn splitmix64_next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

#[inline]
fn uniform_signed(state: &mut u64, limit: f32) -> f32 {
    let bits = splitmix64_next(state) >> 40;
    let unit = (bits as f32) * (1.0 / 16_777_216.0);
    (unit * 2.0 - 1.0) * limit
}

impl CraftNet {
    /// Creates a deterministic Xavier-initialized network (used for offline training initialization).
    #[must_use]
    pub fn new_xavier(seed: u64) -> Self {
        let mut rng = seed;
        let bound_in = (6.0f32 / (CRAFT_NET_INPUT_DIM + CRAFT_NET_HIDDEN_DIM) as f32).sqrt();
        let bound_hid = (6.0f32 / (CRAFT_NET_HIDDEN_DIM + CRAFT_NET_HIDDEN_DIM) as f32).sqrt();
        let bound_val = (6.0f32 / (CRAFT_NET_HIDDEN_DIM + 1) as f32).sqrt();
        let bound_pol = (6.0f32 / (CRAFT_NET_HIDDEN_DIM + CRAFT_NET_ACTION_FAMILIES) as f32).sqrt();

        let w1: Vec<f32> = (0..W1_LEN)
            .map(|_| uniform_signed(&mut rng, bound_in))
            .collect();
        let b1 = vec![0.0f32; B1_LEN];
        let w2: Vec<f32> = (0..W2_LEN)
            .map(|_| uniform_signed(&mut rng, bound_hid))
            .collect();
        let b2 = vec![0.0f32; B2_LEN];
        let wv: Vec<f32> = (0..WV_LEN)
            .map(|_| uniform_signed(&mut rng, bound_val))
            .collect();
        let wp: Vec<f32> = (0..WP_LEN)
            .map(|_| uniform_signed(&mut rng, bound_pol))
            .collect();
        let bp = vec![0.0f32; BP_LEN];

        Self {
            w1: w1.into_boxed_slice(),
            b1: b1.into_boxed_slice(),
            w2: w2.into_boxed_slice(),
            b2: b2.into_boxed_slice(),
            wv: wv.into_boxed_slice(),
            bv: 0.0,
            wp: wp.into_boxed_slice(),
            bp: bp.into_boxed_slice(),
        }
    }

    /// Creates a zero-weight neutral baseline network (predicts `v_log = 0.0`, uniform logits).
    #[must_use]
    pub fn new_neutral() -> Self {
        Self {
            w1: vec![0.0f32; W1_LEN].into_boxed_slice(),
            b1: vec![0.0f32; B1_LEN].into_boxed_slice(),
            w2: vec![0.0f32; W2_LEN].into_boxed_slice(),
            b2: vec![0.0f32; B2_LEN].into_boxed_slice(),
            wv: vec![0.0f32; WV_LEN].into_boxed_slice(),
            bv: 0.0,
            wp: vec![0.0f32; WP_LEN].into_boxed_slice(),
            bp: vec![0.0f32; BP_LEN].into_boxed_slice(),
        }
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_action_biases(bp: [f32; CRAFT_NET_ACTION_FAMILIES]) -> Self {
        let mut net = Self::new_neutral();
        net.bp.copy_from_slice(&bp);
        net
    }

    /// Loads the compiled-in default model (`crates/poe2-solver/assets/craft_net_v2.bin`) once.
    ///
    /// After the first initialization call, every subsequent call performs zero heap allocations.
    #[must_use]
    pub fn default_embedded() -> Option<&'static Self> {
        EMBEDDED_CRAFT_NET
            .get_or_init(|| Self::from_bytes(EMBEDDED_CRAFT_NET_BYTES).ok())
            .as_ref()
    }

    /// Registers a one-time process-wide runtime model override (used by offline trainer benchmarks
    /// to evaluate freshly trained weights immediately without recompiling `include_bytes!`).
    /// Returns `true` if installed, or `false` if an override was already set.
    pub fn set_runtime_override(net: Self) -> bool {
        RUNTIME_CRAFT_NET.set(net).is_ok()
    }

    /// Returns the active inference model (runtime override if installed, else [`Self::default_embedded`]).
    #[must_use]
    pub fn active() -> Option<&'static Self> {
        RUNTIME_CRAFT_NET.get().or_else(Self::default_embedded)
    }

    #[inline]
    fn forward_h2(&self, x: &[f32; CRAFT_NET_INPUT_DIM]) -> [f32; CRAFT_NET_HIDDEN_DIM] {
        let mut clean_x = [0.0f32; CRAFT_NET_INPUT_DIM];
        let mut i = 0usize;
        while i < CRAFT_NET_INPUT_DIM {
            let src = x[i];
            clean_x[i] = if src.is_finite() {
                src.clamp(-100.0, 100.0)
            } else {
                0.0
            };
            i += 1;
        }

        let mut h1 = [0.0f32; CRAFT_NET_HIDDEN_DIM];
        let w1_rows = self.w1.as_chunks::<CRAFT_NET_INPUT_DIM>().0;
        let mut r = 0usize;
        while r < CRAFT_NET_HIDDEN_DIM {
            h1[r] = silu_f32(dot_input(&w1_rows[r], &clean_x) + self.b1[r]);
            r += 1;
        }

        let mut h2 = [0.0f32; CRAFT_NET_HIDDEN_DIM];
        let w2_rows = self.w2.as_chunks::<CRAFT_NET_HIDDEN_DIM>().0;
        let mut r2 = 0usize;
        while r2 < CRAFT_NET_HIDDEN_DIM {
            h2[r2] = silu_f32(dot128(&w2_rows[r2], &h1) + self.b2[r2]) + h1[r2];
            r2 += 1;
        }
        h2
    }

    /// Zero-allocation stack-only value-head forward pass producing sanitized `v_log` without
    /// evaluating the 27-family policy head.
    #[must_use]
    pub fn infer_v_log(&self, x: &[f32; CRAFT_NET_INPUT_DIM]) -> f32 {
        let h2 = self.forward_h2(x);
        let wv_row = &self.wv.as_chunks::<CRAFT_NET_HIDDEN_DIM>().0[0];
        let raw_v = dot128(wv_row, &h2) + self.bv;
        if raw_v.is_finite() {
            raw_v.clamp(0.0, 30.0)
        } else {
            0.0
        }
    }

    /// Zero-allocation stack-only forward pass producing sanitized `v_log` and 27 action logits.
    #[must_use]
    pub fn infer(&self, x: &[f32; CRAFT_NET_INPUT_DIM]) -> CraftNetOutput {
        let h2 = self.forward_h2(x);
        let wv_row = &self.wv.as_chunks::<CRAFT_NET_HIDDEN_DIM>().0[0];
        let raw_v = dot128(wv_row, &h2) + self.bv;
        let v_log = if raw_v.is_finite() {
            raw_v.clamp(0.0, 30.0)
        } else {
            0.0
        };

        let mut action_logits = [0.0f32; CRAFT_NET_ACTION_FAMILIES];
        let wp_rows = self.wp.as_chunks::<CRAFT_NET_HIDDEN_DIM>().0;
        let mut a = 0usize;
        while a < CRAFT_NET_ACTION_FAMILIES {
            let raw_logit = dot128(&wp_rows[a], &h2) + self.bp[a];
            action_logits[a] = if raw_logit.is_finite() {
                raw_logit.clamp(-30.0, 30.0)
            } else {
                0.0
            };
            a += 1;
        }

        CraftNetOutput {
            v_log,
            action_logits,
        }
    }

    /// Serializes weights to deterministic little-endian binary format with `FNV-1a` 64-bit checksum.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut payload = Vec::with_capacity(CRAFT_NET_PARAM_COUNT * 4);
        for slice in [
            self.w1.as_ref(),
            self.b1.as_ref(),
            self.w2.as_ref(),
            self.b2.as_ref(),
            self.wv.as_ref(),
            std::slice::from_ref(&self.bv),
            self.wp.as_ref(),
            self.bp.as_ref(),
        ] {
            for &val in slice {
                payload.extend_from_slice(&val.to_le_bytes());
            }
        }
        let checksum = fnv1a64(&payload);

        let mut out = Vec::with_capacity(TOTAL_SERIALIZED_BYTES);
        out.extend_from_slice(&CRAFT_NET_MAGIC);
        out.extend_from_slice(&CRAFT_NET_VERSION.to_le_bytes());
        out.extend_from_slice(&(CRAFT_NET_INPUT_DIM as u32).to_le_bytes());
        out.extend_from_slice(&(CRAFT_NET_HIDDEN_DIM as u32).to_le_bytes());
        out.extend_from_slice(&(CRAFT_NET_ACTION_FAMILIES as u32).to_le_bytes());
        out.extend_from_slice(&checksum.to_le_bytes());
        out.extend_from_slice(&payload);
        out
    }

    /// Deserializes and validates a [`CraftNet`] binary blob.
    ///
    /// # Errors
    /// Returns a static error message if the magic, version, dimensions, length, checksum, or
    /// any weight (`NaN`/`Inf`) is invalid.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.len() != TOTAL_SERIALIZED_BYTES {
            return Err("invalid CraftNet binary length");
        }
        if bytes[0..4] != CRAFT_NET_MAGIC {
            return Err("invalid CraftNet magic header");
        }
        let read_u32 = |offset: usize| -> u32 {
            u32::from_le_bytes([
                bytes[offset],
                bytes[offset + 1],
                bytes[offset + 2],
                bytes[offset + 3],
            ])
        };
        if read_u32(4) != CRAFT_NET_VERSION {
            return Err("unsupported CraftNet version");
        }
        if read_u32(8) as usize != CRAFT_NET_INPUT_DIM
            || read_u32(12) as usize != CRAFT_NET_HIDDEN_DIM
            || read_u32(16) as usize != CRAFT_NET_ACTION_FAMILIES
        {
            return Err("mismatched CraftNet layer dimensions");
        }
        let expected_checksum = u64::from_le_bytes([
            bytes[20], bytes[21], bytes[22], bytes[23], bytes[24], bytes[25], bytes[26], bytes[27],
        ]);
        let payload = &bytes[HEADER_BYTES..];
        if fnv1a64(payload) != expected_checksum {
            return Err("corrupted CraftNet checksum");
        }

        let mut cursor = 0usize;
        let mut read_vec = |count: usize| -> Result<Box<[f32]>, &'static str> {
            let mut vals = Vec::with_capacity(count);
            for _ in 0..count {
                let v = f32::from_le_bytes([
                    payload[cursor],
                    payload[cursor + 1],
                    payload[cursor + 2],
                    payload[cursor + 3],
                ]);
                cursor += 4;
                if !v.is_finite() {
                    return Err("non-finite weight in CraftNet payload");
                }
                vals.push(v);
            }
            Ok(vals.into_boxed_slice())
        };

        let w1 = read_vec(W1_LEN)?;
        let b1 = read_vec(B1_LEN)?;
        let w2 = read_vec(W2_LEN)?;
        let b2 = read_vec(B2_LEN)?;
        let wv = read_vec(WV_LEN)?;
        let bv_box = read_vec(1)?;
        let wp = read_vec(WP_LEN)?;
        let bp = read_vec(BP_LEN)?;

        Ok(Self {
            w1,
            b1,
            w2,
            b2,
            wv,
            bv: bv_box[0],
            wp,
            bp,
        })
    }

    fn forward_raw(&self, x: &[f32; CRAFT_NET_INPUT_DIM]) -> ForwardCache {
        let mut z1 = [0.0f32; CRAFT_NET_HIDDEN_DIM];
        let mut s1 = [0.0f32; CRAFT_NET_HIDDEN_DIM];
        let mut h1 = [0.0f32; CRAFT_NET_HIDDEN_DIM];
        for i in 0..CRAFT_NET_HIDDEN_DIM {
            let row = &self.w1[i * CRAFT_NET_INPUT_DIM..(i + 1) * CRAFT_NET_INPUT_DIM];
            let z = dot_input(row, x) + self.b1[i];
            let s = sigmoid_f32(z);
            z1[i] = z;
            s1[i] = s;
            h1[i] = z * s;
        }

        let mut z2 = [0.0f32; CRAFT_NET_HIDDEN_DIM];
        let mut s2 = [0.0f32; CRAFT_NET_HIDDEN_DIM];
        let mut h2 = [0.0f32; CRAFT_NET_HIDDEN_DIM];
        for i in 0..CRAFT_NET_HIDDEN_DIM {
            let row = &self.w2[i * CRAFT_NET_HIDDEN_DIM..(i + 1) * CRAFT_NET_HIDDEN_DIM];
            let z = dot128(row, &h1) + self.b2[i];
            let s = sigmoid_f32(z);
            z2[i] = z;
            s2[i] = s;
            h2[i] = z * s + h1[i];
        }

        let v_pred = dot128(&self.wv, &h2) + self.bv;
        let mut logits = [0.0f32; CRAFT_NET_ACTION_FAMILIES];
        for (a, dst) in logits.iter_mut().enumerate() {
            let row = &self.wp[a * CRAFT_NET_HIDDEN_DIM..(a + 1) * CRAFT_NET_HIDDEN_DIM];
            *dst = dot128(row, &h2) + self.bp[a];
        }

        ForwardCache {
            z1,
            s1,
            h1,
            z2,
            s2,
            h2,
            v_pred,
            logits,
        }
    }
}

struct ForwardCache {
    z1: [f32; CRAFT_NET_HIDDEN_DIM],
    s1: [f32; CRAFT_NET_HIDDEN_DIM],
    h1: [f32; CRAFT_NET_HIDDEN_DIM],
    z2: [f32; CRAFT_NET_HIDDEN_DIM],
    s2: [f32; CRAFT_NET_HIDDEN_DIM],
    h2: [f32; CRAFT_NET_HIDDEN_DIM],
    v_pred: f32,
    logits: [f32; CRAFT_NET_ACTION_FAMILIES],
}

/// Offline supervised training sample extracted from an exact Bellman SSP solve.
#[derive(Clone, Debug)]
pub struct TrainingSample {
    pub features: [f32; CRAFT_NET_INPUT_DIM],
    pub target_v_log: f32,
    pub target_action_probs: [f32; CRAFT_NET_ACTION_FAMILIES],
    pub action_mask: [bool; CRAFT_NET_ACTION_FAMILIES],
}

/// Hyperparameters for [`CraftNetTrainer::train_adamw`].
#[derive(Copy, Clone, Debug)]
pub struct TrainConfig {
    pub epochs: usize,
    pub batch_size: usize,
    pub lr: f32,
    pub min_lr: f32,
    pub weight_decay: f32,
    pub value_loss_weight: f32,
    pub policy_loss_weight: f32,
    pub huber_delta: f32,
    pub grad_clip_norm: f32,
    pub seed: u64,
}

impl Default for TrainConfig {
    fn default() -> Self {
        Self {
            epochs: 60,
            batch_size: 256,
            lr: 2e-3,
            min_lr: 1e-4,
            weight_decay: 1e-4,
            value_loss_weight: 1.0,
            policy_loss_weight: 0.5,
            huber_delta: 0.5,
            grad_clip_norm: 2.0,
            seed: 0xC4AF_7001,
        }
    }
}

/// Exact training & validation metrics returned by [`CraftNetTrainer::train_adamw`].
#[derive(Copy, Clone, Debug, Default)]
pub struct TrainMetrics {
    pub train_loss: f64,
    pub val_loss: f64,
    pub val_value_mae: f64,
    pub val_value_r2: f64,
    pub val_top1_acc: f64,
    pub val_top3_acc: f64,
    pub epochs_trained: usize,
}

struct GradAccum {
    w1: Vec<f32>,
    b1: Vec<f32>,
    w2: Vec<f32>,
    b2: Vec<f32>,
    wv: Vec<f32>,
    bv: f32,
    wp: Vec<f32>,
    bp: Vec<f32>,
    loss_sum: f64,
    count: usize,
}

impl GradAccum {
    fn zeros() -> Self {
        Self {
            w1: vec![0.0; W1_LEN],
            b1: vec![0.0; B1_LEN],
            w2: vec![0.0; W2_LEN],
            b2: vec![0.0; B2_LEN],
            wv: vec![0.0; WV_LEN],
            bv: 0.0,
            wp: vec![0.0; WP_LEN],
            bp: vec![0.0; BP_LEN],
            loss_sum: 0.0,
            count: 0,
        }
    }

    fn merge(&mut self, other: &Self) {
        for (dst, &src) in self.w1.iter_mut().zip(&other.w1) {
            *dst += src;
        }
        for (dst, &src) in self.b1.iter_mut().zip(&other.b1) {
            *dst += src;
        }
        for (dst, &src) in self.w2.iter_mut().zip(&other.w2) {
            *dst += src;
        }
        for (dst, &src) in self.b2.iter_mut().zip(&other.b2) {
            *dst += src;
        }
        for (dst, &src) in self.wv.iter_mut().zip(&other.wv) {
            *dst += src;
        }
        self.bv += other.bv;
        for (dst, &src) in self.wp.iter_mut().zip(&other.wp) {
            *dst += src;
        }
        for (dst, &src) in self.bp.iter_mut().zip(&other.bp) {
            *dst += src;
        }
        self.loss_sum += other.loss_sum;
        self.count += other.count;
    }

    fn scale(&mut self, factor: f32) {
        for v in &mut self.w1 {
            *v *= factor;
        }
        for v in &mut self.b1 {
            *v *= factor;
        }
        for v in &mut self.w2 {
            *v *= factor;
        }
        for v in &mut self.b2 {
            *v *= factor;
        }
        for v in &mut self.wv {
            *v *= factor;
        }
        self.bv *= factor;
        for v in &mut self.wp {
            *v *= factor;
        }
        for v in &mut self.bp {
            *v *= factor;
        }
    }

    fn l2_norm(&self) -> f32 {
        let mut sq = f64::from(self.bv) * f64::from(self.bv);
        for slice in [
            self.w1.as_slice(),
            self.b1.as_slice(),
            self.w2.as_slice(),
            self.b2.as_slice(),
            self.wv.as_slice(),
            self.wp.as_slice(),
            self.bp.as_slice(),
        ] {
            for &g in slice {
                sq += f64::from(g) * f64::from(g);
            }
        }
        sq.sqrt() as f32
    }
}

struct AdamWState {
    m_w1: Vec<f32>,
    v_w1: Vec<f32>,
    m_b1: Vec<f32>,
    v_b1: Vec<f32>,
    m_w2: Vec<f32>,
    v_w2: Vec<f32>,
    m_b2: Vec<f32>,
    v_b2: Vec<f32>,
    m_wv: Vec<f32>,
    v_wv: Vec<f32>,
    m_bv: f32,
    v_bv: f32,
    m_wp: Vec<f32>,
    v_wp: Vec<f32>,
    m_bp: Vec<f32>,
    v_bp: Vec<f32>,
    step: u32,
}

impl AdamWState {
    fn zeros() -> Self {
        Self {
            m_w1: vec![0.0; W1_LEN],
            v_w1: vec![0.0; W1_LEN],
            m_b1: vec![0.0; B1_LEN],
            v_b1: vec![0.0; B1_LEN],
            m_w2: vec![0.0; W2_LEN],
            v_w2: vec![0.0; W2_LEN],
            m_b2: vec![0.0; B2_LEN],
            v_b2: vec![0.0; B2_LEN],
            m_wv: vec![0.0; WV_LEN],
            v_wv: vec![0.0; WV_LEN],
            m_bv: 0.0,
            v_bv: 0.0,
            m_wp: vec![0.0; WP_LEN],
            v_wp: vec![0.0; WP_LEN],
            m_bp: vec![0.0; BP_LEN],
            v_bp: vec![0.0; BP_LEN],
            step: 0,
        }
    }

    fn apply_step(&mut self, net: &mut CraftNet, grad: &GradAccum, lr: f32, weight_decay: f32) {
        const BETA1: f32 = 0.9;
        const BETA2: f32 = 0.999;
        const EPS: f32 = 1e-8;

        self.step = self.step.saturating_add(1);
        let step_i = self.step.min(i32::MAX as u32).cast_signed();
        let bc1 = 1.0 - BETA1.powi(step_i);
        let bc2 = 1.0 - BETA2.powi(step_i);

        let update_slice =
            |params: &mut [f32], g: &[f32], m: &mut [f32], v: &mut [f32], decay: f32| {
                for i in 0..params.len() {
                    let gi = g[i];
                    if !gi.is_finite() {
                        continue;
                    }
                    let mi = BETA1 * m[i] + (1.0 - BETA1) * gi;
                    let vi = BETA2 * v[i] + (1.0 - BETA2) * gi * gi;
                    m[i] = mi;
                    v[i] = vi;
                    let m_hat = mi / bc1;
                    let v_hat = vi / bc2;
                    let p_decayed = params[i] * (1.0 - lr * decay);
                    params[i] = p_decayed - lr * m_hat / (v_hat.sqrt() + EPS);
                }
            };

        update_slice(
            &mut net.w1,
            &grad.w1,
            &mut self.m_w1,
            &mut self.v_w1,
            weight_decay,
        );
        update_slice(&mut net.b1, &grad.b1, &mut self.m_b1, &mut self.v_b1, 0.0);
        update_slice(
            &mut net.w2,
            &grad.w2,
            &mut self.m_w2,
            &mut self.v_w2,
            weight_decay,
        );
        update_slice(&mut net.b2, &grad.b2, &mut self.m_b2, &mut self.v_b2, 0.0);
        update_slice(
            &mut net.wv,
            &grad.wv,
            &mut self.m_wv,
            &mut self.v_wv,
            weight_decay,
        );
        update_slice(
            std::slice::from_mut(&mut net.bv),
            std::slice::from_ref(&grad.bv),
            std::slice::from_mut(&mut self.m_bv),
            std::slice::from_mut(&mut self.v_bv),
            0.0,
        );
        update_slice(
            &mut net.wp,
            &grad.wp,
            &mut self.m_wp,
            &mut self.v_wp,
            weight_decay,
        );
        update_slice(&mut net.bp, &grad.bp, &mut self.m_bp, &mut self.v_bp, 0.0);
    }
}

/// Evaluates loss + exact analytic gradients for one sample and accumulates into `grad`.
fn accumulate_sample_grad(
    net: &CraftNet,
    sample: &TrainingSample,
    cfg: &TrainConfig,
    grad: &mut GradAccum,
) -> f64 {
    let ForwardCache {
        z1,
        s1,
        h1,
        z2,
        s2,
        h2,
        v_pred,
        logits,
    } = net.forward_raw(&sample.features);

    // 1. Huber loss on value head.
    let diff = f64::from(v_pred) - f64::from(sample.target_v_log);
    let abs_diff = diff.abs();
    let delta = f64::from(cfg.huber_delta.max(1e-4));
    let (v_loss, dv_raw) = if abs_diff <= delta {
        (0.5 * diff * diff, diff)
    } else {
        (delta * (abs_diff - 0.5 * delta), delta * diff.signum())
    };
    let vw = f64::from(cfg.value_loss_weight);
    let dv = (vw * dv_raw) as f32;

    // 2. Masked cross-entropy loss on policy head over legal families.
    let mut target_sum = 0.0f64;
    let mut max_legal = f64::NEG_INFINITY;
    for a in 0..CRAFT_NET_ACTION_FAMILIES {
        if sample.action_mask[a] {
            target_sum += f64::from(sample.target_action_probs[a].max(0.0));
            max_legal = max_legal.max(f64::from(logits[a]));
        }
    }

    let mut p_loss = 0.0f64;
    let mut dlogits = [0.0f32; CRAFT_NET_ACTION_FAMILIES];
    let pw = f64::from(cfg.policy_loss_weight);
    if target_sum > 1e-6 && max_legal.is_finite() && pw > 0.0 {
        let mut exps = [0.0f64; CRAFT_NET_ACTION_FAMILIES];
        let mut z_sum = 0.0f64;
        for a in 0..CRAFT_NET_ACTION_FAMILIES {
            if sample.action_mask[a] {
                let e = (f64::from(logits[a]) - max_legal).exp();
                exps[a] = e;
                z_sum += e;
            }
        }
        if z_sum > 0.0 && z_sum.is_finite() {
            let log_z = max_legal + z_sum.ln();
            for a in 0..CRAFT_NET_ACTION_FAMILIES {
                if sample.action_mask[a] {
                    let t = f64::from(sample.target_action_probs[a].max(0.0)) / target_sum;
                    let q = exps[a] / z_sum;
                    if t > 0.0 {
                        p_loss -= t * (f64::from(logits[a]) - log_z);
                    }
                    dlogits[a] = (pw * (q - t)) as f32;
                }
            }
        }
    }

    let total_loss = vw * v_loss + pw * p_loss;

    // 3. Backprop through heads into `dh2`.
    grad.bv += dv;
    let mut dh2 = [0.0f32; CRAFT_NET_HIDDEN_DIM];
    for j in 0..CRAFT_NET_HIDDEN_DIM {
        grad.wv[j] += dv * h2[j];
        dh2[j] = dv * net.wv[j];
    }

    for (a, &dp) in dlogits.iter().enumerate() {
        grad.bp[a] += dp;
        if dp != 0.0 {
            let row_off = a * CRAFT_NET_HIDDEN_DIM;
            for j in 0..CRAFT_NET_HIDDEN_DIM {
                grad.wp[row_off + j] += dp * h2[j];
                dh2[j] += dp * net.wp[row_off + j];
            }
        }
    }

    // 4. Backprop through Residual Layer 2 (`h2 = silu(z2) + h1`).
    let mut dh1 = dh2;
    for i in 0..CRAFT_NET_HIDDEN_DIM {
        let dz2 = dh2[i] * silu_deriv_from_sig(z2[i], s2[i]);
        grad.b2[i] += dz2;
        let row_off = i * CRAFT_NET_HIDDEN_DIM;
        for j in 0..CRAFT_NET_HIDDEN_DIM {
            grad.w2[row_off + j] += dz2 * h1[j];
            dh1[j] += dz2 * net.w2[row_off + j];
        }
    }

    // 5. Backprop through Layer 1 (`h1 = silu(z1)`).
    for i in 0..CRAFT_NET_HIDDEN_DIM {
        let dz1 = dh1[i] * silu_deriv_from_sig(z1[i], s1[i]);
        grad.b1[i] += dz1;
        let row_off = i * CRAFT_NET_INPUT_DIM;
        for j in 0..CRAFT_NET_INPUT_DIM {
            grad.w1[row_off + j] += dz1 * sample.features[j];
        }
    }

    grad.loss_sum += total_loss;
    grad.count += 1;
    total_loss
}

/// Evaluates loss, value MAE, value R², Top-1, and Top-3 accuracy on a slice of samples.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn evaluate_samples(
    net: &CraftNet,
    samples: &[TrainingSample],
    cfg: &TrainConfig,
) -> (f64, f64, f64, f64, f64) {
    if samples.is_empty() {
        return (0.0, 0.0, 0.0, 0.0, 0.0);
    }

    let delta = f64::from(cfg.huber_delta.max(1e-4));
    let vw = f64::from(cfg.value_loss_weight);
    let pw = f64::from(cfg.policy_loss_weight);

    let (loss_sum, mae_sum, y_sum, y_sq_sum, ss_res, pol_cnt, top1_hits, top3_hits) = samples
        .par_iter()
        .fold(
            || {
                (
                    0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64, 0usize, 0usize, 0usize,
                )
            },
            |mut acc, sample| {
                let fwd = net.forward_raw(&sample.features);
                let v_pred = fwd.v_pred;
                let logits = fwd.logits;
                let y = f64::from(sample.target_v_log);
                let diff = f64::from(v_pred) - y;
                let abs_diff = diff.abs();
                let v_loss = if abs_diff <= delta {
                    0.5 * diff * diff
                } else {
                    delta * (abs_diff - 0.5 * delta)
                };

                let mut target_sum = 0.0f64;
                let mut max_legal = f64::NEG_INFINITY;
                let mut legal_scores = [(0usize, f32::NEG_INFINITY); CRAFT_NET_ACTION_FAMILIES];
                let mut legal_len = 0usize;
                for a in 0..CRAFT_NET_ACTION_FAMILIES {
                    if sample.action_mask[a] {
                        target_sum += f64::from(sample.target_action_probs[a].max(0.0));
                        max_legal = max_legal.max(f64::from(logits[a]));
                        legal_scores[legal_len] = (a, logits[a]);
                        legal_len += 1;
                    }
                }

                let mut p_loss = 0.0f64;
                if target_sum > 1e-6 && max_legal.is_finite() {
                    let mut z_sum = 0.0f64;
                    for a in 0..CRAFT_NET_ACTION_FAMILIES {
                        if sample.action_mask[a] {
                            z_sum += (f64::from(logits[a]) - max_legal).exp();
                        }
                    }
                    if z_sum > 0.0 && z_sum.is_finite() {
                        let log_z = max_legal + z_sum.ln();
                        for a in 0..CRAFT_NET_ACTION_FAMILIES {
                            if sample.action_mask[a] {
                                let t =
                                    f64::from(sample.target_action_probs[a].max(0.0)) / target_sum;
                                if t > 0.0 {
                                    p_loss -= t * (f64::from(logits[a]) - log_z);
                                }
                            }
                        }
                    }
                    legal_scores[..legal_len].sort_unstable_by(|a, b| b.1.total_cmp(&a.1));
                    acc.5 += 1;
                    if legal_len > 0 && sample.target_action_probs[legal_scores[0].0] > 0.0 {
                        acc.6 += 1;
                    }
                    if legal_scores[..legal_len.min(3)]
                        .iter()
                        .any(|&(idx, _)| sample.target_action_probs[idx] > 0.0)
                    {
                        acc.7 += 1;
                    }
                }

                acc.0 += vw * v_loss + pw * p_loss;
                acc.1 += abs_diff;
                acc.2 += y;
                acc.3 += y * y;
                acc.4 += diff * diff;
                acc
            },
        )
        .reduce(
            || (0.0, 0.0, 0.0, 0.0, 0.0, 0, 0, 0),
            |a, b| {
                (
                    a.0 + b.0,
                    a.1 + b.1,
                    a.2 + b.2,
                    a.3 + b.3,
                    a.4 + b.4,
                    a.5 + b.5,
                    a.6 + b.6,
                    a.7 + b.7,
                )
            },
        );

    let n = samples.len() as f64;
    let mean_loss = loss_sum / n;
    let mae = mae_sum / n;
    let y_mean = y_sum / n;
    let ss_tot = (y_sq_sum - n * y_mean * y_mean).max(0.0);
    let r2 = if ss_tot > 1e-12 {
        1.0 - ss_res / ss_tot
    } else if ss_res <= 1e-12 {
        1.0
    } else {
        0.0
    };
    let top1 = if pol_cnt > 0 {
        top1_hits as f64 / pol_cnt as f64
    } else {
        0.0
    };
    let top3 = if pol_cnt > 0 {
        top3_hits as f64 / pol_cnt as f64
    } else {
        0.0
    };

    (mean_loss, mae, r2, top1, top3)
}

/// Offline pure-Rust `rayon`-parallel `AdamW` trainer for [`CraftNet`].
pub struct CraftNetTrainer;

impl CraftNetTrainer {
    /// Trains [`CraftNet`] with `AdamW`, cosine LR decay, gradient norm clipping, and parallel
    /// mini-batch gradient accumulation.
    #[must_use]
    pub fn train_adamw(
        samples: &[TrainingSample],
        val_samples: &[TrainingSample],
        cfg: TrainConfig,
    ) -> (CraftNet, TrainMetrics) {
        Self::train_adamw_with_progress(samples, val_samples, cfg, |_, _, _, _, _, _| {})
    }

    /// Trains [`CraftNet`] with a per-epoch progress callback `(epoch_1based, train_loss, val_loss, val_mae, val_top1, val_top3)`.
    #[must_use]
    pub fn train_adamw_with_progress(
        samples: &[TrainingSample],
        val_samples: &[TrainingSample],
        cfg: TrainConfig,
        mut on_epoch: impl FnMut(usize, f64, f64, f64, f64, f64),
    ) -> (CraftNet, TrainMetrics) {
        if samples.is_empty() {
            return (CraftNet::new_neutral(), TrainMetrics::default());
        }

        let mut net = CraftNet::new_xavier(cfg.seed);
        let mut opt = AdamWState::zeros();
        let batch_size = cfg.batch_size.max(1).min(samples.len());
        let epochs = cfg.epochs.max(1);
        let batches_per_epoch = samples.len().div_ceil(batch_size);
        let total_steps = (epochs * batches_per_epoch).max(1);

        let mut order: Vec<usize> = (0..samples.len()).collect();
        let mut rng = cfg.seed ^ 0xA5A5_5A5A_1234_5678;

        let mut best_net = net.clone();
        let mut best_val_loss = f64::INFINITY;
        let mut last_train_loss = 0.0f64;
        let mut global_step = 0usize;

        for epoch_idx in 0..epochs {
            // Deterministic Fisher-Yates shuffle.
            for i in (1..order.len()).rev() {
                let j = (splitmix64_next(&mut rng) as usize) % (i + 1);
                order.swap(i, j);
            }

            let mut epoch_loss_sum = 0.0f64;
            let mut epoch_count = 0usize;

            for chunk in order.chunks(batch_size) {
                let mut grad = chunk
                    .par_iter()
                    .fold(GradAccum::zeros, |mut acc, &idx| {
                        let _ = accumulate_sample_grad(&net, &samples[idx], &cfg, &mut acc);
                        acc
                    })
                    .reduce(GradAccum::zeros, |mut a, b| {
                        a.merge(&b);
                        a
                    });

                epoch_loss_sum += grad.loss_sum;
                epoch_count += grad.count;

                if grad.count > 0 {
                    grad.scale(1.0 / (grad.count as f32));
                    let norm = grad.l2_norm();
                    if cfg.grad_clip_norm > 0.0 && norm > cfg.grad_clip_norm {
                        grad.scale(cfg.grad_clip_norm / norm);
                    }
                    let progress = (global_step as f32) / (total_steps as f32);
                    let cosine = f32::midpoint(1.0, (std::f32::consts::PI * progress).cos());
                    let lr_t = cfg.min_lr + (cfg.lr - cfg.min_lr) * cosine;
                    opt.apply_step(&mut net, &grad, lr_t, cfg.weight_decay);
                }
                global_step += 1;
            }

            last_train_loss = if epoch_count > 0 {
                epoch_loss_sum / (epoch_count as f64)
            } else {
                0.0
            };

            if val_samples.is_empty() {
                on_epoch(epoch_idx + 1, last_train_loss, 0.0, 0.0, 0.0, 0.0);
            } else {
                let (v_loss, v_mae, _, v_top1, v_top3) = evaluate_samples(&net, val_samples, &cfg);
                if v_loss.is_finite() && v_loss < best_val_loss {
                    best_val_loss = v_loss;
                    best_net = net.clone();
                }
                on_epoch(
                    epoch_idx + 1,
                    last_train_loss,
                    v_loss,
                    v_mae,
                    v_top1,
                    v_top3,
                );
            }
        }

        let final_net = if !val_samples.is_empty() && best_val_loss.is_finite() {
            best_net
        } else {
            net
        };

        let eval_set = if val_samples.is_empty() {
            samples
        } else {
            val_samples
        };
        let (val_loss, val_value_mae, val_value_r2, val_top1_acc, val_top3_acc) =
            evaluate_samples(&final_net, eval_set, &cfg);

        let metrics = TrainMetrics {
            train_loss: last_train_loss,
            val_loss,
            val_value_mae,
            val_value_r2,
            val_top1_acc,
            val_top3_acc,
            epochs_trained: epochs,
        };
        (final_net, metrics)
    }
}

/// Top-level convenience wrapper for [`CraftNetTrainer::train_adamw`].
#[must_use]
pub fn train_adamw(
    samples: &[TrainingSample],
    val_samples: &[TrainingSample],
    cfg: TrainConfig,
) -> (CraftNet, TrainMetrics) {
    CraftNetTrainer::train_adamw(samples, val_samples, cfg)
}

/// Top-level convenience wrapper for [`CraftNetTrainer::train_adamw_with_progress`].
#[must_use]
pub fn train_adamw_with_progress(
    samples: &[TrainingSample],
    val_samples: &[TrainingSample],
    cfg: TrainConfig,
    on_epoch: impl FnMut(usize, f64, f64, f64, f64, f64),
) -> (CraftNet, TrainMetrics) {
    CraftNetTrainer::train_adamw_with_progress(samples, val_samples, cfg, on_epoch)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn binary_roundtrip_and_corruption_rejection() {
        let net = CraftNet::new_xavier(42);
        let bytes = net.to_bytes();
        assert_eq!(bytes.len(), TOTAL_SERIALIZED_BYTES);

        let decoded = CraftNet::from_bytes(&bytes).unwrap();
        let x = [0.25f32; CRAFT_NET_INPUT_DIM];
        assert_eq!(net.infer(&x), decoded.infer(&x));
        assert_eq!(net.infer_v_log(&x), net.infer(&x).v_log);

        // Bad magic
        let mut bad_magic = bytes.clone();
        bad_magic[0] = b'X';
        assert!(CraftNet::from_bytes(&bad_magic).is_err());

        // Bad version
        let mut bad_ver = bytes.clone();
        bad_ver[4..8].copy_from_slice(&99u32.to_le_bytes());
        assert!(CraftNet::from_bytes(&bad_ver).is_err());

        // Corrupted payload checksum
        let mut bad_crc = bytes.clone();
        bad_crc[HEADER_BYTES + 12] ^= 0x55;
        assert!(CraftNet::from_bytes(&bad_crc).is_err());

        // Non-finite weight with recomputed checksum must still be rejected!
        let mut nan_blob = bytes;
        nan_blob[HEADER_BYTES..HEADER_BYTES + 4].copy_from_slice(&f32::NAN.to_le_bytes());
        let new_crc = fnv1a64(&nan_blob[HEADER_BYTES..]);
        nan_blob[20..28].copy_from_slice(&new_crc.to_le_bytes());
        assert!(CraftNet::from_bytes(&nan_blob).is_err());
    }

    #[test]
    fn embedded_craft_net_loads_and_sanitizes_inputs() {
        let net = CraftNet::default_embedded().expect("embedded craft_net_v2.bin must be valid");
        let mut bad_x = [0.5f32; CRAFT_NET_INPUT_DIM];
        bad_x[0] = f32::NAN;
        bad_x[1] = f32::INFINITY;
        bad_x[2] = f32::NEG_INFINITY;
        let out = net.infer(&bad_x);
        assert!(out.v_log.is_finite() && (0.0..=30.0).contains(&out.v_log));
        assert!(out.action_logits.iter().all(|v| v.is_finite()));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn classify_action_id_covers_all_27_families() {
        // 0: RestartOrBuy
        assert_eq!(
            classify_action_id("restart"),
            NeuralActionFamily::RestartOrBuy
        );
        assert_eq!(
            classify_action_id("sell_and_restart"),
            NeuralActionFamily::RestartOrBuy
        );
        assert_eq!(
            classify_action_id("enter_market"),
            NeuralActionFamily::RestartOrBuy
        );
        assert_eq!(
            classify_action_id("continue_current"),
            NeuralActionFamily::RestartOrBuy
        );
        assert_eq!(
            classify_action_id("buy_white_wand"),
            NeuralActionFamily::RestartOrBuy
        );

        // 1: MagicUpgrade
        assert_eq!(
            classify_action_id("transmute"),
            NeuralActionFamily::MagicUpgrade
        );
        assert_eq!(
            classify_action_id("perfect_transmute"),
            NeuralActionFamily::MagicUpgrade
        );
        assert_eq!(
            classify_action_id("greater_augment"),
            NeuralActionFamily::MagicUpgrade
        );
        assert_eq!(
            classify_action_id("perfect_regal"),
            NeuralActionFamily::MagicUpgrade
        );
        assert_eq!(
            classify_action_id("sinistral_coronation_regal"),
            NeuralActionFamily::MagicUpgrade
        );
        assert_eq!(
            classify_action_id("dextral_coronation_greater_regal"),
            NeuralActionFamily::MagicUpgrade
        );
        assert_eq!(
            classify_action_id("alchemy"),
            NeuralActionFamily::MagicUpgrade
        );
        assert_eq!(
            classify_action_id("sinistral_alchemy_magic"),
            NeuralActionFamily::MagicUpgrade
        );

        // 2: Exalt
        assert_eq!(classify_action_id("exalt"), NeuralActionFamily::Exalt);
        assert_eq!(
            classify_action_id("greater_exalt"),
            NeuralActionFamily::Exalt
        );
        assert_eq!(
            classify_action_id("perfect_exalt"),
            NeuralActionFamily::Exalt
        );

        // 3: SideExalt
        assert_eq!(
            classify_action_id("sinistral_exalt"),
            NeuralActionFamily::SideExalt
        );
        assert_eq!(
            classify_action_id("sinistral_greater_exalt"),
            NeuralActionFamily::SideExalt
        );
        assert_eq!(
            classify_action_id("dextral_perfect_exalt"),
            NeuralActionFamily::SideExalt
        );

        // 4: GreaterExalt
        assert_eq!(
            classify_action_id("greater_omen_exalt"),
            NeuralActionFamily::GreaterExalt
        );
        assert_eq!(
            classify_action_id("greater_omen_perfect_exalt"),
            NeuralActionFamily::GreaterExalt
        );
        assert_eq!(
            classify_action_id("greater_exaltation_exalt"),
            NeuralActionFamily::GreaterExalt
        );

        // 5: GreaterSideExalt
        assert_eq!(
            classify_action_id("greater_sinistral_exalt"),
            NeuralActionFamily::GreaterSideExalt
        );
        assert_eq!(
            classify_action_id("greater_dextral_perfect_exalt"),
            NeuralActionFamily::GreaterSideExalt
        );

        // 6: CatalysingExalt
        assert_eq!(
            classify_action_id("catalysing_flesh_exalt"),
            NeuralActionFamily::CatalysingExalt
        );
        assert_eq!(
            classify_action_id("catalysing_sinistral_flesh_catalyst_greater_exalt"),
            NeuralActionFamily::CatalysingExalt
        );
        assert_eq!(
            classify_action_id("catalysing_greater_exaltation_flesh_catalyst_exalt"),
            NeuralActionFamily::CatalysingExalt
        );
        assert_eq!(
            classify_action_id(
                "catalysing_greater_exaltation_dextral_flesh_catalyst_greater_exalt"
            ),
            NeuralActionFamily::CatalysingExalt
        );

        // 7: Homogenising
        assert_eq!(
            classify_action_id("homogenising_greater_exalt"),
            NeuralActionFamily::Homogenising
        );
        assert_eq!(
            classify_action_id("homogenising_sinistral_perfect_exalt"),
            NeuralActionFamily::Homogenising
        );
        assert_eq!(
            classify_action_id("homogenising_coronation_regal"),
            NeuralActionFamily::Homogenising
        );
        assert_eq!(
            classify_action_id("homogenising_greater_exaltation_exalt"),
            NeuralActionFamily::Homogenising
        );
        assert_eq!(
            classify_action_id("homogenising_greater_exaltation_sinistral_perfect_exalt"),
            NeuralActionFamily::Homogenising
        );

        // 8: Chaos
        assert_eq!(classify_action_id("chaos"), NeuralActionFamily::Chaos);
        assert_eq!(
            classify_action_id("greater_chaos"),
            NeuralActionFamily::Chaos
        );
        assert_eq!(
            classify_action_id("perfect_chaos"),
            NeuralActionFamily::Chaos
        );

        // 9: SideErasure
        assert_eq!(
            classify_action_id("sinistral_erasure_chaos"),
            NeuralActionFamily::SideErasure
        );
        assert_eq!(
            classify_action_id("dextral_erasure_perfect_chaos"),
            NeuralActionFamily::SideErasure
        );

        // 10: Whittling
        assert_eq!(
            classify_action_id("whittling_chaos"),
            NeuralActionFamily::Whittling
        );
        assert_eq!(
            classify_action_id("whittling_greater_chaos"),
            NeuralActionFamily::Whittling
        );

        // 11: WhittlingSide
        assert_eq!(
            classify_action_id("whittling_sinistral_chaos"),
            NeuralActionFamily::WhittlingSide
        );
        assert_eq!(
            classify_action_id("whittling_dextral_perfect_chaos"),
            NeuralActionFamily::WhittlingSide
        );

        // 12: Annul
        assert_eq!(classify_action_id("annul"), NeuralActionFamily::Annul);
        assert_eq!(
            classify_action_id("greater_annul"),
            NeuralActionFamily::Annul
        );

        // 13: SideAnnul
        assert_eq!(
            classify_action_id("sinistral_annul"),
            NeuralActionFamily::SideAnnul
        );
        assert_eq!(
            classify_action_id("dextral_annul"),
            NeuralActionFamily::SideAnnul
        );
        assert_eq!(
            classify_action_id("greater_sinistral_annul"),
            NeuralActionFamily::SideAnnul
        );
        assert_eq!(
            classify_action_id("greater_dextral_annul"),
            NeuralActionFamily::SideAnnul
        );

        // 14: LightAnnul
        assert_eq!(
            classify_action_id("light_annul"),
            NeuralActionFamily::LightAnnul
        );

        // 15: Essence
        assert_eq!(
            classify_action_id("essence_greater_sorcery"),
            NeuralActionFamily::Essence
        );

        // 16: Crystallisation
        assert_eq!(
            classify_action_id("sinistral_crystallisation_essence_alloy_spell"),
            NeuralActionFamily::Crystallisation
        );
        assert_eq!(
            classify_action_id("dextral_crystallisation_essence_alacrity"),
            NeuralActionFamily::Crystallisation
        );

        // 17: Desecrate
        assert_eq!(
            classify_action_id("abyssal_bone"),
            NeuralActionFamily::Desecrate
        );
        assert_eq!(
            classify_action_id("ancient_bone_consume_mark"),
            NeuralActionFamily::Desecrate
        );
        assert_eq!(
            classify_action_id("sinistral_necromancy_abyssal_bone"),
            NeuralActionFamily::Desecrate
        );
        assert_eq!(
            classify_action_id("dextral_necromancy_ancient_bone_replace6"),
            NeuralActionFamily::Desecrate
        );

        // 18: LichDesecrate
        assert_eq!(
            classify_action_id("sovereign_abyssal_bone"),
            NeuralActionFamily::LichDesecrate
        );
        assert_eq!(
            classify_action_id("liege_ancient_bone_consume_mark"),
            NeuralActionFamily::LichDesecrate
        );
        assert_eq!(
            classify_action_id("blackblooded_gnawed_bone_replace6"),
            NeuralActionFamily::LichDesecrate
        );
        assert_eq!(
            classify_action_id("sinistral_necromancy_sovereign_ancient_bone"),
            NeuralActionFamily::LichDesecrate
        );
        assert_eq!(
            classify_action_id("dextral_necromancy_liege_abyssal_bone"),
            NeuralActionFamily::LichDesecrate
        );
        assert_eq!(
            classify_action_id("sinistral_necromancy_blackblooded_abyssal_bone_replace6"),
            NeuralActionFamily::LichDesecrate
        );

        // 19: RevealWell
        assert_eq!(
            classify_action_id("reveal_well_prefix"),
            NeuralActionFamily::RevealWell
        );
        assert_eq!(
            classify_action_id("abyssal_echoes_reveal_prefix_ulaman"),
            NeuralActionFamily::RevealWell
        );
        assert_eq!(
            classify_action_id("resolve_desecration_roll"),
            NeuralActionFamily::RevealWell
        );

        // 20: Putrefaction
        assert_eq!(
            classify_action_id("putrefaction_desecrate"),
            NeuralActionFamily::Putrefaction
        );

        // 21: Fracture
        assert_eq!(
            classify_action_id("fracturing_orb"),
            NeuralActionFamily::Fracture
        );

        // 22: LockPreview
        assert_eq!(
            classify_action_id("hinekora_lock_exalt"),
            NeuralActionFamily::LockPreview
        );
        assert_eq!(
            classify_action_id("hinekora_lock_fracturing_orb"),
            NeuralActionFamily::LockPreview
        );
        assert_eq!(
            classify_action_id("lock_joint_fracturing_orb__or__sanctify_divine"),
            NeuralActionFamily::LockPreview
        );
        assert_eq!(
            classify_action_id("lock_accept_sinistral_exalt"),
            NeuralActionFamily::LockPreview
        );
        assert_eq!(
            classify_action_id("lock_reject_light_annul"),
            NeuralActionFamily::LockPreview
        );
        assert_eq!(
            classify_action_id("lock_reject_divine"),
            NeuralActionFamily::LockPreview
        );
        assert_eq!(
            classify_action_id("lock_reject_reset"),
            NeuralActionFamily::LockPreview
        );

        // 23: AstridSocket
        assert_eq!(
            classify_action_id("socket_astrids_creativity"),
            NeuralActionFamily::AstridSocket
        );
        assert_eq!(
            classify_action_id("socket_astrids_creativity_artificer"),
            NeuralActionFamily::AstridSocket
        );

        // 24: Divine
        assert_eq!(classify_action_id("divine"), NeuralActionFamily::Divine);

        // 25: Sanctify
        assert_eq!(
            classify_action_id("sanctify_divine"),
            NeuralActionFamily::Sanctify
        );

        // 26: Vaal
        assert_eq!(classify_action_id("vaal_orb"), NeuralActionFamily::Vaal);
        assert_eq!(
            classify_action_id("corruption_vaal_orb"),
            NeuralActionFamily::Vaal
        );

        // Verify ALL array indices match variant discriminants 0..27.
        for (i, fam) in NeuralActionFamily::ALL.iter().enumerate() {
            assert_eq!(fam.index(), i);
            assert_ne!(fam.name(), "");
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn analytic_backprop_matches_numerical_finite_difference() {
        let mut net = CraftNet::new_xavier(0xDEAD_BEEF);
        let cfg = TrainConfig {
            value_loss_weight: 1.0,
            policy_loss_weight: 0.75,
            huber_delta: 0.5,
            ..TrainConfig::default()
        };

        let mut features = [0.0f32; CRAFT_NET_INPUT_DIM];
        for (i, slot) in features.iter_mut().enumerate() {
            *slot = ((i as f32) * 0.137).sin() * 0.8;
        }
        let mut mask = [false; CRAFT_NET_ACTION_FAMILIES];
        let mut probs = [0.0f32; CRAFT_NET_ACTION_FAMILIES];
        for &idx in &[0usize, 3, 4, 6, 12, 14] {
            mask[idx] = true;
        }
        probs[3] = 0.5;
        probs[12] = 0.5;
        let sample = TrainingSample {
            features,
            target_v_log: 1.85,
            target_action_probs: probs,
            action_mask: mask,
        };

        let mut analytic = GradAccum::zeros();
        let _ = accumulate_sample_grad(&net, &sample, &cfg, &mut analytic);

        let eval_loss = |n: &CraftNet| -> f64 {
            let mut g = GradAccum::zeros();
            accumulate_sample_grad(n, &sample, &cfg, &mut g)
        };

        let eps = 2e-3f32;
        let check = |label: &str, analytic_g: f32, num_g: f64| {
            let ag = f64::from(analytic_g);
            let denom = ag.abs().max(num_g.abs()).max(1.0);
            let rel_err = (ag - num_g).abs() / denom;
            assert!(
                rel_err < 1e-3,
                "gradient mismatch on {label}: analytic={ag:.6e}, numeric={num_g:.6e}, rel_err={rel_err:.6e}"
            );
        };

        // Check representative indices across all 8 parameter tensors.
        for &idx in &[0usize, 37, 513, W1_LEN - 1] {
            let orig = net.w1[idx];
            net.w1[idx] = orig + eps;
            let lp = eval_loss(&net);
            net.w1[idx] = orig - eps;
            let lm = eval_loss(&net);
            net.w1[idx] = orig;
            check("w1", analytic.w1[idx], (lp - lm) / (2.0 * f64::from(eps)));
        }
        for &idx in &[0usize, 19, 64, B1_LEN - 1] {
            let orig = net.b1[idx];
            net.b1[idx] = orig + eps;
            let lp = eval_loss(&net);
            net.b1[idx] = orig - eps;
            let lm = eval_loss(&net);
            net.b1[idx] = orig;
            check("b1", analytic.b1[idx], (lp - lm) / (2.0 * f64::from(eps)));
        }
        for &idx in &[0usize, 130, 4097, W2_LEN - 1] {
            let orig = net.w2[idx];
            net.w2[idx] = orig + eps;
            let lp = eval_loss(&net);
            net.w2[idx] = orig - eps;
            let lm = eval_loss(&net);
            net.w2[idx] = orig;
            check("w2", analytic.w2[idx], (lp - lm) / (2.0 * f64::from(eps)));
        }
        for &idx in &[0usize, 31, 95, B2_LEN - 1] {
            let orig = net.b2[idx];
            net.b2[idx] = orig + eps;
            let lp = eval_loss(&net);
            net.b2[idx] = orig - eps;
            let lm = eval_loss(&net);
            net.b2[idx] = orig;
            check("b2", analytic.b2[idx], (lp - lm) / (2.0 * f64::from(eps)));
        }
        for &idx in &[0usize, 27, 83, WV_LEN - 1] {
            let orig = net.wv[idx];
            net.wv[idx] = orig + eps;
            let lp = eval_loss(&net);
            net.wv[idx] = orig - eps;
            let lm = eval_loss(&net);
            net.wv[idx] = orig;
            check("wv", analytic.wv[idx], (lp - lm) / (2.0 * f64::from(eps)));
        }
        {
            let orig = net.bv;
            net.bv = orig + eps;
            let lp = eval_loss(&net);
            net.bv = orig - eps;
            let lm = eval_loss(&net);
            net.bv = orig;
            check("bv", analytic.bv, (lp - lm) / (2.0 * f64::from(eps)));
        }
        for &idx in &[0usize, 3 * 128 + 11, 18 * 128 + 77, WP_LEN - 1] {
            let orig = net.wp[idx];
            net.wp[idx] = orig + eps;
            let lp = eval_loss(&net);
            net.wp[idx] = orig - eps;
            let lm = eval_loss(&net);
            net.wp[idx] = orig;
            check("wp", analytic.wp[idx], (lp - lm) / (2.0 * f64::from(eps)));
        }
        for &idx in &[0usize, 3, 12, 18, 26] {
            let orig = net.bp[idx];
            net.bp[idx] = orig + eps;
            let lp = eval_loss(&net);
            net.bp[idx] = orig - eps;
            let lm = eval_loss(&net);
            net.bp[idx] = orig;
            check("bp", analytic.bp[idx], (lp - lm) / (2.0 * f64::from(eps)));
        }
    }

    #[test]
    fn adamw_mini_overfit_drives_loss_down_and_hits_high_accuracy() {
        let mut samples = Vec::with_capacity(64);
        let mut rng = 0x1234_ABCD_5678u64;
        for idx in 0..64usize {
            let class = idx % 8;
            let mut features = [0.0f32; CRAFT_NET_INPUT_DIM];
            features[class] = 1.0;
            features[8 + class] = 0.5;
            for f in features.iter_mut().skip(16).take(16) {
                *f = uniform_signed(&mut rng, 0.1);
            }
            let target_v_log = 0.4 + 0.5 * (class as f32);
            let mut mask = [false; CRAFT_NET_ACTION_FAMILIES];
            for m in mask.iter_mut().take(8) {
                *m = true;
            }
            let mut probs = [0.0f32; CRAFT_NET_ACTION_FAMILIES];
            probs[class] = 1.0;
            samples.push(TrainingSample {
                features,
                target_v_log,
                target_action_probs: probs,
                action_mask: mask,
            });
        }

        let cfg = TrainConfig {
            epochs: 80,
            batch_size: 16,
            lr: 5e-3,
            min_lr: 5e-4,
            weight_decay: 1e-4,
            seed: 777,
            ..TrainConfig::default()
        };
        let init_net = CraftNet::new_xavier(cfg.seed);
        let (init_loss, _, _, _, _) = evaluate_samples(&init_net, &samples, &cfg);

        let (trained, metrics) = train_adamw(&samples, &samples, cfg);
        assert!(
            metrics.val_loss * 10.0 < init_loss,
            "expected >10x loss drop: init={init_loss:.4}, final={:.4}",
            metrics.val_loss
        );
        assert!(
            metrics.val_top1_acc >= 0.95,
            "expected >=95% top-1 accuracy, got {:.3}",
            metrics.val_top1_acc
        );
        assert!(
            metrics.val_value_r2 >= 0.95,
            "expected >=0.95 R2, got {:.3}",
            metrics.val_value_r2
        );

        // Sanity-check serialized output from trained model.
        let decoded = CraftNet::from_bytes(&trained.to_bytes()).unwrap();
        assert_eq!(
            trained.infer(&samples[0].features),
            decoded.infer(&samples[0].features)
        );
    }
}
