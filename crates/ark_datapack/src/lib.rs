pub mod coords;
pub mod database;
pub mod effects;
pub mod pathfinding;
pub mod schema;

pub use coords::{maa_to_tile, rotate_offset, tile_to_maa, tile_to_world, world_to_tile, Direction};
pub use database::{
    CompiledEnemy, CompiledOperator, CompiledSkill, CompiledStage, CompiledWave, GameDatabase,
};
pub use effects::{
    compile_effects, CompiledEffect, CompiledEffectList, CompiledRange, DamageType, EffectSpec,
    ModifierLayer, StatKind, StatusKind, MAX_COMPILED_EFFECTS, MAX_RANGE_TILES,
};
pub use pathfinding::{compute_flow_field, CompiledCheckpoint, CompiledRoute, FlowField};
pub use schema::{
    enemy_tags, from_msgpack_bytes, json_merge, to_msgpack_bytes, AttackFrames, BehaviorId,
    CheckpointKind, CheckpointPack, DeployPosition, EnemyPack, EnemyStats, MotionMode,
    OperatorPack, OperatorStats, OverridePack, OverrideTarget, Profession, RoutePack, SkillPack,
    SkillTrigger, SpType, StageConsts, StagePack, TargetPriority, TileType, WavePack,
};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum DataPackError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("MessagePack decode error: {0}")]
    MsgPackDecode(#[from] rmp_serde::decode::Error),
    #[error("MessagePack encode error: {0}")]
    MsgPackEncode(#[from] rmp_serde::encode::Error),
    #[error("Validation error: {0}")]
    Validation(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coords_and_rotation_alignment() {
        assert_eq!(tile_to_world(4, 3), (4.5, 3.5));
        assert_eq!(world_to_tile(4.99, 3.01), (4, 3));
        assert_eq!(maa_to_tile(tile_to_maa(5, 2)), (5, 2));

        assert_eq!(rotate_offset(2, 1, Direction::Right), (2, 1));
        assert_eq!(rotate_offset(2, 1, Direction::Left), (-2, -1));
        assert_eq!(rotate_offset(2, 1, Direction::Up), (-1, 2));
        assert_eq!(rotate_offset(2, 1, Direction::Down), (1, -2));
    }

    #[test]
    fn operator_spec_json_and_override() {
        let mlynar_json = r#"{
          "id": "char_4064_mlynar",
          "name": "玛恩纳",
          "profession": "guard",
          "stats": {
            "max_hp": 3726, "atk": 385, "def": 502, "res": 15.0,
            "base_interval": 1.2, "block_cnt": 3, "cost": 12, "redeploy_sec": 70.0
          },
          "frames": {
            "attack_windup": 14.0,
            "attack_total": 36.0,
            "projectile_speed": 0.0
          },
          "range": [[0, 0], [1, 0]],
          "skills": [
            {
              "index": 3,
              "sp_init": 20, "sp_cost": 42, "sp_type": "auto", "trigger": "manual",
              "duration_sec": 28.0,
              "effects": [
                { "kind": "range_override", "tiles": [[0,0],[1,0],[2,0],[3,0],[1,1],[1,-1],[2,1],[2,-1]] },
                { "kind": "multi_target", "count": 5 },
                { "kind": "atk_scale", "value": 1.8 }
              ],
              "behavior_id": "mlynar_s3_true_dmg_trait"
            }
          ]
        }"#;

        let mut db = GameDatabase::new();
        let id = db.register_operator_json(mlynar_json).unwrap();
        assert_eq!(id, "char_4064_mlynar");

        // Hot override windup calibration
        db.register_override_json(r#"{
            "target_type": "operator",
            "id": "char_4064_mlynar",
            "patch": { "frames": { "attack_windup": 15.0 } }
        }"#).unwrap();

        let op = db.get_operator("char_4064_mlynar").unwrap();
        assert_eq!(op.windup_frames, 15.0);
        assert_eq!(op.skills[0].behavior_id, BehaviorId::MLYNAR_S3_TRUE_DMG_TRAIT);
        assert_eq!(op.skills[0].range_override.unwrap().len, 8);

        // MessagePack roundtrip
        let parsed: OperatorPack = serde_json::from_str(mlynar_json).unwrap();
        let bytes = to_msgpack_bytes(&parsed).unwrap();
        let decoded: OperatorPack = from_msgpack_bytes(&bytes).unwrap();
        assert_eq!(decoded.id, parsed.id);
        assert_eq!(decoded.stats.atk, parsed.stats.atk);
    }

    #[test]
    fn flow_field_avoids_obstacle_and_corner_cuts() {
        // 5x3 grid: middle wall at (2, 0) and (2, 1), only (2, 2) open
        let tiles = vec![
            TileType::Start, TileType::Low, TileType::High, TileType::Low, TileType::End,
            TileType::Low,   TileType::Low, TileType::High, TileType::Low, TileType::Low,
            TileType::Low,   TileType::Low, TileType::Low,  TileType::Low, TileType::Low,
        ];
        let roadblocks = [0u64; 4];
        let ff = compute_flow_field(5, 3, &tiles, &roadblocks, (4, 0));

        // From (1, 1), cannot cut diagonally past (2, 1) High tile into (2, 2).
        let (d_11, dx_11, dy_11) = ff.sample(1.5, 1.5);
        assert!(d_11 > 4.0 && d_11 < 7.0, "unexpected detoured dist {d_11}");
        assert!(dy_11 > 0.9, "must move straight up around corner, got ({dx_11}, {dy_11})");

        // At (0, 0), distance must be finite and strictly larger than at (1, 0)
        let (d_00, _, _) = ff.sample(0.5, 0.5);
        let (d_10, _, _) = ff.sample(1.5, 0.5);
        assert!(d_00 > d_10);
    }
}
