use ark_behaviors::DefaultBehaviors;
use ark_core::{
    run_batch, Action, BattleOutcome, SimConfig, Simulator, TimedAction,
};
use ark_datapack::{Direction, GameDatabase};
use serde::Deserialize;
use std::fs;
use std::path::PathBuf;

#[derive(Deserialize)]
struct ReplayFile {
    stage_id: String,
    seed: u64,
    squad: Vec<(String, u8)>,
    actions: Vec<ReplayAction>,
    checkpoints: Vec<ReplayCheckpoint>,
}

#[derive(Deserialize)]
struct ReplayAction {
    frame: u32,
    #[serde(rename = "type")]
    action_type: String,
    op: u8,
    #[serde(default)]
    pos: Option<[i32; 2]>,
    #[serde(default)]
    dir: Option<String>,
}

#[derive(Deserialize)]
struct ReplayCheckpoint {
    frame: u32,
    #[serde(default)]
    dp: Option<i32>,
    #[serde(default)]
    kills: Option<u16>,
    #[serde(default = "default_tol")]
    tolerance_frames: u32,
}

fn default_tol() -> u32 {
    1
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn to_timed(actions: &[ReplayAction]) -> Vec<TimedAction> {
    actions
        .iter()
        .map(|a| {
            let act = match a.action_type.as_str() {
                "deploy" => {
                    let p = a.pos.unwrap_or([0, 0]);
                    let d = a.dir.as_deref().and_then(Direction::parse).unwrap_or(Direction::Right);
                    Action::Deploy { squad_idx: a.op, x: p[0], y: p[1], dir: d }
                }
                "skill" => Action::Skill { squad_idx: a.op },
                "retreat" => Action::Retreat { squad_idx: a.op },
                _ => Action::Wait,
            };
            TimedAction { frame: a.frame, action: act }
        })
        .collect()
}

#[test]
fn replay_main_1_7_checkpoints_and_jitter() {
    let root = workspace_root();
    let mut db = GameDatabase::new();
    db.load_pack_dir(root.join("packs")).unwrap();

    let text = fs::read_to_string(root.join("tests/replays/main_1-7_basic.json")).unwrap();
    let rf: ReplayFile = serde_json::from_str(&text).unwrap();
    let script = to_timed(&rf.actions);

    let mut sim = Simulator::new(
        &db,
        &rf.stage_id,
        &rf.squad,
        rf.seed,
        SimConfig::default(),
        DefaultBehaviors,
    )
    .unwrap();

    let mut cursor = 0usize;
    for cp in &rf.checkpoints {
        let start_f = cp.frame.saturating_sub(cp.tolerance_frames);
        let end_f = cp.frame + cp.tolerance_frames;
        let mut matched = false;

        while sim.state.frame <= end_f && sim.state.outcome == BattleOutcome::Running {
            while cursor < script.len() && script[cursor].frame == sim.state.frame {
                sim.apply(script[cursor].action);
                cursor += 1;
            }
            if sim.state.frame >= start_f {
                let dp_ok = cp.dp.map(|d| sim.state.dp() == d).unwrap_or(true);
                let kill_ok = cp.kills.map(|k| sim.state.kill_count >= k).unwrap_or(true);
                if dp_ok && kill_ok {
                    matched = true;
                    break;
                }
            }
            sim.step_one();
        }
        // If victory ended cleanly before end_f with required kills, count as matched.
        if !matched && sim.state.outcome == BattleOutcome::Victory {
            let kill_ok = cp.kills.map(|k| sim.state.kill_count >= k).unwrap_or(true);
            let dp_ok = cp.dp.map(|d| sim.state.dp() == d).unwrap_or(true);
            matched = kill_ok && dp_ok;
        }
        assert!(
            matched,
            "checkpoint frame={} failed (dp={} kills={} outcome={:?})",
            cp.frame, sim.state.dp(), sim.state.kill_count, sim.state.outcome
        );
    }

    // Jitter robustness test using Rayon run_batch (±3 frames)
    let mut jitter_scripts = Vec::new();
    for delta in -3i32..=3i32 {
        let js: Vec<TimedAction> = script
            .iter()
            .map(|ta| TimedAction {
                frame: (ta.frame as i32 + delta).max(1) as u32,
                action: ta.action,
            })
            .collect();
        jitter_scripts.push(js);
    }
    let seeds = vec![rf.seed; jitter_scripts.len()];
    let results = run_batch(
        &db,
        &rf.stage_id,
        &rf.squad,
        &jitter_scripts,
        &seeds,
        SimConfig::default(),
        0,
        DefaultBehaviors,
    )
    .unwrap();
    let wins = results
        .iter()
        .filter(|r| r.summary.outcome == BattleOutcome::Victory)
        .count();
    assert!(
        wins == results.len(),
        "expected all jittered main_1-7 runs to win, got {wins}/{}",
        results.len()
    );
}
