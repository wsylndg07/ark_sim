use crate::arena::UnitHandle;
use crate::state::BattleOutcome;
use ark_datapack::{DamageType, Direction};
use serde::{Deserialize, Serialize};

/// Raw simulation events emitted when `record_events = true`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum SimEvent {
    Deployed {
        frame: u32,
        squad_idx: u8,
        x: i32,
        y: i32,
        dir: Direction,
        dp_after: i32,
        deploy_seq: u32,
    },
    Retreated {
        frame: u32,
        squad_idx: u8,
        dp_refund: i32,
        dp_after: i32,
    },
    SkillActivated {
        frame: u32,
        squad_idx: u8,
        skill_index: u8,
    },
    SkillEnded {
        frame: u32,
        squad_idx: u8,
    },
    SpFull {
        frame: u32,
        squad_idx: u8,
    },
    DpChanged {
        frame: u32,
        dp: i32,
    },
    EnemySpawned {
        frame: u32,
        handle: UnitHandle,
        enemy_idx: u16,
        wave_idx: u16,
    },
    AttackInterrupted {
        frame: u32,
        is_operator: bool,
        handle: UnitHandle,
    },
    Damage {
        frame: u32,
        source_is_operator: bool,
        target_is_operator: bool,
        target: UnitHandle,
        damage_type: DamageType,
        amount: f32,
        hp_after: f32,
    },
    Heal {
        frame: u32,
        target: UnitHandle,
        amount: f32,
        hp_after: f32,
    },
    EnemyKilled {
        frame: u32,
        handle: UnitHandle,
        enemy_idx: u16,
        kill_count: u16,
    },
    OperatorDied {
        frame: u32,
        squad_idx: u8,
    },
    EnemyLeaked {
        frame: u32,
        handle: UnitHandle,
        enemy_idx: u16,
        life_left: i16,
    },
    BattleEnded {
        frame: u32,
        outcome: BattleOutcome,
        life_left: i16,
        kill_count: u16,
    },
}

/// Event buffer that stays completely empty (zero allocations) when disabled.
#[derive(Clone, Debug, Default)]
pub struct EventBuffer {
    pub enabled: bool,
    events: Vec<SimEvent>,
}

impl EventBuffer {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            events: Vec::new(),
        }
    }

    #[inline]
    pub fn push(&mut self, event: SimEvent) {
        if self.enabled {
            self.events.push(event);
        }
    }

    #[inline]
    pub fn drain(&mut self) -> Vec<SimEvent> {
        std::mem::take(&mut self.events)
    }

    #[inline]
    pub fn clear(&mut self) {
        self.events.clear();
    }

    #[inline]
    pub fn as_slice(&self) -> &[SimEvent] {
        &self.events
    }
}
