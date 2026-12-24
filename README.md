# `ark_sim`

High-fidelity, deterministic **30Hz** headless *Arknights* battle simulation engine written in **Rust**, featuring pluggable `DataPack` loading, microsecond `WorldState` snapshot/restore, Rayon multi-core batch replay, native **PyO3** Python bindings, and **MAA Copilot JSON** export.

See the full design specification in [`docs/arknights_simulator_tech_spec.md`](docs/arknights_simulator_tech_spec.md).

> **For AI Agents**: Read [`AGENT_GUIDE.md`](AGENT_GUIDE.md) (or start from [`llms.txt`](llms.txt)) and validate inputs against the JSON Schemas in [`schemas/`](schemas/).

## Key Highlights & Benchmarks

Measured on a 16-thread Windows machine (`release` build, `main_1-7` active winning combat scripts):

| Metric | Result |
| :--- | :--- |
| **`WorldState` size** | **59,632 bytes (58.23 KB)** — flat zero-heap layout |
| **`snapshot()` + `restore()` pair** | **1.42 µs** (~0.71 µs each) |
| **Single-core active combat** | **1.74 ms / 10,000 frames** (174 ns/frame) |
| **Multi-core `run_batch` (Rayon)** | **49,369 games/sec** (4,000 full battles in 81.0 ms) |
| **Python `ark_sim.run_batch` (GIL detached)** | **38,711 games/sec** (1,000 full battles in 25.8 ms) |

## Workspace Structure

```text
ark_sim/
├── Cargo.toml                  # Rust workspace
├── pyproject.toml              # maturin config for PyO3 package
├── docs/
│   └── arknights_simulator_tech_spec.md
├── crates/
│   ├── ark_datapack/           # JSON/MessagePack DataPack schema, overrides & flow-field pathfinding
│   ├── ark_core/               # 30Hz 7-phase kernel, UnityF32 clock, Attack FSM, EffectSpec, Rayon batch
│   ├── ark_behaviors/          # Static-dispatch BehaviorId hooks (Mlynar, Myrtle, SilverAsh, Boss phase)
│   ├── ark_maa_export/         # Frame timeline -> MAA Copilot JSON exporter
│   ├── ark_cli/                # Thin CLI (`ark-sim`: run / batch / export-maa / bench)
│   └── ark_py/                 # PyO3 0.30 Python extension (`import ark_sim`)
├── adapters/                   # Decoupled external crawler/converter examples
├── packs/                      # Sample stages, operators, enemies, and overrides
└── tests/                      # Differential replay fixtures & Python e2e verification
```

## Quick Start

### Build & Test (Rust)

```powershell
cargo test --workspace
cargo build --release --workspace
```

### CLI Usage (`ark-sim`)

```powershell
# Single battle
.\target\release\ark-sim.exe run --packs .\packs --stage main_1-7 --input .\tests\replays\main_1-7_basic.json --events

# Multi-core JSONL batch replay (UTF-8 / BOM-safe)
.\target\release\ark-sim.exe batch --packs .\packs --stage main_1-7 --input scripts.jsonl --threads 0

# Export verified timeline to MAA Copilot JSON
.\target\release\ark-sim.exe export-maa --packs .\packs --stage main_1-7 --input .\tests\replays\main_1-7_basic.json --out .\target\test_copilot.json

# Benchmark single-core latency, snapshot/restore, and Rayon batch throughput
.\target\release\ark-sim.exe bench --packs .\packs --stage main_1-7 --runs 4000 --frames 10000 --threads 0
```

### Python Extension (`import ark_sim`)

Build with `maturin develop --release`, or copy the compiled shared library directly on Windows:

```powershell
Copy-Item target\release\ark_sim.dll ark_sim.pyd -Force
python .\tests\verify_python.py
```

```python
import ark_sim

db = ark_sim.GameDatabase()
db.load_pack_dir("./packs")

sim = ark_sim.Simulator(
    db=db,
    stage_id="main_1-7",
    squad=[("char_151_myrtle", 1), ("char_103_angel", 3)],
    seed=42,
    clock_mode="unity_f32",
)
sim.apply(ark_sim.Action.deploy(0, 2, 1, "Right"))
sim.step(300)
snap = sim.snapshot()
sim.step(300)
sim.restore(snap)
```

## License

MIT
