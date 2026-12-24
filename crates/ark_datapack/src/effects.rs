use serde::{Deserialize, Serialize};

pub const MAX_RANGE_TILES: usize = 32;
pub const MAX_COMPILED_EFFECTS: usize = 16;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DamageType {
    #[default]
    Physical,
    Arts,
    True,
    Heal,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusKind {
    Stun = 0,
    Freeze = 1,
    Bind = 2,
    Slow = 3,
    Cold = 4,
    Silence = 5,
    Sleep = 6,
}

impl StatusKind {
    pub const COUNT: usize = 7;

    #[inline]
    pub const fn as_index(self) -> usize {
        self as usize
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatKind {
    MaxHp,
    Atk,
    Def,
    Res,
    Aspd,
    MoveSpeed,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModifierLayer {
    DirectAdd,
    DirectMul,
    Inspire,
    FinalMul,
    FinalAdd,
}

/// Declarative effect primitive (JSON / MessagePack).
/// Covers ~85% of Arknights skills/talents without recompiling Rust.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EffectSpec {
    RangeOverride {
        tiles: Vec<[i32; 2]>,
    },
    MultiTarget {
        count: u8,
    },
    BlockAllTarget,
    SplashRadius {
        radius: f32,
    },
    DamageTypeOverride {
        damage_type: DamageType,
    },
    AtkScale {
        value: f32,
    },
    StatMod {
        stat: StatKind,
        layer: ModifierLayer,
        value: f32,
    },
    AtkAdd {
        value: f32,
    },
    AtkMul {
        value: f32,
    },
    DefAdd {
        value: f32,
    },
    DefMul {
        value: f32,
    },
    ResAdd {
        value: f32,
    },
    AspdAdd {
        value: f32,
    },
    IntervalDelta {
        value: f32,
    },
    MoveSpeedMul {
        value: f32,
    },
    BlockAdd {
        value: i16,
    },
    BlockOverride {
        value: i16,
    },
    TauntAdd {
        value: i16,
    },
    FlatDefIgnore {
        value: f32,
    },
    PctDefIgnore {
        value: f32,
    },
    FlatResIgnore {
        value: f32,
    },
    PctResIgnore {
        value: f32,
    },
    Fragile {
        value: f32,
        #[serde(default = "default_fragile_duration")]
        duration_sec: f32,
    },
    DmgAmp {
        value: f32,
    },
    Sanctuary {
        value: f32,
    },
    OnHitStatus {
        status: StatusKind,
        duration_sec: f32,
        #[serde(default = "default_chance_one")]
        chance: f32,
    },
    DpGain {
        amount: f32,
        #[serde(default)]
        interval_sec: f32,
    },
    SpGain {
        amount: f32,
        #[serde(default)]
        interval_sec: f32,
    },
    Shield {
        amount: f32,
    },
    PeriodicHeal {
        amount: f32,
        interval_sec: f32,
        #[serde(default)]
        aoe_radius: f32,
    },
    StopAttack,
}

fn default_fragile_duration() -> f32 {
    1.0
}

fn default_chance_one() -> f32 {
    1.0
}

/// Fixed-capacity flat range tile offsets (`Copy`, zero heap).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CompiledRange {
    pub len: u8,
    pub tiles: [(i8, i8); MAX_RANGE_TILES],
}

impl Default for CompiledRange {
    fn default() -> Self {
        Self {
            len: 0,
            tiles: [(0, 0); MAX_RANGE_TILES],
        }
    }
}

impl CompiledRange {
    pub fn from_slices(src: &[[i32; 2]]) -> Self {
        let mut out = Self::default();
        let n = src.len().min(MAX_RANGE_TILES);
        for (i, t) in src.iter().take(n).enumerate() {
            out.tiles[i] = (
                t[0].clamp(i8::MIN as i32, i8::MAX as i32) as i8,
                t[1].clamp(i8::MIN as i32, i8::MAX as i32) as i8,
            );
        }
        out.len = n as u8;
        out
    }

    #[inline]
    pub fn as_slice(&self) -> &[(i8, i8)] {
        &self.tiles[..self.len as usize]
    }
}

/// Flat `Copy` compiled representation of an `EffectSpec`.
/// Zero string lookups and zero heap allocations in the 30Hz hot loop.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum CompiledEffect {
    None,
    UseSkillRange,
    MultiTarget { count: u8 },
    BlockAllTarget,
    SplashRadius { radius: f32 },
    DamageTypeOverride { damage_type: DamageType },
    AtkScale { value: f32 },
    StatMod { stat: StatKind, layer: ModifierLayer, value: f32 },
    IntervalDelta { value: f32 },
    BlockAdd { value: i16 },
    BlockOverride { value: i16 },
    TauntAdd { value: i16 },
    FlatDefIgnore { value: f32 },
    PctDefIgnore { value: f32 },
    FlatResIgnore { value: f32 },
    PctResIgnore { value: f32 },
    Fragile { value: f32, duration_ticks: u16 },
    DmgAmp { value: f32 },
    Sanctuary { value: f32 },
    OnHitStatus { status: StatusKind, duration_ticks: u16, chance: f32 },
    DpGain { amount: f32, interval_ticks: u16 },
    SpGain { amount: f32, interval_ticks: u16 },
    Shield { amount: f32 },
    PeriodicHeal { amount: f32, interval_ticks: u16, aoe_radius: f32 },
    StopAttack,
}

impl Default for CompiledEffect {
    fn default() -> Self {
        Self::None
    }
}

#[derive(Copy, Clone, Debug)]
pub struct CompiledEffectList {
    pub len: u8,
    pub items: [CompiledEffect; MAX_COMPILED_EFFECTS],
}

impl Default for CompiledEffectList {
    fn default() -> Self {
        Self {
            len: 0,
            items: [CompiledEffect::None; MAX_COMPILED_EFFECTS],
        }
    }
}

impl CompiledEffectList {
    #[inline]
    pub fn as_slice(&self) -> &[CompiledEffect] {
        &self.items[..self.len as usize]
    }
}

/// Compile a slice of declarative `EffectSpec` into a flat `CompiledEffectList`
/// plus an optional overridden range.
pub fn compile_effects(specs: &[EffectSpec]) -> (CompiledEffectList, Option<CompiledRange>) {
    let mut list = CompiledEffectList::default();
    let mut range_override = None;

    for spec in specs {
        let compiled = match spec {
            EffectSpec::RangeOverride { tiles } => {
                range_override = Some(CompiledRange::from_slices(tiles));
                CompiledEffect::UseSkillRange
            }
            EffectSpec::MultiTarget { count } => CompiledEffect::MultiTarget { count: (*count).max(1) },
            EffectSpec::BlockAllTarget => CompiledEffect::BlockAllTarget,
            EffectSpec::SplashRadius { radius } => CompiledEffect::SplashRadius { radius: *radius },
            EffectSpec::DamageTypeOverride { damage_type } => {
                CompiledEffect::DamageTypeOverride { damage_type: *damage_type }
            }
            EffectSpec::AtkScale { value } => CompiledEffect::AtkScale { value: *value },
            EffectSpec::StatMod { stat, layer, value } => CompiledEffect::StatMod {
                stat: *stat,
                layer: *layer,
                value: *value,
            },
            EffectSpec::AtkAdd { value } => CompiledEffect::StatMod {
                stat: StatKind::Atk,
                layer: ModifierLayer::DirectAdd,
                value: *value,
            },
            EffectSpec::AtkMul { value } => CompiledEffect::StatMod {
                stat: StatKind::Atk,
                layer: ModifierLayer::DirectMul,
                value: *value,
            },
            EffectSpec::DefAdd { value } => CompiledEffect::StatMod {
                stat: StatKind::Def,
                layer: ModifierLayer::DirectAdd,
                value: *value,
            },
            EffectSpec::DefMul { value } => CompiledEffect::StatMod {
                stat: StatKind::Def,
                layer: ModifierLayer::DirectMul,
                value: *value,
            },
            EffectSpec::ResAdd { value } => CompiledEffect::StatMod {
                stat: StatKind::Res,
                layer: ModifierLayer::DirectAdd,
                value: *value,
            },
            EffectSpec::AspdAdd { value } => CompiledEffect::StatMod {
                stat: StatKind::Aspd,
                layer: ModifierLayer::DirectAdd,
                value: *value,
            },
            EffectSpec::MoveSpeedMul { value } => CompiledEffect::StatMod {
                stat: StatKind::MoveSpeed,
                layer: ModifierLayer::DirectMul,
                value: *value,
            },
            EffectSpec::IntervalDelta { value } => CompiledEffect::IntervalDelta { value: *value },
            EffectSpec::BlockAdd { value } => CompiledEffect::BlockAdd { value: *value },
            EffectSpec::BlockOverride { value } => CompiledEffect::BlockOverride { value: *value },
            EffectSpec::TauntAdd { value } => CompiledEffect::TauntAdd { value: *value },
            EffectSpec::FlatDefIgnore { value } => CompiledEffect::FlatDefIgnore { value: *value },
            EffectSpec::PctDefIgnore { value } => CompiledEffect::PctDefIgnore { value: *value },
            EffectSpec::FlatResIgnore { value } => CompiledEffect::FlatResIgnore { value: *value },
            EffectSpec::PctResIgnore { value } => CompiledEffect::PctResIgnore { value: *value },
            EffectSpec::Fragile { value, duration_sec } => CompiledEffect::Fragile {
                value: *value,
                duration_ticks: sec_to_ticks(*duration_sec).max(1),
            },
            EffectSpec::DmgAmp { value } => CompiledEffect::DmgAmp { value: *value },
            EffectSpec::Sanctuary { value } => CompiledEffect::Sanctuary { value: *value },
            EffectSpec::OnHitStatus { status, duration_sec, chance } => CompiledEffect::OnHitStatus {
                status: *status,
                duration_ticks: sec_to_ticks(*duration_sec).max(1),
                chance: chance.clamp(0.0, 1.0),
            },
            EffectSpec::DpGain { amount, interval_sec } => CompiledEffect::DpGain {
                amount: *amount,
                interval_ticks: sec_to_ticks(*interval_sec),
            },
            EffectSpec::SpGain { amount, interval_sec } => CompiledEffect::SpGain {
                amount: *amount,
                interval_ticks: sec_to_ticks(*interval_sec),
            },
            EffectSpec::Shield { amount } => CompiledEffect::Shield { amount: *amount },
            EffectSpec::PeriodicHeal { amount, interval_sec, aoe_radius } => CompiledEffect::PeriodicHeal {
                amount: *amount,
                interval_ticks: sec_to_ticks(*interval_sec).max(1),
                aoe_radius: *aoe_radius,
            },
            EffectSpec::StopAttack => CompiledEffect::StopAttack,
        };

        if (list.len as usize) < MAX_COMPILED_EFFECTS {
            list.items[list.len as usize] = compiled;
            list.len += 1;
        }
    }

    (list, range_override)
}

#[inline]
fn sec_to_ticks(sec: f32) -> u16 {
    if sec <= 0.0 {
        0
    } else {
        (sec * 30.0_f32).round_ties_even().clamp(0.0, u16::MAX as f32) as u16
    }
}
