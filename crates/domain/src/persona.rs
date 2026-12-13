//! Agent persona and profile validation, independent of persistence and presentation.
//!
//! The seed is the agent id (stable across renames); the traits are user-chosen at genesis.
//! Every value is range-checked at the type level, so an out-of-range persona cannot exist.

use std::borrow::Cow;

use serde::{Deserialize, Serialize};

/// Max characters of an agent title (shown under the sigil and in the LLM identity).
pub const AGENT_TITLE_MAX_CHARS: usize = 80;

/// Max characters of an agent description (persona prompt and identity card).
pub const AGENT_DESCRIPTION_MAX_CHARS: usize = 600;

/// Max UTF-8 byte length of a persona structural seed on the wire and at construction.
pub const PERSONA_SEED_MAX_BYTES: usize = 512;

/// Max byte length reserved for the base seed before appending `#<k>` (`<= 6` bytes for `#32767`).
const PERSONA_BASE_SEED_MAX_BYTES: usize = PERSONA_SEED_MAX_BYTES - 6;

const FNV1A_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_PRIME: u64 = 0x0100_0000_01b3;

/// Persona validation failure (wire `400`).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PersonaError {
    #[error("hue {0} is outside 0..=359")]
    HueOutOfRange(u16),
    #[error("trait {0} is outside 0..=100")]
    TraitOutOfRange(u8),
    #[error("moons {0} is outside 0..=1")]
    MoonsOutOfRange(u8),
    #[error("variant {0} is outside 0..=999")]
    VariantOutOfRange(u16),
    #[error("title exceeds {AGENT_TITLE_MAX_CHARS} characters")]
    TitleTooLong,
    #[error("title must not contain line breaks, control, or bidirectional override characters")]
    TitleContainsControlChars,
    #[error("description exceeds {AGENT_DESCRIPTION_MAX_CHARS} characters")]
    DescriptionTooLong,
    #[error("description must not contain control or bidirectional override characters")]
    DescriptionContainsControlChars,
}

/// Planetary archetype selectable for an orbiter at genesis or reshape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanetBody {
    Ringed,
    Banded,
    Cratered,
}

impl PlanetBody {
    pub const ALL: [Self; 3] = [Self::Ringed, Self::Banded, Self::Cratered];

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Ringed => "ringed",
            Self::Banded => "banded",
            Self::Cratered => "cratered",
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Ringed => "Ringed Exoplanet",
            Self::Banded => "Gas Giant",
            Self::Cratered => "Telluric World",
        }
    }

    #[must_use]
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Ringed => "Ringed",
            Self::Banded => "Gas Giant",
            Self::Cratered => "Telluric",
        }
    }

    #[must_use]
    pub fn from_name(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == raw.trim())
    }
}

/// Number of natural satellites orbiting a planetary agent (`0..=1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct MoonCount(u8);

impl MoonCount {
    pub const ZERO: Self = Self(0);
    pub const MAX: u8 = 1;

    #[must_use]
    pub fn get(self) -> u8 {
        self.0
    }
}

impl TryFrom<u8> for MoonCount {
    type Error = PersonaError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        if value <= Self::MAX {
            Ok(Self(value))
        } else {
            Err(PersonaError::MoonsOutOfRange(value))
        }
    }
}

impl From<MoonCount> for u8 {
    fn from(count: MoonCount) -> Self {
        count.0
    }
}

/// Surface and orbital variation index (`0..=999`) for exploring reliefs within an archetype.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub struct MorphVariant(u16);

impl MorphVariant {
    pub const MAX: u16 = 999;

    #[must_use]
    pub fn get(self) -> u16 {
        self.0
    }
}

impl TryFrom<u16> for MorphVariant {
    type Error = PersonaError;

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        if value <= Self::MAX {
            Ok(Self(value))
        } else {
            Err(PersonaError::VariantOutOfRange(value))
        }
    }
}

impl From<MorphVariant> for u16 {
    fn from(variant: MorphVariant) -> Self {
        variant.0
    }
}

/// Colour wheel position in degrees, `0..=359`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u16", into = "u16")]
pub struct Hue(u16);

impl Hue {
    pub const MAX: u16 = 359;

    #[must_use]
    pub fn get(self) -> u16 {
        self.0
    }
}

impl TryFrom<u16> for Hue {
    type Error = PersonaError;

    fn try_from(value: u16) -> Result<Self, Self::Error> {
        if value <= Self::MAX {
            Ok(Self(value))
        } else {
            Err(PersonaError::HueOutOfRange(value))
        }
    }
}

impl From<Hue> for u16 {
    fn from(hue: Hue) -> Self {
        hue.0
    }
}

/// Personality dial, `0..=100`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct TraitLevel(u8);

impl TraitLevel {
    pub const MAX: u8 = 100;

    #[must_use]
    pub fn get(self) -> u8 {
        self.0
    }

    /// Normalized value in `0.0..=1.0` (`self.get() / TraitLevel::MAX`).
    #[must_use]
    pub fn unit(self) -> f64 {
        f64::from(self.0) / f64::from(Self::MAX)
    }
}

impl TryFrom<u8> for TraitLevel {
    type Error = PersonaError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        if value <= Self::MAX {
            Ok(Self(value))
        } else {
            Err(PersonaError::TraitOutOfRange(value))
        }
    }
}

impl From<TraitLevel> for u8 {
    fn from(level: TraitLevel) -> Self {
        level.0
    }
}

/// User-chosen persona dials (genesis sliders, `POST`/`PATCH /api/agents` `persona`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersonaTraits {
    pub hue: Hue,
    pub energy: TraitLevel,
    pub warmth: TraitLevel,
    pub rigor: TraitLevel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<PlanetBody>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moons: Option<MoonCount>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<MorphVariant>,
}

impl PersonaTraits {
    /// Middle of every dial: the genesis form starting point.
    pub const BALANCED: Self = Self {
        hue: Hue(180),
        energy: TraitLevel(50),
        warmth: TraitLevel(50),
        rigor: TraitLevel(50),
        body: None,
        moons: None,
        variant: None,
    };

    /// Deterministic traits for agents created before personas existed.
    #[must_use]
    pub fn derived_from_seed(seed: &str) -> Self {
        let hash = fnv1a_64(seed.as_bytes());
        let level = |shift: u32| TraitLevel(((hash >> shift) % 101) as u8);
        Self {
            hue: Hue((hash % 360) as u16),
            energy: level(16),
            warmth: level(28),
            rigor: level(40),
            body: None,
            moons: None,
            variant: None,
        }
    }
}

/// Upper bound on candidate seeds (`base#k`) inspected by [`craft_persona_seed`].
///
/// With 3 planet bodies and 2 moon counts (`1/6` joint probability), reaching
/// [`MorphVariant::MAX`] (`999`) requires ~6,000 candidates on average; `32,768` gives >15σ headroom.
pub const MAX_SEED_SEARCH_CANDIDATES: u32 = 32_768;

/// Planetary archetype and moon count drawn by `seed` at `rigor` when ranked as an orbiter.
#[must_use]
pub fn orbiter_morphology(seed: &str, rigor: TraitLevel) -> (PlanetBody, MoonCount) {
    let core = crate::sigil::draw_orbiter_core(seed, rigor);
    (core.body, core.moon_count)
}

fn is_bidi_control(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

fn sanitize_and_cap_seed(raw: &str, max_bytes: usize) -> Cow<'_, str> {
    if raw.len() <= max_bytes && !raw.chars().any(|c| c.is_control() || is_bidi_control(c)) {
        return Cow::Borrowed(raw);
    }
    let mut cleaned = String::with_capacity(raw.len().min(max_bytes));
    for ch in raw.chars() {
        if ch.is_control() || is_bidi_control(ch) {
            continue;
        }
        if cleaned.len() + ch.len_utf8() > max_bytes {
            break;
        }
        cleaned.push(ch);
    }
    Cow::Owned(cleaned)
}

fn strip_variant_suffix(seed: &str) -> &str {
    match seed.rsplit_once('#') {
        Some((base, suffix))
            if !base.is_empty()
                && !suffix.is_empty()
                && suffix.bytes().all(|b| b.is_ascii_digit()) =>
        {
            base
        }
        _ => seed,
    }
}

fn format_variant_suffix(mut k: u32, buf: &mut [u8; 16]) -> &[u8] {
    let mut pos = buf.len();
    loop {
        pos -= 1;
        buf[pos] = b'0' + (k % 10) as u8;
        k /= 10;
        if k == 0 {
            break;
        }
    }
    pos -= 1;
    buf[pos] = b'#';
    &buf[pos..]
}

/// Craft a deterministic persona seed from `base_seed` that satisfies optional `body`, `moons`,
/// and `variant` overrides while keeping `base_seed` verbatim when nothing is overridden.
#[must_use]
pub fn craft_persona_seed(base_seed: &str, traits: &PersonaTraits) -> String {
    if traits.body.is_none() && traits.moons.is_none() && traits.variant.is_none() {
        return sanitize_and_cap_seed(base_seed, PERSONA_SEED_MAX_BYTES).into_owned();
    }
    let sanitized = sanitize_and_cap_seed(base_seed, PERSONA_SEED_MAX_BYTES);
    let raw_base = strip_variant_suffix(&sanitized);
    let base = sanitize_and_cap_seed(raw_base, PERSONA_BASE_SEED_MAX_BYTES);
    let target_variant = traits.variant.map_or(0, MorphVariant::get);
    if traits.body.is_none() && traits.moons.is_none() {
        if target_variant == 0 {
            return base.into_owned();
        }
        return format!("{base}#{target_variant}");
    }
    let base_hash = fnv1a_64(base.as_bytes());
    let mut suffix_buf = [0u8; 16];
    let mut matched: u16 = 0;
    for k in 0..MAX_SEED_SEARCH_CANDIDATES {
        let hash = if k == 0 {
            base_hash
        } else {
            fnv1a_64_continue(base_hash, format_variant_suffix(k, &mut suffix_buf))
        };
        let core = crate::sigil::draw_orbiter_core_from_hash(hash, traits.rigor);
        let body_ok = traits.body.is_none_or(|target| target == core.body);
        let moons_ok = traits.moons.is_none_or(|target| target == core.moon_count);
        if body_ok && moons_ok {
            if matched == target_variant {
                return if k == 0 {
                    base.into_owned()
                } else {
                    format!("{base}#{k}")
                };
            }
            matched = matched.saturating_add(1);
        }
    }
    base.into_owned()
}

/// Short UI descriptor for the `energy` dial (`0..=100`).
#[must_use]
pub fn energy_descriptor(level: TraitLevel) -> &'static str {
    match level.get() {
        0..=33 => "Measured",
        34..=66 => "Steady",
        _ => "Kinetic",
    }
}

/// Short UI descriptor for the `warmth` dial (`0..=100`).
#[must_use]
pub fn warmth_descriptor(level: TraitLevel) -> &'static str {
    match level.get() {
        0..=33 => "Clinical",
        34..=66 => "Grounded",
        _ => "Empathetic",
    }
}

/// Short UI descriptor for the `rigor` dial (`0..=100`).
#[must_use]
pub fn rigor_descriptor(level: TraitLevel) -> &'static str {
    match level.get() {
        0..=33 => "Exploratory",
        34..=66 => "Structured",
        _ => "Exact",
    }
}

/// Natural-language behavioral temperament sentence compiled into the LLM identity prompt.
#[must_use]
pub fn temperament_sentence(traits: &PersonaTraits) -> String {
    let energy_clause = match traits.energy.get() {
        0..=33 => "measured, calm, and deliberate",
        34..=66 => "steady, balanced, and composed",
        _ => "kinetic, brisk, and proactive",
    };
    let warmth_clause = match traits.warmth.get() {
        0..=33 => "clinical, direct, and unsentimental",
        34..=66 => "grounded, candid, and approachable",
        _ => "empathetic, warm, and encouraging",
    };
    let rigor_clause = match traits.rigor.get() {
        0..=33 => "exploratory, lateral, and adaptable",
        34..=66 => "structured, pragmatic, and clear",
        _ => "rigorous, methodical, and exact",
    };
    format!(
        "Temperament: {energy_clause} (energy {}/100); {warmth_clause} (warmth {}/100); {rigor_clause} (rigor {}/100).",
        traits.energy.get(),
        traits.warmth.get(),
        traits.rigor.get()
    )
}

fn deserialize_persona_seed<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let seed = String::deserialize(deserializer)?;
    if seed.len() > PERSONA_SEED_MAX_BYTES {
        return Err(serde::de::Error::custom(format!(
            "persona seed exceeds {PERSONA_SEED_MAX_BYTES} bytes"
        )));
    }
    if seed.chars().any(|c| c.is_control() || is_bidi_control(c)) {
        return Err(serde::de::Error::custom(
            "persona seed must not contain control or bidirectional override characters",
        ));
    }
    Ok(seed)
}

/// Full persona: structural seed (agent id or crafted morphology seed) plus the dials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Persona {
    #[serde(deserialize_with = "deserialize_persona_seed")]
    seed: String,
    hue: Hue,
    energy: TraitLevel,
    warmth: TraitLevel,
    rigor: TraitLevel,
}

impl Persona {
    #[must_use]
    pub fn new(seed: impl AsRef<str>, traits: PersonaTraits) -> Self {
        let crafted_seed = craft_persona_seed(seed.as_ref(), &traits);
        Self {
            seed: crafted_seed,
            hue: traits.hue,
            energy: traits.energy,
            warmth: traits.warmth,
            rigor: traits.rigor,
        }
    }

    #[must_use]
    pub fn derived_from_seed(seed: impl AsRef<str>) -> Self {
        let clean = sanitize_and_cap_seed(seed.as_ref(), PERSONA_SEED_MAX_BYTES);
        let traits = PersonaTraits::derived_from_seed(&clean);
        let crafted_seed = craft_persona_seed(&clean, &traits);
        Self {
            seed: crafted_seed,
            hue: traits.hue,
            energy: traits.energy,
            warmth: traits.warmth,
            rigor: traits.rigor,
        }
    }

    #[must_use]
    pub fn seed(&self) -> &str {
        &self.seed
    }

    #[must_use]
    pub fn hue(&self) -> Hue {
        self.hue
    }

    #[must_use]
    pub fn energy(&self) -> TraitLevel {
        self.energy
    }

    #[must_use]
    pub fn warmth(&self) -> TraitLevel {
        self.warmth
    }

    #[must_use]
    pub fn rigor(&self) -> TraitLevel {
        self.rigor
    }

    /// Extract the continuous persona dials (`hue`, `energy`, `warmth`, `rigor`).
    ///
    /// Optional morphology overrides (`body`, `moons`, `variant`) are compiled into `self.seed`
    /// at construction time and are therefore returned as `None` here.
    #[must_use]
    pub fn traits(&self) -> PersonaTraits {
        PersonaTraits {
            hue: self.hue,
            energy: self.energy,
            warmth: self.warmth,
            rigor: self.rigor,
            body: None,
            moons: None,
            variant: None,
        }
    }
}

/// Reject a title or description over its cap (counted in characters, not bytes) or containing
/// disallowed control / bidirectional override characters.
pub fn validate_agent_profile_text(title: &str, description: &str) -> Result<(), PersonaError> {
    if title.chars().nth(AGENT_TITLE_MAX_CHARS).is_some() {
        return Err(PersonaError::TitleTooLong);
    }
    if title.chars().any(|c| c.is_control() || is_bidi_control(c)) {
        return Err(PersonaError::TitleContainsControlChars);
    }
    if description
        .chars()
        .nth(AGENT_DESCRIPTION_MAX_CHARS)
        .is_some()
    {
        return Err(PersonaError::DescriptionTooLong);
    }
    if description
        .chars()
        .any(|c| (c.is_control() && !matches!(c, '\n' | '\r' | '\t')) || is_bidi_control(c))
    {
        return Err(PersonaError::DescriptionContainsControlChars);
    }
    Ok(())
}

/// FNV-1a 64-bit: tiny, stable across platforms and releases (sigils must never reshuffle).
#[must_use]
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    fnv1a_64_continue(FNV1A_OFFSET_BASIS, bytes)
}

pub(crate) fn fnv1a_64_continue(seed_hash: u64, bytes: &[u8]) -> u64 {
    bytes.iter().fold(seed_hash, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(FNV1A_PRIME)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn traits_round_trip_and_reject_out_of_range_values() {
        let wire = json!({ "hue": 359, "energy": 0, "warmth": 100, "rigor": 42 });
        let traits: PersonaTraits = serde_json::from_value(wire.clone()).expect("valid traits");
        assert_eq!(serde_json::to_value(traits).expect("serialize"), wire);

        for moons_raw in [0u8, 1] {
            let valid =
                json!({ "hue": 359, "energy": 0, "warmth": 100, "rigor": 42, "moons": moons_raw });
            let parsed: PersonaTraits = serde_json::from_value(valid.clone()).expect("valid moons");
            assert_eq!(serde_json::to_value(parsed).expect("serialize"), valid);
        }

        for bad in [
            json!({ "hue": 360, "energy": 0, "warmth": 0, "rigor": 0 }),
            json!({ "hue": 0, "energy": 101, "warmth": 0, "rigor": 0 }),
            json!({ "hue": 0, "energy": 0, "warmth": -1, "rigor": 0 }),
            json!({ "hue": 0, "energy": 0, "warmth": 0 }),
            json!({ "hue": 0, "energy": 0, "warmth": 0, "rigor": 0, "seed": "x" }),
            json!({ "hue": 0, "energy": 0, "warmth": 0, "rigor": 0, "body": "star" }),
            json!({ "hue": 0, "energy": 0, "warmth": 0, "rigor": 0, "moons": 2 }),
            json!({ "hue": 0, "energy": 0, "warmth": 0, "rigor": 0, "moons": 3 }),
            json!({ "hue": 0, "energy": 0, "warmth": 0, "rigor": 0, "variant": 1000 }),
        ] {
            assert!(
                serde_json::from_value::<PersonaTraits>(bad.clone()).is_err(),
                "must reject {bad}"
            );
        }
    }

    #[test]
    fn craft_persona_seed_hits_every_planet_class_moon_count_and_variant() {
        for body in PlanetBody::ALL {
            for moons_raw in 0..=MoonCount::MAX {
                let moons = MoonCount::try_from(moons_raw).expect("moons");
                let mut seen_seeds = std::collections::BTreeSet::new();
                for v in [0u16, 1, 2, MorphVariant::MAX] {
                    let mut traits = PersonaTraits::BALANCED;
                    traits.body = Some(body);
                    traits.moons = Some(moons);
                    traits.variant = Some(MorphVariant::try_from(v).expect("variant"));
                    let persona = Persona::new("nova", traits);
                    let (actual_body, actual_moons) =
                        orbiter_morphology(&persona.seed, persona.rigor);
                    assert_eq!(actual_body, body, "seed={} v={v}", persona.seed);
                    assert_eq!(actual_moons, moons, "seed={} v={v}", persona.seed);
                    assert!(
                        seen_seeds.insert(persona.seed),
                        "each variant must produce a distinct surface seed"
                    );
                }
            }
        }
    }

    #[test]
    fn temperament_sentence_reflects_energy_warmth_and_rigor_poles() {
        let low: PersonaTraits = serde_json::from_value(json!({
            "hue": 200, "energy": 15, "warmth": 10, "rigor": 20
        }))
        .expect("low");
        let low_text = temperament_sentence(&low);
        assert!(low_text.contains("measured, calm, and deliberate (energy 15/100)"));
        assert!(low_text.contains("clinical, direct, and unsentimental (warmth 10/100)"));
        assert!(low_text.contains("exploratory, lateral, and adaptable (rigor 20/100)"));

        let high: PersonaTraits = serde_json::from_value(json!({
            "hue": 42, "energy": 85, "warmth": 90, "rigor": 95
        }))
        .expect("high");
        let high_text = temperament_sentence(&high);
        assert!(high_text.contains("kinetic, brisk, and proactive (energy 85/100)"));
        assert!(high_text.contains("empathetic, warm, and encouraging (warmth 90/100)"));
        assert!(high_text.contains("rigorous, methodical, and exact (rigor 95/100)"));
    }

    #[test]
    fn derived_persona_is_deterministic_in_range_and_seed_sensitive() {
        let a = Persona::derived_from_seed("nova");
        assert_eq!(a, Persona::derived_from_seed("nova"));
        assert_ne!(a.traits(), Persona::derived_from_seed("rook").traits());
        for seed in ["", "a", "nova", "research-bot-2", "zoë"] {
            let p = Persona::derived_from_seed(seed);
            assert!(p.hue.get() <= Hue::MAX);
            for level in [p.energy, p.warmth, p.rigor] {
                assert!(level.get() <= TraitLevel::MAX);
            }
        }
    }

    #[test]
    fn persona_wire_carries_seed_and_dials() {
        let traits = PersonaTraits::derived_from_seed("seed");
        let persona = Persona::new("nova", traits);
        let wire = serde_json::to_value(&persona).expect("serialize");
        assert_eq!(wire["seed"], "nova");
        assert_eq!(
            serde_json::from_value::<Persona>(wire).expect("parse"),
            persona
        );
        assert_eq!(persona.traits(), traits);
    }

    #[test]
    fn profile_text_caps_count_characters() {
        let title = "é".repeat(AGENT_TITLE_MAX_CHARS);
        let description = "李".repeat(AGENT_DESCRIPTION_MAX_CHARS);
        assert_eq!(validate_agent_profile_text(&title, &description), Ok(()));
        assert_eq!(
            validate_agent_profile_text(&format!("{title}x"), ""),
            Err(PersonaError::TitleTooLong)
        );
        assert_eq!(
            validate_agent_profile_text("", &format!("{description}x")),
            Err(PersonaError::DescriptionTooLong)
        );
    }

    #[test]
    fn fnv1a_matches_reference_vectors() {
        assert_eq!(fnv1a_64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a_64(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[test]
    fn craft_persona_seed_preserves_unmodified_seed_and_re_crafts_from_base_when_overridden() {
        let unmodified = PersonaTraits::BALANCED;
        assert_eq!(craft_persona_seed("nova#42", &unmodified), "nova#42");

        let mut reset_variant = PersonaTraits::BALANCED;
        reset_variant.variant = Some(MorphVariant::try_from(0).expect("variant 0"));
        assert_eq!(craft_persona_seed("nova#42", &reset_variant), "nova");

        let mut shifted_variant = PersonaTraits::BALANCED;
        shifted_variant.variant = Some(MorphVariant::try_from(7).expect("variant 7"));
        assert_eq!(craft_persona_seed("nova#42", &shifted_variant), "nova#7");
    }

    #[test]
    fn sigil_shape_orbiter_morphology_always_matches_orbiter_morphology_contract() {
        use crate::sigil::{CrewRank, SigilShape};

        for seed in ["nova", "rook", "iris", "vex", "kai", "nova#999"] {
            for rigor_raw in [0u8, 25, 50, 75, 100] {
                let mut traits = PersonaTraits::BALANCED;
                traits.rigor = TraitLevel::try_from(rigor_raw).expect("rigor");
                let persona = Persona::new(seed, traits);
                let (expected_body, expected_moons) =
                    orbiter_morphology(persona.seed(), persona.rigor());
                let shape = SigilShape::from_persona(&persona, CrewRank::Orbiter);
                assert_eq!(shape.body().as_planet_body(), Some(expected_body));
                assert_eq!(shape.moons().len(), usize::from(expected_moons.get()));
            }
        }
    }

    #[test]
    fn persona_deserialization_rejects_oversized_or_control_char_seeds() {
        let max_seed = "a".repeat(PERSONA_SEED_MAX_BYTES);
        let ok_wire = json!({
            "seed": max_seed,
            "hue": 180,
            "energy": 50,
            "warmth": 50,
            "rigor": 50
        });
        let parsed: Persona = serde_json::from_value(ok_wire).expect("max byte seed is valid");
        assert_eq!(parsed.seed().len(), PERSONA_SEED_MAX_BYTES);

        for bad_seed in [
            "a".repeat(PERSONA_SEED_MAX_BYTES + 1),
            "nova\0bot".to_string(),
            "nova\nbot".to_string(),
            "nova\x1bbot".to_string(),
            "nova\u{202E}bot".to_string(),
        ] {
            let bad_wire = json!({
                "seed": bad_seed,
                "hue": 180,
                "energy": 50,
                "warmth": 50,
                "rigor": 50
            });
            assert!(
                serde_json::from_value::<Persona>(bad_wire.clone()).is_err(),
                "must reject persona wire with invalid seed: {bad_wire}"
            );
        }
    }

    #[test]
    fn persona_new_truncates_oversized_utf8_seed_and_round_trips_wire() {
        let huge = format!("é\0\u{202E}{}", "é".repeat(400));
        let mut traits = PersonaTraits::BALANCED;
        traits.body = Some(PlanetBody::Ringed);
        traits.moons = Some(MoonCount::try_from(1).expect("moons"));
        traits.variant = Some(MorphVariant::try_from(12).expect("variant"));

        let persona = Persona::new(huge, traits);
        assert!(persona.seed().len() <= PERSONA_SEED_MAX_BYTES);
        assert!(!persona.seed().contains('\0'));
        assert!(!persona.seed().contains('\u{202E}'));
        assert_eq!(
            orbiter_morphology(persona.seed(), persona.rigor()),
            (PlanetBody::Ringed, MoonCount::try_from(1).expect("moons"))
        );
        let wire = serde_json::to_value(&persona).expect("serialize");
        let reparsed: Persona = serde_json::from_value(wire).expect("round-trip deserialize");
        assert_eq!(reparsed, persona);
    }

    #[test]
    fn craft_persona_seed_strips_only_trailing_numeric_variant_suffix() {
        let mut variant_0 = PersonaTraits::BALANCED;
        variant_0.variant = Some(MorphVariant::try_from(0).expect("v0"));
        let mut variant_3 = PersonaTraits::BALANCED;
        variant_3.variant = Some(MorphVariant::try_from(3).expect("v3"));
        let mut variant_7 = PersonaTraits::BALANCED;
        variant_7.variant = Some(MorphVariant::try_from(7).expect("v7"));

        assert_eq!(craft_persona_seed("#alpha", &variant_0), "#alpha");
        assert_eq!(craft_persona_seed("#alpha", &variant_3), "#alpha#3");
        assert_eq!(craft_persona_seed("agent#dev", &variant_0), "agent#dev");
        assert_eq!(craft_persona_seed("agent#dev", &variant_7), "agent#dev#7");
        assert_eq!(
            craft_persona_seed("agent#dev#42", &variant_7),
            "agent#dev#7"
        );
    }

    #[test]
    fn profile_text_rejects_control_and_bidi_chars_with_multiline_description_allowed() {
        assert_eq!(
            validate_agent_profile_text(
                "Mission Specialist",
                "Line one.\nLine two.\r\n\tIndented."
            ),
            Ok(())
        );
        for bad_title in [
            "Role\nTitle: Injected",
            "Role\rInjected",
            "Role\tBadge",
            "Role\0Null",
            "Role\x1b[31m",
            "Role\u{202E}ecruoS",
            "Role\u{2066}iso",
        ] {
            assert_eq!(
                validate_agent_profile_text(bad_title, "Valid description."),
                Err(PersonaError::TitleContainsControlChars),
                "must reject title {bad_title:?}"
            );
        }
        for bad_desc in [
            "Null\0byte",
            "Bell\x07ring",
            "Ansi\x1b[2J",
            "Delete\x7fchar",
            "Bidi\u{202E}override",
            "Isolate\u{2069}pop",
        ] {
            assert_eq!(
                validate_agent_profile_text("Valid Title", bad_desc),
                Err(PersonaError::DescriptionContainsControlChars),
                "must reject description {bad_desc:?}"
            );
        }
    }

    #[test]
    fn planet_body_lookup_and_dial_boundaries_hold() {
        for body in PlanetBody::ALL {
            assert_eq!(
                PlanetBody::from_name(&format!("  {} \n", body.name())),
                Some(body)
            );
            assert!(!body.label().is_empty());
            assert!(!body.short_label().is_empty());
        }
        assert_eq!(PlanetBody::from_name("star"), None);

        assert_eq!(TraitLevel::try_from(0).expect("0").unit(), 0.0);
        assert_eq!(TraitLevel::try_from(50).expect("50").unit(), 0.5);
        assert_eq!(TraitLevel::try_from(100).expect("100").unit(), 1.0);

        let check_poles = |raw: u8, e: &str, w: &str, r: &str, clause_frag: &str| {
            let lvl = TraitLevel::try_from(raw).expect("lvl");
            assert_eq!(energy_descriptor(lvl), e);
            assert_eq!(warmth_descriptor(lvl), w);
            assert_eq!(rigor_descriptor(lvl), r);
            let mut t = PersonaTraits::BALANCED;
            t.energy = lvl;
            t.warmth = lvl;
            t.rigor = lvl;
            assert!(temperament_sentence(&t).contains(clause_frag));
        };
        check_poles(33, "Measured", "Clinical", "Exploratory", "measured, calm");
        check_poles(34, "Steady", "Grounded", "Structured", "steady, balanced");
        check_poles(
            66,
            "Steady",
            "Grounded",
            "Structured",
            "structured, pragmatic",
        );
        check_poles(67, "Kinetic", "Empathetic", "Exact", "rigorous, methodical");
    }
}
