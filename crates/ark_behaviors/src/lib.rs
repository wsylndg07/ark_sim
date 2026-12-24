use ark_core::{
    ActiveBuff, BehaviorContext, BehaviorDispatcher, BehaviorUnit, EffectiveStats, EnemyState,
    SimEvent, UnitHandle, MAX_ENEMIES,
};
use ark_datapack::{rotate_offset, BehaviorId, DamageType, ModifierLayer};

/// Static-dispatch built-in behavior library (Section 7.2).
/// Zero vtable overhead: every `match` arm inlines cleanly.
#[derive(Copy, Clone, Debug, Default)]
pub struct DefaultBehaviors;

impl BehaviorDispatcher for DefaultBehaviors {
    #[inline]
    fn on_deploy(&self, id: BehaviorId, ctx: &mut BehaviorContext<'_>) {
        if id == BehaviorId::MLYNAR_TRAIT {
            if let BehaviorUnit::Operator(oh) = ctx.self_unit {
                if let Some(op) = ctx.state.operators.get_mut(oh) {
                    op.eff.block_cnt = 0;
                    op.eff.flags |= EffectiveStats::FLAG_STOP_ATTACK;
                }
            }
        }
    }

    #[inline]
    fn on_tick(&self, id: BehaviorId, ctx: &mut BehaviorContext<'_>) {
        match id {
            BehaviorId::MLYNAR_TRAIT => tick_mlynar_trait(ctx),
            BehaviorId::MYRTLE_S1_DP_GEN => tick_myrtle_s1(ctx),
            BehaviorId::SILVERASH_S3_TRUESILVER => tick_silverash_s3(ctx),
            _ => {}
        }
    }

    #[inline]
    fn on_skill_start(&self, id: BehaviorId, ctx: &mut BehaviorContext<'_>) {
        match id {
            BehaviorId::MYRTLE_S1_DP_GEN => {
                if let BehaviorUnit::Operator(oh) = ctx.self_unit {
                    if let Some(op) = ctx.state.operators.get_mut(oh) {
                        op.custom_vars[0] = 0; // accumulated DP ticks
                        op.custom_vars[1] = 0; // total DP granted so far
                        op.eff.block_cnt = 0;
                        op.eff.flags |= EffectiveStats::FLAG_STOP_ATTACK;
                    }
                }
            }
            BehaviorId::SILVERASH_S3_TRUESILVER => {
                if let BehaviorUnit::Operator(oh) = ctx.self_unit {
                    if let Some(op) = ctx.state.operators.get_mut(oh) {
                        op.upsert_buff(ActiveBuff::new(
                            ActiveBuff::KIND_DEF,
                            ModifierLayer::DirectMul as u8,
                            -0.70,
                            900, // 30s max duration, cleared early on skill_end
                            ActiveBuff::TAG_SILVERASH_DEF,
                        ));
                    }
                }
            }
            _ => {}
        }
    }

    #[inline]
    fn on_skill_end(&self, id: BehaviorId, ctx: &mut BehaviorContext<'_>) {
        match id {
            BehaviorId::MLYNAR_TRAIT | BehaviorId::MLYNAR_S3_TRUE_DMG_TRAIT => {
                if let BehaviorUnit::Operator(oh) = ctx.self_unit {
                    if let Some(op) = ctx.state.operators.get_mut(oh) {
                        op.custom_vars[0] = 0;
                        op.remove_buff_tag(ActiveBuff::TAG_MLYNAR_RAMP);
                        op.stats_dirty = true;
                    }
                }
            }
            BehaviorId::MYRTLE_S1_DP_GEN => {
                if let BehaviorUnit::Operator(oh) = ctx.self_unit {
                    if let Some(op) = ctx.state.operators.get_mut(oh) {
                        op.custom_vars[0] = 0;
                        op.custom_vars[1] = 0;
                        op.stats_dirty = true;
                    }
                }
            }
            BehaviorId::SILVERASH_S3_TRUESILVER => {
                if let BehaviorUnit::Operator(oh) = ctx.self_unit {
                    if let Some(op) = ctx.state.operators.get_mut(oh) {
                        op.remove_buff_tag(ActiveBuff::TAG_SILVERASH_DEF);
                        op.stats_dirty = true;
                    }
                }
            }
            _ => {}
        }
    }

    #[inline]
    fn on_attack_hit(&self, id: BehaviorId, ctx: &mut BehaviorContext<'_>, target: UnitHandle) {
        if id == BehaviorId::MLYNAR_S3_TRUE_DMG_TRAIT {
            hit_mlynar_s3_true_dmg(ctx, target);
        }
    }

    #[inline]
    fn on_lethal(&self, id: BehaviorId, ctx: &mut BehaviorContext<'_>) -> bool {
        if id == BehaviorId::BOSS_PHASE_REVIVE {
            return lethal_boss_phase_revive(ctx);
        }
        false
    }
}

/// Mlynar trait: while skill inactive, does not attack and has 0 block,
/// ramping ATK by +5%/sec up to +200% (40s = 1200 ticks).
fn tick_mlynar_trait(ctx: &mut BehaviorContext<'_>) {
    let BehaviorUnit::Operator(oh) = ctx.self_unit else {
        return;
    };
    let Some(op) = ctx.state.operators.get_mut(oh) else {
        return;
    };
    if !op.skill_active {
        let ticks = (op.custom_vars[0] + 1).min(1200);
        op.custom_vars[0] = ticks;
        // Update buff every 30 frames (each second = +5% ATK).
        if ticks % 30 == 0 || ticks == 1200 {
            let secs = (ticks / 30) as f32;
            let bonus = (secs * 0.05).min(2.0);
            op.upsert_buff(ActiveBuff::new(
                ActiveBuff::KIND_ATK,
                ModifierLayer::DirectMul as u8,
                bonus,
                u16::MAX,
                ActiveBuff::TAG_MLYNAR_RAMP,
            ));
        }
        // Recalc immediately before forcing 0 block & stop_attack so post-tick recalc cannot leak 1 frame.
        if op.stats_dirty {
            let op_data = &ctx.squad_ops[op.op_idx as usize];
            ark_core::Simulator::<DefaultBehaviors>::recalc_operator_stats(op, op_data);
        }
        op.eff.block_cnt = 0;
        op.eff.flags |= EffectiveStats::FLAG_STOP_ATTACK;
    }
}

/// Mlynar S3 bonus True damage equal to 12% of current ATK on hit.
fn hit_mlynar_s3_true_dmg(ctx: &mut BehaviorContext<'_>, target: UnitHandle) {
    let BehaviorUnit::Operator(oh) = ctx.self_unit else {
        return;
    };
    let bonus_true = match ctx.state.operators.get(oh) {
        Some(op) if op.skill_active => op.eff.atk * 0.12,
        _ => return,
    };
    if bonus_true <= 0.0 {
        return;
    }
    if let Some(enemy) = ctx.state.enemies.get_mut(target) {
        if enemy.invuln_ticks == 0 {
            enemy.hp -= bonus_true;
            ctx.events.push(SimEvent::Damage {
                frame: ctx.state.frame,
                source_is_operator: true,
                target_is_operator: false,
                target,
                damage_type: DamageType::True,
                amount: bonus_true,
                hp_after: enemy.hp,
            });
        }
    }
}

/// Myrtle S1: stops attacking & drops block to 0 while granting 14 DP smoothly over 8s (240 ticks).
fn tick_myrtle_s1(ctx: &mut BehaviorContext<'_>) {
    let BehaviorUnit::Operator(oh) = ctx.self_unit else {
        return;
    };
    let grant = {
        let Some(op) = ctx.state.operators.get_mut(oh) else {
            return;
        };
        if !op.skill_active {
            return;
        }
        op.eff.block_cnt = 0;
        op.eff.flags |= EffectiveStats::FLAG_STOP_ATTACK;

        op.custom_vars[0] += 1;
        let t = op.custom_vars[0].min(240);
        let expected_dp = (t * 14) / 240;
        let delta = expected_dp - op.custom_vars[1];
        if delta > 0 {
            op.custom_vars[1] = expected_dp;
        }
        delta
    };
    if grant > 0 {
        let max_dp = ctx.stage.consts.max_dp * 1000;
        ctx.state.dp_milli = (ctx.state.dp_milli + grant * 1000).min(max_dp);
        ctx.events.push(SimEvent::DpChanged {
            frame: ctx.state.frame,
            dp: ctx.state.dp(),
        });
    }
}

/// SilverAsh S3: reveals stealthed enemies within his range while Truesilver Slash is active.
fn tick_silverash_s3(ctx: &mut BehaviorContext<'_>) {
    let BehaviorUnit::Operator(oh) = ctx.self_unit else {
        return;
    };
    let (ox, oy, dir, op_idx, skill_slot, skill_active) = {
        let Some(op) = ctx.state.operators.get(oh) else {
            return;
        };
        (op.x as i32, op.y as i32, op.dir, op.op_idx, op.skill_slot, op.skill_active)
    };
    if !skill_active {
        return;
    }
    let op_data = &ctx.squad_ops[op_idx as usize];
    let range = op_data
        .skills
        .get(skill_slot as usize)
        .and_then(|s| s.range_override.as_ref())
        .unwrap_or(&op_data.range);

    let mut e_handles = [UnitHandle::INVALID; MAX_ENEMIES];
    let n = ctx.state.enemies.collect_handles(&mut e_handles);
    for &eh in &e_handles[..n] {
        if let Some(e) = ctx.state.enemies.get_mut(eh) {
            if (e.flags & EnemyState::FLAG_HIDDEN) == 0 {
                continue;
            }
            let ex = e.x.floor() as i32;
            let ey = e.y.floor() as i32;
            for &(rdx, rdy) in range.as_slice() {
                let (wx, wy) = rotate_offset(rdx as i32, rdy as i32, dir);
                if ox + wx == ex && oy + wy == ey {
                    e.flags |= EnemyState::FLAG_REVEALED;
                    break;
                }
            }
        }
    }
}

/// Boss Phase 2 revive: on first lethal damage, restores full HP, grants 3s (90 ticks)
/// invulnerability, and permanently buffs +50% ATK and +30% MoveSpeed.
fn lethal_boss_phase_revive(ctx: &mut BehaviorContext<'_>) -> bool {
    let BehaviorUnit::Enemy(eh) = ctx.self_unit else {
        return false;
    };
    let Some(e) = ctx.state.enemies.get_mut(eh) else {
        return false;
    };
    if e.custom_vars[0] != 0 {
        return false;
    }
    e.custom_vars[0] = 1;
    e.hp = e.eff.max_hp;
    e.invuln_ticks = 90;
    e.upsert_buff(ActiveBuff::new(
        ActiveBuff::KIND_ATK,
        ModifierLayer::DirectMul as u8,
        0.50,
        u16::MAX,
        ActiveBuff::TAG_BOSS_PHASE2,
    ));
    e.upsert_buff(ActiveBuff::new(
        ActiveBuff::KIND_MOVE_SPEED,
        ModifierLayer::DirectMul as u8,
        0.30,
        u16::MAX,
        ActiveBuff::TAG_BOSS_PHASE2,
    ));
    e.set_stats_dirty(true);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use ark_core::{Action, SimConfig, Simulator};
    use ark_datapack::{
        AttackFrames, Direction, EffectSpec, EnemyPack, EnemyStats, GameDatabase, MotionMode,
        OperatorPack, OperatorStats, Profession, RoutePack, SkillPack, SkillTrigger, SpType,
        StageConsts, StagePack, TileType, WavePack,
    };

    #[test]
    fn myrtle_s1_grants_14_dp_over_duration() {
        let mut db = GameDatabase::new();
        db.register_operator(OperatorPack {
            id: "char_151_myrtle".into(),
            name: "桃金娘".into(),
            profession: Profession::Vanguard,
            position: None,
            target_priority: Default::default(),
            stats: OperatorStats {
                max_hp: 1565.0, atk: 520.0, def: 300.0, res: 0.0,
                base_interval: 1.3, base_aspd: 100.0, block_cnt: 1,
                cost: 10, redeploy_sec: 70.0, taunt_level: 0,
                can_target_air: false, can_target_ground: true,
                damage_type: DamageType::Physical,
            },
            frames: AttackFrames { attack_windup: 12.0, attack_total: 39.0, projectile_speed: 0.0 },
            range: vec![[0, 0]],
            passive_effects: vec![],
            behavior_id: None,
            skills: vec![SkillPack {
                index: 1,
                name: "支援指令·β型".into(),
                sp_init: 22.0,
                sp_cost: 22.0,
                sp_type: SpType::Auto,
                trigger: SkillTrigger::Manual,
                duration_sec: 8.0,
                effects: vec![
                    EffectSpec::StopAttack,
                    EffectSpec::BlockOverride { value: 0 },
                ],
                behavior_id: Some("myrtle_s1_dp_gen".into()),
            }],
        }).unwrap();
        db.register_stage(StagePack {
            id: "dp_test".into(),
            name: "DP Test".into(),
            grid: vec![vec![TileType::Start, TileType::Low, TileType::End]],
            routes: vec![RoutePack { id: "r0".into(), motion: MotionMode::Walk, start: [0, 0], end: [2, 0], checkpoints: vec![] }],
            waves: vec![WavePack {
                id: "keepalive".into(), enemy_id: "e_ka".into(), route_id: "r0".into(),
                spawn_frame: 9999, count: 1, interval_frames: 30, pre_delay_frames: 0, after_wave: None,
            }],
            consts: StageConsts { init_dp: 10, dp_rate_per_sec: 0.0, max_dp: 99, max_life_points: 3, deploy_limit: 8, max_frames: 600 },
        }).unwrap();
        db.register_enemy(EnemyPack {
            id: "e_ka".into(), name: "KA".into(), motion: MotionMode::Walk,
            stats: EnemyStats {
                max_hp: 100.0, atk: 0.0, def: 0.0, res: 0.0,
                base_interval: 2.0, base_aspd: 100.0, move_speed: 0.0,
                mass_level: 1, range_radius: 0.0, life_point_reduce: 1,
                taunt_level: 0, damage_type: DamageType::Physical,
            },
            frames: AttackFrames { attack_windup: 10.0, attack_total: 30.0, projectile_speed: 0.0 },
            tags: vec![], effects: vec![], behavior_id: None,
        }).unwrap();

        let mut sim = Simulator::new(
            &db, "dp_test", &[("char_151_myrtle", 1)], 0, SimConfig::default(), DefaultBehaviors,
        ).unwrap();
        assert!(sim.apply(Action::Deploy { squad_idx: 0, x: 1, y: 0, dir: Direction::Right }));
        assert_eq!(sim.state.dp(), 0);
        assert!(sim.apply(Action::Skill { squad_idx: 0 }));
        sim.step(245);
        assert_eq!(sim.state.dp(), 14, "Myrtle S1 must generate exactly 14 DP");
    }

    #[test]
    fn boss_phase_revive_cancels_first_lethal() {
        let mut db = GameDatabase::new();
        db.register_operator(OperatorPack {
            id: "op_nuker".into(),
            name: "Nuker".into(),
            profession: Profession::Guard,
            position: None,
            target_priority: Default::default(),
            stats: OperatorStats {
                max_hp: 5000.0, atk: 5000.0, def: 500.0, res: 0.0,
                base_interval: 1.0, base_aspd: 100.0, block_cnt: 3,
                cost: 10, redeploy_sec: 10.0, taunt_level: 0,
                can_target_air: false, can_target_ground: true,
                damage_type: DamageType::True,
            },
            frames: AttackFrames { attack_windup: 5.0, attack_total: 30.0, projectile_speed: 0.0 },
            range: vec![[0, 0], [1, 0]],
            passive_effects: vec![],
            behavior_id: None,
            skills: vec![],
        }).unwrap();
        db.register_enemy(EnemyPack {
            id: "e_boss".into(),
            name: "Boss".into(),
            motion: MotionMode::Walk,
            stats: EnemyStats {
                max_hp: 2000.0, atk: 100.0, def: 0.0, res: 0.0,
                base_interval: 2.0, base_aspd: 100.0, move_speed: 0.0,
                mass_level: 5, range_radius: 0.0, life_point_reduce: 2,
                taunt_level: 0, damage_type: DamageType::Physical,
            },
            frames: AttackFrames { attack_windup: 10.0, attack_total: 40.0, projectile_speed: 0.0 },
            tags: vec!["boss".into()],
            effects: vec![],
            behavior_id: Some("boss_phase_revive".into()),
        }).unwrap();
        db.register_stage(StagePack {
            id: "boss_test".into(),
            name: "Boss".into(),
            grid: vec![vec![TileType::Start, TileType::Low, TileType::End]],
            routes: vec![RoutePack { id: "r0".into(), motion: MotionMode::Walk, start: [1, 0], end: [2, 0], checkpoints: vec![] }],
            waves: vec![WavePack {
                id: "w0".into(), enemy_id: "e_boss".into(), route_id: "r0".into(),
                spawn_frame: 1, count: 1, interval_frames: 30, pre_delay_frames: 0, after_wave: None,
            }],
            consts: StageConsts { init_dp: 20, dp_rate_per_sec: 1.0, max_dp: 99, max_life_points: 3, deploy_limit: 8, max_frames: 300 },
        }).unwrap();

        let mut sim = Simulator::new(
            &db, "boss_test", &[("op_nuker", 0)], 0, SimConfig::default(), DefaultBehaviors,
        ).unwrap();
        sim.apply(Action::Deploy { squad_idx: 0, x: 1, y: 0, dir: Direction::Right });
        sim.step(15);
        // After first lethal hit at frame 6, boss must still be alive in Phase 2 (invulnerable!).
        assert_eq!(sim.state.enemies.len(), 1);
        let eh = {
            let mut buf = [UnitHandle::INVALID; MAX_ENEMIES];
            sim.state.enemies.collect_handles(&mut buf);
            buf[0]
        };
        assert_eq!(sim.state.enemies.get(eh).unwrap().custom_vars[0], 1);
        assert!(sim.state.enemies.get(eh).unwrap().invuln_ticks > 0);
        // Wait for invulnerability to expire and second kill.
        sim.step(150);
        assert_eq!(sim.state.kill_count, 1);
        assert_eq!(sim.state.outcome, ark_core::BattleOutcome::Victory);
    }

    #[test]
    fn silverash_s3_reveals_stealth_and_mlynar_ramps_atk() {
        let mut db = GameDatabase::new();
        db.register_operator(OperatorPack {
            id: "char_4064_mlynar".into(),
            name: "玛恩纳".into(),
            profession: Profession::Guard,
            position: None,
            target_priority: Default::default(),
            stats: OperatorStats {
                max_hp: 3726.0, atk: 385.0, def: 502.0, res: 15.0,
                base_interval: 1.2, base_aspd: 100.0, block_cnt: 3,
                cost: 12, redeploy_sec: 70.0, taunt_level: 0,
                can_target_air: false, can_target_ground: true,
                damage_type: DamageType::Physical,
            },
            frames: AttackFrames { attack_windup: 14.0, attack_total: 36.0, projectile_speed: 0.0 },
            range: vec![[0, 0], [1, 0]],
            passive_effects: vec![],
            behavior_id: Some("mlynar_trait".into()),
            skills: vec![SkillPack {
                index: 3,
                name: "未照耀的荣光".into(),
                sp_init: 20.0,
                sp_cost: 42.0,
                sp_type: SpType::Auto,
                trigger: SkillTrigger::Manual,
                duration_sec: 28.0,
                effects: vec![
                    EffectSpec::RangeOverride { tiles: vec![[0, 0], [1, 0], [2, 0]] },
                    EffectSpec::AtkScale { value: 1.8 },
                    EffectSpec::MultiTarget { count: 5 },
                ],
                behavior_id: Some("mlynar_s3_true_dmg_trait".into()),
            }],
        }).unwrap();
        db.register_stage(StagePack {
            id: "mlynar_test".into(),
            name: "Mlynar".into(),
            grid: vec![vec![TileType::Start, TileType::Low, TileType::Low, TileType::End]],
            routes: vec![RoutePack { id: "r0".into(), motion: MotionMode::Walk, start: [0, 0], end: [3, 0], checkpoints: vec![] }],
            waves: vec![WavePack {
                id: "keepalive".into(), enemy_id: "e_ka".into(), route_id: "r0".into(),
                spawn_frame: 9999, count: 1, interval_frames: 30, pre_delay_frames: 0, after_wave: None,
            }],
            consts: StageConsts { init_dp: 20, dp_rate_per_sec: 1.0, max_dp: 99, max_life_points: 3, deploy_limit: 8, max_frames: 2000 },
        }).unwrap();
        db.register_enemy(EnemyPack {
            id: "e_ka".into(), name: "KA".into(), motion: MotionMode::Walk,
            stats: EnemyStats {
                max_hp: 100.0, atk: 0.0, def: 0.0, res: 0.0,
                base_interval: 2.0, base_aspd: 100.0, move_speed: 0.0,
                mass_level: 1, range_radius: 0.0, life_point_reduce: 1,
                taunt_level: 0, damage_type: DamageType::Physical,
            },
            frames: AttackFrames { attack_windup: 10.0, attack_total: 30.0, projectile_speed: 0.0 },
            tags: vec![], effects: vec![], behavior_id: None,
        }).unwrap();

        let mut sim = Simulator::new(
            &db, "mlynar_test", &[("char_4064_mlynar", 3)], 0, SimConfig::default(), DefaultBehaviors,
        ).unwrap();
        sim.apply(Action::Deploy { squad_idx: 0, x: 1, y: 0, dir: Direction::Right });
        let h = sim.state.squad[0].deployed_handle;
        // Immediately on deploy frame, Mlynar must already have 0 block and stop_attack.
        assert_eq!(sim.state.operators.get(h).unwrap().eff.block_cnt, 0);
        assert!(sim.state.operators.get(h).unwrap().eff.stop_attack());

        // On frame 30 (when passive ramp buff updates), there must be NO 1-frame block/attack leak.
        sim.step(30);
        assert_eq!(sim.state.operators.get(h).unwrap().eff.block_cnt, 0);
        assert!(sim.state.operators.get(h).unwrap().eff.stop_attack());

        sim.step(570); // total 600 frames (20s) -> +100% ATK ramp
        let atk_20s = sim.state.operators.get(h).unwrap().eff.atk;
        assert!((atk_20s - 770.0).abs() < 1.0, "expected ~770 ATK at 20s, got {atk_20s}");

        // SilverAsh S3 stealth reveal test
        let mut db_sa = GameDatabase::new();
        db_sa.register_operator(OperatorPack {
            id: "char_172_svrash".into(),
            name: "银灰".into(),
            profession: Profession::Guard,
            position: None,
            target_priority: Default::default(),
            stats: OperatorStats {
                max_hp: 2560.0, atk: 763.0, def: 447.0, res: 10.0,
                base_interval: 1.3, base_aspd: 100.0, block_cnt: 2,
                cost: 20, redeploy_sec: 70.0, taunt_level: 0,
                can_target_air: true, can_target_ground: true,
                damage_type: DamageType::Physical,
            },
            frames: AttackFrames { attack_windup: 10.0, attack_total: 39.0, projectile_speed: 0.0 },
            range: vec![[0, 0], [1, 0], [2, 0]],
            passive_effects: vec![],
            behavior_id: None,
            skills: vec![SkillPack {
                index: 3,
                name: "真银斩".into(),
                sp_init: 90.0,
                sp_cost: 90.0,
                sp_type: SpType::Auto,
                trigger: SkillTrigger::Manual,
                duration_sec: 30.0,
                effects: vec![
                    EffectSpec::AtkMul { value: 2.0 },
                    EffectSpec::MultiTarget { count: 6 },
                ],
                behavior_id: Some("silverash_s3_truesilver".into()),
            }],
        }).unwrap();
        db_sa.register_enemy(EnemyPack {
            id: "e_stealth".into(),
            name: "Stealth".into(),
            motion: MotionMode::Walk,
            stats: EnemyStats {
                max_hp: 1500.0, atk: 100.0, def: 0.0, res: 0.0,
                base_interval: 2.0, base_aspd: 100.0, move_speed: 0.0,
                mass_level: 1, range_radius: 0.0, life_point_reduce: 1,
                taunt_level: 0, damage_type: DamageType::Physical,
            },
            frames: AttackFrames { attack_windup: 10.0, attack_total: 30.0, projectile_speed: 0.0 },
            tags: vec!["invisible".into()],
            effects: vec![],
            behavior_id: None,
        }).unwrap();
        db_sa.register_stage(StagePack {
            id: "sa_stealth_test".into(),
            name: "SA Stealth".into(),
            grid: vec![vec![TileType::Start, TileType::Low, TileType::Low, TileType::Low, TileType::End]],
            routes: vec![RoutePack { id: "r0".into(), motion: MotionMode::Walk, start: [2, 0], end: [4, 0], checkpoints: vec![] }],
            waves: vec![WavePack {
                id: "w0".into(), enemy_id: "e_stealth".into(), route_id: "r0".into(),
                spawn_frame: 1, count: 1, interval_frames: 30, pre_delay_frames: 0, after_wave: None,
            }],
            consts: StageConsts { init_dp: 30, dp_rate_per_sec: 1.0, max_dp: 99, max_life_points: 3, deploy_limit: 8, max_frames: 600 },
        }).unwrap();

        let mut sim_sa = Simulator::new(
            &db_sa, "sa_stealth_test", &[("char_172_svrash", 3)], 0, SimConfig::default(), DefaultBehaviors,
        ).unwrap();
        sim_sa.apply(Action::Deploy { squad_idx: 0, x: 1, y: 0, dir: Direction::Right });
        sim_sa.step(60);
        // Before S3 activation, SilverAsh must NOT damage the stealthed enemy.
        assert_eq!(sim_sa.state.kill_count, 0);
        let eh = {
            let mut buf = [UnitHandle::INVALID; MAX_ENEMIES];
            sim_sa.state.enemies.collect_handles(&mut buf);
            buf[0]
        };
        assert_eq!(sim_sa.state.enemies.get(eh).unwrap().hp, 1500.0, "stealth enemy must remain undamaged before S3");

        // Activate S3: SilverAsh reveals and kills the stealthed enemy!
        assert!(sim_sa.apply(Action::Skill { squad_idx: 0 }));
        sim_sa.step(40);
        assert_eq!(sim_sa.state.kill_count, 1, "SilverAsh S3 must reveal and kill stealthed enemy");
    }
}
