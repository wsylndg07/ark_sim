"""Example adapter showing how an external crawler feeds DataPacks into ark_sim."""

import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

import ark_sim


def build_custom_operator() -> dict:
    return {
        "id": "char_custom_demo",
        "name": "示例干员",
        "profession": "sniper",
        "position": "ranged",
        "stats": {
            "max_hp": 1500,
            "atk": 600,
            "def": 150,
            "res": 0.0,
            "base_interval": 1.0,
            "block_cnt": 1,
            "cost": 12,
            "redeploy_sec": 70.0,
            "can_target_air": True,
            "can_target_ground": True,
        },
        "frames": {
            "attack_windup": 8.0,
            "attack_total": 30.0,
            "projectile_speed": 10.0,
        },
        "range": [[0, 0], [1, 0], [2, 0], [3, 0]],
        "skills": [
            {
                "index": 1,
                "name": "强力击",
                "sp_init": 0,
                "sp_cost": 4,
                "sp_type": "attack",
                "trigger": "auto",
                "duration_sec": 1.0,
                "effects": [{"kind": "atk_scale", "value": 2.0}],
            }
        ],
    }


if __name__ == "__main__":
    db = ark_sim.GameDatabase()
    db.load_pack_dir(str(ROOT / "packs"))
    op_id = db.register_operator(build_custom_operator())
    print("Hot-registered operator:", op_id)
    print("Total operators:", len(db.operator_ids()))
