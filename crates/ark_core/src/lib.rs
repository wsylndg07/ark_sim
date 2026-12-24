pub mod action;
pub mod arena;
pub mod behavior;
pub mod clock;
pub mod events;
pub mod rng;
pub mod sim;
pub mod state;
pub mod stats;

pub use action::{Action, TimedAction};
pub use arena::{FixedArena, UnitHandle};
pub use behavior::{BehaviorContext, BehaviorDispatcher, BehaviorUnit, NoopDispatcher};
pub use clock::{
    calc_attack_interval_frames, calc_total_anim_frames, calc_windup_frames, round_frames,
    ClockMode, RoundingMode, SimTimer, MAX_ASPD, MIN_ASPD, MIN_ATTACK_INTERVAL_SEC, TICK_RATE,
    TICK_RATE_F32, UNITY_DT,
};
pub use events::{EventBuffer, SimEvent};
pub use rng::Xoshiro256PlusPlus;
pub use sim::{
    run_batch, run_batch_with_assets, BatchResult, BattleAssets, BattleSummary, SimConfig,
    SimError, Simulator,
};
pub use state::{
    ActiveBuff, AttackFsmState, AttackPhase, BattleOutcome, EnemyState, OperatorState,
    ProjectileState, SquadSlot, StatusTimers, WaveRuntime, WaveSpawnerState, WorldState,
    MAX_BUFFS_PER_UNIT, MAX_ENEMIES, MAX_OPERATORS, MAX_PROJECTILES, MAX_SQUAD, MAX_WAVES,
};
pub use stats::{compute_damage, DamageParams, EffectiveStats, StatAccum};

#[cfg(test)]
mod tests {
    use super::*;
    use ark_datapack::{
        AttackFrames, DamageType, Direction, EnemyPack, EnemyStats, GameDatabase, ModifierLayer,
        MotionMode, OperatorPack, OperatorStats, Profession, RoutePack, StageConsts, StagePack,
        StatusKind, TileType, WavePack,
    };

    #[test]
    fn world_state_size_fits_budget() {
        let size = std::mem::size_of::<WorldState>();
        println!("WorldState size = {} bytes ({:.2} KB)", size, size as f64 / 1024.0);
        assert!(
            size <= 65_536,
            "WorldState too large: {size} bytes (budget 65536)"
        );
    }

    #[test]
    fn aspd_frame_alignment_bankers_rounding_and_clamps() {
        // 24.5 -> 24 under banker's rounding (HalfToEven), 25 under HalfAwayFromZero
        assert_eq!(round_frames(24.5, RoundingMode::HalfToEven), 24);
        assert_eq!(round_frames(24.5, RoundingMode::HalfAwayFromZero), 25);
        assert_eq!(round_frames(25.5, RoundingMode::HalfToEven), 26);
        assert_eq!(round_frames(24.4, RoundingMode::HalfToEven), 24);
        assert_eq!(round_frames(24.6, RoundingMode::HalfToEven), 25);

        // Normal 1.0s interval at ASPD 100 -> 30 frames
        assert_eq!(
            calc_attack_interval_frames(1.0, 0.0, 100.0, RoundingMode::HalfToEven),
            30
        );
        // ASPD clamp low (5 -> 20)
        assert_eq!(
            calc_attack_interval_frames(1.0, 0.0, 5.0, RoundingMode::HalfToEven),
            150
        );
        // ASPD clamp high (1000 -> 600) -> 1.0 / 6.0 * 30 = 5 frames
        assert_eq!(
            calc_attack_interval_frames(1.0, 0.0, 1000.0, RoundingMode::HalfToEven),
            5
        );
        // 0.067s floor -> round(0.067 * 30) = round(2.01) = 2 frames
        assert_eq!(
            calc_attack_interval_frames(0.01, 0.0, 600.0, RoundingMode::HalfToEven),
            2
        );
        // Windup clamp >= 1
        assert_eq!(calc_windup_frames(1.0, 600.0, RoundingMode::HalfToEven), 1);
    }

    #[test]
    fn stat_multiplier_hierarchy_and_inspire_max() {
        let mut s = StatAccum::new(500.0);
        s.apply(ModifierLayer::DirectAdd, 100.0); // 600
        s.apply(ModifierLayer::DirectMul, 0.5);   // +50%
        s.apply(ModifierLayer::DirectMul, 0.5);   // +50% => x2.0 = 1200
        s.apply(ModifierLayer::Inspire, 200.0);
        s.apply(ModifierLayer::Inspire, 350.0);   // Inspire takes MAX (350), not sum (550)!
        s.apply(ModifierLayer::FinalMul, 0.2);    // x1.2
        s.apply(ModifierLayer::FinalMul, 0.5);    // x1.5 => (1200 + 350) * 1.2 * 1.5 = 2790
        s.apply(ModifierLayer::FinalAdd, 10.0);   // 2800
        assert!((s.finish() - 2800.0).abs() < 1e-4);
    }

    #[test]
    fn damage_formulas_physical_arts_true_and_floors() {
        // Physical 5% floor when DEF > ATK
        let phys_floor = compute_damage(&DamageParams {
            damage_type: DamageType::Physical,
            atk: 1000.0,
            atk_scale: 1.0,
            target_def: 5000.0,
            ..Default::default()
        });
        assert!((phys_floor - 50.0).abs() < 1e-4);

        // Physical with flat & pct DEF ignore + Fragile + DmgAmp + Sanctuary
        // eff_def = (1000 - 200) * (1 - 0.5) = 400
        // raw = 1000 - 400 = 600
        // final = 600 * (1 + 0.5) * 1.2 * (1 - 0.25) = 810
        let phys = compute_damage(&DamageParams {
            damage_type: DamageType::Physical,
            atk: 1000.0,
            atk_scale: 1.0,
            target_def: 1000.0,
            flat_def_ignore: 200.0,
            pct_def_ignore: 0.5,
            target_fragile: 0.5,
            dmg_amp: 1.2,
            target_sanctuary: 0.25,
            ..Default::default()
        });
        assert!((phys - 810.0).abs() < 1e-3);

        // Arts with RES clamp & 5% floor
        let arts_floor = compute_damage(&DamageParams {
            damage_type: DamageType::Arts,
            atk: 1000.0,
            atk_scale: 1.0,
            target_res: 120.0,
            ..Default::default()
        });
        assert!((arts_floor - 50.0).abs() < 1e-4);

        // True damage ignores DEF, RES, and Sanctuary, but still benefits from Fragile/DmgAmp
        let true_dmg = compute_damage(&DamageParams {
            damage_type: DamageType::True,
            atk: 1000.0,
            atk_scale: 1.0,
            target_def: 9999.0,
            target_res: 100.0,
            target_sanctuary: 0.9,
            target_fragile: 0.5,
            dmg_amp: 1.0,
            ..Default::default()
        });
        assert!((true_dmg - 1500.0).abs() < 1e-3);
    }

    fn make_test_db() -> GameDatabase {
        let mut db = GameDatabase::new();
        db.register_operator(OperatorPack {
            id: "op_guard".into(),
            name: "TestGuard".into(),
            profession: Profession::Guard,
            position: None,
            target_priority: Default::default(),
            stats: OperatorStats {
                max_hp: 2500.0,
                atk: 500.0,
                def: 300.0,
                res: 0.0,
                base_interval: 1.0, // 30 frames
                base_aspd: 100.0,
                block_cnt: 2,
                cost: 10,
                redeploy_sec: 10.0,
                taunt_level: 0,
                can_target_air: false,
                can_target_ground: true,
                damage_type: DamageType::Physical,
            },
            frames: AttackFrames {
                attack_windup: 10.0,
                attack_total: 40.0, // backswing (30) > cooldown (20) to verify backswing interrupt!
                projectile_speed: 0.0,
            },
            range: vec![[0, 0], [1, 0]],
            passive_effects: vec![],
            behavior_id: None,
            skills: vec![],
        }).unwrap();

        db.register_enemy(EnemyPack {
            id: "e_dummy".into(),
            name: "Dummy".into(),
            motion: MotionMode::Walk,
            stats: EnemyStats {
                max_hp: 10_000.0,
                atk: 100.0,
                def: 0.0,
                res: 0.0,
                base_interval: 2.0,
                base_aspd: 100.0,
                move_speed: 0.0,
                mass_level: 1,
                range_radius: 0.0,
                life_point_reduce: 1,
                taunt_level: 0,
                damage_type: DamageType::Physical,
            },
            frames: AttackFrames {
                attack_windup: 15.0,
                attack_total: 45.0,
                projectile_speed: 0.0,
            },
            tags: vec![],
            effects: vec![],
            behavior_id: None,
        }).unwrap();

        db.register_stage(StagePack {
            id: "test_lane".into(),
            name: "Test Lane".into(),
            grid: vec![vec![TileType::Start, TileType::Low, TileType::Low, TileType::End]],
            routes: vec![RoutePack {
                id: "r0".into(),
                motion: MotionMode::Walk,
                start: [1, 0],
                end: [3, 0],
                checkpoints: vec![],
            }],
            waves: vec![WavePack {
                id: "w0".into(),
                enemy_id: "e_dummy".into(),
                route_id: "r0".into(),
                spawn_frame: 1,
                count: 1,
                interval_frames: 30,
                pre_delay_frames: 0,
                after_wave: None,
            }],
            consts: StageConsts {
                init_dp: 30,
                dp_rate_per_sec: 1.0,
                max_dp: 99,
                max_life_points: 3,
                deploy_limit: 8,
                max_frames: 600,
            },
        }).unwrap();
        db
    }

    #[test]
    fn attack_fsm_exact_hit_frames_backswing_interrupt_and_stun_cancel() {
        let db = make_test_db();
        let mut sim = Simulator::new(
            &db,
            "test_lane",
            &[("op_guard", 0)],
            42,
            SimConfig::default(),
            NoopDispatcher,
        ).unwrap();

        assert!(sim.apply(Action::Deploy {
            squad_idx: 0,
            x: 1,
            y: 0,
            dir: Direction::Right,
        }));

        // Step 120 frames and record every operator damage frame.
        sim.step(120);
        let events = sim.drain_events();
        let hit_frames: Vec<u32> = events
            .iter()
            .filter_map(|e| match e {
                SimEvent::Damage { frame, source_is_operator: true, .. } => Some(*frame),
                _ => None,
            })
            .collect();

        // Enemy spawns frame 1; op starts Windup frame 1 (cooldown 30, windup 10) -> first hit frame 11!
        // Even though total_anim=40 (backswing=30), cooldown ends at frame 31, interrupting backswing -> hits at 11, 41, 71, 101!
        assert_eq!(hit_frames, vec![11, 41, 71, 101], "got hit frames: {hit_frames:?}");

        // Now test Stun interruption during Windup (吞攻):
        let mut sim2 = Simulator::new(
            &db,
            "test_lane",
            &[("op_guard", 0)],
            42,
            SimConfig::default(),
            NoopDispatcher,
        ).unwrap();
        sim2.apply(Action::Deploy { squad_idx: 0, x: 1, y: 0, dir: Direction::Right });
        sim2.step(5); // mid-windup
        let op_h = sim2.state.squad[0].deployed_handle;
        sim2.state.operators.get_mut(op_h).unwrap().statuses.apply(StatusKind::Stun, 10);
        sim2.step(10);
        let ev2 = sim2.drain_events();
        assert!(ev2.iter().any(|e| matches!(e, SimEvent::AttackInterrupted { is_operator: true, .. })));
        assert!(!ev2.iter().any(|e| matches!(e, SimEvent::Damage { frame, source_is_operator: true, .. } if *frame == 11)));
    }

    #[test]
    fn snapshot_restore_and_determinism() {
        let db = make_test_db();
        let mut sim = Simulator::new(
            &db,
            "test_lane",
            &[("op_guard", 0)],
            12345,
            SimConfig::default(),
            NoopDispatcher,
        ).unwrap();

        sim.apply(Action::Deploy { squad_idx: 0, x: 1, y: 0, dir: Direction::Right });
        sim.step(50);
        let snap = sim.snapshot();

        sim.step(100);
        let dp_a = sim.state.dp_milli;
        let hp_a = sim.state.enemies.slots[0].hp;
        let f_a = sim.state.frame;

        sim.restore(&snap);
        assert_eq!(sim.state.frame, 50);
        sim.step(100);
        assert_eq!(sim.state.frame, f_a);
        assert_eq!(sim.state.dp_milli, dp_a);
        assert_eq!(sim.state.enemies.slots[0].hp.to_bits(), hp_a.to_bits());
    }

    #[test]
    fn ranged_enemy_targets_last_deployed_operator() {
        let mut db = GameDatabase::new();
        for id in ["op_a", "op_b"] {
            db.register_operator(OperatorPack {
                id: id.into(),
                name: id.into(),
                profession: Profession::Defender,
                position: None,
                target_priority: Default::default(),
                stats: OperatorStats {
                    max_hp: 5000.0, atk: 100.0, def: 0.0, res: 0.0,
                    base_interval: 1.5, base_aspd: 100.0, block_cnt: 3,
                    cost: 10, redeploy_sec: 10.0, taunt_level: 0,
                    can_target_air: false, can_target_ground: true,
                    damage_type: DamageType::Physical,
                },
                frames: AttackFrames { attack_windup: 10.0, attack_total: 45.0, projectile_speed: 0.0 },
                range: vec![[0, 0]],
                passive_effects: vec![],
                behavior_id: None,
                skills: vec![],
            }).unwrap();
        }
        db.register_enemy(EnemyPack {
            id: "e_sniper".into(),
            name: "Sniper".into(),
            motion: MotionMode::Walk,
            stats: EnemyStats {
                max_hp: 1000.0, atk: 200.0, def: 0.0, res: 0.0,
                base_interval: 1.0, base_aspd: 100.0, move_speed: 0.0,
                mass_level: 1, range_radius: 5.0, life_point_reduce: 1,
                taunt_level: 0, damage_type: DamageType::Physical,
            },
            frames: AttackFrames { attack_windup: 5.0, attack_total: 30.0, projectile_speed: 0.0 },
            tags: vec!["ranged".into()],
            effects: vec![],
            behavior_id: None,
        }).unwrap();
        db.register_stage(StagePack {
            id: "taunt_test".into(),
            name: "Taunt".into(),
            grid: vec![vec![TileType::Start, TileType::Low, TileType::Low, TileType::End]],
            routes: vec![RoutePack { id: "r0".into(), motion: MotionMode::Walk, start: [0, 0], end: [3, 0], checkpoints: vec![] }],
            waves: vec![WavePack {
                id: "w0".into(), enemy_id: "e_sniper".into(), route_id: "r0".into(),
                spawn_frame: 2, count: 1, interval_frames: 30, pre_delay_frames: 0, after_wave: None,
            }],
            consts: StageConsts { init_dp: 50, dp_rate_per_sec: 1.0, max_dp: 99, max_life_points: 3, deploy_limit: 8, max_frames: 300 },
        }).unwrap();

        let mut sim = Simulator::new(
            &db, "taunt_test", &[("op_a", 0), ("op_b", 0)], 0, SimConfig::default(), NoopDispatcher,
        ).unwrap();
        sim.apply(Action::Deploy { squad_idx: 0, x: 1, y: 0, dir: Direction::Right }); // deploy_seq 1
        sim.apply(Action::Deploy { squad_idx: 1, x: 2, y: 0, dir: Direction::Right }); // deploy_seq 2 (later!)
        sim.step(20);

        let ha = sim.state.squad[0].deployed_handle;
        let hb = sim.state.squad[1].deployed_handle;
        assert_eq!(sim.state.operators.get(ha).unwrap().hp, 5000.0, "first op should not be hit");
        assert!(sim.state.operators.get(hb).unwrap().hp < 5000.0, "last-deployed op must take ranged aggro");
    }
}
