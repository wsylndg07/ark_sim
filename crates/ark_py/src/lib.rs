use ark_behaviors::DefaultBehaviors;
use ark_core::{
    run_batch as core_run_batch, Action as CoreAction, BehaviorContext, BehaviorDispatcher,
    BehaviorUnit, ClockMode, RoundingMode, SimConfig, Simulator as CoreSimulator, TimedAction,
    WorldState,
};
use ark_datapack::{BehaviorId, Direction, GameDatabase as CoreGameDatabase};
use ark_maa_export::{export_copilot, ExportOptions};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

// ---------------------------------------------------------------------------
// JSON <-> Python value helpers
// ---------------------------------------------------------------------------

fn py_to_json(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    if obj.is_none() {
        Ok(Value::Null)
    } else if let Ok(b) = obj.cast::<PyBool>() {
        Ok(Value::Bool(b.is_true()))
    } else if let Ok(i) = obj.cast::<PyInt>() {
        if let Ok(v) = i.extract::<i64>() {
            Ok(Value::from(v))
        } else {
            let v: u64 = i.extract()?;
            Ok(Value::from(v))
        }
    } else if let Ok(f) = obj.cast::<PyFloat>() {
        let v = f.value();
        Ok(serde_json::Number::from_f64(v)
            .map(Value::Number)
            .unwrap_or(Value::Null))
    } else if let Ok(s) = obj.cast::<PyString>() {
        Ok(Value::String(s.to_str()?.to_string()))
    } else if let Ok(list) = obj.cast::<PyList>() {
        let mut out = Vec::with_capacity(list.len());
        for item in list.iter() {
            out.push(py_to_json(&item)?);
        }
        Ok(Value::Array(out))
    } else if let Ok(tup) = obj.cast::<PyTuple>() {
        let mut out = Vec::with_capacity(tup.len());
        for item in tup.iter() {
            out.push(py_to_json(&item)?);
        }
        Ok(Value::Array(out))
    } else if let Ok(dict) = obj.cast::<PyDict>() {
        let mut map = Map::with_capacity(dict.len());
        for (k, v) in dict.iter() {
            let key = k.str()?.to_str()?.to_string();
            map.insert(key, py_to_json(&v)?);
        }
        Ok(Value::Object(map))
    } else {
        Err(PyValueError::new_err(format!(
            "unsupported Python type for JSON conversion: {}",
            obj.get_type().name()?
        )))
    }
}

fn py_data_to_json_value(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    if let Ok(s) = obj.cast::<PyString>() {
        let text = s.to_str()?;
        serde_json::from_str(text).map_err(|e| PyValueError::new_err(format!("invalid JSON: {e}")))
    } else {
        py_to_json(obj)
    }
}

fn json_to_py(py: Python<'_>, val: &Value) -> PyResult<Py<PyAny>> {
    match val {
        Value::Null => Ok(py.None()),
        Value::Bool(b) => Ok((*b).into_pyobject(py)?.to_owned().into_any().unbind()),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(i.into_pyobject(py)?.into_any().unbind())
            } else if let Some(u) = n.as_u64() {
                Ok(u.into_pyobject(py)?.into_any().unbind())
            } else {
                let f = n.as_f64().unwrap_or(0.0);
                Ok(f.into_pyobject(py)?.into_any().unbind())
            }
        }
        Value::String(s) => Ok(PyString::new(py, s).into_any().unbind()),
        Value::Array(arr) => {
            let list = PyList::empty(py);
            for item in arr {
                list.append(json_to_py(py, item)?)?;
            }
            Ok(list.into_any().unbind())
        }
        Value::Object(map) => {
            let dict = PyDict::new(py);
            for (k, v) in map {
                dict.set_item(k, json_to_py(py, v)?)?;
            }
            Ok(dict.into_any().unbind())
        }
    }
}

fn parse_clock_mode(s: &str) -> PyResult<ClockMode> {
    match s.to_ascii_lowercase().as_str() {
        "unity_f32" | "unity" => Ok(ClockMode::UnityF32),
        "exact_tick" | "exact" => Ok(ClockMode::ExactTick),
        other => Err(PyValueError::new_err(format!("unknown clock_mode: {other}"))),
    }
}

fn parse_rounding_mode(s: Option<&str>) -> PyResult<RoundingMode> {
    match s.map(|v| v.to_ascii_lowercase()).as_deref() {
        None | Some("half_to_even") | Some("bankers") => Ok(RoundingMode::HalfToEven),
        Some("half_away_from_zero") | Some("traditional") => Ok(RoundingMode::HalfAwayFromZero),
        Some(other) => Err(PyValueError::new_err(format!("unknown rounding_mode: {other}"))),
    }
}

// ---------------------------------------------------------------------------
// Hybrid Dispatcher: Zero-cost DefaultBehaviors + optional Python callbacks
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct PyHybridDispatcher {
    /// When empty, zero Python GIL calls happen anywhere in the tick loop.
    hooks: Arc<RwLock<HashMap<BehaviorId, Py<PyAny>>>>,
}

impl PyHybridDispatcher {
    fn invoke_hook(&self, hook_name: &str, id: BehaviorId, ctx: &mut BehaviorContext<'_>) {
        if self.hooks.read().unwrap().is_empty() {
            return;
        }
        let cb_opt = self.hooks.read().unwrap().get(&id).map(|cb| {
            Python::attach(|py| cb.clone_ref(py))
        });
        let Some(cb) = cb_opt else {
            return;
        };
        Python::attach(|py| {
            let info = PyDict::new(py);
            let _ = info.set_item("hook", hook_name);
            let _ = info.set_item("behavior_id", id.0);
            let _ = info.set_item("frame", ctx.state.frame);
            let _ = info.set_item("dp", ctx.state.dp());
            match ctx.self_unit {
                BehaviorUnit::Operator(h) => {
                    let _ = info.set_item("unit_kind", "operator");
                    let _ = info.set_item("unit_index", h.index);
                    if let Some(op) = ctx.state.operators.get(h) {
                        let _ = info.set_item("hp", op.hp);
                        let _ = info.set_item("skill_active", op.skill_active);
                    }
                }
                BehaviorUnit::Enemy(h) => {
                    let _ = info.set_item("unit_kind", "enemy");
                    let _ = info.set_item("unit_index", h.index);
                    if let Some(e) = ctx.state.enemies.get(h) {
                        let _ = info.set_item("hp", e.hp);
                    }
                }
            }
            let _ = cb.call1(py, (info,));
        });
    }
}

impl BehaviorDispatcher for PyHybridDispatcher {
    fn on_deploy(&self, id: BehaviorId, ctx: &mut BehaviorContext<'_>) {
        DefaultBehaviors.on_deploy(id, ctx);
        self.invoke_hook("on_deploy", id, ctx);
    }

    fn on_tick(&self, id: BehaviorId, ctx: &mut BehaviorContext<'_>) {
        DefaultBehaviors.on_tick(id, ctx);
        self.invoke_hook("on_tick", id, ctx);
    }

    fn on_skill_start(&self, id: BehaviorId, ctx: &mut BehaviorContext<'_>) {
        DefaultBehaviors.on_skill_start(id, ctx);
        self.invoke_hook("on_skill_start", id, ctx);
    }

    fn on_skill_end(&self, id: BehaviorId, ctx: &mut BehaviorContext<'_>) {
        DefaultBehaviors.on_skill_end(id, ctx);
        self.invoke_hook("on_skill_end", id, ctx);
    }

    fn on_attack_hit(&self, id: BehaviorId, ctx: &mut BehaviorContext<'_>, target: ark_core::UnitHandle) {
        DefaultBehaviors.on_attack_hit(id, ctx, target);
        self.invoke_hook("on_attack_hit", id, ctx);
    }

    fn on_lethal(&self, id: BehaviorId, ctx: &mut BehaviorContext<'_>) -> bool {
        let survived = DefaultBehaviors.on_lethal(id, ctx);
        if !survived {
            self.invoke_hook("on_lethal", id, ctx);
        }
        survived
    }
}

// ---------------------------------------------------------------------------
// Python Classes
// ---------------------------------------------------------------------------

#[pyclass(name = "GameDatabase")]
#[derive(Clone)]
pub struct PyGameDatabase {
    inner: Arc<RwLock<CoreGameDatabase>>,
}

#[pymethods]
impl PyGameDatabase {
    #[new]
    fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(CoreGameDatabase::new())),
        }
    }

    fn load_pack_dir(&self, path: &str) -> PyResult<()> {
        self.inner
            .write()
            .unwrap()
            .load_pack_dir(path)
            .map_err(|e| PyValueError::new_err(e.to_string()))
    }

    fn register_stage(&self, data: &Bound<'_, PyAny>) -> PyResult<String> {
        let val = py_data_to_json_value(data)?;
        let id = val
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| PyValueError::new_err("stage missing 'id'"))?
            .to_string();
        self.inner
            .write()
            .unwrap()
            .register_stage_value(val)
            .map_err(|e| PyValueError::new_err(e.to_string()))?;
        Ok(id)
    }

    fn register_operator(&self, data: &Bound<'_, PyAny>) -> PyResult<String> {
        let val = py_data_to_json_value(data)?;
        let id = val
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| PyValueError::new_err("operator missing 'id'"))?
            .to_string();
        self.inner
            .write()
            .unwrap()
            .register_operator_value(val)
            .map_err(|e| PyValueError::new_err(e.to_string()))?;
        Ok(id)
    }

    fn register_enemy(&self, data: &Bound<'_, PyAny>) -> PyResult<String> {
        let val = py_data_to_json_value(data)?;
        let id = val
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| PyValueError::new_err("enemy missing 'id'"))?
            .to_string();
        self.inner
            .write()
            .unwrap()
            .register_enemy_value(val)
            .map_err(|e| PyValueError::new_err(e.to_string()))?;
        Ok(id)
    }

    fn register_override(&self, data: &Bound<'_, PyAny>) -> PyResult<()> {
        let val = py_data_to_json_value(data)?;
        let mut db = self.inner.write().unwrap();
        if let Value::Array(arr) = val {
            for item in arr {
                db.register_override_value(item)
                    .map_err(|e| PyValueError::new_err(e.to_string()))?;
            }
            Ok(())
        } else {
            db.register_override_value(val)
                .map_err(|e| PyValueError::new_err(e.to_string()))
        }
    }

    fn stage_ids(&self) -> Vec<String> {
        self.inner.read().unwrap().stage_ids()
    }

    fn operator_ids(&self) -> Vec<String> {
        self.inner.read().unwrap().operator_ids()
    }

    fn enemy_ids(&self) -> Vec<String> {
        self.inner.read().unwrap().enemy_ids()
    }
}

#[pyclass(name = "Action", from_py_object)]
#[derive(Copy, Clone, Debug)]
pub struct PyAction {
    inner: CoreAction,
}

#[pymethods]
impl PyAction {
    #[staticmethod]
    fn deploy(squad_idx: u8, x: i32, y: i32, direction: &str) -> PyResult<Self> {
        let dir = Direction::parse(direction)
            .ok_or_else(|| PyValueError::new_err(format!("invalid direction: {direction}")))?;
        Ok(Self {
            inner: CoreAction::Deploy {
                squad_idx,
                x,
                y,
                dir,
            },
        })
    }

    #[staticmethod]
    fn skill(squad_idx: u8) -> Self {
        Self {
            inner: CoreAction::Skill { squad_idx },
        }
    }

    #[staticmethod]
    fn retreat(squad_idx: u8) -> Self {
        Self {
            inner: CoreAction::Retreat { squad_idx },
        }
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.inner)
    }
}

#[pyclass(name = "Snapshot")]
#[derive(Clone)]
pub struct PySnapshot {
    inner: WorldState,
}

#[pymethods]
impl PySnapshot {
    #[getter]
    fn frame(&self) -> u32 {
        self.inner.frame
    }
    #[getter]
    fn dp(&self) -> i32 {
        self.inner.dp()
    }
}

#[pyclass(name = "Simulator", unsendable)]
pub struct PySimulator {
    db: Arc<RwLock<CoreGameDatabase>>,
    inner: CoreSimulator<PyHybridDispatcher>,
    hooks: Arc<RwLock<HashMap<BehaviorId, Py<PyAny>>>>,
}

#[pymethods]
impl PySimulator {
    #[new]
    #[pyo3(signature = (db, stage_id, squad, seed=0, clock_mode="unity_f32", rounding_mode=None, record_events=true, max_frames=None))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        db: &PyGameDatabase,
        stage_id: &str,
        squad: Vec<(String, u8)>,
        seed: u64,
        clock_mode: &str,
        rounding_mode: Option<&str>,
        record_events: bool,
        max_frames: Option<u32>,
    ) -> PyResult<Self> {
        let cm = parse_clock_mode(clock_mode)?;
        let rm = parse_rounding_mode(rounding_mode)?;
        let config = SimConfig {
            clock_mode: cm,
            rounding_mode: rm,
            record_events,
            max_frames_override: max_frames,
        };
        let hooks = Arc::new(RwLock::new(HashMap::new()));
        let dispatcher = PyHybridDispatcher {
            hooks: Arc::clone(&hooks),
        };
        let db_guard = db.inner.read().unwrap();
        let sim = CoreSimulator::new(&db_guard, stage_id, &squad, seed, config, dispatcher)
            .map_err(|e| PyValueError::new_err(e.to_string()))?;
        drop(db_guard);
        Ok(Self {
            db: Arc::clone(&db.inner),
            inner: sim,
            hooks,
        })
    }

    #[pyo3(signature = (frames=1))]
    fn step(&mut self, frames: u32) -> &'static str {
        match self.inner.step(frames) {
            ark_core::BattleOutcome::Running => "running",
            ark_core::BattleOutcome::Victory => "victory",
            ark_core::BattleOutcome::Defeat => "defeat",
        }
    }

    fn apply(&mut self, action: &PyAction) -> bool {
        self.inner.apply(action.inner)
    }

    fn snapshot(&self) -> PySnapshot {
        PySnapshot {
            inner: self.inner.snapshot(),
        }
    }

    fn restore(&mut self, snap: &PySnapshot) {
        self.inner.restore(&snap.inner);
    }

    fn register_behavior_hook(&self, behavior_name: &str, callback: Py<PyAny>) {
        let id = self.db.write().unwrap().resolve_behavior_id(Some(behavior_name));
        self.hooks.write().unwrap().insert(id, callback);
    }

    fn state(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let ws = self.inner.state();
        let root = PyDict::new(py);
        root.set_item("frame", ws.frame)?;
        root.set_item("dp", ws.dp())?;
        root.set_item("dp_milli", ws.dp_milli)?;
        root.set_item("life_points", ws.life_points)?;
        root.set_item("kill_count", ws.kill_count)?;
        root.set_item("leak_count", ws.leak_count)?;
        root.set_item(
            "outcome",
            match ws.outcome {
                ark_core::BattleOutcome::Running => "running",
                ark_core::BattleOutcome::Victory => "victory",
                ark_core::BattleOutcome::Defeat => "defeat",
            },
        )?;

        let ops_list = PyList::empty(py);
        let mut op_handles = [ark_core::UnitHandle::INVALID; ark_core::MAX_OPERATORS];
        let op_n = ws.operators.collect_handles(&mut op_handles);
        for &h in &op_handles[..op_n] {
            let o = ws.operators.get(h).unwrap();
            let d = PyDict::new(py);
            d.set_item("squad_idx", o.squad_idx)?;
            d.set_item("id", &self.inner.assets.squad_ops[o.op_idx as usize].id)?;
            d.set_item("x", o.x)?;
            d.set_item("y", o.y)?;
            d.set_item("dir", o.dir.as_str())?;
            d.set_item("hp", o.hp)?;
            d.set_item("max_hp", o.eff.max_hp)?;
            d.set_item("atk", o.eff.atk)?;
            d.set_item("def", o.eff.def)?;
            d.set_item("sp", o.sp)?;
            d.set_item("skill_ready", o.skill_ready)?;
            d.set_item("skill_active", o.skill_active)?;
            d.set_item("blocked_count", o.blocked_count)?;
            d.set_item("deploy_seq", o.deploy_seq)?;
            ops_list.append(d)?;
        }
        root.set_item("operators", ops_list)?;

        let e_list = PyList::empty(py);
        let mut e_handles = [ark_core::UnitHandle::INVALID; ark_core::MAX_ENEMIES];
        let e_n = ws.enemies.collect_handles(&mut e_handles);
        for &h in &e_handles[..e_n] {
            let e = ws.enemies.get(h).unwrap();
            let d = PyDict::new(py);
            d.set_item("index", h.index)?;
            d.set_item("id", &self.inner.assets.stage_enemies[e.enemy_idx as usize].id)?;
            d.set_item("x", e.x)?;
            d.set_item("y", e.y)?;
            d.set_item("hp", e.hp)?;
            d.set_item("max_hp", e.eff.max_hp)?;
            d.set_item("dist_to_goal", e.dist_to_goal)?;
            d.set_item("blocked", e.blocked_by.is_valid())?;
            e_list.append(d)?;
        }
        root.set_item("enemies", e_list)?;

        Ok(root.into_any().unbind())
    }

    fn drain_events(&mut self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let events = self.inner.drain_events();
        let val = serde_json::to_value(events)
            .map_err(|e| PyValueError::new_err(e.to_string()))?;
        json_to_py(py, &val)
    }

    #[getter]
    fn frame(&self) -> u32 {
        self.inner.state.frame
    }

    #[getter]
    fn dp(&self) -> i32 {
        self.inner.state.dp()
    }

    #[getter]
    fn life_points(&self) -> i16 {
        self.inner.state.life_points
    }

    #[getter]
    fn kill_count(&self) -> u16 {
        self.inner.state.kill_count
    }

    #[getter]
    fn outcome(&self) -> &'static str {
        match self.inner.state.outcome {
            ark_core::BattleOutcome::Running => "running",
            ark_core::BattleOutcome::Victory => "victory",
            ark_core::BattleOutcome::Defeat => "defeat",
        }
    }
}

/// Multi-core parallel batch replay releasing the Python GIL (Section 8.1).
#[pyfunction]
#[pyo3(signature = (db, stage_id, squad, scripts, seeds=None, threads=0, clock_mode="unity_f32", rounding_mode=None, max_frames=None))]
#[allow(clippy::too_many_arguments)]
fn run_batch(
    py: Python<'_>,
    db: &PyGameDatabase,
    stage_id: &str,
    squad: Vec<(String, u8)>,
    scripts: Vec<Vec<(u32, PyAction)>>,
    seeds: Option<Vec<u64>>,
    threads: usize,
    clock_mode: &str,
    rounding_mode: Option<&str>,
    max_frames: Option<u32>,
) -> PyResult<Py<PyAny>> {
    let cm = parse_clock_mode(clock_mode)?;
    let rm = parse_rounding_mode(rounding_mode)?;
    let config = SimConfig {
        clock_mode: cm,
        rounding_mode: rm,
        record_events: false,
        max_frames_override: max_frames,
    };

    let core_scripts: Vec<Vec<TimedAction>> = scripts
        .into_iter()
        .map(|s| {
            s.into_iter()
                .map(|(frame, act)| TimedAction {
                    frame,
                    action: act.inner,
                })
                .collect()
        })
        .collect();
    let core_seeds = seeds.unwrap_or_else(|| vec![0; core_scripts.len()]);
    let db_snapshot = db.inner.read().unwrap().clone();
    let stage_id_owned = stage_id.to_string();

    let results = py
        .detach(move || {
            core_run_batch(
                &db_snapshot,
                &stage_id_owned,
                &squad,
                &core_scripts,
                &core_seeds,
                config,
                threads,
                DefaultBehaviors,
            )
        })
        .map_err(|e| PyValueError::new_err(e.to_string()))?;

    let val = serde_json::to_value(results).map_err(|e| PyValueError::new_err(e.to_string()))?;
    json_to_py(py, &val)
}

/// Export verified frame script to MAA Copilot JSON dict.
#[pyfunction]
#[pyo3(signature = (db, stage_id, squad, script, seed=0, speed_2x=false, direct_click=false, max_frames=None))]
#[allow(clippy::too_many_arguments)]
fn export_maa(
    py: Python<'_>,
    db: &PyGameDatabase,
    stage_id: &str,
    squad: Vec<(String, u8)>,
    script: Vec<(u32, PyAction)>,
    seed: u64,
    speed_2x: bool,
    direct_click: bool,
    max_frames: Option<u32>,
) -> PyResult<Py<PyAny>> {
    let actions: Vec<TimedAction> = script
        .into_iter()
        .map(|(frame, act)| TimedAction {
            frame,
            action: act.inner,
        })
        .collect();
    let config = SimConfig {
        record_events: true,
        max_frames_override: max_frames,
        ..SimConfig::default()
    };
    let db_guard = db.inner.read().unwrap();
    let mut sim = CoreSimulator::new(&db_guard, stage_id, &squad, seed, config, DefaultBehaviors)
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
    drop(db_guard);
    let _ = sim.run_script(&actions, config.max_frames_override);
    let events = sim.drain_events();

    let opts = ExportOptions {
        stage_name: stage_id.to_string(),
        doc_title: format!("ark_sim {stage_id}"),
        speed_2x,
        direct_click_mode: direct_click,
        ..Default::default()
    };
    let copilot = export_copilot(
        &sim.assets.stage,
        &sim.assets.squad_ops,
        &sim.assets.squad_skill_slots,
        &actions,
        &events,
        &opts,
    );
    let val = serde_json::to_value(copilot).map_err(|e| PyValueError::new_err(e.to_string()))?;
    json_to_py(py, &val)
}

#[pymodule]
fn ark_sim(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyGameDatabase>()?;
    m.add_class::<PyAction>()?;
    m.add_class::<PySnapshot>()?;
    m.add_class::<PySimulator>()?;
    m.add_function(wrap_pyfunction!(run_batch, m)?)?;
    m.add_function(wrap_pyfunction!(export_maa, m)?)?;
    Ok(())
}
