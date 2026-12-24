use crate::arena::{FixedArena, UnitHandle};
use crate::clock::SimTimer;
use crate::rng::Xoshiro256PlusPlus;
use crate::stats::EffectiveStats;
use ark_datapack::{BehaviorId, DamageType, Direction, StatusKind};
use serde::{Deserialize, Serialize};

pub const MAX_OPERATORS: usize = 32;
pub const MAX_ENEMIES: usize = 128;
pub const MAX_PROJECTILES: usize = 128;
pub const MAX_BUFFS_PER_UNIT: usize = 16;
pub const MAX_SQUAD: usize = 13;
pub const MAX_WAVES: usize = 64;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BattleOutcome {
    #[default]
    Running,
    Victory,
    Defeat,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AttackPhase {
    #[default]
    Idle,
    Windup,
    Backswing,
}

/// Three-phase attack state machine (Section 4.3).
#[derive(Copy, Clone, Debug, Default)]
pub struct AttackFsmState {
    pub phase: AttackPhase,
    pub target: UnitHandle,
    pub cooldown_left: u16,
    pub windup_left: u16,
    pub backswing_left: u16,
}

/// Compact 8-byte active buff slot (`Copy`, zero heap).
/// `kind_and_layer` packs `kind` in low 4 bits and `ModifierLayer` in high 4 bits.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct ActiveBuff {
    pub value: f32,
    pub ticks_left: u16,
    pub kind_and_layer: u8,
    pub tag: u8,
}

impl ActiveBuff {
    pub const KIND_MAX_HP: u8 = 0;
    pub const KIND_ATK: u8 = 1;
    pub const KIND_DEF: u8 = 2;
    pub const KIND_RES: u8 = 3;
    pub const KIND_ASPD: u8 = 4;
    pub const KIND_MOVE_SPEED: u8 = 5;
    pub const KIND_DMG_AMP: u8 = 6;
    pub const KIND_SANCTUARY: u8 = 7;

    /// Tag values for built-in/behavior-managed buffs that update in place.
    pub const TAG_GENERAL: u8 = 0;
    pub const TAG_MLYNAR_RAMP: u8 = 1;
    pub const TAG_SILVERASH_DEF: u8 = 2;
    pub const TAG_BOSS_PHASE2: u8 = 3;
    pub const TAG_INVULNERABLE: u8 = 4;

    #[inline]
    pub const fn new(kind: u8, layer: u8, value: f32, ticks_left: u16, tag: u8) -> Self {
        Self {
            value,
            ticks_left,
            kind_and_layer: (kind & 0x0F) | ((layer & 0x0F) << 4),
            tag,
        }
    }

    #[inline]
    pub const fn kind(self) -> u8 {
        self.kind_and_layer & 0x0F
    }

    #[inline]
    pub const fn layer(self) -> u8 {
        (self.kind_and_layer >> 4) & 0x0F
    }
}

/// Fixed-size status effect timer block (Section 4.4).
#[derive(Copy, Clone, Debug, Default)]
pub struct StatusTimers {
    pub ticks: [u16; StatusKind::COUNT],
    pub fragile_value: f32,
    pub fragile_ticks: u16,
}

impl StatusTimers {
    #[inline]
    pub fn apply(&mut self, kind: StatusKind, duration_ticks: u16) {
        let slot = &mut self.ticks[kind.as_index()];
        if duration_ticks > *slot {
            *slot = duration_ticks;
        }
    }

    #[inline]
    pub fn apply_fragile(&mut self, value: f32, duration_ticks: u16) {
        if value >= self.fragile_value || self.fragile_ticks == 0 {
            self.fragile_value = value;
            self.fragile_ticks = self.fragile_ticks.max(duration_ticks);
        }
    }

    #[inline]
    pub fn is_active(&self, kind: StatusKind) -> bool {
        self.ticks[kind.as_index()] > 0
    }

    /// Hard CC prevents initiating/continuing attacks (cancels windup = 吞攻).
    #[inline]
    pub fn is_hard_cc(&self) -> bool {
        self.ticks[StatusKind::Stun.as_index()] > 0
            || self.ticks[StatusKind::Freeze.as_index()] > 0
            || self.ticks[StatusKind::Sleep.as_index()] > 0
    }

    #[inline]
    pub fn is_immobilized(&self) -> bool {
        self.is_hard_cc() || self.ticks[StatusKind::Bind.as_index()] > 0
    }

    #[inline]
    pub fn is_silenced(&self) -> bool {
        self.ticks[StatusKind::Silence.as_index()] > 0
    }

    #[inline]
    pub fn active_fragile(&self) -> f32 {
        if self.fragile_ticks > 0 {
            self.fragile_value
        } else {
            0.0
        }
    }

    /// Tick all status timers down by 1. Returns `true` if any status expired (stats may change).
    #[inline]
    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        for t in &mut self.ticks {
            if *t > 0 {
                *t -= 1;
                if *t == 0 {
                    changed = true;
                }
            }
        }
        if self.fragile_ticks > 0 {
            self.fragile_ticks -= 1;
            if self.fragile_ticks == 0 {
                self.fragile_value = 0.0;
                changed = true;
            }
        }
        changed
    }
}

/// 待部署区槽位 (Squad slot) & redeploy countdown.
#[derive(Copy, Clone, Debug, Default)]
pub struct SquadSlot {
    pub op_idx: u8,
    pub skill_slot: u8,
    pub deploy_count: u8,
    pub active: bool,
    pub redeploy_left: u16,
    pub deployed_handle: UnitHandle,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct OperatorState {
    pub squad_idx: u8,
    pub op_idx: u8,
    pub skill_slot: u8,
    pub dir: Direction,
    pub x: i16,
    pub y: i16,
    pub deploy_seq: u32,
    pub hp: f32,
    pub shield: f32,
    pub sp: f32,
    pub skill_timer: SimTimer,
    pub periodic_timer: u16,
    pub sp_periodic_timer: u16,
    pub blocked_count: i16,
    pub skill_ready: bool,
    pub skill_active: bool,
    pub stats_dirty: bool,
    pub buff_len: u8,
    pub behavior_id: BehaviorId,
    pub skill_behavior_id: BehaviorId,
    pub custom_vars: [i32; 4],
    pub attack: AttackFsmState,
    pub eff: EffectiveStats,
    pub statuses: StatusTimers,
    pub buffs: [ActiveBuff; MAX_BUFFS_PER_UNIT],
}

impl OperatorState {
    #[inline]
    pub fn world_pos(&self) -> (f32, f32) {
        (self.x as f32 + 0.5, self.y as f32 + 0.5)
    }

    #[inline]
    pub fn upsert_buff(&mut self, buff: ActiveBuff) {
        if buff.tag != ActiveBuff::TAG_GENERAL {
            for b in &mut self.buffs[..self.buff_len as usize] {
                if b.tag == buff.tag {
                    *b = buff;
                    self.stats_dirty = true;
                    return;
                }
            }
        }
        if (self.buff_len as usize) < MAX_BUFFS_PER_UNIT {
            self.buffs[self.buff_len as usize] = buff;
            self.buff_len += 1;
            self.stats_dirty = true;
        }
    }

    #[inline]
    pub fn remove_buff_tag(&mut self, tag: u8) {
        let mut i = 0;
        while i < self.buff_len as usize {
            if self.buffs[i].tag == tag {
                self.buff_len -= 1;
                self.buffs[i] = self.buffs[self.buff_len as usize];
                self.stats_dirty = true;
            } else {
                i += 1;
            }
        }
    }
}

#[derive(Copy, Clone, Debug, Default)]
pub struct EnemyState {
    pub enemy_idx: u16,
    pub wave_idx: u16,
    pub route_idx: u16,
    pub checkpoint_idx: u16,
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
    pub dist_to_goal: f32,
    pub hp: f32,
    pub shield: f32,
    pub wait_timer: SimTimer,
    pub blocked_by: UnitHandle,
    pub last_attacker: UnitHandle,
    pub behavior_id: BehaviorId,
    pub custom_vars: [i32; 4],
    pub invuln_ticks: u16,
    /// bit0 = reached_goal, bit1 = hidden (stealth), bit2 = revealed, bit3 = stats_dirty, bit4 = waiting
    pub flags: u8,
    pub buff_len: u8,
    pub attack: AttackFsmState,
    pub eff: EffectiveStats,
    pub statuses: StatusTimers,
    pub buffs: [ActiveBuff; MAX_BUFFS_PER_UNIT],
}

impl EnemyState {
    pub const FLAG_REACHED_GOAL: u8 = 1 << 0;
    pub const FLAG_HIDDEN: u8 = 1 << 1;
    pub const FLAG_REVEALED: u8 = 1 << 2;
    pub const FLAG_STATS_DIRTY: u8 = 1 << 3;
    pub const FLAG_WAITING: u8 = 1 << 4;

    #[inline]
    pub const fn reached_goal(&self) -> bool {
        (self.flags & Self::FLAG_REACHED_GOAL) != 0
    }
    #[inline]
    pub const fn is_hidden(&self) -> bool {
        (self.flags & Self::FLAG_HIDDEN) != 0 && (self.flags & Self::FLAG_REVEALED) == 0
    }
    #[inline]
    pub const fn stats_dirty(&self) -> bool {
        (self.flags & Self::FLAG_STATS_DIRTY) != 0
    }
    #[inline]
    pub fn set_stats_dirty(&mut self, dirty: bool) {
        if dirty {
            self.flags |= Self::FLAG_STATS_DIRTY;
        } else {
            self.flags &= !Self::FLAG_STATS_DIRTY;
        }
    }
    #[inline]
    pub const fn is_waiting(&self) -> bool {
        (self.flags & Self::FLAG_WAITING) != 0
    }

    #[inline]
    pub fn upsert_buff(&mut self, buff: ActiveBuff) {
        if buff.tag != ActiveBuff::TAG_GENERAL {
            for b in &mut self.buffs[..self.buff_len as usize] {
                if b.tag == buff.tag {
                    *b = buff;
                    self.set_stats_dirty(true);
                    return;
                }
            }
        }
        if (self.buff_len as usize) < MAX_BUFFS_PER_UNIT {
            self.buffs[self.buff_len as usize] = buff;
            self.buff_len += 1;
            self.set_stats_dirty(true);
        }
    }
}

#[derive(Copy, Clone, Debug, Default)]
pub struct ProjectileState {
    pub source: UnitHandle,
    pub target: UnitHandle,
    pub x: f32,
    pub y: f32,
    pub tx: f32,
    pub ty: f32,
    pub speed: f32,
    pub atk: f32,
    pub atk_scale: f32,
    pub splash_radius: f32,
    pub flat_def_ignore: f32,
    pub pct_def_ignore: f32,
    pub flat_res_ignore: f32,
    pub pct_res_ignore: f32,
    pub dmg_amp: f32,
    pub on_hit_fragile: f32,
    pub on_hit_fragile_ticks: u16,
    pub on_hit_status_ticks: u16,
    pub on_hit_status: u8, // 0xFF = none
    pub from_operator: bool,
    pub damage_type: DamageType,
    pub behavior_id: BehaviorId,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct WaveRuntime {
    pub spawned: u16,
    pub next_spawn_frame: u32,
    pub finish_frame: u32,
    pub started: bool,
    pub done: bool,
}

#[derive(Clone, Debug)]
pub struct WaveSpawnerState {
    pub wave_count: u16,
    pub total_enemies_to_spawn: u16,
    pub total_enemies_spawned: u16,
    pub waves: [WaveRuntime; MAX_WAVES],
}

impl Default for WaveSpawnerState {
    fn default() -> Self {
        Self {
            wave_count: 0,
            total_enemies_to_spawn: 0,
            total_enemies_spawned: 0,
            waves: [WaveRuntime::default(); MAX_WAVES],
        }
    }
}

/// Complete mutable battle state: pure flat memory, zero heap allocation,
/// fast `memcpy` snapshot/restore (~40-60 KB).
#[derive(Clone, Debug)]
pub struct WorldState {
    pub frame: u32,
    /// Deployment points in milli-units (1000 = 1 DP) to avoid float accumulation drift.
    pub dp_milli: i32,
    pub life_points: i16,
    pub kill_count: u16,
    pub leak_count: u16,
    pub deploy_seq_counter: u32,
    pub topology_version: u32,
    pub roadblocks: [u64; 4],
    pub rng: Xoshiro256PlusPlus,
    pub outcome: BattleOutcome,
    pub squad_len: u8,
    pub deployed_count: u8,
    pub squad: [SquadSlot; MAX_SQUAD],
    pub operators: FixedArena<OperatorState, MAX_OPERATORS>,
    pub enemies: FixedArena<EnemyState, MAX_ENEMIES>,
    pub projectiles: FixedArena<ProjectileState, MAX_PROJECTILES>,
    pub wave_cursor: WaveSpawnerState,
}

impl Default for WorldState {
    fn default() -> Self {
        Self {
            frame: 0,
            dp_milli: 0,
            life_points: 0,
            kill_count: 0,
            leak_count: 0,
            deploy_seq_counter: 0,
            topology_version: 0,
            roadblocks: [0u64; 4],
            rng: Xoshiro256PlusPlus::default(),
            outcome: BattleOutcome::Running,
            squad_len: 0,
            deployed_count: 0,
            squad: [SquadSlot::default(); MAX_SQUAD],
            operators: FixedArena::new(),
            enemies: FixedArena::new(),
            projectiles: FixedArena::new(),
            wave_cursor: WaveSpawnerState::default(),
        }
    }
}

impl WorldState {
    #[inline]
    pub const fn dp(&self) -> i32 {
        self.dp_milli / 1000
    }
}
