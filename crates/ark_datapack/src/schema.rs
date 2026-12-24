use crate::effects::{DamageType, EffectSpec};
use serde::{Deserialize, Serialize};

/// Static-dispatch behavior hook identifier (zero vtable overhead).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct BehaviorId(pub u16);

impl BehaviorId {
    pub const NONE: Self = Self(0);
    pub const MLYNAR_TRAIT: Self = Self(1);
    pub const MLYNAR_S3_TRUE_DMG_TRAIT: Self = Self(2);
    pub const MYRTLE_S1_DP_GEN: Self = Self(3);
    pub const SILVERASH_S3_TRUESILVER: Self = Self(4);
    pub const BOSS_PHASE_REVIVE: Self = Self(5);
    /// IDs >= CUSTOM_BASE are dynamically assigned for unknown/hot-registered behavior names.
    pub const CUSTOM_BASE: u16 = 1000;

    #[inline]
    pub const fn is_none(self) -> bool {
        self.0 == 0
    }

    pub fn from_builtin_name(name: &str) -> Option<Self> {
        match name {
            "" | "none" => Some(Self::NONE),
            "mlynar_trait" => Some(Self::MLYNAR_TRAIT),
            "mlynar_s3_true_dmg_trait" => Some(Self::MLYNAR_S3_TRUE_DMG_TRAIT),
            "myrtle_s1_dp_gen" => Some(Self::MYRTLE_S1_DP_GEN),
            "silverash_s3_truesilver" => Some(Self::SILVERASH_S3_TRUESILVER),
            "boss_phase_revive" => Some(Self::BOSS_PHASE_REVIVE),
            _ => None,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profession {
    Vanguard,
    #[default]
    Guard,
    Defender,
    Sniper,
    Caster,
    Medic,
    Supporter,
    Specialist,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeployPosition {
    #[default]
    Melee,
    Ranged,
    All,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetPriority {
    #[default]
    ClosestToGoal,
    AntiAirFirst,
    LowestDef,
    HighestWeight,
    LowestHpRatio,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpType {
    #[default]
    Auto,
    Attack,
    Defensive,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillTrigger {
    #[default]
    Manual,
    Auto,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OperatorStats {
    pub max_hp: f32,
    pub atk: f32,
    pub def: f32,
    #[serde(default)]
    pub res: f32,
    pub base_interval: f32,
    #[serde(default = "default_aspd")]
    pub base_aspd: f32,
    #[serde(default = "default_block_one")]
    pub block_cnt: i16,
    pub cost: i32,
    #[serde(default = "default_redeploy")]
    pub redeploy_sec: f32,
    #[serde(default)]
    pub taunt_level: i16,
    #[serde(default = "default_true")]
    pub can_target_air: bool,
    #[serde(default = "default_true")]
    pub can_target_ground: bool,
    #[serde(default)]
    pub damage_type: DamageType,
}

fn default_aspd() -> f32 {
    100.0
}
fn default_block_one() -> i16 {
    1
}
fn default_redeploy() -> f32 {
    70.0
}
fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AttackFrames {
    pub attack_windup: f32,
    pub attack_total: f32,
    #[serde(default)]
    pub projectile_speed: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SkillPack {
    pub index: u8,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub sp_init: f32,
    pub sp_cost: f32,
    #[serde(default)]
    pub sp_type: SpType,
    #[serde(default)]
    pub trigger: SkillTrigger,
    #[serde(default)]
    pub duration_sec: f32,
    #[serde(default)]
    pub effects: Vec<EffectSpec>,
    #[serde(default)]
    pub behavior_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OperatorPack {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub profession: Profession,
    #[serde(default)]
    pub position: Option<DeployPosition>,
    #[serde(default)]
    pub target_priority: TargetPriority,
    pub stats: OperatorStats,
    pub frames: AttackFrames,
    #[serde(default)]
    pub range: Vec<[i32; 2]>,
    #[serde(default)]
    pub passive_effects: Vec<EffectSpec>,
    #[serde(default)]
    pub behavior_id: Option<String>,
    #[serde(default)]
    pub skills: Vec<SkillPack>,
}

impl OperatorPack {
    pub fn effective_position(&self) -> DeployPosition {
        if let Some(p) = self.position {
            return p;
        }
        match self.profession {
            Profession::Sniper | Profession::Caster | Profession::Medic | Profession::Supporter => {
                DeployPosition::Ranged
            }
            Profession::Vanguard | Profession::Guard | Profession::Defender => DeployPosition::Melee,
            Profession::Specialist => DeployPosition::Melee,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MotionMode {
    #[default]
    Walk,
    Fly,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EnemyStats {
    pub max_hp: f32,
    pub atk: f32,
    pub def: f32,
    #[serde(default)]
    pub res: f32,
    #[serde(default = "default_enemy_interval")]
    pub base_interval: f32,
    #[serde(default = "default_aspd")]
    pub base_aspd: f32,
    #[serde(default = "default_move_speed")]
    pub move_speed: f32,
    #[serde(default = "default_mass")]
    pub mass_level: u8,
    #[serde(default)]
    pub range_radius: f32,
    #[serde(default = "default_life_cost")]
    pub life_point_reduce: i16,
    #[serde(default)]
    pub taunt_level: i16,
    #[serde(default)]
    pub damage_type: DamageType,
}

fn default_enemy_interval() -> f32 {
    2.0
}
fn default_move_speed() -> f32 {
    1.0
}
fn default_mass() -> u8 {
    1
}
fn default_life_cost() -> i16 {
    1
}

/// Bitflags for enemy special tags (zero allocation).
pub mod enemy_tags {
    pub const FLYING: u32 = 1 << 0;
    pub const INVISIBLE: u32 = 1 << 1;
    pub const UNBLOCKABLE: u32 = 1 << 2;
    pub const BOSS: u32 = 1 << 3;
    pub const ELITE: u32 = 1 << 4;
    pub const STUN_IMMUNE: u32 = 1 << 5;
    pub const FREEZE_IMMUNE: u32 = 1 << 6;
    pub const SILENCE_IMMUNE: u32 = 1 << 7;
    pub const BIND_IMMUNE: u32 = 1 << 8;
    pub const INVULNERABLE: u32 = 1 << 9;
    pub const RANGED: u32 = 1 << 10;

    pub fn from_strings(tags: &[String], motion: super::MotionMode, range_radius: f32) -> u32 {
        let mut bits = 0u32;
        if motion == super::MotionMode::Fly {
            bits |= FLYING;
        }
        if range_radius > 0.0 {
            bits |= RANGED;
        }
        for t in tags {
            match t.to_ascii_lowercase().as_str() {
                "flying" | "air" => bits |= FLYING,
                "invisible" | "stealth" => bits |= INVISIBLE,
                "unblockable" => bits |= UNBLOCKABLE,
                "boss" => bits |= BOSS,
                "elite" => bits |= ELITE,
                "stun_immune" => bits |= STUN_IMMUNE,
                "freeze_immune" => bits |= FREEZE_IMMUNE,
                "silence_immune" => bits |= SILENCE_IMMUNE,
                "bind_immune" => bits |= BIND_IMMUNE,
                "invulnerable" => bits |= INVULNERABLE,
                "ranged" => bits |= RANGED,
                _ => {}
            }
        }
        bits
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EnemyPack {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub motion: MotionMode,
    pub stats: EnemyStats,
    pub frames: AttackFrames,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub effects: Vec<EffectSpec>,
    #[serde(default)]
    pub behavior_id: Option<String>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TileType {
    #[serde(alias = "High", alias = "HIGH", alias = "Ranged")]
    High,
    #[default]
    #[serde(alias = "Low", alias = "LOW", alias = "Melee")]
    Low,
    #[serde(alias = "Forbidden", alias = "FORBIDDEN")]
    Forbidden,
    #[serde(alias = "Start", alias = "START")]
    Start,
    #[serde(alias = "End", alias = "END")]
    End,
    #[serde(alias = "Hole", alias = "HOLE")]
    Hole,
    #[serde(alias = "Roadblock", alias = "ROADBLOCK")]
    Roadblock,
}

impl TileType {
    #[inline]
    pub const fn is_walkable(self) -> bool {
        matches!(self, Self::Low | Self::Start | Self::End)
    }

    #[inline]
    pub const fn allow_melee(self) -> bool {
        matches!(self, Self::Low)
    }

    #[inline]
    pub const fn allow_ranged(self) -> bool {
        matches!(self, Self::High)
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckpointKind {
    #[default]
    #[serde(alias = "Move", alias = "MOVE")]
    Move,
    #[serde(alias = "WaitForSeconds", alias = "WAIT_FOR_SECONDS")]
    WaitForSeconds,
    #[serde(alias = "AppearAtPos", alias = "APPEAR_AT_POS")]
    AppearAtPos,
    #[serde(alias = "Disappear", alias = "DISAPPEAR")]
    Disappear,
    #[serde(alias = "PatrolMove", alias = "PATROL_MOVE")]
    PatrolMove,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CheckpointPack {
    #[serde(default)]
    pub kind: CheckpointKind,
    pub pos: [i32; 2],
    #[serde(default)]
    pub time_sec: f32,
    #[serde(default)]
    pub random_offset: [f32; 2],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RoutePack {
    pub id: String,
    #[serde(default)]
    pub motion: MotionMode,
    pub start: [i32; 2],
    pub end: [i32; 2],
    #[serde(default)]
    pub checkpoints: Vec<CheckpointPack>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WavePack {
    #[serde(default)]
    pub id: String,
    pub enemy_id: String,
    pub route_id: String,
    #[serde(default)]
    pub spawn_frame: u32,
    #[serde(default = "default_count_one")]
    pub count: u16,
    #[serde(default)]
    pub interval_frames: u32,
    #[serde(default)]
    pub pre_delay_frames: u32,
    /// Optional wave index whose completion triggers `spawn_frame` relative to it.
    #[serde(default)]
    pub after_wave: Option<String>,
}

fn default_count_one() -> u16 {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StageConsts {
    pub init_dp: i32,
    #[serde(default = "default_dp_rate")]
    pub dp_rate_per_sec: f32,
    #[serde(default = "default_max_dp")]
    pub max_dp: i32,
    pub max_life_points: i16,
    #[serde(default = "default_deploy_limit")]
    pub deploy_limit: u8,
    #[serde(default = "default_max_frames")]
    pub max_frames: u32,
}

fn default_dp_rate() -> f32 {
    1.0
}
fn default_max_dp() -> i32 {
    99
}
fn default_deploy_limit() -> u8 {
    8
}
fn default_max_frames() -> u32 {
    18_000
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StagePack {
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// Row-major grid: `grid[row][col]` where `row = 0` is bottom row (y = 0).
    pub grid: Vec<Vec<TileType>>,
    pub routes: Vec<RoutePack>,
    pub waves: Vec<WavePack>,
    pub consts: StageConsts,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverrideTarget {
    Stage,
    Operator,
    Enemy,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OverridePack {
    pub target_type: OverrideTarget,
    pub id: String,
    pub patch: serde_json::Value,
}

/// Deep-merge `patch` JSON object into `base` in place.
pub fn json_merge(base: &mut serde_json::Value, patch: &serde_json::Value) {
    match (base, patch) {
        (serde_json::Value::Object(b), serde_json::Value::Object(p)) => {
            for (k, v) in p {
                json_merge(b.entry(k.clone()).or_insert(serde_json::Value::Null), v);
            }
        }
        (b, p) => {
            *b = p.clone();
        }
    }
}

pub fn to_msgpack_bytes<T: Serialize>(value: &T) -> Result<Vec<u8>, rmp_serde::encode::Error> {
    rmp_serde::to_vec_named(value)
}

pub fn from_msgpack_bytes<T: for<'de> Deserialize<'de>>(
    bytes: &[u8],
) -> Result<T, rmp_serde::decode::Error> {
    rmp_serde::from_slice(bytes)
}
