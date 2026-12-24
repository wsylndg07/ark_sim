use crate::effects::{
    compile_effects, CompiledEffectList, CompiledRange, DamageType,
};
use crate::pathfinding::CompiledRoute;
use crate::schema::{
    enemy_tags, json_merge, BehaviorId, DeployPosition, EnemyPack, MotionMode, OperatorPack,
    OverridePack, OverrideTarget, Profession, SkillTrigger, SpType, StageConsts, StagePack,
    TargetPriority, TileType,
};
use crate::DataPackError;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct CompiledSkill {
    pub index: u8,
    pub name: String,
    pub sp_init: f32,
    pub sp_cost: f32,
    pub sp_type: SpType,
    pub trigger: SkillTrigger,
    pub duration_sec: f32,
    pub effects: CompiledEffectList,
    pub range_override: Option<CompiledRange>,
    pub behavior_id: BehaviorId,
}

#[derive(Clone, Debug)]
pub struct CompiledOperator {
    pub id: String,
    pub name: String,
    pub profession: Profession,
    pub position: DeployPosition,
    pub target_priority: TargetPriority,
    pub max_hp: f32,
    pub atk: f32,
    pub def: f32,
    pub res: f32,
    pub base_interval: f32,
    pub base_aspd: f32,
    pub block_cnt: i16,
    pub cost: i32,
    pub redeploy_sec: f32,
    pub taunt_level: i16,
    pub can_target_air: bool,
    pub can_target_ground: bool,
    pub damage_type: DamageType,
    pub windup_frames: f32,
    pub total_frames: f32,
    pub projectile_speed: f32,
    pub range: CompiledRange,
    pub passive_effects: CompiledEffectList,
    pub behavior_id: BehaviorId,
    pub skills: Vec<CompiledSkill>,
}

impl CompiledOperator {
    pub fn skill_by_index(&self, skill_index: u8) -> Option<(usize, &CompiledSkill)> {
        self.skills.iter().enumerate().find(|(_, s)| s.index == skill_index)
    }
}

#[derive(Clone, Debug)]
pub struct CompiledEnemy {
    pub id: String,
    pub name: String,
    pub motion: MotionMode,
    pub max_hp: f32,
    pub atk: f32,
    pub def: f32,
    pub res: f32,
    pub base_interval: f32,
    pub base_aspd: f32,
    pub move_speed: f32,
    pub mass_level: u8,
    pub range_radius: f32,
    pub life_point_reduce: i16,
    pub taunt_level: i16,
    pub damage_type: DamageType,
    pub windup_frames: f32,
    pub total_frames: f32,
    pub projectile_speed: f32,
    pub tags: u32,
    pub effects: CompiledEffectList,
    pub behavior_id: BehaviorId,
}

#[derive(Clone, Debug)]
pub struct CompiledWave {
    pub id: String,
    pub enemy_id: String,
    pub enemy_local_idx: u16,
    pub route_idx: u16,
    pub spawn_frame: u32,
    pub count: u16,
    pub interval_frames: u32,
    pub pre_delay_frames: u32,
    pub after_wave_idx: Option<u16>,
}

#[derive(Clone, Debug)]
pub struct CompiledStage {
    pub id: String,
    pub name: String,
    pub width: usize,
    pub height: usize,
    pub tiles: Vec<TileType>,
    pub routes: Vec<CompiledRoute>,
    pub waves: Vec<CompiledWave>,
    pub unique_enemy_ids: Vec<String>,
    pub consts: StageConsts,
}

impl CompiledStage {
    #[inline]
    pub fn tile_at(&self, col: i32, row: i32) -> TileType {
        if col < 0 || row < 0 || col as usize >= self.width || row as usize >= self.height {
            return TileType::Forbidden;
        }
        self.tiles[row as usize * self.width + col as usize]
    }

    pub fn recompute_routes_with_roadblocks(&self, roadblocks: &[u64; 4]) -> Vec<CompiledRoute> {
        let mut out = Vec::with_capacity(self.routes.len());
        for r in &self.routes {
            let rp = crate::schema::RoutePack {
                id: r.id.clone(),
                motion: r.motion,
                start: [r.start.0, r.start.1],
                end: [r.end.0, r.end.1],
                checkpoints: r
                    .checkpoints
                    .iter()
                    .map(|c| crate::schema::CheckpointPack {
                        kind: c.kind,
                        pos: [c.pos.0, c.pos.1],
                        time_sec: c.time_sec,
                        random_offset: [c.random_offset.0, c.random_offset.1],
                    })
                    .collect(),
            };
            out.push(CompiledRoute::compile(&rp, self.width, self.height, &self.tiles, roadblocks));
        }
        out
    }
}

/// Pluggable in-memory database supporting directory batch load,
/// incremental hot-registration, and JSON field-level overrides.
#[derive(Clone, Debug, Default)]
pub struct GameDatabase {
    raw_stages: HashMap<String, Value>,
    raw_operators: HashMap<String, Value>,
    raw_enemies: HashMap<String, Value>,
    overrides: Vec<OverridePack>,

    stages: HashMap<String, Arc<CompiledStage>>,
    operators: HashMap<String, Arc<CompiledOperator>>,
    enemies: HashMap<String, Arc<CompiledEnemy>>,

    behavior_names: HashMap<String, BehaviorId>,
    behavior_ids: HashMap<BehaviorId, String>,
    next_custom_behavior: u16,
}

impl GameDatabase {
    pub fn new() -> Self {
        let mut db = Self {
            next_custom_behavior: BehaviorId::CUSTOM_BASE,
            ..Default::default()
        };
        for (name, id) in [
            ("none", BehaviorId::NONE),
            ("mlynar_trait", BehaviorId::MLYNAR_TRAIT),
            ("mlynar_s3_true_dmg_trait", BehaviorId::MLYNAR_S3_TRUE_DMG_TRAIT),
            ("myrtle_s1_dp_gen", BehaviorId::MYRTLE_S1_DP_GEN),
            ("silverash_s3_truesilver", BehaviorId::SILVERASH_S3_TRUESILVER),
            ("boss_phase_revive", BehaviorId::BOSS_PHASE_REVIVE),
        ] {
            db.behavior_names.insert(name.to_string(), id);
            db.behavior_ids.insert(id, name.to_string());
        }
        db
    }

    pub fn resolve_behavior_id(&mut self, name: Option<&str>) -> BehaviorId {
        let Some(n) = name.map(str::trim).filter(|s| !s.is_empty()) else {
            return BehaviorId::NONE;
        };
        if let Some(id) = BehaviorId::from_builtin_name(n) {
            return id;
        }
        if let Some(&id) = self.behavior_names.get(n) {
            return id;
        }
        let id = BehaviorId(self.next_custom_behavior);
        self.next_custom_behavior = self.next_custom_behavior.saturating_add(1);
        self.behavior_names.insert(n.to_string(), id);
        self.behavior_ids.insert(id, n.to_string());
        id
    }

    pub fn behavior_name(&self, id: BehaviorId) -> Option<&str> {
        self.behavior_ids.get(&id).map(String::as_str)
    }

    pub fn load_pack_dir(&mut self, dir: impl AsRef<Path>) -> Result<(), DataPackError> {
        let root = dir.as_ref();
        for sub in ["operators", "enemies", "stages", "overrides"] {
            let p = root.join(sub);
            if !p.is_dir() {
                continue;
            }
            let mut entries: Vec<_> = fs::read_dir(&p)?
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|path| path.is_file())
                .collect();
            entries.sort();

            for path in entries {
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let value: Value = match ext.as_str() {
                    "json" => {
                        let text = fs::read_to_string(&path)?;
                        serde_json::from_str(&text)?
                    }
                    "msgpack" | "mpk" => {
                        let bytes = fs::read(&path)?;
                        rmp_serde::from_slice(&bytes)?
                    }
                    _ => continue,
                };

                match sub {
                    "operators" => self.register_operator_value(value)?,
                    "enemies" => self.register_enemy_value(value)?,
                    "stages" => self.register_stage_value(value)?,
                    "overrides" => {
                        if let Value::Array(arr) = value {
                            for item in arr {
                                self.register_override_value(item)?;
                            }
                        } else {
                            self.register_override_value(value)?;
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    pub fn register_operator_json(&mut self, json_str: &str) -> Result<String, DataPackError> {
        let val: Value = serde_json::from_str(json_str)?;
        let id = val
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| DataPackError::Validation("operator missing string field 'id'".into()))?
            .to_string();
        self.register_operator_value(val)?;
        Ok(id)
    }

    pub fn register_operator(&mut self, pack: OperatorPack) -> Result<(), DataPackError> {
        let val = serde_json::to_value(pack)?;
        self.register_operator_value(val)
    }

    pub fn register_operator_value(&mut self, mut value: Value) -> Result<(), DataPackError> {
        let id = value
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| DataPackError::Validation("operator missing string field 'id'".into()))?
            .to_string();
        for ov in &self.overrides {
            if ov.target_type == OverrideTarget::Operator && ov.id == id {
                json_merge(&mut value, &ov.patch);
            }
        }
        let pack: OperatorPack = serde_json::from_value(value.clone())?;
        let compiled = self.compile_operator(pack);
        self.raw_operators.insert(id.clone(), value);
        self.operators.insert(id, Arc::new(compiled));
        Ok(())
    }

    pub fn register_enemy_json(&mut self, json_str: &str) -> Result<String, DataPackError> {
        let val: Value = serde_json::from_str(json_str)?;
        let id = val
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| DataPackError::Validation("enemy missing string field 'id'".into()))?
            .to_string();
        self.register_enemy_value(val)?;
        Ok(id)
    }

    pub fn register_enemy(&mut self, pack: EnemyPack) -> Result<(), DataPackError> {
        let val = serde_json::to_value(pack)?;
        self.register_enemy_value(val)
    }

    pub fn register_enemy_value(&mut self, mut value: Value) -> Result<(), DataPackError> {
        let id = value
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| DataPackError::Validation("enemy missing string field 'id'".into()))?
            .to_string();
        for ov in &self.overrides {
            if ov.target_type == OverrideTarget::Enemy && ov.id == id {
                json_merge(&mut value, &ov.patch);
            }
        }
        let pack: EnemyPack = serde_json::from_value(value.clone())?;
        let compiled = self.compile_enemy(pack);
        self.raw_enemies.insert(id.clone(), value);
        self.enemies.insert(id, Arc::new(compiled));
        Ok(())
    }

    pub fn register_stage_json(&mut self, json_str: &str) -> Result<String, DataPackError> {
        let val: Value = serde_json::from_str(json_str)?;
        let id = val
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| DataPackError::Validation("stage missing string field 'id'".into()))?
            .to_string();
        self.register_stage_value(val)?;
        Ok(id)
    }

    pub fn register_stage(&mut self, pack: StagePack) -> Result<(), DataPackError> {
        let val = serde_json::to_value(pack)?;
        self.register_stage_value(val)
    }

    pub fn register_stage_value(&mut self, mut value: Value) -> Result<(), DataPackError> {
        let id = value
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| DataPackError::Validation("stage missing string field 'id'".into()))?
            .to_string();
        for ov in &self.overrides {
            if ov.target_type == OverrideTarget::Stage && ov.id == id {
                json_merge(&mut value, &ov.patch);
            }
        }
        let pack: StagePack = serde_json::from_value(value.clone())?;
        let compiled = self.compile_stage(pack)?;
        self.raw_stages.insert(id.clone(), value);
        self.stages.insert(id, Arc::new(compiled));
        Ok(())
    }

    pub fn register_override_json(&mut self, json_str: &str) -> Result<(), DataPackError> {
        let val: Value = serde_json::from_str(json_str)?;
        if let Value::Array(arr) = val {
            for item in arr {
                self.register_override_value(item)?;
            }
            Ok(())
        } else {
            self.register_override_value(val)
        }
    }

    pub fn register_override_value(&mut self, value: Value) -> Result<(), DataPackError> {
        let ov: OverridePack = serde_json::from_value(value)?;
        match ov.target_type {
            OverrideTarget::Operator => {
                if let Some(mut raw) = self.raw_operators.get(&ov.id).cloned() {
                    json_merge(&mut raw, &ov.patch);
                    let pack: OperatorPack = serde_json::from_value(raw.clone())?;
                    let compiled = self.compile_operator(pack);
                    self.raw_operators.insert(ov.id.clone(), raw);
                    self.operators.insert(ov.id.clone(), Arc::new(compiled));
                }
            }
            OverrideTarget::Enemy => {
                if let Some(mut raw) = self.raw_enemies.get(&ov.id).cloned() {
                    json_merge(&mut raw, &ov.patch);
                    let pack: EnemyPack = serde_json::from_value(raw.clone())?;
                    let compiled = self.compile_enemy(pack);
                    self.raw_enemies.insert(ov.id.clone(), raw);
                    self.enemies.insert(ov.id.clone(), Arc::new(compiled));
                }
            }
            OverrideTarget::Stage => {
                if let Some(mut raw) = self.raw_stages.get(&ov.id).cloned() {
                    json_merge(&mut raw, &ov.patch);
                    let pack: StagePack = serde_json::from_value(raw.clone())?;
                    let compiled = self.compile_stage(pack)?;
                    self.raw_stages.insert(ov.id.clone(), raw);
                    self.stages.insert(ov.id.clone(), Arc::new(compiled));
                }
            }
        }
        self.overrides.push(ov);
        Ok(())
    }

    #[inline]
    pub fn get_stage(&self, id: &str) -> Option<Arc<CompiledStage>> {
        self.stages.get(id).cloned()
    }

    #[inline]
    pub fn get_operator(&self, id: &str) -> Option<Arc<CompiledOperator>> {
        self.operators.get(id).cloned()
    }

    #[inline]
    pub fn get_enemy(&self, id: &str) -> Option<Arc<CompiledEnemy>> {
        self.enemies.get(id).cloned()
    }

    pub fn stage_ids(&self) -> Vec<String> {
        let mut v: Vec<_> = self.stages.keys().cloned().collect();
        v.sort();
        v
    }

    pub fn operator_ids(&self) -> Vec<String> {
        let mut v: Vec<_> = self.operators.keys().cloned().collect();
        v.sort();
        v
    }

    pub fn enemy_ids(&self) -> Vec<String> {
        let mut v: Vec<_> = self.enemies.keys().cloned().collect();
        v.sort();
        v
    }

    fn compile_operator(&mut self, pack: OperatorPack) -> CompiledOperator {
        let position = pack.effective_position();
        let (passive_effects, _) = compile_effects(&pack.passive_effects);
        let behavior_id = self.resolve_behavior_id(pack.behavior_id.as_deref());
        let range = CompiledRange::from_slices(&pack.range);

        let mut skills = Vec::with_capacity(pack.skills.len());
        for sk in pack.skills {
            let (effects, range_override) = compile_effects(&sk.effects);
            let sk_bid = self.resolve_behavior_id(sk.behavior_id.as_deref());
            skills.push(CompiledSkill {
                index: sk.index,
                name: sk.name,
                sp_init: sk.sp_init,
                sp_cost: sk.sp_cost,
                sp_type: sk.sp_type,
                trigger: sk.trigger,
                duration_sec: sk.duration_sec,
                effects,
                range_override,
                behavior_id: sk_bid,
            });
        }

        CompiledOperator {
            id: pack.id,
            name: pack.name,
            profession: pack.profession,
            position,
            target_priority: pack.target_priority,
            max_hp: pack.stats.max_hp,
            atk: pack.stats.atk,
            def: pack.stats.def,
            res: pack.stats.res,
            base_interval: pack.stats.base_interval,
            base_aspd: pack.stats.base_aspd,
            block_cnt: pack.stats.block_cnt,
            cost: pack.stats.cost,
            redeploy_sec: pack.stats.redeploy_sec,
            taunt_level: pack.stats.taunt_level,
            can_target_air: pack.stats.can_target_air,
            can_target_ground: pack.stats.can_target_ground,
            damage_type: pack.stats.damage_type,
            windup_frames: pack.frames.attack_windup,
            total_frames: pack.frames.attack_total,
            projectile_speed: pack.frames.projectile_speed,
            range,
            passive_effects,
            behavior_id,
            skills,
        }
    }

    fn compile_enemy(&mut self, pack: EnemyPack) -> CompiledEnemy {
        let tags = enemy_tags::from_strings(&pack.tags, pack.motion, pack.stats.range_radius);
        let (effects, _) = compile_effects(&pack.effects);
        let behavior_id = self.resolve_behavior_id(pack.behavior_id.as_deref());

        CompiledEnemy {
            id: pack.id,
            name: pack.name,
            motion: pack.motion,
            max_hp: pack.stats.max_hp,
            atk: pack.stats.atk,
            def: pack.stats.def,
            res: pack.stats.res,
            base_interval: pack.stats.base_interval,
            base_aspd: pack.stats.base_aspd,
            move_speed: pack.stats.move_speed,
            mass_level: pack.stats.mass_level,
            range_radius: pack.stats.range_radius,
            life_point_reduce: pack.stats.life_point_reduce,
            taunt_level: pack.stats.taunt_level,
            damage_type: pack.stats.damage_type,
            windup_frames: pack.frames.attack_windup,
            total_frames: pack.frames.attack_total,
            projectile_speed: pack.frames.projectile_speed,
            tags,
            effects,
            behavior_id,
        }
    }

    fn compile_stage(&self, pack: StagePack) -> Result<CompiledStage, DataPackError> {
        let height = pack.grid.len();
        if height == 0 {
            return Err(DataPackError::Validation(format!(
                "stage '{}' has empty grid",
                pack.id
            )));
        }
        let width = pack.grid[0].len();
        if width == 0 {
            return Err(DataPackError::Validation(format!(
                "stage '{}' has zero-width grid",
                pack.id
            )));
        }

        let mut tiles = Vec::with_capacity(width * height);
        let mut roadblocks = [0u64; 4];
        for (r, row) in pack.grid.iter().enumerate() {
            if row.len() != width {
                return Err(DataPackError::Validation(format!(
                    "stage '{}' row {} width {} != {}",
                    pack.id, r, row.len(), width
                )));
            }
            for (c, &t) in row.iter().enumerate() {
                if t == TileType::Roadblock {
                    let idx = r * width + c;
                    if idx < 256 {
                        roadblocks[idx >> 6] |= 1u64 << (idx & 63);
                    }
                }
                tiles.push(t);
            }
        }

        let mut route_map = HashMap::new();
        let mut routes = Vec::with_capacity(pack.routes.len());
        for (i, r) in pack.routes.iter().enumerate() {
            route_map.insert(r.id.clone(), i as u16);
            routes.push(CompiledRoute::compile(r, width, height, &tiles, &roadblocks));
        }

        let mut wave_id_map = HashMap::new();
        for (i, w) in pack.waves.iter().enumerate() {
            if !w.id.is_empty() {
                wave_id_map.insert(w.id.clone(), i as u16);
            }
        }

        let mut unique_enemy_ids = Vec::new();
        let mut enemy_idx_map = HashMap::new();
        let mut waves = Vec::with_capacity(pack.waves.len());

        for w in pack.waves {
            let Some(&route_idx) = route_map.get(&w.route_id) else {
                return Err(DataPackError::Validation(format!(
                    "stage '{}' wave references unknown route '{}'",
                    pack.id, w.route_id
                )));
            };
            let enemy_local_idx = *enemy_idx_map.entry(w.enemy_id.clone()).or_insert_with(|| {
                let idx = unique_enemy_ids.len() as u16;
                unique_enemy_ids.push(w.enemy_id.clone());
                idx
            });
            let after_wave_idx = w
                .after_wave
                .as_ref()
                .and_then(|aid| wave_id_map.get(aid).copied());

            waves.push(CompiledWave {
                id: w.id,
                enemy_id: w.enemy_id,
                enemy_local_idx,
                route_idx,
                spawn_frame: w.spawn_frame,
                count: w.count,
                interval_frames: w.interval_frames,
                pre_delay_frames: w.pre_delay_frames,
                after_wave_idx,
            });
        }

        Ok(CompiledStage {
            id: pack.id,
            name: pack.name,
            width,
            height,
            tiles,
            routes,
            waves,
            unique_enemy_ids,
            consts: pack.consts,
        })
    }
}
