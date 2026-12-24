# External Data Adapters

`ark_core` does not depend on any specific external wiki or game data dump format.
Place your crawler or parser scripts in this directory and emit standard `DataPack`
JSON/MessagePack files into `packs/`:

- `packs/stages/<stage_id>.json`
- `packs/operators/<op_id>.json`
- `packs/enemies/<enemy_id>.json`
- `packs/overrides/*.json`

See `example_adapter.py` for hot-registering crawled dicts directly into `ark_sim.GameDatabase`.
