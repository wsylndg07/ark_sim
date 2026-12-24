use crate::action::{Action, TimedAction};
use crate::arena::UnitHandle;
use crate::behavior::{BehaviorContext, BehaviorDispatcher, BehaviorUnit, NoopDispatcher};
use crate::clock::{
    calc_attack_interval_frames, calc_total_anim_frames, calc_windup_frames, round_frames,
    ClockMode, RoundingMode, SimTimer, TICK_RATE_F32, UNITY_DT,
};
use crate::events::{EventBuffer, SimEvent};
use crate::rng::Xoshiro256PlusPlus;
use crate::state::{
    ActiveBuff, AttackPhase, BattleOutcome, EnemyState, OperatorState, ProjectileState,
    SquadSlot, WorldState, MAX_SQUAD, MAX_WAVES,
};
use crate::stats::{compute_damage, DamageParams, EffectiveStats, StatAccum};
use ark_datapack::{
    enemy_tags, rotate_offset, tile_to_world, BehaviorId, CheckpointKind, CompiledEffect,
    CompiledEnemy, CompiledOperator, CompiledRange, CompiledStage, DamageType, DeployPosition,
    Direction, GameDatabase, ModifierLayer, MotionMode, SkillTrigger, SpType, StatKind, StatusKind,
    TargetPriority, TileType,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use thiserror::Error;

const BLOCK_RADIUS: f32 = 0.65;
const GOAL_RADIUS: f32 = 0.35;
const CHECKPOINT_RADIUS: f32 = 0.25;
const ENEMY_MOVE_SCALE: f32 = 0.5; // Arknights move_speed 1.0 == 0.5 tiles/sec
const MAX_PENDING_HITS: usize = 128;

#[derive(Debug, Error)]
pub enum SimError {
    #[error("stage not found: {0}")]
    StageNotFound(String),
    #[error("operator not found: {0}")]
    OperatorNotFound(String),
    #[error("enemy not found: {0}")]
    EnemyNotFound(String),
    #[error("squad exceeds MAX_SQUAD ({MAX_SQUAD}): {0}")]
    SquadTooLarge(usize),
    #[error("invalid skill index {skill_index} for operator '{op_id}'")]
    InvalidSkill { op_id: String, skill_index: u8 },
    #[error("rayon thread pool error: {0}")]
    ThreadPool(String),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimConfig {
    pub clock_mode: ClockMode,
    pub rounding_mode: RoundingMode,
    pub record_events: bool,
    pub max_frames_override: Option<u32>,
}

impl Default for SimConfig {
    fn default() -> Self {
        Self {
            clock_mode: ClockMode::UnityF32,
            rounding_mode: RoundingMode::HalfToEven,
            record_events: true,
            max_frames_override: None,
        }
    }
}

/// Pre-resolved read-only battle assets.
/// Zero HashMap or String lookups ever occur during simulation ticks.
#[derive(Clone, Debug)]
pub struct BattleAssets {
    pub stage: Arc<CompiledStage>,
    pub squad_ops: Vec<Arc<CompiledOperator>>,
    pub squad_skill_slots: Vec<u8>,
    pub stage_enemies: Vec<Arc<CompiledEnemy>>,
    pub dp_rate_milli_per_sec: i64,
    pub max_dp_milli: i32,
    pub max_frames: u32,
}

impl BattleAssets {
    pub fn resolve(
        db: &GameDatabase,
        stage_id: &str,
        squad: &[(impl AsRef<str>, u8)],
        max_frames_override: Option<u32>,
    ) -> Result<Self, SimError> {
        if squad.len() > MAX_SQUAD {
            return Err(SimError::SquadTooLarge(squad.len()));
        }
        let stage = db
            .get_stage(stage_id)
            .ok_or_else(|| SimError::StageNotFound(stage_id.to_string()))?;

        let mut squad_ops = Vec::with_capacity(squad.len());
        let mut squad_skill_slots = Vec::with_capacity(squad.len());
        for (op_id_ref, skill_index) in squad {
            let op_id = op_id_ref.as_ref();
            let op = db
                .get_operator(op_id)
                .ok_or_else(|| SimError::OperatorNotFound(op_id.to_string()))?;
            let slot = if op.skills.is_empty() && *skill_index == 0 {
                0
            } else {
                op.skill_by_index(*skill_index)
                    .map(|(idx, _)| idx as u8)
                    .ok_or_else(|| SimError::InvalidSkill {
                        op_id: op_id.to_string(),
                        skill_index: *skill_index,
                    })?
            };
            squad_ops.push(op);
            squad_skill_slots.push(slot);
        }

        let mut stage_enemies = Vec::with_capacity(stage.unique_enemy_ids.len());
        for eid in &stage.unique_enemy_ids {
            let e = db
                .get_enemy(eid)
                .ok_or_else(|| SimError::EnemyNotFound(eid.clone()))?;
            stage_enemies.push(e);
        }

        let dp_rate_milli_per_sec = (stage.consts.dp_rate_per_sec * 1000.0).round() as i64;
        let max_dp_milli = stage.consts.max_dp * 1000;
        let max_frames = max_frames_override.unwrap_or(stage.consts.max_frames);

        Ok(Self {
            stage,
            squad_ops,
            squad_skill_slots,
            stage_enemies,
            dp_rate_milli_per_sec,
            max_dp_milli,
            max_frames,
        })
    }
}

#[derive(Copy, Clone, Debug)]
struct PendingHit {
    source: UnitHandle,
    target: UnitHandle,
    from_operator: bool,
    damage_type: DamageType,
    atk: f32,
    atk_scale: f32,
    splash_radius: f32,
    flat_def_ignore: f32,
    pct_def_ignore: f32,
    flat_res_ignore: f32,
    pct_res_ignore: f32,
    dmg_amp: f32,
    on_hit_fragile: f32,
    on_hit_fragile_ticks: u16,
    on_hit_status: u8,
    on_hit_status_ticks: u16,
    behavior_id: BehaviorId,
    tx: f32,
    ty: f32,
}

impl Default for PendingHit {
    fn default() -> Self {
        Self {
            source: UnitHandle::INVALID,
            target: UnitHandle::INVALID,
            from_operator: true,
            damage_type: DamageType::Physical,
            atk: 0.0,
            atk_scale: 1.0,
            splash_radius: 0.0,
            flat_def_ignore: 0.0,
            pct_def_ignore: 0.0,
            flat_res_ignore: 0.0,
            pct_res_ignore: 0.0,
            dmg_amp: 1.0,
            on_hit_fragile: 0.0,
            on_hit_fragile_ticks: 0,
            on_hit_status: 0xFF,
            on_hit_status_ticks: 0,
            behavior_id: BehaviorId::NONE,
            tx: 0.0,
            ty: 0.0,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BattleSummary {
    pub frame: u32,
    pub outcome: BattleOutcome,
    pub dp: i32,
    pub life_points: i16,
    pub kill_count: u16,
    pub leak_count: u16,
    pub actions_accepted: u32,
    pub actions_rejected: u32,
}

/// High-fidelity 30Hz headless Arknights battle simulator.
pub struct Simulator<D: BehaviorDispatcher = NoopDispatcher> {
    pub assets: Arc<BattleAssets>,
    pub state: WorldState,
    pub config: SimConfig,
    pub events: EventBuffer,
    pub dispatcher: D,
    pending_hits: Vec<PendingHit>,
}

impl<D: BehaviorDispatcher> Simulator<D> {
    pub fn new(
        db: &GameDatabase,
        stage_id: &str,
        squad: &[(impl AsRef<str>, u8)],
        seed: u64,
        config: SimConfig,
        dispatcher: D,
    ) -> Result<Self, SimError> {
        let assets = Arc::new(BattleAssets::resolve(
            db,
            stage_id,
            squad,
            config.max_frames_override,
        )?);
        Ok(Self::from_assets(assets, seed, config, dispatcher))
    }

    pub fn from_assets(
        assets: Arc<BattleAssets>,
        seed: u64,
        config: SimConfig,
        dispatcher: D,
    ) -> Self {
        let mut state = WorldState {
            dp_milli: assets.stage.consts.init_dp * 1000,
            life_points: assets.stage.consts.max_life_points,
            rng: Xoshiro256PlusPlus::from_seed(seed),
            squad_len: assets.squad_ops.len() as u8,
            ..WorldState::default()
        };

        for (i, &sk_slot) in assets.squad_skill_slots.iter().enumerate() {
            state.squad[i] = SquadSlot {
                op_idx: i as u8,
                skill_slot: sk_slot,
                deploy_count: 0,
                active: false,
                redeploy_left: 0,
                deployed_handle: UnitHandle::INVALID,
            };
        }

        let wave_count = assets.stage.waves.len().min(MAX_WAVES);
        state.wave_cursor.wave_count = wave_count as u16;
        let mut total = 0u16;
        for (i, w) in assets.stage.waves.iter().take(wave_count).enumerate() {
            total = total.saturating_add(w.count);
            let immediate = w.after_wave_idx.is_none();
            state.wave_cursor.waves[i].started = immediate;
            state.wave_cursor.waves[i].next_spawn_frame = w.spawn_frame + w.pre_delay_frames;
        }
        state.wave_cursor.total_enemies_to_spawn = total;

        Self {
            assets,
            state,
            config,
            events: EventBuffer::new(config.record_events),
            dispatcher,
            pending_hits: Vec::new(),
        }
    }

    #[inline]
    pub fn snapshot(&self) -> WorldState {
        self.state.clone()
    }

    #[inline]
    pub fn restore(&mut self, snap: &WorldState) {
        self.state = snap.clone();
    }

    #[inline]
    pub fn state(&self) -> &WorldState {
        &self.state
    }

    #[inline]
    pub fn drain_events(&mut self) -> Vec<SimEvent> {
        self.events.drain()
    }

    /// Execute a single player action immediately (P1 semantics).
    pub fn apply(&mut self, action: Action) -> bool {
        if self.state.outcome != BattleOutcome::Running {
            return false;
        }
        match action {
            Action::Wait => true,
            Action::Deploy { squad_idx, x, y, dir } => self.try_deploy(squad_idx, x, y, dir),
            Action::Skill { squad_idx } => self.try_activate_skill(squad_idx),
            Action::Retreat { squad_idx } => self.try_retreat(squad_idx),
        }
    }

    /// Advance the simulation by `frames` logical 30Hz ticks.
    pub fn step(&mut self, frames: u32) -> BattleOutcome {
        for _ in 0..frames {
            if self.state.outcome != BattleOutcome::Running {
                break;
            }
            self.step_one();
        }
        self.state.outcome
    }

    /// Run a complete timed action script efficiently without per-frame scanning.
    pub fn run_script(
        &mut self,
        script: &[TimedAction],
        max_frames: Option<u32>,
    ) -> BattleSummary {
        let limit = max_frames.unwrap_or(self.assets.max_frames);
        let mut accepted = 0u32;
        let mut rejected = 0u32;

        // Sort only if out of order (fast linear check avoids allocation for sorted scripts).
        let is_sorted = script.windows(2).all(|w| w[0].frame <= w[1].frame);
        let sorted_owned;
        let actions: &[TimedAction] = if is_sorted {
            script
        } else {
            let mut v = script.to_vec();
            v.sort_by_key(|a| a.frame);
            sorted_owned = v;
            &sorted_owned
        };

        let mut cursor = 0usize;
        while self.state.outcome == BattleOutcome::Running && self.state.frame < limit {
            while cursor < actions.len() && actions[cursor].frame == self.state.frame {
                if self.apply(actions[cursor].action) {
                    accepted += 1;
                } else {
                    rejected += 1;
                }
                cursor += 1;
            }
            let next_stop = actions
                .get(cursor)
                .map(|a| a.frame.min(limit))
                .unwrap_or(limit);
            while self.state.frame < next_stop && self.state.outcome == BattleOutcome::Running {
                self.step_one();
            }
        }

        BattleSummary {
            frame: self.state.frame,
            outcome: self.state.outcome,
            dp: self.state.dp(),
            life_points: self.state.life_points,
            kill_count: self.state.kill_count,
            leak_count: self.state.leak_count,
            actions_accepted: accepted,
            actions_rejected: rejected,
        }
    }

    /// Execute one logical 30Hz frame strictly following the 7-phase pipeline (Section 5).
    /// Note: P1 actions are injected via `apply()` immediately before `step_one()`.
    pub fn step_one(&mut self) -> BattleOutcome {
        if self.state.outcome != BattleOutcome::Running {
            return self.state.outcome;
        }

        self.state.frame += 1;

        // P2: Natural DP recovery & Wave spawning
        self.phase2_dp_and_spawn();

        // P3: Blocking & movement
        self.phase3_move_and_block();

        // P4: Buffs, CC, skill timers, redeploy CD, SP gain, auto skills, behavior on_tick
        self.phase4_buffs_cc_sp();

        // P5: Targeting & 3-phase Attack FSM (reuse pre-allocated scratch vec, zero memset)
        let mut hits = std::mem::take(&mut self.pending_hits);
        hits.clear();
        if !self.state.operators.is_empty() {
            self.phase5_targeting_and_attack(&mut hits);
        }

        // P6: Projectiles & damage/heal settlement
        if !hits.is_empty() || !self.state.projectiles.is_empty() {
            self.phase6_projectiles_and_damage(&hits);
        }
        hits.clear();
        self.pending_hits = hits;

        // P7: Death / leak / cleanup / outcome
        self.phase7_death_leak_cleanup();

        self.state.outcome
    }

    // -----------------------------------------------------------------------
    // P1: Player Actions
    // -----------------------------------------------------------------------

    fn deploy_cost(base_cost: i32, deploy_count: u8) -> i32 {
        match deploy_count {
            0 => base_cost,
            1 => (base_cost * 3 + 1) / 2, // 1.5x rounded up (or exact integer)
            _ => base_cost * 2,
        }
    }

    fn try_deploy(&mut self, squad_idx: u8, x: i32, y: i32, dir: Direction) -> bool {
        let s_idx = squad_idx as usize;
        if s_idx >= self.state.squad_len as usize {
            return false;
        }
        let slot = self.state.squad[s_idx];
        if slot.active || slot.redeploy_left > 0 {
            return false;
        }
        if self.state.deployed_count >= self.assets.stage.consts.deploy_limit {
            return false;
        }

        let op_data = &self.assets.squad_ops[slot.op_idx as usize];
        let cost = Self::deploy_cost(op_data.cost, slot.deploy_count);
        if self.state.dp_milli < cost * 1000 {
            return false;
        }

        let tile = self.assets.stage.tile_at(x, y);
        let tile_ok = match op_data.position {
            DeployPosition::Melee => tile.allow_melee(),
            DeployPosition::Ranged => tile.allow_ranged(),
            DeployPosition::All => tile.allow_melee() || tile.allow_ranged(),
        };
        if !tile_ok {
            return false;
        }

        // Check tile occupancy
        let mut occupied = false;
        for idx in self.state.operators.active_mask() {
            let o = &self.state.operators.slots[idx];
            if o.x as i32 == x && o.y as i32 == y {
                occupied = true;
                break;
            }
        }
        if occupied {
            return false;
        }

        self.state.dp_milli -= cost * 1000;
        self.state.deploy_seq_counter += 1;
        let deploy_seq = self.state.deploy_seq_counter;

        let (sp_init, sp_cost, skill_behavior_id) = op_data
            .skills
            .get(slot.skill_slot as usize)
            .map(|s| (s.sp_init, s.sp_cost, s.behavior_id))
            .unwrap_or((0.0, 0.0, BehaviorId::NONE));

        let mut op_state = OperatorState {
            squad_idx,
            op_idx: slot.op_idx,
            skill_slot: slot.skill_slot,
            dir,
            x: x as i16,
            y: y as i16,
            deploy_seq,
            hp: op_data.max_hp,
            shield: 0.0,
            sp: sp_init.min(sp_cost),
            skill_ready: sp_cost > 0.0 && sp_init >= sp_cost,
            skill_active: false,
            stats_dirty: true,
            behavior_id: op_data.behavior_id,
            skill_behavior_id,
            ..OperatorState::default()
        };

        // Apply initial passive shield if present.
        for eff in op_data.passive_effects.as_slice() {
            if let CompiledEffect::Shield { amount } = *eff {
                op_state.shield += amount;
            }
        }

        Self::recalc_operator_stats(&mut op_state, op_data);
        op_state.hp = op_state.eff.max_hp;

        let Some(handle) = self.state.operators.alloc(op_state) else {
            // Refund DP on arena exhaustion.
            self.state.dp_milli += cost * 1000;
            return false;
        };

        self.state.squad[s_idx].active = true;
        self.state.squad[s_idx].deployed_handle = handle;
        self.state.squad[s_idx].deploy_count = slot.deploy_count.saturating_add(1);
        self.state.deployed_count += 1;

        self.events.push(SimEvent::Deployed {
            frame: self.state.frame,
            squad_idx,
            x,
            y,
            dir,
            dp_after: self.state.dp(),
            deploy_seq,
        });
        self.events.push(SimEvent::DpChanged {
            frame: self.state.frame,
            dp: self.state.dp(),
        });

        let bid = op_data.behavior_id;
        if !bid.is_none() {
            let mut ctx = BehaviorContext {
                state: &mut self.state,
                stage: &self.assets.stage,
                squad_ops: &self.assets.squad_ops,
                stage_enemies: &self.assets.stage_enemies,
                self_unit: BehaviorUnit::Operator(handle),
                events: &mut self.events,
            };
            self.dispatcher.on_deploy(bid, &mut ctx);
        }

        true
    }

    fn try_activate_skill(&mut self, squad_idx: u8) -> bool {
        let s_idx = squad_idx as usize;
        if s_idx >= self.state.squad_len as usize {
            return false;
        }
        let slot = self.state.squad[s_idx];
        if !slot.active {
            return false;
        }
        let handle = slot.deployed_handle;
        let Some(op) = self.state.operators.get(handle) else {
            return false;
        };
        if !op.skill_ready || op.skill_active || op.statuses.is_hard_cc() {
            return false;
        }
        let op_data = &self.assets.squad_ops[op.op_idx as usize];
        let Some(skill) = op_data.skills.get(op.skill_slot as usize) else {
            return false;
        };

        let dur = skill.duration_sec;
        let skill_index = skill.index;
        let sk_bid = skill.behavior_id;
        let op_bid = op.behavior_id;
        let mut instant_dp = 0i32;
        let mut instant_shield = 0.0_f32;
        let mut instant_sp = 0.0_f32;

        for eff in skill.effects.as_slice() {
            match *eff {
                CompiledEffect::DpGain { amount, interval_ticks: 0 } => {
                    instant_dp += (amount * 1000.0).round() as i32;
                }
                CompiledEffect::Shield { amount } => instant_shield += amount,
                CompiledEffect::SpGain { amount, interval_ticks: 0 } => instant_sp += amount,
                _ => {}
            }
        }

        if instant_dp != 0 {
            self.state.dp_milli = (self.state.dp_milli + instant_dp).min(self.assets.max_dp_milli);
            let dp_now = self.state.dp();
            self.events.push(SimEvent::DpChanged {
                frame: self.state.frame,
                dp: dp_now,
            });
        }

        let op_mut = self.state.operators.get_mut(handle).unwrap();
        op_mut.sp = instant_sp.min(skill.sp_cost);
        op_mut.skill_ready = false;
        op_mut.periodic_timer = 0;
        op_mut.sp_periodic_timer = 0;
        op_mut.shield += instant_shield;
        op_mut.stats_dirty = true;

        let is_duration_skill = dur > 0.0;
        if is_duration_skill {
            op_mut.skill_active = true;
            op_mut.skill_timer =
                SimTimer::from_seconds(dur, self.config.clock_mode, self.config.rounding_mode);
            Self::recalc_operator_stats(op_mut, op_data);
        }

        self.events.push(SimEvent::SkillActivated {
            frame: self.state.frame,
            squad_idx,
            skill_index,
        });

        for bid in [op_bid, sk_bid] {
            if !bid.is_none() {
                let mut ctx = BehaviorContext {
                    state: &mut self.state,
                    stage: &self.assets.stage,
                    squad_ops: &self.assets.squad_ops,
                    stage_enemies: &self.assets.stage_enemies,
                    self_unit: BehaviorUnit::Operator(handle),
                    events: &mut self.events,
                };
                self.dispatcher.on_skill_start(bid, &mut ctx);
            }
        }

        if let Some(o) = self.state.operators.get_mut(handle) {
            if o.stats_dirty {
                Self::recalc_operator_stats(o, op_data);
            }
        }

        if !is_duration_skill {
            self.events.push(SimEvent::SkillEnded {
                frame: self.state.frame,
                squad_idx,
            });
        }

        true
    }

    fn try_retreat(&mut self, squad_idx: u8) -> bool {
        let s_idx = squad_idx as usize;
        if s_idx >= self.state.squad_len as usize {
            return false;
        }
        let slot = self.state.squad[s_idx];
        if !slot.active {
            return false;
        }
        let handle = slot.deployed_handle;
        let op_data = &self.assets.squad_ops[slot.op_idx as usize];
        let prev_cost = Self::deploy_cost(op_data.cost, slot.deploy_count.saturating_sub(1));
        let refund = prev_cost / 2;
        let redeploy_sec = op_data.redeploy_sec;

        self.release_blocks_by(handle);
        self.state.operators.free(handle);
        self.state.squad[s_idx].active = false;
        self.state.squad[s_idx].deployed_handle = UnitHandle::INVALID;
        self.state.squad[s_idx].redeploy_left =
            round_frames(redeploy_sec * TICK_RATE_F32, self.config.rounding_mode) as u16;
        self.state.deployed_count = self.state.deployed_count.saturating_sub(1);
        self.state.dp_milli = (self.state.dp_milli + refund * 1000).min(self.assets.max_dp_milli);

        self.events.push(SimEvent::Retreated {
            frame: self.state.frame,
            squad_idx,
            dp_refund: refund,
            dp_after: self.state.dp(),
        });
        self.events.push(SimEvent::DpChanged {
            frame: self.state.frame,
            dp: self.state.dp(),
        });
        true
    }

    fn release_blocks_by(&mut self, op_handle: UnitHandle) {
        for idx in self.state.enemies.active_mask() {
            let e = &mut self.state.enemies.slots[idx];
            if e.blocked_by == op_handle {
                e.blocked_by = UnitHandle::INVALID;
            }
        }
    }

    // -----------------------------------------------------------------------
    // P2: Natural DP & Wave Spawning
    // -----------------------------------------------------------------------

    fn phase2_dp_and_spawn(&mut self) {
        let f = self.state.frame as i64;
        let rate = self.assets.dp_rate_milli_per_sec;
        if rate > 0 && self.state.dp_milli < self.assets.max_dp_milli {
            let dp_before = self.state.dp();
            let inc = ((f * rate) / 30 - ((f - 1) * rate) / 30) as i32;
            self.state.dp_milli = (self.state.dp_milli + inc).min(self.assets.max_dp_milli);
            let dp_after = self.state.dp();
            if dp_after != dp_before {
                self.events.push(SimEvent::DpChanged {
                    frame: self.state.frame,
                    dp: dp_after,
                });
            }
        }

        let wave_count = self.state.wave_cursor.wave_count as usize;
        let cur_frame = self.state.frame;
        for i in 0..wave_count {
            let (enemy_local_idx, route_idx, w_count, w_interval, w_spawn, w_predelay, after_wave_idx) = {
                let w_def = &self.assets.stage.waves[i];
                (
                    w_def.enemy_local_idx,
                    w_def.route_idx,
                    w_def.count,
                    w_def.interval_frames,
                    w_def.spawn_frame,
                    w_def.pre_delay_frames,
                    w_def.after_wave_idx,
                )
            };
            let mut rt = self.state.wave_cursor.waves[i];
            if rt.done {
                continue;
            }
            if !rt.started {
                if let Some(prev_idx) = after_wave_idx {
                    let prev_rt = self.state.wave_cursor.waves[prev_idx as usize];
                    if prev_rt.done {
                        rt.started = true;
                        rt.next_spawn_frame = prev_rt.finish_frame + w_spawn + w_predelay;
                        self.state.wave_cursor.waves[i] = rt;
                    } else {
                        continue;
                    }
                } else {
                    rt.started = true;
                    rt.next_spawn_frame = w_spawn + w_predelay;
                    self.state.wave_cursor.waves[i] = rt;
                }
            }

            while !rt.done && cur_frame >= rt.next_spawn_frame {
                if self.spawn_enemy(i as u16, enemy_local_idx, route_idx) {
                    rt.spawned += 1;
                    self.state.wave_cursor.total_enemies_spawned += 1;
                    if rt.spawned >= w_count {
                        rt.done = true;
                        rt.finish_frame = cur_frame;
                    } else {
                        rt.next_spawn_frame = cur_frame + w_interval.max(1);
                    }
                } else {
                    // Arena full; retry next tick.
                    break;
                }
            }
            self.state.wave_cursor.waves[i] = rt;
        }
    }

    fn spawn_enemy(&mut self, wave_idx: u16, enemy_idx: u16, route_idx: u16) -> bool {
        let e_def = &self.assets.stage_enemies[enemy_idx as usize];
        let route = &self.assets.stage.routes[route_idx as usize];
        let (sx, sy) = route.start_world;
        let (dist, _, _) = route.query(0, sx, sy);

        let mut flags = EnemyState::FLAG_STATS_DIRTY;
        if (e_def.tags & enemy_tags::INVISIBLE) != 0 {
            flags |= EnemyState::FLAG_HIDDEN;
        }

        let mut es = EnemyState {
            enemy_idx,
            wave_idx,
            route_idx,
            checkpoint_idx: 0,
            x: sx,
            y: sy,
            dist_to_goal: dist,
            hp: e_def.max_hp,
            shield: 0.0,
            blocked_by: UnitHandle::INVALID,
            last_attacker: UnitHandle::INVALID,
            behavior_id: e_def.behavior_id,
            flags,
            ..EnemyState::default()
        };

        for eff in e_def.effects.as_slice() {
            if let CompiledEffect::Shield { amount } = *eff {
                es.shield += amount;
            }
        }
        Self::recalc_enemy_stats(&mut es, e_def);
        es.hp = es.eff.max_hp;

        let Some(handle) = self.state.enemies.alloc(es) else {
            return false;
        };

        self.events.push(SimEvent::EnemySpawned {
            frame: self.state.frame,
            handle,
            enemy_idx,
            wave_idx,
        });
        true
    }

    // -----------------------------------------------------------------------
    // P3: Blocking & Movement
    // -----------------------------------------------------------------------

    fn phase3_move_and_block(&mut self) {
        if self.state.enemies.is_empty() {
            return;
        }
        let op_mask = self.state.operators.active_mask();
        let e_mask = self.state.enemies.active_mask();
        let has_ops = !self.state.operators.is_empty();

        // Reset blocked counts before recounting.
        for oidx in op_mask {
            self.state.operators.slots[oidx].blocked_count = 0;
        }

        // 1) Validate existing blocks.
        for eidx in e_mask {
            let e = &self.state.enemies.slots[eidx];
            let e_def = &self.assets.stage_enemies[e.enemy_idx as usize];
            let blocker = e.blocked_by;
            if !blocker.is_valid() {
                continue;
            }
            let unblock = e_def.motion == MotionMode::Fly
                || (e_def.tags & enemy_tags::UNBLOCKABLE) != 0
                || match self.state.operators.get(blocker) {
                    None => true,
                    Some(op) => {
                        op.statuses.is_active(StatusKind::Sleep)
                            || op.blocked_count >= op.eff.block_cnt
                    }
                };
            if unblock {
                self.state.enemies.slots[eidx].blocked_by = UnitHandle::INVALID;
            } else {
                self.state.operators.get_mut(blocker).unwrap().blocked_count += 1;
            }
        }

        // 2) Assign newly blocked ground enemies.
        if has_ops {
            for eidx in e_mask {
                let (ex, ey, already_blocked, e_idx) = {
                    let e = &self.state.enemies.slots[eidx];
                    (e.x, e.y, e.blocked_by.is_valid(), e.enemy_idx)
                };
                if already_blocked {
                    continue;
                }
                let e_def = &self.assets.stage_enemies[e_idx as usize];
                if e_def.motion == MotionMode::Fly || (e_def.tags & enemy_tags::UNBLOCKABLE) != 0 {
                    continue;
                }

                let mut chosen = UnitHandle::INVALID;
                let mut best_seq = 0u32;
                for oidx in op_mask {
                    let op = &self.state.operators.slots[oidx];
                    if op.blocked_count >= op.eff.block_cnt
                        || op.statuses.is_active(StatusKind::Sleep)
                    {
                        continue;
                    }
                    let (ox, oy) = op.world_pos();
                    let dx = ex - ox;
                    let dy = ey - oy;
                    if dx * dx + dy * dy <= BLOCK_RADIUS * BLOCK_RADIUS && op.deploy_seq > best_seq {
                        best_seq = op.deploy_seq;
                        chosen = self.state.operators.handle_at(oidx);
                    }
                }
                if chosen.is_valid() {
                    self.state.enemies.slots[eidx].blocked_by = chosen;
                    self.state.operators.get_mut(chosen).unwrap().blocked_count += 1;
                }
            }
        }

        // 3) Advance unblocked enemies along precomputed routes (O(1) flow field queries).
        let clock_mode = self.config.clock_mode;
        let rounding = self.config.rounding_mode;
        for eidx in e_mask {
            let e = &mut self.state.enemies.slots[eidx];
            if e.reached_goal() {
                continue;
            }
            if e.blocked_by.is_valid() || e.statuses.is_immobilized() {
                e.vx = 0.0;
                e.vy = 0.0;
                continue;
            }

            let route = &self.assets.stage.routes[e.route_idx as usize];

            // Waiting checkpoint
            if e.is_waiting() {
                if e.wait_timer.tick(clock_mode) {
                    e.flags &= !EnemyState::FLAG_WAITING;
                    e.checkpoint_idx += 1;
                }
                continue;
            }

            // Handle instant checkpoints (AppearAtPos / Disappear / WaitForSeconds entry)
            while (e.checkpoint_idx as usize) < route.checkpoints.len() {
                let cp = &route.checkpoints[e.checkpoint_idx as usize];
                match cp.kind {
                    CheckpointKind::WaitForSeconds => {
                        if cp.time_sec > 0.0 {
                            e.wait_timer = SimTimer::from_seconds(cp.time_sec, clock_mode, rounding);
                            e.flags |= EnemyState::FLAG_WAITING;
                            break;
                        } else {
                            e.checkpoint_idx += 1;
                        }
                    }
                    CheckpointKind::AppearAtPos => {
                        e.x = cp.world_pos.0;
                        e.y = cp.world_pos.1;
                        e.checkpoint_idx += 1;
                    }
                    CheckpointKind::Disappear => {
                        e.checkpoint_idx += 1;
                    }
                    CheckpointKind::Move | CheckpointKind::PatrolMove => break,
                }
            }
            if e.is_waiting() {
                continue;
            }

            let mut speed = e.eff.move_speed * ENEMY_MOVE_SCALE;
            if e.statuses.is_active(StatusKind::Slow) {
                speed *= 0.2; // Arknights Slow = -80% move speed
            }
            let step_dist = speed * UNITY_DT;

            let (rem_total, dx, dy) = route.query(e.checkpoint_idx as usize, e.x, e.y);
            e.dist_to_goal = rem_total;

            if step_dist > 0.0 {
                e.vx = dx * speed;
                e.vy = dy * speed;
                e.x += dx * step_dist;
                e.y += dy * step_dist;
            }

            // Advance checkpoint if close to current checkpoint center.
            if let Some(cp) = route.checkpoints.get(e.checkpoint_idx as usize) {
                let cdx = cp.world_pos.0 - e.x;
                let cdy = cp.world_pos.1 - e.y;
                if cdx * cdx + cdy * cdy <= CHECKPOINT_RADIUS * CHECKPOINT_RADIUS {
                    e.checkpoint_idx += 1;
                }
            }

            // Check arrival at blue box.
            if (e.checkpoint_idx as usize) >= route.checkpoints.len() {
                let gdx = route.end_world.0 - e.x;
                let gdy = route.end_world.1 - e.y;
                if gdx * gdx + gdy * gdy <= GOAL_RADIUS * GOAL_RADIUS
                    || (e.checkpoint_idx as usize) >= route.checkpoints.len()
                {
                    e.flags |= EnemyState::FLAG_REACHED_GOAL;
                    e.dist_to_goal = 0.0;
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // P4: Buffs, CC, Skill Timers, SP, Redeploy CD, Behavior on_tick
    // -----------------------------------------------------------------------

    fn phase4_buffs_cc_sp(&mut self) {
        let clock_mode = self.config.clock_mode;

        // Tick redeploy cooldowns.
        for s_idx in 0..self.state.squad_len as usize {
            let slot = &mut self.state.squad[s_idx];
            if !slot.active && slot.redeploy_left > 0 {
                slot.redeploy_left -= 1;
            }
        }

        // Clear per-frame stealth reveal flags BEFORE operator on_tick hooks (e.g. SilverAsh S3).
        if !self.state.enemies.is_empty() {
            for eidx in self.state.enemies.active_mask() {
                self.state.enemies.slots[eidx].flags &= !EnemyState::FLAG_REVEALED;
            }
        }

        // Operators
        if !self.state.operators.is_empty() {
        let op_mask = self.state.operators.active_mask();

        for oidx in op_mask {
            let oh = self.state.operators.handle_at(oidx);
            if !self.state.operators.is_alive(oh) {
                continue;
            }
            let (squad_idx, op_idx, skill_slot, op_bid, sk_bid, skill_ended, auto_trigger, periodic_dp, periodic_heal, periodic_sp) = {
                let op = self.state.operators.get_mut(oh).unwrap();
                let op_data = &self.assets.squad_ops[op.op_idx as usize];

                // Tick buffs
                let mut i = 0;
                while i < op.buff_len as usize {
                    if op.buffs[i].ticks_left > 0 {
                        op.buffs[i].ticks_left -= 1;
                        if op.buffs[i].ticks_left == 0 {
                            op.buff_len -= 1;
                            op.buffs[i] = op.buffs[op.buff_len as usize];
                            op.stats_dirty = true;
                            continue;
                        }
                    }
                    i += 1;
                }

                if op.statuses.tick() {
                    op.stats_dirty = true;
                }

                let mut skill_ended = false;
                let mut p_dp = 0i32;
                let mut p_heal: Option<(f32, f32)> = None;
                let mut p_sp = 0.0_f32;

                if op.skill_active {
                    if let Some(sk) = op_data.skills.get(op.skill_slot as usize) {
                        for eff in sk.effects.as_slice() {
                            match *eff {
                                CompiledEffect::DpGain { amount, interval_ticks } if interval_ticks > 0 => {
                                    op.periodic_timer += 1;
                                    if op.periodic_timer >= interval_ticks {
                                        op.periodic_timer = 0;
                                        p_dp += (amount * 1000.0).round() as i32;
                                    }
                                }
                                CompiledEffect::PeriodicHeal { amount, interval_ticks, aoe_radius } => {
                                    op.periodic_timer += 1;
                                    if op.periodic_timer >= interval_ticks {
                                        op.periodic_timer = 0;
                                        p_heal = Some((amount, aoe_radius));
                                    }
                                }
                                CompiledEffect::SpGain { amount, interval_ticks } if interval_ticks > 0 => {
                                    op.sp_periodic_timer += 1;
                                    if op.sp_periodic_timer >= interval_ticks {
                                        op.sp_periodic_timer = 0;
                                        p_sp += amount;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }

                    if op.skill_timer.tick(clock_mode) {
                        op.skill_active = false;
                        op.stats_dirty = true;
                        skill_ended = true;
                    }
                } else if let Some(sk) = op_data.skills.get(op.skill_slot as usize) {
                    if sk.sp_type == SpType::Auto && !op.skill_ready && sk.sp_cost > 0.0 {
                        op.sp += UNITY_DT;
                        if op.sp >= sk.sp_cost {
                            op.sp = sk.sp_cost;
                            op.skill_ready = true;
                            self.events.push(SimEvent::SpFull {
                                frame: self.state.frame,
                                squad_idx: op.squad_idx,
                            });
                        }
                    }
                }

                let auto_trig = op.skill_ready
                    && !op.skill_active
                    && !op.statuses.is_hard_cc()
                    && op_data
                        .skills
                        .get(op.skill_slot as usize)
                        .map(|s| s.trigger == SkillTrigger::Auto)
                        .unwrap_or(false);

                (
                    op.squad_idx,
                    op.op_idx,
                    op.skill_slot,
                    op.behavior_id,
                    op.skill_behavior_id,
                    skill_ended,
                    auto_trig,
                    p_dp,
                    p_heal,
                    p_sp,
                )
            };

            if periodic_dp != 0 {
                self.state.dp_milli =
                    (self.state.dp_milli + periodic_dp).min(self.assets.max_dp_milli);
                self.events.push(SimEvent::DpChanged {
                    frame: self.state.frame,
                    dp: self.state.dp(),
                });
            }
            if periodic_sp > 0.0 {
                if let Some(op) = self.state.operators.get_mut(oh) {
                    let op_data = &self.assets.squad_ops[op_idx as usize];
                    if let Some(sk) = op_data.skills.get(skill_slot as usize) {
                        op.sp = (op.sp + periodic_sp).min(sk.sp_cost);
                    }
                }
            }
            if let Some((heal_amt, aoe)) = periodic_heal {
                let (ox, oy) = self.state.operators.get(oh).unwrap().world_pos();
                for other_idx in op_mask {
                    let other_h = self.state.operators.handle_at(other_idx);
                    if let Some(other) = self.state.operators.get_mut(other_h) {
                        let (tx, ty) = other.world_pos();
                        let d2 = (tx - ox) * (tx - ox) + (ty - oy) * (ty - oy);
                        if other_h == oh || (aoe > 0.0 && d2 <= aoe * aoe) {
                            let new_hp = (other.hp + heal_amt).min(other.eff.max_hp);
                            other.hp = new_hp;
                        }
                    }
                }
            }

            if skill_ended {
                self.events.push(SimEvent::SkillEnded {
                    frame: self.state.frame,
                    squad_idx,
                });
                for bid in [op_bid, sk_bid] {
                    if !bid.is_none() {
                        let mut ctx = BehaviorContext {
                            state: &mut self.state,
                            stage: &self.assets.stage,
                            squad_ops: &self.assets.squad_ops,
                            stage_enemies: &self.assets.stage_enemies,
                            self_unit: BehaviorUnit::Operator(oh),
                            events: &mut self.events,
                        };
                        self.dispatcher.on_skill_end(bid, &mut ctx);
                    }
                }
            }

            if auto_trigger {
                self.try_activate_skill(squad_idx);
            }

            // Behavior on_tick
            if !op_bid.is_none() {
                let mut ctx = BehaviorContext {
                    state: &mut self.state,
                    stage: &self.assets.stage,
                    squad_ops: &self.assets.squad_ops,
                    stage_enemies: &self.assets.stage_enemies,
                    self_unit: BehaviorUnit::Operator(oh),
                    events: &mut self.events,
                };
                self.dispatcher.on_tick(op_bid, &mut ctx);
            }
            let still_skill_active = self
                .state
                .operators
                .get(oh)
                .map(|o| o.skill_active)
                .unwrap_or(false);
            if still_skill_active && !sk_bid.is_none() && sk_bid != op_bid {
                let mut ctx = BehaviorContext {
                    state: &mut self.state,
                    stage: &self.assets.stage,
                    squad_ops: &self.assets.squad_ops,
                    stage_enemies: &self.assets.stage_enemies,
                    self_unit: BehaviorUnit::Operator(oh),
                    events: &mut self.events,
                };
                self.dispatcher.on_tick(sk_bid, &mut ctx);
            }

            if let Some(op) = self.state.operators.get_mut(oh) {
                if op.stats_dirty {
                    let op_data = &self.assets.squad_ops[op.op_idx as usize];
                    Self::recalc_operator_stats(op, op_data);
                }
            }
        }
        }

        // Enemies
        if self.state.enemies.is_empty() {
            return;
        }
        for eidx in self.state.enemies.active_mask() {
            let eh = self.state.enemies.handle_at(eidx);
            let e_bid = {
                let e = self.state.enemies.get_mut(eh).unwrap();
                if e.invuln_ticks > 0 {
                    e.invuln_ticks -= 1;
                }
                let mut i = 0;
                while i < e.buff_len as usize {
                    if e.buffs[i].ticks_left > 0 {
                        e.buffs[i].ticks_left -= 1;
                        if e.buffs[i].ticks_left == 0 {
                            e.buff_len -= 1;
                            e.buffs[i] = e.buffs[e.buff_len as usize];
                            e.set_stats_dirty(true);
                            continue;
                        }
                    }
                    i += 1;
                }
                if e.statuses.tick() {
                    e.set_stats_dirty(true);
                }
                e.behavior_id
            };

            if !e_bid.is_none() {
                let mut ctx = BehaviorContext {
                    state: &mut self.state,
                    stage: &self.assets.stage,
                    squad_ops: &self.assets.squad_ops,
                    stage_enemies: &self.assets.stage_enemies,
                    self_unit: BehaviorUnit::Enemy(eh),
                    events: &mut self.events,
                };
                self.dispatcher.on_tick(e_bid, &mut ctx);
            }

            if let Some(e) = self.state.enemies.get_mut(eh) {
                if e.stats_dirty() {
                    let e_def = &self.assets.stage_enemies[e.enemy_idx as usize];
                    Self::recalc_enemy_stats(e, e_def);
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // P5: Targeting & 3-Phase Attack FSM
    // -----------------------------------------------------------------------

    fn phase5_targeting_and_attack(&mut self, pending_hits: &mut Vec<PendingHit>) {
        if self.state.operators.is_empty() {
            return;
        }
        let rounding = self.config.rounding_mode;

        let op_mask = self.state.operators.active_mask();
        let e_mask = self.state.enemies.active_mask();

        // --- Operators ---
        for oidx in op_mask {
            let oh = self.state.operators.handle_at(oidx);
            let (op_idx, skill_slot, skill_active, dir, ox, oy, eff, hard_cc, cur_phase, cur_target, cur_cd, cur_wu, cur_bs, op_bid, sk_bid) = {
                let o = self.state.operators.get_mut(oh).unwrap();
                o.attack.cooldown_left = o.attack.cooldown_left.saturating_sub(1);
                (
                    o.op_idx,
                    o.skill_slot,
                    o.skill_active,
                    o.dir,
                    o.x as i32,
                    o.y as i32,
                    o.eff,
                    o.statuses.is_hard_cc(),
                    o.attack.phase,
                    o.attack.target,
                    o.attack.cooldown_left,
                    o.attack.windup_left,
                    o.attack.backswing_left,
                    o.behavior_id,
                    o.skill_behavior_id,
                )
            };

            let op_data = &self.assets.squad_ops[op_idx as usize];
            if eff.stop_attack() {
                let o = self.state.operators.get_mut(oh).unwrap();
                o.attack.phase = AttackPhase::Idle;
                o.attack.target = UnitHandle::INVALID;
                continue;
            }

            if hard_cc {
                if cur_phase == AttackPhase::Windup {
                    let o = self.state.operators.get_mut(oh).unwrap();
                    o.attack.phase = AttackPhase::Idle;
                    o.attack.target = UnitHandle::INVALID;
                    o.attack.windup_left = 0;
                    self.events.push(SimEvent::AttackInterrupted {
                        frame: self.state.frame,
                        is_operator: true,
                        handle: oh,
                    });
                }
                continue;
            }

            let active_range: &CompiledRange = if skill_active && eff.use_skill_range() {
                op_data
                    .skills
                    .get(skill_slot as usize)
                    .and_then(|s| s.range_override.as_ref())
                    .unwrap_or(&op_data.range)
            } else {
                &op_data.range
            };

            let aspd_eff = if self.state.operators.get(oh).unwrap().statuses.is_active(StatusKind::Cold) {
                (eff.aspd - 30.0).max(20.0)
            } else {
                eff.aspd
            };

            let is_heal = eff.damage_type == DamageType::Heal;

            match cur_phase {
                AttackPhase::Windup => {
                    let valid_target = if is_heal {
                        self.state.operators.is_alive(cur_target)
                    } else {
                        self.is_enemy_targetable_in_range(cur_target, oh, ox, oy, dir, active_range, op_data)
                    };
                    if !valid_target {
                        let o = self.state.operators.get_mut(oh).unwrap();
                        o.attack.phase = AttackPhase::Idle;
                        o.attack.target = UnitHandle::INVALID;
                        o.attack.windup_left = 0;
                        continue;
                    }

                    let new_wu = cur_wu.saturating_sub(1);
                    if new_wu == 0 {
                        let total_anim =
                            calc_total_anim_frames(op_data.total_frames, aspd_eff, rounding);
                        let wu_frames =
                            calc_windup_frames(op_data.windup_frames, aspd_eff, rounding);
                        let bs = total_anim.saturating_sub(wu_frames) as u16;

                        // Fire attack (attack SP gain on release frame, Section 4.4)
                        {
                            let o = self.state.operators.get_mut(oh).unwrap();
                            o.attack.phase = AttackPhase::Backswing;
                            o.attack.backswing_left = bs;
                            o.attack.windup_left = 0;

                            if !o.skill_active {
                                if let Some(sk) = op_data.skills.get(o.skill_slot as usize) {
                                    if sk.sp_type == SpType::Attack && !sk.sp_cost.is_nan() && !o.skill_ready && sk.sp_cost > 0.0 {
                                        o.sp += 1.0;
                                        if o.sp >= sk.sp_cost {
                                            o.sp = sk.sp_cost;
                                            o.skill_ready = true;
                                            self.events.push(SimEvent::SpFull {
                                                frame: self.state.frame,
                                                squad_idx: o.squad_idx,
                                            });
                                        }
                                    }
                                }
                            }
                        }

                        let hit_bid = if skill_active && !sk_bid.is_none() { sk_bid } else { op_bid };

                        if is_heal {
                            if pending_hits.len() < MAX_PENDING_HITS {
                                let (tx, ty) = self
                                    .state
                                    .operators
                                    .get(cur_target)
                                    .map(|t| t.world_pos())
                                    .unwrap_or((ox as f32 + 0.5, oy as f32 + 0.5));
                                pending_hits.push(PendingHit {
                                    source: oh,
                                    target: cur_target,
                                    from_operator: true,
                                    damage_type: DamageType::Heal,
                                    atk: eff.atk,
                                    atk_scale: eff.atk_scale,
                                    behavior_id: hit_bid,
                                    tx,
                                    ty,
                                    ..PendingHit::default()
                                });
                            }
                        } else {
                            let mut targets = [UnitHandle::INVALID; 8];
                            let max_t = if eff.block_all_target() {
                                8
                            } else {
                                (eff.multi_target as usize).clamp(1, 8)
                            };
                            targets[0] = cur_target;
                            let mut t_count = 1usize;
                            if max_t > 1 {
                                t_count = self.collect_operator_targets(
                                    oh,
                                    ox,
                                    oy,
                                    dir,
                                    active_range,
                                    op_data,
                                    max_t,
                                    eff.block_all_target(),
                                    &mut targets,
                                );
                            }

                            let proj_speed = op_data.projectile_speed;
                            let (fragile_v, fragile_t, status_k, status_t) =
                                self.roll_operator_on_hit(op_idx, skill_slot, skill_active);

                            let (src_x, src_y) = tile_to_world(ox, oy);
                            for &th in &targets[..t_count] {
                                let (tx, ty) = match self.state.enemies.get(th) {
                                    Some(e) => (e.x, e.y),
                                    None => continue,
                                };
                                if proj_speed > 0.0 {
                                    self.state.projectiles.alloc(ProjectileState {
                                        source: oh,
                                        target: th,
                                        x: src_x,
                                        y: src_y,
                                        tx,
                                        ty,
                                        speed: proj_speed,
                                        atk: eff.atk,
                                        atk_scale: eff.atk_scale,
                                        splash_radius: eff.splash_radius,
                                        flat_def_ignore: eff.flat_def_ignore,
                                        pct_def_ignore: eff.pct_def_ignore,
                                        flat_res_ignore: eff.flat_res_ignore,
                                        pct_res_ignore: eff.pct_res_ignore,
                                        dmg_amp: eff.dmg_amp,
                                        on_hit_fragile: fragile_v,
                                        on_hit_fragile_ticks: fragile_t,
                                        on_hit_status: status_k,
                                        on_hit_status_ticks: status_t,
                                        from_operator: true,
                                        damage_type: eff.damage_type,
                                        behavior_id: hit_bid,
                                    });
                                } else if pending_hits.len() < MAX_PENDING_HITS {
                                    pending_hits.push(PendingHit {
                                        source: oh,
                                        target: th,
                                        from_operator: true,
                                        damage_type: eff.damage_type,
                                        atk: eff.atk,
                                        atk_scale: eff.atk_scale,
                                        splash_radius: eff.splash_radius,
                                        flat_def_ignore: eff.flat_def_ignore,
                                        pct_def_ignore: eff.pct_def_ignore,
                                        flat_res_ignore: eff.flat_res_ignore,
                                        pct_res_ignore: eff.pct_res_ignore,
                                        dmg_amp: eff.dmg_amp,
                                        on_hit_fragile: fragile_v,
                                        on_hit_fragile_ticks: fragile_t,
                                        on_hit_status: status_k,
                                        on_hit_status_ticks: status_t,
                                        behavior_id: hit_bid,
                                        tx,
                                        ty,
                                    });
                                }
                            }
                        }
                    } else {
                        self.state.operators.get_mut(oh).unwrap().attack.windup_left = new_wu;
                    }
                }
                AttackPhase::Idle | AttackPhase::Backswing => {
                    let new_bs = cur_bs.saturating_sub(1);
                    if cur_phase == AttackPhase::Backswing {
                        let o = self.state.operators.get_mut(oh).unwrap();
                        o.attack.backswing_left = new_bs;
                    }
                    // Can initiate (or interrupt backswing!) as soon as cooldown == 0 and target exists.
                    if cur_cd == 0 {
                        let found = if is_heal {
                            self.find_heal_target(ox, oy, dir, active_range)
                        } else {
                            let mut buf = [UnitHandle::INVALID; 8];
                            let n = self.collect_operator_targets(
                                oh,
                                ox,
                                oy,
                                dir,
                                active_range,
                                op_data,
                                1,
                                false,
                                &mut buf,
                            );
                            if n > 0 { buf[0] } else { UnitHandle::INVALID }
                        };

                        if found.is_valid() {
                            let n_atk = calc_attack_interval_frames(
                                op_data.base_interval,
                                eff.interval_delta,
                                aspd_eff,
                                rounding,
                            ) as u16;
                            let n_wu =
                                calc_windup_frames(op_data.windup_frames, aspd_eff, rounding) as u16;
                            let o = self.state.operators.get_mut(oh).unwrap();
                            o.attack.phase = AttackPhase::Windup;
                            o.attack.target = found;
                            o.attack.cooldown_left = n_atk;
                            o.attack.windup_left = n_wu;
                            o.attack.backswing_left = 0;

                            if !op_bid.is_none() {
                                let mut ctx = BehaviorContext {
                                    state: &mut self.state,
                                    stage: &self.assets.stage,
                                    squad_ops: &self.assets.squad_ops,
                                    stage_enemies: &self.assets.stage_enemies,
                                    self_unit: BehaviorUnit::Operator(oh),
                                    events: &mut self.events,
                                };
                                self.dispatcher.on_attack_start(op_bid, &mut ctx, found);
                            }
                        } else if cur_phase == AttackPhase::Backswing && new_bs == 0 {
                            self.state.operators.get_mut(oh).unwrap().attack.phase = AttackPhase::Idle;
                        }
                    } else if cur_phase == AttackPhase::Backswing && new_bs == 0 {
                        self.state.operators.get_mut(oh).unwrap().attack.phase = AttackPhase::Idle;
                    }
                }
            }
        }

        // --- Enemies ---
        for eidx in e_mask {
            let eh = self.state.enemies.handle_at(eidx);
            let (enemy_idx, ex, ey, eff, hard_cc, blocked_by, cur_phase, cur_target, cur_cd, cur_wu, cur_bs, e_bid, reached) = {
                let e = self.state.enemies.get_mut(eh).unwrap();
                e.attack.cooldown_left = e.attack.cooldown_left.saturating_sub(1);
                (
                    e.enemy_idx,
                    e.x,
                    e.y,
                    e.eff,
                    e.statuses.is_hard_cc(),
                    e.blocked_by,
                    e.attack.phase,
                    e.attack.target,
                    e.attack.cooldown_left,
                    e.attack.windup_left,
                    e.attack.backswing_left,
                    e.behavior_id,
                    e.reached_goal(),
                )
            };

            if reached || eff.stop_attack() || eff.atk <= 0.0 {
                continue;
            }
            let e_def = &self.assets.stage_enemies[enemy_idx as usize];
            if !blocked_by.is_valid() && e_def.range_radius <= 0.0 {
                // Melee unblocked enemy cannot attack.
                if cur_phase == AttackPhase::Windup {
                    let e = self.state.enemies.get_mut(eh).unwrap();
                    e.attack.phase = AttackPhase::Idle;
                    e.attack.target = UnitHandle::INVALID;
                }
                continue;
            }

            if hard_cc {
                if cur_phase == AttackPhase::Windup {
                    let e = self.state.enemies.get_mut(eh).unwrap();
                    e.attack.phase = AttackPhase::Idle;
                    e.attack.target = UnitHandle::INVALID;
                    e.attack.windup_left = 0;
                    self.events.push(SimEvent::AttackInterrupted {
                        frame: self.state.frame,
                        is_operator: false,
                        handle: eh,
                    });
                }
                continue;
            }

            let aspd_eff = if self.state.enemies.get(eh).unwrap().statuses.is_active(StatusKind::Cold) {
                (eff.aspd - 30.0).max(20.0)
            } else {
                eff.aspd
            };

            match cur_phase {
                AttackPhase::Windup => {
                    if !self.state.operators.is_alive(cur_target) {
                        let e = self.state.enemies.get_mut(eh).unwrap();
                        e.attack.phase = AttackPhase::Idle;
                        e.attack.target = UnitHandle::INVALID;
                        e.attack.windup_left = 0;
                        continue;
                    }
                    let new_wu = cur_wu.saturating_sub(1);
                    if new_wu == 0 {
                        let total_anim =
                            calc_total_anim_frames(e_def.total_frames, aspd_eff, rounding);
                        let wu_frames =
                            calc_windup_frames(e_def.windup_frames, aspd_eff, rounding);
                        let e = self.state.enemies.get_mut(eh).unwrap();
                        e.attack.phase = AttackPhase::Backswing;
                        e.attack.backswing_left = total_anim.saturating_sub(wu_frames) as u16;
                        e.attack.windup_left = 0;

                        let (tx, ty) = self.state.operators.get(cur_target).unwrap().world_pos();
                        if e_def.projectile_speed > 0.0 {
                            self.state.projectiles.alloc(ProjectileState {
                                source: eh,
                                target: cur_target,
                                x: ex,
                                y: ey,
                                tx,
                                ty,
                                speed: e_def.projectile_speed,
                                atk: eff.atk,
                                atk_scale: eff.atk_scale,
                                splash_radius: eff.splash_radius,
                                flat_def_ignore: eff.flat_def_ignore,
                                pct_def_ignore: eff.pct_def_ignore,
                                flat_res_ignore: eff.flat_res_ignore,
                                pct_res_ignore: eff.pct_res_ignore,
                                dmg_amp: eff.dmg_amp,
                                on_hit_status: 0xFF,
                                from_operator: false,
                                damage_type: eff.damage_type,
                                behavior_id: e_bid,
                                ..ProjectileState::default()
                            });
                        } else if pending_hits.len() < MAX_PENDING_HITS {
                            pending_hits.push(PendingHit {
                                source: eh,
                                target: cur_target,
                                from_operator: false,
                                damage_type: eff.damage_type,
                                atk: eff.atk,
                                atk_scale: eff.atk_scale,
                                splash_radius: eff.splash_radius,
                                flat_def_ignore: eff.flat_def_ignore,
                                pct_def_ignore: eff.pct_def_ignore,
                                flat_res_ignore: eff.flat_res_ignore,
                                pct_res_ignore: eff.pct_res_ignore,
                                dmg_amp: eff.dmg_amp,
                                behavior_id: e_bid,
                                tx,
                                ty,
                                ..PendingHit::default()
                            });
                        }
                    } else {
                        self.state.enemies.get_mut(eh).unwrap().attack.windup_left = new_wu;
                    }
                }
                AttackPhase::Idle | AttackPhase::Backswing => {
                    let new_bs = cur_bs.saturating_sub(1);
                    if cur_phase == AttackPhase::Backswing {
                        self.state.enemies.get_mut(eh).unwrap().attack.backswing_left = new_bs;
                    }
                    if cur_cd == 0 {
                        let target = if blocked_by.is_valid() {
                            blocked_by
                        } else {
                            self.find_enemy_target(ex, ey, e_def.range_radius)
                        };
                        if target.is_valid() {
                            let n_atk = calc_attack_interval_frames(
                                e_def.base_interval,
                                eff.interval_delta,
                                aspd_eff,
                                rounding,
                            ) as u16;
                            let n_wu =
                                calc_windup_frames(e_def.windup_frames, aspd_eff, rounding) as u16;
                            let e = self.state.enemies.get_mut(eh).unwrap();
                            e.attack.phase = AttackPhase::Windup;
                            e.attack.target = target;
                            e.attack.cooldown_left = n_atk;
                            e.attack.windup_left = n_wu;
                            e.attack.backswing_left = 0;
                        } else if cur_phase == AttackPhase::Backswing && new_bs == 0 {
                            self.state.enemies.get_mut(eh).unwrap().attack.phase = AttackPhase::Idle;
                        }
                    } else if cur_phase == AttackPhase::Backswing && new_bs == 0 {
                        self.state.enemies.get_mut(eh).unwrap().attack.phase = AttackPhase::Idle;
                    }
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // P6: Projectiles & Damage/Heal Settlement
    // -----------------------------------------------------------------------

    fn phase6_projectiles_and_damage(&mut self, instant_hits: &[PendingHit]) {
        // 1) Settle instant hits from P5.
        for hit in instant_hits {
            self.settle_hit(hit);
        }

        // 2) Advance active projectiles.
        if self.state.projectiles.is_empty() {
            return;
        }
        for pidx in self.state.projectiles.active_mask() {
            let ph = self.state.projectiles.handle_at(pidx);
            let mut p = *self.state.projectiles.get(ph).unwrap();
            // Homing update while target is alive.
            if p.from_operator {
                if let Some(e) = self.state.enemies.get(p.target) {
                    p.tx = e.x;
                    p.ty = e.y;
                }
            } else if let Some(o) = self.state.operators.get(p.target) {
                let (ox, oy) = o.world_pos();
                p.tx = ox;
                p.ty = oy;
            }

            let dx = p.tx - p.x;
            let dy = p.ty - p.y;
            let dist = (dx * dx + dy * dy).sqrt();
            let step = p.speed * UNITY_DT;

            if dist <= step + 0.05 {
                let hit = PendingHit {
                    source: p.source,
                    target: p.target,
                    from_operator: p.from_operator,
                    damage_type: p.damage_type,
                    atk: p.atk,
                    atk_scale: p.atk_scale,
                    splash_radius: p.splash_radius,
                    flat_def_ignore: p.flat_def_ignore,
                    pct_def_ignore: p.pct_def_ignore,
                    flat_res_ignore: p.flat_res_ignore,
                    pct_res_ignore: p.pct_res_ignore,
                    dmg_amp: p.dmg_amp,
                    on_hit_fragile: p.on_hit_fragile,
                    on_hit_fragile_ticks: p.on_hit_fragile_ticks,
                    on_hit_status: p.on_hit_status,
                    on_hit_status_ticks: p.on_hit_status_ticks,
                    behavior_id: p.behavior_id,
                    tx: p.tx,
                    ty: p.ty,
                };
                self.settle_hit(&hit);
                self.state.projectiles.free(ph);
            } else {
                let inv = 1.0 / dist;
                p.x += dx * inv * step;
                p.y += dy * inv * step;
                *self.state.projectiles.get_mut(ph).unwrap() = p;
            }
        }
    }

    fn settle_hit(&mut self, hit: &PendingHit) {
        if hit.damage_type == DamageType::Heal {
            if let Some(op) = self.state.operators.get_mut(hit.target) {
                let amount = (hit.atk * hit.atk_scale).max(0.0);
                op.hp = (op.hp + amount).min(op.eff.max_hp);
                self.events.push(SimEvent::Heal {
                    frame: self.state.frame,
                    target: hit.target,
                    amount,
                    hp_after: op.hp,
                });
            }
            return;
        }

        if hit.from_operator {
            if hit.splash_radius > 0.0 {
                let r2 = hit.splash_radius * hit.splash_radius;
                for eidx in self.state.enemies.active_mask() {
                    let eh = self.state.enemies.handle_at(eidx);
                    let in_splash = match self.state.enemies.get(eh) {
                        Some(e) => {
                            let dx = e.x - hit.tx;
                            let dy = e.y - hit.ty;
                            eh == hit.target || dx * dx + dy * dy <= r2
                        }
                        None => false,
                    };
                    if in_splash {
                        self.apply_damage_to_enemy(hit, eh);
                    }
                }
            } else if self.state.enemies.is_alive(hit.target) {
                self.apply_damage_to_enemy(hit, hit.target);
            }

            if !hit.behavior_id.is_none() && self.state.operators.is_alive(hit.source) {
                let mut ctx = BehaviorContext {
                    state: &mut self.state,
                    stage: &self.assets.stage,
                    squad_ops: &self.assets.squad_ops,
                    stage_enemies: &self.assets.stage_enemies,
                    self_unit: BehaviorUnit::Operator(hit.source),
                    events: &mut self.events,
                };
                self.dispatcher.on_attack_hit(hit.behavior_id, &mut ctx, hit.target);
            }
        } else if self.state.operators.is_alive(hit.target) {
            self.apply_damage_to_operator(hit, hit.target);
        }
    }

    fn apply_damage_to_enemy(&mut self, hit: &PendingHit, enemy_handle: UnitHandle) {
        let Some(e) = self.state.enemies.get_mut(enemy_handle) else {
            return;
        };
        if e.invuln_ticks > 0 {
            return;
        }
        let e_def = &self.assets.stage_enemies[e.enemy_idx as usize];
        if (e_def.tags & enemy_tags::INVULNERABLE) != 0 {
            return;
        }

        let dmg = compute_damage(&DamageParams {
            damage_type: hit.damage_type,
            atk: hit.atk,
            atk_scale: hit.atk_scale,
            target_def: e.eff.def,
            target_res: e.eff.res,
            flat_def_ignore: hit.flat_def_ignore,
            pct_def_ignore: hit.pct_def_ignore,
            flat_res_ignore: hit.flat_res_ignore,
            pct_res_ignore: hit.pct_res_ignore,
            target_fragile: e.statuses.active_fragile(),
            dmg_amp: hit.dmg_amp,
            target_sanctuary: e.eff.sanctuary,
        });

        let mut rem = dmg;
        if e.shield > 0.0 {
            let absorb = e.shield.min(rem);
            e.shield -= absorb;
            rem -= absorb;
        }
        e.hp -= rem;
        e.last_attacker = hit.source;

        if hit.on_hit_fragile > 0.0 && hit.on_hit_fragile_ticks > 0 {
            e.statuses.apply_fragile(hit.on_hit_fragile, hit.on_hit_fragile_ticks);
        }
        if hit.on_hit_status != 0xFF && hit.on_hit_status_ticks > 0 {
            let kind = status_from_u8(hit.on_hit_status);
            let immune = match kind {
                StatusKind::Stun => (e_def.tags & enemy_tags::STUN_IMMUNE) != 0,
                StatusKind::Freeze => (e_def.tags & enemy_tags::FREEZE_IMMUNE) != 0,
                StatusKind::Silence => (e_def.tags & enemy_tags::SILENCE_IMMUNE) != 0,
                StatusKind::Bind => (e_def.tags & enemy_tags::BIND_IMMUNE) != 0,
                _ => false,
            };
            if !immune {
                e.statuses.apply(kind, hit.on_hit_status_ticks);
            }
        }

        let hp_after = e.hp;
        let e_bid = e.behavior_id;

        self.events.push(SimEvent::Damage {
            frame: self.state.frame,
            source_is_operator: true,
            target_is_operator: false,
            target: enemy_handle,
            damage_type: hit.damage_type,
            amount: dmg,
            hp_after,
        });

        if !e_bid.is_none() {
            let mut ctx = BehaviorContext {
                state: &mut self.state,
                stage: &self.assets.stage,
                squad_ops: &self.assets.squad_ops,
                stage_enemies: &self.assets.stage_enemies,
                self_unit: BehaviorUnit::Enemy(enemy_handle),
                events: &mut self.events,
            };
            self.dispatcher.on_damaged(e_bid, &mut ctx, dmg);
        }
    }

    fn apply_damage_to_operator(&mut self, hit: &PendingHit, op_handle: UnitHandle) {
        let Some(op) = self.state.operators.get_mut(op_handle) else {
            return;
        };
        let dmg = compute_damage(&DamageParams {
            damage_type: hit.damage_type,
            atk: hit.atk,
            atk_scale: hit.atk_scale,
            target_def: op.eff.def,
            target_res: op.eff.res,
            flat_def_ignore: hit.flat_def_ignore,
            pct_def_ignore: hit.pct_def_ignore,
            flat_res_ignore: hit.flat_res_ignore,
            pct_res_ignore: hit.pct_res_ignore,
            target_fragile: op.statuses.active_fragile(),
            dmg_amp: hit.dmg_amp,
            target_sanctuary: op.eff.sanctuary,
        });

        let mut rem = dmg;
        if op.shield > 0.0 {
            let absorb = op.shield.min(rem);
            op.shield -= absorb;
            rem -= absorb;
        }
        op.hp -= rem;

        // Defensive SP gain strictly on damage settlement frame (Section 4.4).
        let op_data = &self.assets.squad_ops[op.op_idx as usize];
        if !op.skill_active {
            if let Some(sk) = op_data.skills.get(op.skill_slot as usize) {
                if sk.sp_type == SpType::Defensive && !op.skill_ready && sk.sp_cost > 0.0 {
                    op.sp += 1.0;
                    if op.sp >= sk.sp_cost {
                        op.sp = sk.sp_cost;
                        op.skill_ready = true;
                        self.events.push(SimEvent::SpFull {
                            frame: self.state.frame,
                            squad_idx: op.squad_idx,
                        });
                    }
                }
            }
        }

        let hp_after = op.hp;
        let op_bid = op.behavior_id;

        self.events.push(SimEvent::Damage {
            frame: self.state.frame,
            source_is_operator: false,
            target_is_operator: true,
            target: op_handle,
            damage_type: hit.damage_type,
            amount: dmg,
            hp_after,
        });

        if !op_bid.is_none() {
            let mut ctx = BehaviorContext {
                state: &mut self.state,
                stage: &self.assets.stage,
                squad_ops: &self.assets.squad_ops,
                stage_enemies: &self.assets.stage_enemies,
                self_unit: BehaviorUnit::Operator(op_handle),
                events: &mut self.events,
            };
            self.dispatcher.on_damaged(op_bid, &mut ctx, dmg);
        }
    }

    // -----------------------------------------------------------------------
    // P7: Death, Leak, Cleanup & Victory/Defeat
    // -----------------------------------------------------------------------

    fn phase7_death_leak_cleanup(&mut self) {
        // Enemies dead or leaked
        if !self.state.enemies.is_empty() {
        for eidx in self.state.enemies.active_mask() {
            let eh = self.state.enemies.handle_at(eidx);
            let (hp, reached, enemy_idx, blocker, attacker, e_bid) = {
                let e = self.state.enemies.get(eh).unwrap();
                (e.hp, e.reached_goal(), e.enemy_idx, e.blocked_by, e.last_attacker, e.behavior_id)
            };

            if hp <= 0.0 {
                let survived = if !e_bid.is_none() {
                    let mut ctx = BehaviorContext {
                        state: &mut self.state,
                        stage: &self.assets.stage,
                        squad_ops: &self.assets.squad_ops,
                        stage_enemies: &self.assets.stage_enemies,
                        self_unit: BehaviorUnit::Enemy(eh),
                        events: &mut self.events,
                    };
                    self.dispatcher.on_lethal(e_bid, &mut ctx)
                } else {
                    false
                };
                if survived {
                    continue;
                }

                if blocker.is_valid() {
                    if let Some(o) = self.state.operators.get_mut(blocker) {
                        o.blocked_count = o.blocked_count.saturating_sub(1);
                    }
                }
                if attacker.is_valid() {
                    let a_bid = self.state.operators.get(attacker).map(|o| o.behavior_id).unwrap_or(BehaviorId::NONE);
                    if !a_bid.is_none() {
                        let mut ctx = BehaviorContext {
                            state: &mut self.state,
                            stage: &self.assets.stage,
                            squad_ops: &self.assets.squad_ops,
                            stage_enemies: &self.assets.stage_enemies,
                            self_unit: BehaviorUnit::Operator(attacker),
                            events: &mut self.events,
                        };
                        self.dispatcher.on_kill(a_bid, &mut ctx, eh);
                    }
                }
                if !e_bid.is_none() {
                    let mut ctx = BehaviorContext {
                        state: &mut self.state,
                        stage: &self.assets.stage,
                        squad_ops: &self.assets.squad_ops,
                        stage_enemies: &self.assets.stage_enemies,
                        self_unit: BehaviorUnit::Enemy(eh),
                        events: &mut self.events,
                    };
                    self.dispatcher.on_death(e_bid, &mut ctx);
                }

                self.state.kill_count += 1;
                self.state.enemies.free(eh);
                self.events.push(SimEvent::EnemyKilled {
                    frame: self.state.frame,
                    handle: eh,
                    enemy_idx,
                    kill_count: self.state.kill_count,
                });
            } else if reached {
                if blocker.is_valid() {
                    if let Some(o) = self.state.operators.get_mut(blocker) {
                        o.blocked_count = o.blocked_count.saturating_sub(1);
                    }
                }
                let lp_reduce = self.assets.stage_enemies[enemy_idx as usize].life_point_reduce;
                self.state.life_points = (self.state.life_points - lp_reduce).max(0);
                self.state.leak_count += 1;
                self.state.enemies.free(eh);
                self.events.push(SimEvent::EnemyLeaked {
                    frame: self.state.frame,
                    handle: eh,
                    enemy_idx,
                    life_left: self.state.life_points,
                });
            }
        }
        }

        // Operators dead
        if !self.state.operators.is_empty() {
        for oidx in self.state.operators.active_mask() {
            let oh = self.state.operators.handle_at(oidx);
            let (hp, squad_idx, op_idx, op_bid) = {
                let o = self.state.operators.get(oh).unwrap();
                (o.hp, o.squad_idx, o.op_idx, o.behavior_id)
            };
            if hp <= 0.0 {
                let survived = if !op_bid.is_none() {
                    let mut ctx = BehaviorContext {
                        state: &mut self.state,
                        stage: &self.assets.stage,
                        squad_ops: &self.assets.squad_ops,
                        stage_enemies: &self.assets.stage_enemies,
                        self_unit: BehaviorUnit::Operator(oh),
                        events: &mut self.events,
                    };
                    self.dispatcher.on_lethal(op_bid, &mut ctx)
                } else {
                    false
                };
                if survived {
                    continue;
                }

                let redeploy_sec = self.assets.squad_ops[op_idx as usize].redeploy_sec;
                self.release_blocks_by(oh);
                self.state.operators.free(oh);
                let s_idx = squad_idx as usize;
                self.state.squad[s_idx].active = false;
                self.state.squad[s_idx].deployed_handle = UnitHandle::INVALID;
                self.state.squad[s_idx].redeploy_left =
                    round_frames(redeploy_sec * TICK_RATE_F32, self.config.rounding_mode) as u16;
                self.state.deployed_count = self.state.deployed_count.saturating_sub(1);
                self.events.push(SimEvent::OperatorDied {
                    frame: self.state.frame,
                    squad_idx,
                });
            }
        }
        }

        // Outcome check
        if self.state.life_points <= 0 {
            self.state.outcome = BattleOutcome::Defeat;
            self.events.push(SimEvent::BattleEnded {
                frame: self.state.frame,
                outcome: BattleOutcome::Defeat,
                life_left: self.state.life_points,
                kill_count: self.state.kill_count,
            });
        } else if self.state.wave_cursor.total_enemies_spawned
            >= self.state.wave_cursor.total_enemies_to_spawn
            && self.state.enemies.is_empty()
        {
            self.state.outcome = BattleOutcome::Victory;
            self.events.push(SimEvent::BattleEnded {
                frame: self.state.frame,
                outcome: BattleOutcome::Victory,
                life_left: self.state.life_points,
                kill_count: self.state.kill_count,
            });
        } else if self.state.frame >= self.assets.max_frames {
            self.state.outcome = BattleOutcome::Defeat;
            self.events.push(SimEvent::BattleEnded {
                frame: self.state.frame,
                outcome: BattleOutcome::Defeat,
                life_left: self.state.life_points,
                kill_count: self.state.kill_count,
            });
        }
    }

    // -----------------------------------------------------------------------
    // Helpers: Targeting, Range, On-Hit, Stat Recalculation
    // -----------------------------------------------------------------------

    #[inline]
    fn is_in_range(
        ox: i32,
        oy: i32,
        dir: Direction,
        range: &CompiledRange,
        ex: f32,
        ey: f32,
    ) -> bool {
        let tx = ex.floor() as i32;
        let ty = ey.floor() as i32;
        for &(rdx, rdy) in range.as_slice() {
            let (wx, wy) = rotate_offset(rdx as i32, rdy as i32, dir);
            if ox + wx == tx && oy + wy == ty {
                return true;
            }
        }
        false
    }

    fn is_enemy_targetable_in_range(
        &self,
        eh: UnitHandle,
        oh: UnitHandle,
        ox: i32,
        oy: i32,
        dir: Direction,
        range: &CompiledRange,
        op_data: &CompiledOperator,
    ) -> bool {
        let Some(e) = self.state.enemies.get(eh) else {
            return false;
        };
        if e.reached_goal() || e.is_hidden() {
            return false;
        }
        let e_def = &self.assets.stage_enemies[e.enemy_idx as usize];
        if (e_def.tags & enemy_tags::INVULNERABLE) != 0 {
            return false;
        }
        if e_def.motion == MotionMode::Fly && !op_data.can_target_air {
            return false;
        }
        if e_def.motion == MotionMode::Walk && !op_data.can_target_ground {
            return false;
        }
        e.blocked_by == oh || Self::is_in_range(ox, oy, dir, range, e.x, e.y)
    }

    #[allow(clippy::too_many_arguments)]
    fn collect_operator_targets(
        &self,
        oh: UnitHandle,
        ox: i32,
        oy: i32,
        dir: Direction,
        range: &CompiledRange,
        op_data: &CompiledOperator,
        max_targets: usize,
        block_all: bool,
        out: &mut [UnitHandle; 8],
    ) -> usize {
        let limit = if block_all { 8 } else { max_targets.clamp(1, 8) };

        if limit == 1 {
            let mut best_h = UnitHandle::INVALID;
            let mut best_prio = i32::MIN;
            let mut best_metric = f32::INFINITY;

            for eidx in self.state.enemies.active_mask() {
                let e = &self.state.enemies.slots[eidx];
                if e.reached_goal() || e.is_hidden() {
                    continue;
                }
                let e_def = &self.assets.stage_enemies[e.enemy_idx as usize];
                if (e_def.tags & enemy_tags::INVULNERABLE) != 0 {
                    continue;
                }
                let is_fly = e_def.motion == MotionMode::Fly;
                if is_fly && !op_data.can_target_air {
                    continue;
                }
                if !is_fly && !op_data.can_target_ground {
                    continue;
                }
                let is_blocked_by_me = e.blocked_by == oh;
                if !is_blocked_by_me && !Self::is_in_range(ox, oy, dir, range, e.x, e.y) {
                    continue;
                }
                let mut prio = (e.eff.taunt_level as i32) * 100;
                if is_blocked_by_me {
                    prio += 10;
                }
                if op_data.target_priority == TargetPriority::AntiAirFirst && is_fly {
                    prio += 50;
                }
                let metric = match op_data.target_priority {
                    TargetPriority::LowestDef => e.eff.def,
                    TargetPriority::HighestWeight => -(e_def.mass_level as f32),
                    TargetPriority::LowestHpRatio => e.hp / e.eff.max_hp.max(1.0),
                    _ => e.dist_to_goal,
                };
                if prio > best_prio || (prio == best_prio && metric < best_metric) {
                    best_prio = prio;
                    best_metric = metric;
                    best_h = self.state.enemies.handle_at(eidx);
                }
            }
            if best_h.is_valid() {
                out[0] = best_h;
                1
            } else {
                0
            }
        } else {
            // Inline top-K (K <= 8) insertion — zero 1.5 KB stack array initialization!
            let mut top = [(UnitHandle::INVALID, i32::MIN, f32::INFINITY); 8];
            let mut count = 0usize;

            for eidx in self.state.enemies.active_mask() {
                let e = &self.state.enemies.slots[eidx];
                if e.reached_goal() || e.is_hidden() {
                    continue;
                }
                let e_def = &self.assets.stage_enemies[e.enemy_idx as usize];
                if (e_def.tags & enemy_tags::INVULNERABLE) != 0 {
                    continue;
                }
                let is_fly = e_def.motion == MotionMode::Fly;
                if is_fly && !op_data.can_target_air {
                    continue;
                }
                if !is_fly && !op_data.can_target_ground {
                    continue;
                }
                let is_blocked_by_me = e.blocked_by == oh;
                if !is_blocked_by_me && !Self::is_in_range(ox, oy, dir, range, e.x, e.y) {
                    continue;
                }
                let mut prio = (e.eff.taunt_level as i32) * 100;
                if is_blocked_by_me {
                    prio += 10;
                }
                if op_data.target_priority == TargetPriority::AntiAirFirst && is_fly {
                    prio += 50;
                }
                let metric = match op_data.target_priority {
                    TargetPriority::LowestDef => e.eff.def,
                    TargetPriority::HighestWeight => -(e_def.mass_level as f32),
                    TargetPriority::LowestHpRatio => e.hp / e.eff.max_hp.max(1.0),
                    _ => e.dist_to_goal,
                };

                if count == limit {
                    let last = top[limit - 1];
                    if !(prio > last.1 || (prio == last.1 && metric < last.2)) {
                        continue;
                    }
                } else {
                    count += 1;
                }
                let eh = self.state.enemies.handle_at(eidx);
                let mut pos = count - 1;
                while pos > 0 {
                    let prev = top[pos - 1];
                    if prio > prev.1 || (prio == prev.1 && metric < prev.2) {
                        top[pos] = prev;
                        pos -= 1;
                    } else {
                        break;
                    }
                }
                top[pos] = (eh, prio, metric);
            }

            for i in 0..count {
                out[i] = top[i].0;
            }
            count
        }
    }

    fn find_heal_target(
        &self,
        ox: i32,
        oy: i32,
        dir: Direction,
        range: &CompiledRange,
    ) -> UnitHandle {
        let mut best = UnitHandle::INVALID;
        let mut best_ratio = 1.0_f32;
        for oidx in self.state.operators.active_mask() {
            let t = &self.state.operators.slots[oidx];
            if t.hp >= t.eff.max_hp - 0.5 {
                continue;
            }
            let (tx, ty) = t.world_pos();
            if !Self::is_in_range(ox, oy, dir, range, tx, ty) {
                continue;
            }
            let ratio = t.hp / t.eff.max_hp.max(1.0);
            if ratio < best_ratio {
                best_ratio = ratio;
                best = self.state.operators.handle_at(oidx);
            }
        }
        best
    }

    /// Enemy targeting (Section 6.3): taunt DESC -> deploy_seq DESC (后下先抗).
    fn find_enemy_target(
        &self,
        ex: f32,
        ey: f32,
        range_radius: f32,
    ) -> UnitHandle {
        let r2 = range_radius * range_radius;
        let mut best = UnitHandle::INVALID;
        let mut best_taunt = i16::MIN;
        let mut best_seq = 0u32;

        for oidx in self.state.operators.active_mask() {
            let o = &self.state.operators.slots[oidx];
            let (ox, oy) = o.world_pos();
            let dx = ox - ex;
            let dy = oy - ey;
            if dx * dx + dy * dy > r2 {
                continue;
            }
            if o.eff.taunt_level > best_taunt
                || (o.eff.taunt_level == best_taunt && o.deploy_seq > best_seq)
            {
                best = self.state.operators.handle_at(oidx);
                best_taunt = o.eff.taunt_level;
                best_seq = o.deploy_seq;
            }
        }
        best
    }

    fn roll_operator_on_hit(
        &mut self,
        op_idx: u8,
        skill_slot: u8,
        skill_active: bool,
    ) -> (f32, u16, u8, u16) {
        let op_data = &self.assets.squad_ops[op_idx as usize];
        let mut fragile_v = 0.0_f32;
        let mut fragile_t = 0u16;
        let mut status_k = 0xFFu8;
        let mut status_t = 0u16;

        let apply_list = |effects: &[CompiledEffect],
                          rng: &mut Xoshiro256PlusPlus,
                          fv: &mut f32,
                          ft: &mut u16,
                          sk: &mut u8,
                          st: &mut u16| {
            for eff in effects {
                match *eff {
                    CompiledEffect::Fragile { value, duration_ticks } => {
                        if value >= *fv {
                            *fv = value;
                            *ft = (*ft).max(duration_ticks);
                        }
                    }
                    CompiledEffect::OnHitStatus { status, duration_ticks, chance } => {
                        if rng.chance(chance) {
                            *sk = status as u8;
                            *st = (*st).max(duration_ticks);
                        }
                    }
                    _ => {}
                }
            }
        };

        apply_list(
            op_data.passive_effects.as_slice(),
            &mut self.state.rng,
            &mut fragile_v,
            &mut fragile_t,
            &mut status_k,
            &mut status_t,
        );
        if skill_active {
            if let Some(sk) = op_data.skills.get(skill_slot as usize) {
                apply_list(
                    sk.effects.as_slice(),
                    &mut self.state.rng,
                    &mut fragile_v,
                    &mut fragile_t,
                    &mut status_k,
                    &mut status_t,
                );
            }
        }
        (fragile_v, fragile_t, status_k, status_t)
    }

    pub fn recalc_operator_stats(op: &mut OperatorState, data: &CompiledOperator) {
        let mut hp = StatAccum::new(data.max_hp);
        let mut atk = StatAccum::new(data.atk);
        let mut def = StatAccum::new(data.def);
        let mut res = StatAccum::new(data.res);
        let mut aspd = StatAccum::new(data.base_aspd);

        let mut interval_delta = 0.0_f32;
        let mut atk_scale = 1.0_f32;
        let mut flat_def_ign = 0.0_f32;
        let mut pct_def_ign = 0.0_f32;
        let mut flat_res_ign = 0.0_f32;
        let mut pct_res_ign = 0.0_f32;
        let mut dmg_amp = 1.0_f32;
        let mut sanctuary = 0.0_f32;
        let mut splash = 0.0_f32;
        let mut block = data.block_cnt;
        let mut taunt = data.taunt_level;
        let mut multi_target = 1u8;
        let mut damage_type = data.damage_type;
        let mut flags = 0u8;

        let mut apply_compiled = |eff: CompiledEffect| match eff {
            CompiledEffect::UseSkillRange => flags |= EffectiveStats::FLAG_USE_SKILL_RANGE,
            CompiledEffect::MultiTarget { count } => multi_target = multi_target.max(count),
            CompiledEffect::BlockAllTarget => flags |= EffectiveStats::FLAG_BLOCK_ALL_TARGET,
            CompiledEffect::SplashRadius { radius } => splash = splash.max(radius),
            CompiledEffect::DamageTypeOverride { damage_type: dt } => damage_type = dt,
            CompiledEffect::AtkScale { value } => atk_scale *= value,
            CompiledEffect::StatMod { stat, layer, value } => match stat {
                StatKind::MaxHp => hp.apply(layer, value),
                StatKind::Atk => atk.apply(layer, value),
                StatKind::Def => def.apply(layer, value),
                StatKind::Res => res.apply(layer, value),
                StatKind::Aspd => aspd.apply(layer, value),
                StatKind::MoveSpeed => {}
            },
            CompiledEffect::IntervalDelta { value } => interval_delta += value,
            CompiledEffect::BlockAdd { value } => block = block.saturating_add(value),
            CompiledEffect::BlockOverride { value } => block = value,
            CompiledEffect::TauntAdd { value } => taunt = taunt.saturating_add(value),
            CompiledEffect::FlatDefIgnore { value } => flat_def_ign += value,
            CompiledEffect::PctDefIgnore { value } => {
                pct_def_ign = 1.0 - (1.0 - pct_def_ign) * (1.0 - value.clamp(0.0, 1.0));
            }
            CompiledEffect::FlatResIgnore { value } => flat_res_ign += value,
            CompiledEffect::PctResIgnore { value } => {
                pct_res_ign = 1.0 - (1.0 - pct_res_ign) * (1.0 - value.clamp(0.0, 1.0));
            }
            CompiledEffect::DmgAmp { value } => dmg_amp *= value,
            CompiledEffect::Sanctuary { value } => sanctuary = sanctuary.max(value),
            CompiledEffect::StopAttack => flags |= EffectiveStats::FLAG_STOP_ATTACK,
            _ => {}
        };

        for &eff in data.passive_effects.as_slice() {
            apply_compiled(eff);
        }
        if op.skill_active {
            if let Some(sk) = data.skills.get(op.skill_slot as usize) {
                for &eff in sk.effects.as_slice() {
                    apply_compiled(eff);
                }
            }
        }

        // Dynamic timed buffs
        for b in &op.buffs[..op.buff_len as usize] {
            let layer = layer_from_u8(b.layer());
            match b.kind() {
                ActiveBuff::KIND_MAX_HP => hp.apply(layer, b.value),
                ActiveBuff::KIND_ATK => atk.apply(layer, b.value),
                ActiveBuff::KIND_DEF => def.apply(layer, b.value),
                ActiveBuff::KIND_RES => res.apply(layer, b.value),
                ActiveBuff::KIND_ASPD => aspd.apply(layer, b.value),
                ActiveBuff::KIND_DMG_AMP => dmg_amp *= b.value,
                ActiveBuff::KIND_SANCTUARY => sanctuary = sanctuary.max(b.value),
                _ => {}
            }
        }

        op.eff = EffectiveStats {
            max_hp: hp.finish().max(1.0),
            atk: atk.finish().max(0.0),
            def: def.finish().max(0.0),
            res: res.finish().clamp(0.0, 100.0),
            aspd: aspd.finish().clamp(20.0, 600.0),
            interval_delta,
            move_speed: 0.0,
            atk_scale,
            flat_def_ignore: flat_def_ign,
            pct_def_ignore: pct_def_ign,
            flat_res_ignore: flat_res_ign,
            pct_res_ignore: pct_res_ign,
            dmg_amp,
            sanctuary,
            splash_radius: splash,
            block_cnt: block.max(0),
            taunt_level: taunt,
            multi_target,
            damage_type,
            flags,
        };
        op.stats_dirty = false;
    }

    pub fn recalc_enemy_stats(e: &mut EnemyState, data: &CompiledEnemy) {
        let mut hp = StatAccum::new(data.max_hp);
        let mut atk = StatAccum::new(data.atk);
        let mut def = StatAccum::new(data.def);
        let mut res = StatAccum::new(data.res);
        let mut aspd = StatAccum::new(data.base_aspd);
        let mut ms = StatAccum::new(data.move_speed);
        let mut dmg_amp = 1.0_f32;
        let mut sanctuary = 0.0_f32;
        let mut interval_delta = 0.0_f32;
        let mut flags = 0u8;

        for &eff in data.effects.as_slice() {
            match eff {
                CompiledEffect::StatMod { stat, layer, value } => match stat {
                    StatKind::MaxHp => hp.apply(layer, value),
                    StatKind::Atk => atk.apply(layer, value),
                    StatKind::Def => def.apply(layer, value),
                    StatKind::Res => res.apply(layer, value),
                    StatKind::Aspd => aspd.apply(layer, value),
                    StatKind::MoveSpeed => ms.apply(layer, value),
                },
                CompiledEffect::IntervalDelta { value } => interval_delta += value,
                CompiledEffect::DmgAmp { value } => dmg_amp *= value,
                CompiledEffect::Sanctuary { value } => sanctuary = sanctuary.max(value),
                CompiledEffect::StopAttack => flags |= EffectiveStats::FLAG_STOP_ATTACK,
                _ => {}
            }
        }

        for b in &e.buffs[..e.buff_len as usize] {
            let layer = layer_from_u8(b.layer());
            match b.kind() {
                ActiveBuff::KIND_MAX_HP => hp.apply(layer, b.value),
                ActiveBuff::KIND_ATK => atk.apply(layer, b.value),
                ActiveBuff::KIND_DEF => def.apply(layer, b.value),
                ActiveBuff::KIND_RES => res.apply(layer, b.value),
                ActiveBuff::KIND_ASPD => aspd.apply(layer, b.value),
                ActiveBuff::KIND_MOVE_SPEED => ms.apply(layer, b.value),
                ActiveBuff::KIND_DMG_AMP => dmg_amp *= b.value,
                ActiveBuff::KIND_SANCTUARY => sanctuary = sanctuary.max(b.value),
                _ => {}
            }
        }

        e.eff = EffectiveStats {
            max_hp: hp.finish().max(1.0),
            atk: atk.finish().max(0.0),
            def: def.finish().max(0.0),
            res: res.finish().clamp(0.0, 100.0),
            aspd: aspd.finish().clamp(20.0, 600.0),
            interval_delta,
            move_speed: ms.finish().max(0.0),
            atk_scale: 1.0,
            dmg_amp,
            sanctuary,
            damage_type: data.damage_type,
            taunt_level: data.taunt_level,
            multi_target: 1,
            flags,
            ..EffectiveStats::default()
        };
        e.set_stats_dirty(false);
    }

    pub fn is_tile_valid_for_deploy(&self, squad_idx: u8, x: i32, y: i32) -> bool {
        let s_idx = squad_idx as usize;
        if s_idx >= self.state.squad_len as usize {
            return false;
        }
        let op_data = &self.assets.squad_ops[self.state.squad[s_idx].op_idx as usize];
        let t = self.assets.stage.tile_at(x, y);
        match op_data.position {
            DeployPosition::Melee => t.allow_melee(),
            DeployPosition::Ranged => t.allow_ranged(),
            DeployPosition::All => t.allow_melee() || t.allow_ranged(),
        }
    }

    pub fn stage_tile(&self, x: i32, y: i32) -> TileType {
        self.assets.stage.tile_at(x, y)
    }
}

#[inline]
const fn layer_from_u8(v: u8) -> ModifierLayer {
    match v {
        0 => ModifierLayer::DirectAdd,
        1 => ModifierLayer::DirectMul,
        2 => ModifierLayer::Inspire,
        3 => ModifierLayer::FinalMul,
        _ => ModifierLayer::FinalAdd,
    }
}

#[inline]
const fn status_from_u8(v: u8) -> StatusKind {
    match v {
        0 => StatusKind::Stun,
        1 => StatusKind::Freeze,
        2 => StatusKind::Bind,
        3 => StatusKind::Slow,
        4 => StatusKind::Cold,
        5 => StatusKind::Silence,
        _ => StatusKind::Sleep,
    }
}

/// Result returned per battle in `run_batch`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BatchResult {
    pub index: usize,
    pub seed: u64,
    pub summary: BattleSummary,
}

/// High-throughput multi-core batch runner backed by Rayon (Section 7.3 & 8.1).
pub fn run_batch<D: BehaviorDispatcher + Copy + 'static>(
    db: &GameDatabase,
    stage_id: &str,
    squad: &[(impl AsRef<str>, u8)],
    scripts: &[Vec<TimedAction>],
    seeds: &[u64],
    mut config: SimConfig,
    threads: usize,
    dispatcher: D,
) -> Result<Vec<BatchResult>, SimError> {
    config.record_events = false;
    let assets = Arc::new(BattleAssets::resolve(
        db,
        stage_id,
        squad,
        config.max_frames_override,
    )?);
    run_batch_with_assets(assets, scripts, seeds, config, threads, dispatcher)
}

pub fn run_batch_with_assets<D: BehaviorDispatcher + Copy + 'static>(
    assets: Arc<BattleAssets>,
    scripts: &[Vec<TimedAction>],
    seeds: &[u64],
    mut config: SimConfig,
    threads: usize,
    dispatcher: D,
) -> Result<Vec<BatchResult>, SimError> {
    config.record_events = false;
    let exec = || {
        scripts
            .par_iter()
            .enumerate()
            .map(|(idx, script)| {
                let seed = seeds.get(idx).copied().unwrap_or(0);
                let mut sim = Simulator::from_assets(Arc::clone(&assets), seed, config, dispatcher);
                let summary = sim.run_script(script, config.max_frames_override);
                BatchResult {
                    index: idx,
                    seed,
                    summary,
                }
            })
            .collect::<Vec<_>>()
    };

    if threads == 0 {
        Ok(exec())
    } else {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .map_err(|e| SimError::ThreadPool(e.to_string()))?;
        Ok(pool.install(exec))
    }
}
