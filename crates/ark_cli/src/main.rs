use ark_behaviors::DefaultBehaviors;
use ark_core::{
    run_batch_with_assets, Action, BattleAssets, ClockMode, RoundingMode, SimConfig, Simulator,
    TimedAction, WorldState,
};
use ark_datapack::{Direction, GameDatabase};
use ark_maa_export::{export_copilot, ExportOptions};
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

#[derive(Parser)]
#[command(name = "ark-sim", about = "High-fidelity 30Hz Arknights battle simulator CLI")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run a single battle from a script JSON file.
    Run {
        #[arg(long, default_value = "./packs")]
        packs: PathBuf,
        #[arg(long)]
        stage: String,
        #[arg(long)]
        input: PathBuf,
        #[arg(long, default_value_t = 0)]
        seed: u64,
        #[arg(long, default_value = "unity_f32")]
        clock_mode: String,
        #[arg(long, default_value_t = false)]
        events: bool,
        #[arg(long)]
        max_frames: Option<u32>,
    },
    /// Stream JSONL scripts and run in parallel using Rayon.
    Batch {
        #[arg(long, default_value = "./packs")]
        packs: PathBuf,
        #[arg(long)]
        stage: String,
        #[arg(long)]
        input: PathBuf,
        #[arg(long, default_value_t = 0)]
        threads: usize,
        #[arg(long, default_value = "unity_f32")]
        clock_mode: String,
        #[arg(long)]
        max_frames: Option<u32>,
    },
    /// Run a script and export verified actions to MAA Copilot JSON.
    ExportMaa {
        #[arg(long, default_value = "./packs")]
        packs: PathBuf,
        #[arg(long)]
        stage: String,
        #[arg(long)]
        input: PathBuf,
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long, default_value_t = false)]
        speed_2x: bool,
        #[arg(long, default_value_t = false)]
        direct_click: bool,
    },
    /// Benchmark single-core latency, snapshot/restore, and multi-core batch throughput.
    Bench {
        #[arg(long, default_value = "./packs")]
        packs: PathBuf,
        #[arg(long, default_value = "main_1-7")]
        stage: String,
        #[arg(long, default_value_t = 4000)]
        runs: usize,
        #[arg(long, default_value_t = 10000)]
        frames: u32,
        #[arg(long, default_value_t = 0)]
        threads: usize,
    },
}

#[derive(Clone, Debug, Deserialize)]
struct ScriptFile {
    #[serde(default)]
    seed: u64,
    #[serde(default)]
    squad: Vec<SquadEntry>,
    #[serde(default)]
    actions: Vec<RawAction>,
    #[serde(default)]
    max_frames: Option<u32>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
enum SquadEntry {
    Tuple(String, u8),
    Object { id: String, skill: u8 },
}

impl SquadEntry {
    fn as_pair(&self) -> (&str, u8) {
        match self {
            Self::Tuple(id, sk) => (id.as_str(), *sk),
            Self::Object { id, skill } => (id.as_str(), *skill),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
struct RawAction {
    frame: u32,
    #[serde(rename = "type")]
    action_type: String,
    #[serde(alias = "squad_idx", alias = "op", default)]
    op: u8,
    #[serde(default)]
    pos: Option<[i32; 2]>,
    #[serde(default)]
    x: Option<i32>,
    #[serde(default)]
    y: Option<i32>,
    #[serde(default)]
    dir: Option<String>,
}

impl RawAction {
    fn to_timed_action(&self) -> TimedAction {
        let action = match self.action_type.to_ascii_lowercase().as_str() {
            "deploy" => {
                let (x, y) = if let Some(p) = self.pos {
                    (p[0], p[1])
                } else {
                    (self.x.unwrap_or(0), self.y.unwrap_or(0))
                };
                let dir = self
                    .dir
                    .as_deref()
                    .and_then(Direction::parse)
                    .unwrap_or(Direction::Right);
                Action::Deploy {
                    squad_idx: self.op,
                    x,
                    y,
                    dir,
                }
            }
            "skill" => Action::Skill { squad_idx: self.op },
            "retreat" => Action::Retreat { squad_idx: self.op },
            _ => Action::Wait,
        };
        TimedAction {
            frame: self.frame,
            action,
        }
    }
}

#[derive(Serialize)]
struct RunOutput {
    stage: String,
    seed: u64,
    summary: ark_core::BattleSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    events: Option<Vec<ark_core::SimEvent>>,
}

fn parse_clock_mode(s: &str) -> ClockMode {
    match s.to_ascii_lowercase().as_str() {
        "exact_tick" | "exact" => ClockMode::ExactTick,
        _ => ClockMode::UnityF32,
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Run {
            packs,
            stage,
            input,
            seed,
            clock_mode,
            events,
            max_frames,
        } => {
            let mut db = GameDatabase::new();
            db.load_pack_dir(&packs)?;
            let sf: ScriptFile = serde_json::from_str(&fs::read_to_string(&input)?)?;
            let squad: Vec<(&str, u8)> = sf.squad.iter().map(SquadEntry::as_pair).collect();
            let actions: Vec<TimedAction> = sf.actions.iter().map(RawAction::to_timed_action).collect();
            let use_seed = if seed != 0 { seed } else { sf.seed };

            let config = SimConfig {
                clock_mode: parse_clock_mode(&clock_mode),
                rounding_mode: RoundingMode::HalfToEven,
                record_events: events,
                max_frames_override: max_frames.or(sf.max_frames),
            };

            let mut sim = Simulator::new(&db, &stage, &squad, use_seed, config, DefaultBehaviors)?;
            let summary = sim.run_script(&actions, config.max_frames_override);
            let out = RunOutput {
                stage,
                seed: use_seed,
                summary,
                events: events.then(|| sim.drain_events()),
            };
            println!("{}", serde_json::to_string_pretty(&out)?);
        }

        Commands::Batch {
            packs,
            stage,
            input,
            threads,
            clock_mode,
            max_frames,
        } => {
            let mut db = GameDatabase::new();
            db.load_pack_dir(&packs)?;
            let file = fs::File::open(&input)?;
            let reader = io::BufReader::new(file);

            let mut parsed_lines: Vec<ScriptFile> = Vec::new();
            for line in reader.lines() {
                let raw = line?;
                let l = raw.trim_start_matches('\u{feff}').trim();
                if l.is_empty() {
                    continue;
                }
                parsed_lines.push(serde_json::from_str(l)?);
            }
            if parsed_lines.is_empty() {
                return Ok(());
            }

            let squad: Vec<(&str, u8)> = parsed_lines[0].squad.iter().map(SquadEntry::as_pair).collect();
            let assets = Arc::new(BattleAssets::resolve(&db, &stage, &squad, max_frames)?);
            let scripts: Vec<Vec<TimedAction>> = parsed_lines
                .iter()
                .map(|sf| sf.actions.iter().map(RawAction::to_timed_action).collect())
                .collect();
            let seeds: Vec<u64> = parsed_lines.iter().map(|sf| sf.seed).collect();

            let config = SimConfig {
                clock_mode: parse_clock_mode(&clock_mode),
                rounding_mode: RoundingMode::HalfToEven,
                record_events: false,
                max_frames_override: max_frames,
            };

            let results = run_batch_with_assets(
                assets,
                &scripts,
                &seeds,
                config,
                threads,
                DefaultBehaviors,
            )?;

            let stdout = io::stdout();
            let mut handle = stdout.lock();
            for r in results {
                writeln!(handle, "{}", serde_json::to_string(&r)?)?;
            }
        }

        Commands::ExportMaa {
            packs,
            stage,
            input,
            out,
            speed_2x,
            direct_click,
        } => {
            let mut db = GameDatabase::new();
            db.load_pack_dir(&packs)?;
            let sf: ScriptFile = serde_json::from_str(&fs::read_to_string(&input)?)?;
            let squad: Vec<(&str, u8)> = sf.squad.iter().map(SquadEntry::as_pair).collect();
            let actions: Vec<TimedAction> = sf.actions.iter().map(RawAction::to_timed_action).collect();

            let config = SimConfig {
                record_events: true,
                max_frames_override: sf.max_frames,
                ..SimConfig::default()
            };
            let mut sim = Simulator::new(&db, &stage, &squad, sf.seed, config, DefaultBehaviors)?;
            let _ = sim.run_script(&actions, config.max_frames_override);
            let events = sim.drain_events();

            let opts = ExportOptions {
                stage_name: stage.clone(),
                doc_title: format!("ark_sim {stage}"),
                doc_details: "Exported from verified ark_sim frame timeline".into(),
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
            let json = serde_json::to_string_pretty(&copilot)?;
            if let Some(path) = out {
                fs::write(path, json)?;
            } else {
                println!("{json}");
            }
        }

        Commands::Bench {
            packs,
            stage,
            runs,
            frames,
            threads,
        } => {
            let mut db = GameDatabase::new();
            db.load_pack_dir(&packs)?;

            let op_ids = db.operator_ids();
            let squad: Vec<(&str, u8)> = if db.get_operator("char_151_myrtle").is_some()
                && db.get_operator("char_103_angel").is_some()
            {
                vec![("char_151_myrtle", 1), ("char_103_angel", 3)]
            } else {
                op_ids
                    .iter()
                    .take(2)
                    .map(|id| {
                        let sk = db
                            .get_operator(id)
                            .and_then(|o| o.skills.first().map(|s| s.index))
                            .unwrap_or(0);
                        (id.as_str(), sk)
                    })
                    .collect()
            };

            let active_script: Vec<TimedAction> = if stage == "main_1-7" && squad.len() >= 2 {
                vec![
                    TimedAction { frame: 1, action: Action::Deploy { squad_idx: 0, x: 2, y: 1, dir: Direction::Right } },
                    TimedAction { frame: 300, action: Action::Deploy { squad_idx: 1, x: 3, y: 2, dir: Direction::Right } },
                    TimedAction { frame: 305, action: Action::Skill { squad_idx: 0 } },
                ]
            } else {
                Vec::new()
            };

            let assets = Arc::new(BattleAssets::resolve(&db, &stage, &squad, Some(frames))?);

            // 1) WorldState size
            let ws_bytes = std::mem::size_of::<WorldState>();

            // 2) Single-core active-combat latency (restore from snapshot + run real battles to completion)
            let config = SimConfig {
                record_events: false,
                max_frames_override: Some(frames),
                ..SimConfig::default()
            };
            let mut bench_sim = Simulator::from_assets(Arc::clone(&assets), 0, config, DefaultBehaviors);
            let init_snap = bench_sim.snapshot();
            let t0 = Instant::now();
            let single_iters = 200u32;
            let mut total_frames = 0u64;
            let mut total_kills = 0u64;
            for _ in 0..single_iters {
                bench_sim.restore(&init_snap);
                let summary = bench_sim.run_script(&active_script, Some(frames));
                total_frames += summary.frame as u64;
                total_kills += summary.kill_count as u64;
            }
            let single_elapsed = t0.elapsed();
            let ns_per_frame = single_elapsed.as_nanos() as f64 / total_frames.max(1) as f64;
            let ms_per_10k = ns_per_frame * 10_000.0 / 1_000_000.0;

            // 3) snapshot / restore benchmark (mid-combat snapshot)
            let mut sim = Simulator::from_assets(Arc::clone(&assets), 0, config, DefaultBehaviors);
            for ta in &active_script {
                if ta.frame <= 350 {
                    while sim.state.frame < ta.frame {
                        sim.step_one();
                    }
                    sim.apply(ta.action);
                }
            }
            sim.step(50);
            let t_snap = Instant::now();
            let snap_iters = 50_000u32;
            let mut snap = sim.snapshot();
            for _ in 0..snap_iters {
                std::hint::black_box(&snap);
                snap = sim.snapshot();
                sim.restore(&snap);
            }
            let snap_us = t_snap.elapsed().as_secs_f64() * 1_000_000.0 / snap_iters as f64;

            // 4) Multi-core batch throughput (real winning scripts)
            let scripts: Vec<Vec<TimedAction>> = (0..runs).map(|_| active_script.clone()).collect();
            let seeds: Vec<u64> = (0..runs).map(|i| i as u64).collect();
            let t_batch = Instant::now();
            let results = run_batch_with_assets(
                Arc::clone(&assets),
                &scripts,
                &seeds,
                config,
                threads,
                DefaultBehaviors,
            )?;
            let batch_elapsed = t_batch.elapsed();
            let games_per_sec = results.len() as f64 / batch_elapsed.as_secs_f64();
            let wins = results.iter().filter(|r| r.summary.outcome == ark_core::BattleOutcome::Victory).count();

            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "stage": stage,
                    "world_state_bytes": ws_bytes,
                    "world_state_kb": (ws_bytes as f64) / 1024.0,
                    "single_core_total_frames": total_frames,
                    "single_core_total_kills": total_kills,
                    "single_core_active_ns_per_frame": ns_per_frame,
                    "single_core_active_ms_per_10k_frames": ms_per_10k,
                    "snapshot_restore_pair_us": snap_us,
                    "batch_runs": runs,
                    "batch_wins": wins,
                    "batch_frames_cap": frames,
                    "batch_threads": threads,
                    "batch_elapsed_ms": batch_elapsed.as_secs_f64() * 1000.0,
                    "batch_games_per_sec": games_per_sec
                }))?
            );
        }
    }

    Ok(())
}
