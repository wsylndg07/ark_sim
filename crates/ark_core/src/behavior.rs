use crate::arena::UnitHandle;
use crate::events::EventBuffer;
use crate::state::WorldState;
use ark_datapack::{BehaviorId, CompiledEnemy, CompiledOperator, CompiledStage};
use std::sync::Arc;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BehaviorUnit {
    Operator(UnitHandle),
    Enemy(UnitHandle),
}

pub struct BehaviorContext<'a> {
    pub state: &'a mut WorldState,
    pub stage: &'a CompiledStage,
    pub squad_ops: &'a [Arc<CompiledOperator>],
    pub stage_enemies: &'a [Arc<CompiledEnemy>],
    pub self_unit: BehaviorUnit,
    pub events: &'a mut EventBuffer,
}

/// Static-dispatch behavior plugin trait (Section 7.2).
/// Implemented as a ZST with `#[inline]` match in `ark_behaviors` for zero vtable overhead.
pub trait BehaviorDispatcher: Send + Sync {
    #[inline]
    fn on_deploy(&self, _id: BehaviorId, _ctx: &mut BehaviorContext<'_>) {}

    #[inline]
    fn on_tick(&self, _id: BehaviorId, _ctx: &mut BehaviorContext<'_>) {}

    #[inline]
    fn on_skill_start(&self, _id: BehaviorId, _ctx: &mut BehaviorContext<'_>) {}

    #[inline]
    fn on_skill_end(&self, _id: BehaviorId, _ctx: &mut BehaviorContext<'_>) {}

    #[inline]
    fn on_attack_start(&self, _id: BehaviorId, _ctx: &mut BehaviorContext<'_>, _target: UnitHandle) {}

    #[inline]
    fn on_attack_hit(&self, _id: BehaviorId, _ctx: &mut BehaviorContext<'_>, _target: UnitHandle) {}

    /// Called when damage is about to reduce HP below zero or after damage lands.
    /// Return `true` to cancel lethal death (e.g., boss phase revive).
    #[inline]
    fn on_lethal(&self, _id: BehaviorId, _ctx: &mut BehaviorContext<'_>) -> bool {
        false
    }

    #[inline]
    fn on_damaged(&self, _id: BehaviorId, _ctx: &mut BehaviorContext<'_>, _amount: f32) {}

    #[inline]
    fn on_kill(&self, _id: BehaviorId, _ctx: &mut BehaviorContext<'_>, _victim: UnitHandle) {}

    #[inline]
    fn on_death(&self, _id: BehaviorId, _ctx: &mut BehaviorContext<'_>) {}
}

/// Zero-sized default no-op dispatcher.
#[derive(Copy, Clone, Debug, Default)]
pub struct NoopDispatcher;

impl BehaviorDispatcher for NoopDispatcher {}
