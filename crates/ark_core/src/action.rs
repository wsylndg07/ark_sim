use ark_datapack::Direction;
use serde::{Deserialize, Serialize};

/// Atomic player action injected at a logical frame (Section 5 P1 / Section 8.1).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    Deploy {
        #[serde(alias = "op")]
        squad_idx: u8,
        x: i32,
        y: i32,
        #[serde(default)]
        dir: Direction,
    },
    Skill {
        #[serde(alias = "op")]
        squad_idx: u8,
    },
    Retreat {
        #[serde(alias = "op")]
        squad_idx: u8,
    },
    Wait,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimedAction {
    pub frame: u32,
    pub action: Action,
}
