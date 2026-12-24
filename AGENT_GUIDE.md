# `ark_sim` Agent & Tool Invocation Manual

Machine-oriented, strictly code-accurate reference for AI agents calling `ark_sim` without reading Rust source files.

- **Index**: [`llms.txt`](llms.txt)
- **JSON Schemas (Draft 2020-12)**: [`schemas/script.schema.json`](schemas/script.schema.json), [`schemas/stage_pack.schema.json`](schemas/stage_pack.schema.json), [`schemas/operator_pack.schema.json`](schemas/operator_pack.schema.json), [`schemas/enemy_pack.schema.json`](schemas/enemy_pack.schema.json), [`schemas/override_pack.schema.json`](schemas/override_pack.schema.json)
- **Architecture Spec**: [`docs/arknights_simulator_tech_spec.md`](docs/arknights_simulator_tech_spec.md)

---

## 0. Mode Selection & Bootstrap

| Agent Capability | Use Mode | Why |
| :--- | :--- | :--- |
| Python sandbox / code exec | **Python `import ark_sim`** | Zero process spawn, ~1.4 µs `snapshot()`/`restore()`, ~38k games/s GIL-free `run_batch()`, hot-register JSON/dict packs, optional prototype Python hooks |
| Shell / subprocess only | **CLI `ark-sim`** | Language-agnostic JSON stdout & JSONL batch streaming; zero Python dependency |

### Build From Source (once)

```powershell
# Run tests (15 unit + replay/jitter tests)
cargo test --workspace

# Build release CLI + Python cdylib
cargo build --release --workspace

# Expose Python module (Windows)
Copy-Item target\release\ark_sim.dll ark_sim.pyd -Force
# Linux: cp target/release/libark_sim.so ark_sim.so
# macOS: cp target/release/libark_sim.dylib ark_sim.so
# Or with maturin: maturin develop --release
```

### Smoke Check

```powershell
.\target\release\ark-sim.exe run --packs .\packs --stage main_1-7 --input .\tests\replays\main_1-7_basic.json
python .\tests\verify_python.py
```

---

## 1. Engine Invariants & Hard Limits

### Time & Determinism
- Fixed tick rate: **30 logical frames/sec** (`dt = 1/30 s`).
- Initial state starts at `frame = 0`; each `step_one()` increments `frame += 1` first, then executes P2→P7. Actions applied via `apply()` run immediately before the next tick (P1 semantics).
- `clock_mode`:
  - `"unity_f32"` *(default)*: `dt = 1.0_f32 / 30.0_f32` (`0.033333335`), matches Unity float32 timing.
  - `"exact_tick"`: pure integer tick countdown (zero float drift) for differential checks.
- `rounding_mode`:
  - `"half_to_even"` *(default)*: Unity `Mathf.Round` banker's rounding (`24.5 -> 24`, `25.5 -> 26`).
  - `"half_away_from_zero"`: traditional rounding (`24.5 -> 25`).
- PRNG: deterministic `Xoshiro256PlusPlus` seeded by `u64`. Identical inputs + `seed` produce bit-exact results.
- Attack interval alignment:
  - `M_aspd = clamp(ASPD, 20, 600) / 100`
  - `N_atk = max(1, round(max(0.067, (base_interval + interval_delta) / M_aspd) * 30))`
  - `N_windup = max(1, round(attack_windup / M_aspd))`
- Enemy movement scale: `move_speed = 1.0` equals **`0.5 tiles/sec`** (`0.5 / 30` tiles/frame). `Slow` reduces movement speed to `20%` (`* 0.2`); `Cold` reduces ASPD by `-30` (clamped `>= 20`).

### Grid & Direction Coordinates
- Bottom-left origin: `(x = col, y = row)` where **`grid[0]` is the bottom row (`y = 0`)**.
- Tile `(x, y)` world center is `(x + 0.5, y + 0.5)`; MAA coordinate is `[x, y]`.
- Range offsets `[dx, dy]` in `OperatorPack` are authored for facing `"Right"` and rotate as:
  - `"Right"` → `(dx, dy)`
  - `"Left"` → `(-dx, -dy)`
  - `"Up"` → `(-dy, dx)`
  - `"Down"` → `(dy, -dx)`
- Direction parsing is case-insensitive (`"up"`, `"Up"`, `"UP"`, `"down"`, `"left"`, `"right"`).
- Tile rules:
  - Walkable by ground enemies: `Low`, `Start`, `End` (excluding `Roadblock`).
  - Deployable: `melee` → `Low`; `ranged` → `High`; `all` → `Low` or `High`.

### Hard Arena / Capacity Limits
| Constant | Value | Note |
| :--- | ---: | :--- |
| `MAX_SQUAD` | `13` | `Simulator::new` errors if `len(squad) > 13` |
| `MAX_OPERATORS` | `32` | Max simultaneous deployed operators |
| `MAX_ENEMIES` | `128` | Max simultaneous active enemies (spawns retry next frame if full) |
| `MAX_PROJECTILES` | `128` | Max simultaneous in-flight projectiles |
| `MAX_BUFFS_PER_UNIT` | `16` | Active timed buffs per unit |
| `MAX_WAVES` | `64` | Stage waves beyond 64 are ignored |
| `MAX_RANGE_TILES` | `32` | Extra range offsets are truncated |
| `MAX_COMPILED_EFFECTS` | `16` | Extra effects per passive/skill/enemy are truncated |
| `MAX_PENDING_HITS` | `128` | Instant hits queued per tick |
| `WorldState` size | `59,632 B` | Flat `Copy`/memcpy layout (58.23 KB) |

---

## 2. CLI Interface Contract (`ark-sim`)

Binary path after release build: `target/release/ark-sim.exe` (Windows) or `target/release/ark-sim` (Unix).

### Subcommands & Flags

#### `ark-sim run`
Run one battle and print JSON `RunOutput` to `stdout`.
```text
--packs <PATH>        Default: ./packs
--stage <ID>          Required
--input <SCRIPT.JSON> Required
--seed <U64>          Default: 0 (note: if 0, script JSON's `seed` is used)
--clock-mode <MODE>   Default: unity_f32  (unity_f32 | exact_tick)
--events              Flag; default false. Include `events` array in stdout JSON
--max-frames <U32>    Optional; overrides script `max_frames` and stage `consts.max_frames`
```

#### `ark-sim batch`
Stream a JSONL file (one `script` object per non-empty line; leading UTF-8 BOM `\u{feff}` is automatically stripped) across Rayon threads and print one `BatchResult` JSON line per input line.
```text
--packs <PATH>          Default: ./packs
--stage <ID>            Required
--input <SCRIPTS.JSONL> Required
--threads <USIZE>       Default: 0 (all logical cores)
--clock-mode <MODE>     Default: unity_f32  (unity_f32 | exact_tick)
--max-frames <U32>      Optional
```
> **Important**: `batch` resolves `squad` **once from line 1** and reuses those resolved `BattleAssets` for all lines in the file. Keep the same `squad` across all lines of a JSONL batch.

#### `ark-sim export-maa`
Simulate a script with event recording, then emit MAA Copilot JSON (`version: 3`) with `ResetStopwatch` anchors, `SpeedUp` (gap/margin `< 5` frames), and `BulletTime` (gap/margin `< 3` frames).
```text
--packs <PATH>        Default: ./packs
--stage <ID>          Required
--input <SCRIPT.JSON> Required
--out <FILE.JSON>     Optional (prints to stdout if omitted)
--speed-2x            Flag; halves `pre_delay` ms
--direct-click        Flag; emits `Click`/`Swipe` with `with_pause: true` on micro-window actions
```

#### `ark-sim bench`
Benchmark `WorldState` size, single-core active combat latency, `snapshot()`/`restore()` pair cost, and multi-core `run_batch` throughput.
```text
--packs <PATH>    Default: ./packs
--stage <ID>      Default: main_1-7
--runs <USIZE>    Default: 4000
--frames <U32>    Default: 10000
--threads <USIZE> Default: 0
```

### Input JSON: `script.json` / `scripts.jsonl` line
Schema: [`schemas/script.schema.json`](schemas/script.schema.json)
```json
{
  "seed": 42,
  "squad": [
    ["char_151_myrtle", 1],
    { "id": "char_103_angel", "skill": 3 }
  ],
  "actions": [
    { "frame": 1, "type": "deploy", "op": 0, "pos": [2, 1], "dir": "Right" },
    { "frame": 300, "type": "deploy", "squad_idx": 1, "x": 3, "y": 2, "dir": "Right" },
    { "frame": 305, "type": "skill", "op": 0 },
    { "frame": 500, "type": "retreat", "op": 0 }
  ],
  "max_frames": 10000
}
```
- `squad` items accept either `["operator_id", skill_index]` or `{"id": "operator_id", "skill": skill_index}`.
- `actions[].type` accepts `"deploy"`, `"skill"`, `"retreat"` (case-insensitive; any other string maps to `Wait`).
- Operator index accepts `"op"` or `"squad_idx"` (default `0`).
- Deploy coordinates accept `"pos": [x, y]` or separate `"x"` / `"y"` (default `0`). `"dir"` defaults to `"Right"`.
- Actions do not have to be pre-sorted; `run_script` sorts automatically if out of order.

### Output Schemas
`RunOutput` (`ark-sim run`):
```json
{
  "stage": "main_1-7",
  "seed": 42,
  "summary": {
    "frame": 675,
    "outcome": "victory",
    "dp": 27,
    "life_points": 3,
    "kill_count": 7,
    "leak_count": 0,
    "actions_accepted": 3,
    "actions_rejected": 0
  },
  "events": []
}
```
`outcome` ∈ `{"running", "victory", "defeat"}`. `events` is omitted unless `--events` is passed.

`BatchResult` (each line of `ark-sim batch`, and each element returned by Python `run_batch`):
```json
{"index":0,"seed":1,"summary":{"frame":675,"outcome":"victory","dp":27,"life_points":3,"kill_count":7,"leak_count":0,"actions_accepted":3,"actions_rejected":0}}
```

### All 14 `SimEvent` Variants (tagged by `"event"`)
| `"event"` | Fields |
| :--- | :--- |
| `"deployed"` | `frame, squad_idx, x, y, dir, dp_after, deploy_seq` |
| `"retreated"` | `frame, squad_idx, dp_refund, dp_after` |
| `"skill_activated"` | `frame, squad_idx, skill_index` |
| `"skill_ended"` | `frame, squad_idx` |
| `"sp_full"` | `frame, squad_idx` |
| `"dp_changed"` | `frame, dp` |
| `"enemy_spawned"` | `frame, handle: {index, gen}, enemy_idx, wave_idx` |
| `"attack_interrupted"` | `frame, is_operator, handle: {index, gen}` |
| `"damage"` | `frame, source_is_operator, target_is_operator, target: {index, gen}, damage_type, amount, hp_after` |
| `"heal"` | `frame, target: {index, gen}, amount, hp_after` |
| `"enemy_killed"` | `frame, handle: {index, gen}, enemy_idx, kill_count` |
| `"operator_died"` | `frame, squad_idx` |
| `"enemy_leaked"` | `frame, handle: {index, gen}, enemy_idx, life_left` |
| `"battle_ended"` | `frame, outcome, life_left, kill_count` |

---

## 3. Python API Contract (`import ark_sim`)

All invalid IDs, JSON errors, invalid directions, invalid clock/rounding modes, `len(squad) > 13`, and invalid `skill_index` raise `ValueError`.

### `GameDatabase()`
- `load_pack_dir(path: str) -> None` — loads `operators/`, `enemies/`, `stages/`, `overrides/` (`.json`, `.msgpack`, `.mpk`) in that order, sorted by filename.
- `register_stage(data: dict | str) -> str` — hot-register or replace stage; returns `id`. Precomputes route flow fields immediately.
- `register_operator(data: dict | str) -> str` — hot-register or replace operator; returns `id`.
- `register_enemy(data: dict | str) -> str` — hot-register or replace enemy; returns `id`.
- `register_override(data: dict | list | str) -> None` — deep-merge JSON patch onto stored raw pack and recompile; also stored for future registrations.
- `stage_ids() -> list[str]`, `operator_ids() -> list[str]`, `enemy_ids() -> list[str]` — sorted IDs.

### `Action` (copyable value object)
- `Action.deploy(squad_idx: int, x: int, y: int, direction: str) -> Action`
- `Action.skill(squad_idx: int) -> Action`
- `Action.retreat(squad_idx: int) -> Action`

### `Snapshot`
- Read-only properties: `frame: int`, `dp: int`.

### `Simulator` *(unsendable: keep on creating thread)*
```python
Simulator(
    db: GameDatabase,
    stage_id: str,
    squad: list[tuple[str, int]],       # [(operator_id, skill_index), ...]
    seed: int = 0,
    clock_mode: str = "unity_f32",      # "unity_f32" | "exact_tick"
    rounding_mode: str | None = None,   # None/"half_to_even" | "half_away_from_zero"
    record_events: bool = True,
    max_frames: int | None = None,
)
```
Methods & properties:
- `step(frames: int = 1) -> str` — returns `"running" | "victory" | "defeat"`. Stops early when battle ends.
- `apply(action: Action) -> bool` — returns `False` if rejected (see Section 5).
- `snapshot() -> Snapshot` / `restore(snap: Snapshot) -> None`.
- `state() -> dict` — returns:
  ```python
  {
      "frame": int, "dp": int, "dp_milli": int,
      "life_points": int, "kill_count": int, "leak_count": int,
      "outcome": "running" | "victory" | "defeat",
      "operators": [{
          "squad_idx": int, "id": str, "x": int, "y": int, "dir": str,
          "hp": float, "max_hp": float, "atk": float, "def": float,
          "sp": float, "skill_ready": bool, "skill_active": bool,
          "blocked_count": int, "deploy_seq": int,
      }, ...],
      "enemies": [{
          "index": int, "id": str, "x": float, "y": float,
          "hp": float, "max_hp": float, "dist_to_goal": float, "blocked": bool,
      }, ...],
  }
  ```
- `drain_events() -> list[dict]` — returns and clears buffered `SimEvent` dicts (empty when `record_events=False`).
- `register_behavior_hook(behavior_name: str, callback: Callable[[dict], None]) -> None` — attaches a Python prototype hook called after static dispatch on `on_deploy`, `on_tick`, `on_skill_start`, `on_skill_end`, `on_attack_hit`, `on_lethal`. Payload keys: `hook`, `behavior_id`, `frame`, `dp`, `unit_kind` (`"operator"|"enemy"`), `unit_index`, `hp`, plus `skill_active` for operators. *(Do not register hooks during high-throughput search; zero hooks = zero GIL calls.)*
- Properties: `frame`, `dp`, `life_points`, `kill_count`, `outcome`.

### Module Functions
```python
run_batch(
    db: GameDatabase,
    stage_id: str,
    squad: list[tuple[str, int]],
    scripts: list[list[tuple[int, Action]]],
    seeds: list[int] | None = None,     # defaults to [0] * len(scripts)
    threads: int = 0,                   # 0 = all logical cores
    clock_mode: str = "unity_f32",
    rounding_mode: str | None = None,
    max_frames: int | None = None,
) -> list[dict]                         # list of BatchResult dicts (releases GIL)

export_maa(
    db: GameDatabase,
    stage_id: str,
    squad: list[tuple[str, int]],
    script: list[tuple[int, Action]],
    seed: int = 0,
    speed_2x: bool = False,
    direct_click: bool = False,
    max_frames: int | None = None,
) -> dict                               # MAA Copilot JSON v3 dict
```

### Minimal Copy-Paste Recipes

**1. Batch evaluation + ±3 frame jitter robustness**
```python
import ark_sim

db = ark_sim.GameDatabase()
db.load_pack_dir("./packs")
squad = [("char_151_myrtle", 1), ("char_103_angel", 3)]
base = [
    (1, ark_sim.Action.deploy(0, 2, 1, "Right")),
    (300, ark_sim.Action.deploy(1, 3, 2, "Right")),
    (305, ark_sim.Action.skill(0)),
]
scripts = [[(max(1, f + d), a) for f, a in base] for d in range(-3, 4)]
results = ark_sim.run_batch(db, "main_1-7", squad, scripts, seeds=[42] * len(scripts))
pass_rate = sum(r["summary"]["outcome"] == "victory" for r in results) / len(results)
```

**2. Microsecond branching search with `snapshot()` / `restore()`**
```python
sim = ark_sim.Simulator(db, "main_1-7", squad, seed=42, record_events=False)
sim.apply(ark_sim.Action.deploy(0, 2, 1, "Right"))
sim.step(299)
snap = sim.snapshot()

for deploy_x in (2, 3, 4, 5):
    sim.restore(snap)
    ok = sim.apply(ark_sim.Action.deploy(1, deploy_x, 2, "Right"))
    if ok:
        sim.step(600)
        print(deploy_x, sim.outcome, sim.kill_count, sim.life_points)
```

---

## 4. `DataPack` Contract

### Load Order & Overrides
`load_pack_dir` processes `operators` → `enemies` → `stages` → `overrides`.
`OverridePack` supports either a single object or an array of objects:
```json
{
  "target_type": "operator",
  "id": "char_4064_mlynar",
  "patch": { "frames": { "attack_windup": 14.0 } }
}
```
`patch` is recursively deep-merged onto the raw JSON value (arrays/scalars replace; objects merge), then recompiled.

### Built-in Static `behavior_id`s
| Name | Applies To | Behavior |
| :--- | :--- | :--- |
| `"none"` / `""` | any | No-op |
| `"mlynar_trait"` | Operator | While skill inactive: `block=0`, `stop_attack`, ATK ramps `+5%/s` up to `+200%` (40s). Resets on skill end. |
| `"mlynar_s3_true_dmg_trait"` | Skill | Adds bonus True damage `0.12 * op.eff.atk` per hit while skill active; resets ramp on skill end. |
| `"myrtle_s1_dp_gen"` | Skill | `block=0`, `stop_attack`, grants 14 DP smoothly across 240 ticks (8s). |
| `"silverash_s3_truesilver"` | Skill | Applies `-70%` DEF during skill and reveals `invisible` enemies inside active range. |
| `"boss_phase_revive"` | Enemy | On first lethal hit: restores full HP, grants 90 ticks (3s) invulnerability, `+50%` ATK, `+30%` move speed. |

Unknown `behavior_id` strings are accepted and dynamically assigned IDs `>= 1000` (usable via `register_behavior_hook` in Python).

### Supported Enemy `tags` (case-insensitive)
`"flying"` / `"air"`, `"invisible"` / `"stealth"`, `"unblockable"`, `"boss"`, `"elite"`, `"stun_immune"`, `"freeze_immune"`, `"silence_immune"`, `"bind_immune"`, `"invulnerable"`, `"ranged"`.
*(Automatically inferred: `motion == "fly"` adds `FLYING`; `stats.range_radius > 0` adds `RANGED`.)*

### All 31 Declarative `EffectSpec` Kinds (`{"kind": "...", ...}`)
Enums:
- `damage_type`: `"physical" | "arts" | "true" | "heal"`
- `status`: `"stun" | "freeze" | "bind" | "slow" | "cold" | "silence" | "sleep"`
- `stat`: `"max_hp" | "atk" | "def" | "res" | "aspd" | "move_speed"`
- `layer`: `"direct_add" | "direct_mul" | "inspire" | "final_mul" | "final_add"`

| `kind` | Parameters | Meaning |
| :--- | :--- | :--- |
| `range_override` | `tiles: [[dx, dy], ...]` | Replace range while skill active |
| `multi_target` | `count: u8` | Hit up to `count` targets (capped at 8) |
| `block_all_target` | *(none)* | Target all blocked enemies (up to 8) |
| `splash_radius` | `radius: f32` | AoE damage radius around impact |
| `damage_type_override` | `damage_type` | Override unit damage type |
| `atk_scale` | `value: f32` | Multiplicative damage/ATK scale (e.g. `1.8`) |
| `stat_mod` | `stat, layer, value` | Full Arknights multiplier hierarchy modifier |
| `atk_add` / `atk_mul` | `value: f32` | Shorthand for `atk` `direct_add` / `direct_mul` |
| `def_add` / `def_mul` | `value: f32` | Shorthand for `def` `direct_add` / `direct_mul` |
| `res_add` | `value: f32` | Shorthand for `res` `direct_add` |
| `aspd_add` | `value: f32` | Shorthand for `aspd` `direct_add` |
| `interval_delta` | `value: f32` | Fixed seconds added to `base_interval` (negative = faster) |
| `move_speed_mul` | `value: f32` | Shorthand for `move_speed` `direct_mul` |
| `block_add` / `block_override` | `value: i16` | Add to or replace `block_cnt` |
| `taunt_add` | `value: i16` | Add to `taunt_level` |
| `flat_def_ignore` / `pct_def_ignore` | `value: f32` | Flat / fractional (`0.0..=1.0`) DEF ignore |
| `flat_res_ignore` / `pct_res_ignore` | `value: f32` | Flat / fractional (`0.0..=1.0`) RES ignore |
| `fragile` | `value: f32, duration_sec=1.0` | On-hit Fragile debuff (max taken, not summed) |
| `dmg_amp` | `value: f32` | Multiplicative damage amp (`*= value`) |
| `sanctuary` | `value: f32` | Damage reduction (`1 - max(sanctuary)`, ignored by True dmg) |
| `on_hit_status` | `status, duration_sec, chance=1.0` | Apply status on hit (respects immunity tags) |
| `dp_gain` | `amount: f32, interval_sec=0.0` | `0.0` = instant on skill start; `>0` = periodic |
| `sp_gain` | `amount: f32, interval_sec=0.0` | `0.0` = instant on skill start; `>0` = periodic |
| `shield` | `amount: f32` | Grant flat absorb shield |
| `periodic_heal` | `amount, interval_sec, aoe_radius=0.0` | Periodic self/AoE heal while skill active |
| `stop_attack` | *(none)* | Disable attacking while active |

---

## 5. Agent Debugging & Failure Playbook

### Why `apply()` Returned `false` (`actions_rejected > 0`)
- **`Deploy` rejected** if ANY holds:
  1. `battle` already ended (`outcome != "running"`).
  2. `squad_idx >= len(squad)`.
  3. Operator already deployed OR `redeploy_left > 0`.
  4. `deployed_count >= stage.consts.deploy_limit`.
  5. Insufficient DP. Note redeploy cost escalation: 1st deploy = `cost`, 2nd = `ceil(1.5 * cost)`, 3rd+ = `2 * cost`.
  6. Tile mismatch (`melee` requires `Low`, `ranged` requires `High`, `all` accepts `Low`/`High`). Remember `grid[0]` is `y=0` (bottom row)!
  7. Tile already occupied by another operator.
- **`Skill` rejected** if operator is not deployed, `!skill_ready`, already `skill_active`, under hard CC (`Stun`/`Freeze`/`Sleep`), or has no skill at `skill_slot`.
- **`Retreat` rejected** if operator is not deployed. (Refunds `floor(prev_deploy_cost / 2)`.)

### Common Schema Pitfalls
- **`invalid skill index 0 for operator '...'`**: `skill_index=0` is only valid when the operator's `skills` array is empty. Otherwise pass the exact `skills[].index` (e.g. `1` for Myrtle, `3` for Mlynar/Exusiai/SilverAsh).
- **`batch` JSONL mismatch**: line 1's `squad` is used for every line in the file.
- **Empty `waves: []`**: ends in immediate `victory` on frame 1 (add a far-future wave if testing long idle timers).
- **Inspecting failures**: re-run failing script with `ark-sim run ... --events` and check `sp_full`, `dp_changed`, `attack_interrupted`, `operator_died`, and `enemy_leaked` frames.
