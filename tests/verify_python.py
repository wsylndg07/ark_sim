import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

import ark_sim

db = ark_sim.GameDatabase()
db.load_pack_dir(str(ROOT / "packs"))
assert "main_1-7" in db.stage_ids()
assert "char_4064_mlynar" in db.operator_ids()
assert "enemy_1004_boss" in db.enemy_ids()

# Hot-register a custom operator with custom behavior hook
hook_calls = []
db.register_operator({
    "id": "char_py_hook_test",
    "name": "HookTest",
    "profession": "guard",
    "stats": {"max_hp": 2000, "atk": 500, "def": 300, "base_interval": 1.0, "cost": 10},
    "frames": {"attack_windup": 10.0, "attack_total": 30.0},
    "range": [[0, 0], [1, 0]],
    "behavior_id": "my_custom_py_hook",
    "skills": [{"index": 1, "sp_init": 5, "sp_cost": 10, "duration_sec": 5.0}],
})
squad = [("char_151_myrtle", 1), ("char_103_angel", 3), ("char_py_hook_test", 1)]
sim = ark_sim.Simulator(db=db, stage_id="main_1-7", squad=squad, seed=42, clock_mode="unity_f32")
sim.register_behavior_hook("my_custom_py_hook", lambda info: hook_calls.append(info["hook"]))

assert sim.apply(ark_sim.Action.deploy(0, 2, 1, "Right"))
sim.step(150)  # +5 DP -> 10 DP
assert sim.apply(ark_sim.Action.deploy(2, 1, 1, "Right"))
snap = sim.snapshot()
dp_snap = sim.dp
sim.step(200)
sim.restore(snap)
assert sim.frame == 150 and sim.dp == dp_snap

sim.step(420)  # +14 DP -> 14 DP
assert sim.apply(ark_sim.Action.deploy(1, 3, 2, "Right"))
sim.step(300)
st = sim.state()
ev = sim.drain_events()
assert st["frame"] > 0 and len(ev) > 0
assert len(hook_calls) > 0, "expected custom Python behavior hook to fire"

# Test run_batch (GIL-free Rayon)
scripts = [
    [(1, ark_sim.Action.deploy(0, 2, 1, "Right")), (300, ark_sim.Action.deploy(1, 3, 2, "Right"))]
    for _ in range(1000)
]
t0 = time.perf_counter()
res = ark_sim.run_batch(
    db=db,
    stage_id="main_1-7",
    squad=[("char_151_myrtle", 1), ("char_103_angel", 3)],
    scripts=scripts,
    seeds=list(range(1000)),
    threads=0,
)
dt = time.perf_counter() - t0
wins = sum(1 for r in res if r["summary"]["outcome"] == "victory")
print(f"run_batch: {len(res)} games, {wins} wins in {dt*1000:.2f} ms ({len(res)/dt:.0f} games/s)")
assert wins == 1000

# Test export_maa
cop = ark_sim.export_maa(
    db=db,
    stage_id="main_1-7",
    squad=[("char_151_myrtle", 1), ("char_103_angel", 3)],
    script=scripts[0],
    speed_2x=False,
)
assert cop["version"] == 3 and len(cop["actions"]) > 0
print(f"ALL PYTHON 3.15 CHECKS PASSED! events={len(ev)}, hook_calls={len(hook_calls)}, copilot_actions={len(cop['actions'])}")
