use crate::coords::tile_to_world;
use crate::schema::{CheckpointKind, MotionMode, RoutePack, TileType};
use std::cmp::Ordering;
use std::collections::BinaryHeap;

const INF_DIST: f32 = 1.0e9;

/// Precomputed shortest-path distance field & unit direction vectors to a single target tile.
#[derive(Clone, Debug)]
pub struct FlowField {
    pub width: usize,
    pub height: usize,
    pub target: (i32, i32),
    pub dist: Vec<f32>,
    pub dir: Vec<(f32, f32)>,
}

#[derive(Copy, Clone)]
struct HeapNode {
    cost: f32,
    idx: usize,
}

impl PartialEq for HeapNode {
    fn eq(&self, other: &Self) -> bool {
        self.cost == other.cost && self.idx == other.idx
    }
}
impl Eq for HeapNode {}

impl PartialOrd for HeapNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for HeapNode {
    fn cmp(&self, other: &Self) -> Ordering {
        other.cost.total_cmp(&self.cost).then_with(|| other.idx.cmp(&self.idx))
    }
}

#[inline]
pub fn is_tile_roadblocked(col: usize, row: usize, width: usize, roadblocks: &[u64; 4]) -> bool {
    let idx = row * width + col;
    if idx >= 256 {
        return false;
    }
    ((roadblocks[idx >> 6] >> (idx & 63)) & 1) != 0
}

#[inline]
fn is_walkable_at(
    col: i32,
    row: i32,
    width: usize,
    height: usize,
    tiles: &[TileType],
    roadblocks: &[u64; 4],
) -> bool {
    if col < 0 || row < 0 || col as usize >= width || row as usize >= height {
        return false;
    }
    let c = col as usize;
    let r = row as usize;
    tiles[r * width + c].is_walkable() && !is_tile_roadblocked(c, r, width, roadblocks)
}

/// Compute an 8-directional Dijkstra flow field from `target` without corner cutting.
pub fn compute_flow_field(
    width: usize,
    height: usize,
    tiles: &[TileType],
    roadblocks: &[u64; 4],
    target: (i32, i32),
) -> FlowField {
    let total = width * height;
    let mut dist = vec![INF_DIST; total];
    let mut next_tile = vec![usize::MAX; total];
    let mut dir = vec![(0.0_f32, 0.0_f32); total];

    if target.0 < 0
        || target.1 < 0
        || target.0 as usize >= width
        || target.1 as usize >= height
    {
        return FlowField { width, height, target, dist, dir };
    }

    let target_idx = target.1 as usize * width + target.0 as usize;
    dist[target_idx] = 0.0;
    next_tile[target_idx] = target_idx;

    let mut heap = BinaryHeap::new();
    heap.push(HeapNode { cost: 0.0, idx: target_idx });

    const DIRS: [(i32, i32, f32); 8] = [
        (1, 0, 1.0),
        (-1, 0, 1.0),
        (0, 1, 1.0),
        (0, -1, 1.0),
        (1, 1, std::f32::consts::SQRT_2),
        (1, -1, std::f32::consts::SQRT_2),
        (-1, 1, std::f32::consts::SQRT_2),
        (-1, -1, std::f32::consts::SQRT_2),
    ];

    while let Some(HeapNode { cost, idx }) = heap.pop() {
        if cost > dist[idx] {
            continue;
        }
        let cx = (idx % width) as i32;
        let cy = (idx / width) as i32;

        for (dx, dy, step_cost) in DIRS {
            let nx = cx + dx;
            let ny = cy + dy;
            if !is_walkable_at(nx, ny, width, height, tiles, roadblocks) {
                continue;
            }
            // Prevent diagonal corner cutting through unwalkable orthogonal tiles.
            if dx != 0 && dy != 0 {
                if !is_walkable_at(cx + dx, cy, width, height, tiles, roadblocks)
                    || !is_walkable_at(cx, cy + dy, width, height, tiles, roadblocks)
                {
                    continue;
                }
            }
            let nidx = ny as usize * width + nx as usize;
            let ncost = cost + step_cost;
            if ncost + 1e-6 < dist[nidx] {
                dist[nidx] = ncost;
                next_tile[nidx] = idx;
                heap.push(HeapNode { cost: ncost, idx: nidx });
            }
        }
    }

    for r in 0..height {
        for c in 0..width {
            let idx = r * width + c;
            let nxt = next_tile[idx];
            if nxt == usize::MAX || nxt == idx {
                continue;
            }
            let nc = (nxt % width) as i32;
            let nr = (nxt / width) as i32;
            let (sx, sy) = tile_to_world(c as i32, r as i32);
            let (tx, ty) = tile_to_world(nc, nr);
            let dx = tx - sx;
            let dy = ty - sy;
            let len = (dx * dx + dy * dy).sqrt();
            if len > 1e-6 {
                dir[idx] = (dx / len, dy / len);
            }
        }
    }

    FlowField { width, height, target, dist, dir }
}

impl FlowField {
    /// O(1) lookup for `(remaining_dist_to_target, unit_dir_x, unit_dir_y)`.
    #[inline]
    pub fn sample(&self, x: f32, y: f32) -> (f32, f32, f32) {
        let col = (x.floor() as i32).clamp(0, self.width as i32 - 1) as usize;
        let row = (y.floor() as i32).clamp(0, self.height as i32 - 1) as usize;
        let idx = row * self.width + col;
        let (dx, dy) = self.dir[idx];
        let tile_dist = self.dist[idx];
        if tile_dist >= INF_DIST * 0.5 {
            // Fallback straight-line toward target if disconnected.
            let (tx, ty) = tile_to_world(self.target.0, self.target.1);
            let rx = tx - x;
            let ry = ty - y;
            let d = (rx * rx + ry * ry).sqrt();
            if d > 1e-5 {
                return (d, rx / d, ry / d);
            }
            return (0.0, 0.0, 0.0);
        }
        // Refine with exact offset from current position to current tile center along direction.
        let (tx, ty) = tile_to_world(self.target.0, self.target.1);
        if (col as i32, row as i32) == self.target {
            let rx = tx - x;
            let ry = ty - y;
            let d = (rx * rx + ry * ry).sqrt();
            if d > 1e-5 {
                return (d, rx / d, ry / d);
            }
            return (0.0, 0.0, 0.0);
        }
        let (cx, cy) = tile_to_world(col as i32, row as i32);
        let adjust = (cx - x) * dx + (cy - y) * dy;
        ((tile_dist + adjust).max(0.0), dx, dy)
    }
}

#[derive(Clone, Debug)]
pub struct CompiledCheckpoint {
    pub kind: CheckpointKind,
    pub pos: (i32, i32),
    pub world_pos: (f32, f32),
    pub time_sec: f32,
    pub random_offset: (f32, f32),
    /// FlowField to reach `pos` (only populated for ground Move/PatrolMove).
    pub flow_field: Option<FlowField>,
    /// Precomputed remaining route distance AFTER reaching this checkpoint.
    pub suffix_dist: f32,
}

#[derive(Clone, Debug)]
pub struct CompiledRoute {
    pub id: String,
    pub motion: MotionMode,
    pub start: (i32, i32),
    pub start_world: (f32, f32),
    pub end: (i32, i32),
    pub end_world: (f32, f32),
    pub checkpoints: Vec<CompiledCheckpoint>,
    /// Fallback direct flow field to `end`.
    pub end_flow: Option<FlowField>,
}

impl CompiledRoute {
    pub fn compile(
        route: &RoutePack,
        width: usize,
        height: usize,
        tiles: &[TileType],
        roadblocks: &[u64; 4],
    ) -> Self {
        let start = (route.start[0], route.start[1]);
        let end = (route.end[0], route.end[1]);
        let start_world = tile_to_world(start.0, start.1);
        let end_world = tile_to_world(end.0, end.1);

        let end_flow = if route.motion == MotionMode::Walk {
            Some(compute_flow_field(width, height, tiles, roadblocks, end))
        } else {
            None
        };

        let mut checkpoints = Vec::with_capacity(route.checkpoints.len() + 1);
        for cp in &route.checkpoints {
            let pos = (cp.pos[0], cp.pos[1]);
            let flow_field = if route.motion == MotionMode::Walk
                && matches!(cp.kind, CheckpointKind::Move | CheckpointKind::PatrolMove)
            {
                Some(compute_flow_field(width, height, tiles, roadblocks, pos))
            } else {
                None
            };
            checkpoints.push(CompiledCheckpoint {
                kind: cp.kind,
                pos,
                world_pos: tile_to_world(pos.0, pos.1),
                time_sec: cp.time_sec,
                random_offset: (cp.random_offset[0], cp.random_offset[1]),
                flow_field,
                suffix_dist: 0.0,
            });
        }

        // Ensure final checkpoint always leads to the blue box `end`.
        let needs_end = checkpoints
            .last()
            .map(|c| c.pos != end || !matches!(c.kind, CheckpointKind::Move))
            .unwrap_or(true);
        if needs_end {
            checkpoints.push(CompiledCheckpoint {
                kind: CheckpointKind::Move,
                pos: end,
                world_pos: end_world,
                time_sec: 0.0,
                random_offset: (0.0, 0.0),
                flow_field: end_flow.clone(),
                suffix_dist: 0.0,
            });
        }

        // Precompute suffix distances backward for O(1) distance-to-goal queries.
        let mut acc = 0.0_f32;
        for i in (0..checkpoints.len()).rev() {
            checkpoints[i].suffix_dist = acc;
            if i > 0 {
                let prev = &checkpoints[i - 1];
                let curr = &checkpoints[i];
                if matches!(curr.kind, CheckpointKind::Move | CheckpointKind::PatrolMove) {
                    let seg = if let Some(ff) = &curr.flow_field {
                        let (d, _, _) = ff.sample(prev.world_pos.0, prev.world_pos.1);
                        d
                    } else {
                        let dx = curr.world_pos.0 - prev.world_pos.0;
                        let dy = curr.world_pos.1 - prev.world_pos.1;
                        (dx * dx + dy * dy).sqrt()
                    };
                    acc += seg;
                }
            }
        }

        Self {
            id: route.id.clone(),
            motion: route.motion,
            start,
            start_world,
            end,
            end_world,
            checkpoints,
            end_flow,
        }
    }

    /// O(1) query for `(remaining_total_dist, dir_x, dir_y)` at checkpoint `cp_idx`.
    #[inline]
    pub fn query(&self, cp_idx: usize, x: f32, y: f32) -> (f32, f32, f32) {
        let Some(cp) = self.checkpoints.get(cp_idx) else {
            let rx = self.end_world.0 - x;
            let ry = self.end_world.1 - y;
            let d = (rx * rx + ry * ry).sqrt();
            return if d > 1e-5 { (d, rx / d, ry / d) } else { (0.0, 0.0, 0.0) };
        };

        if let Some(ff) = &cp.flow_field {
            let (d, dx, dy) = ff.sample(x, y);
            (d + cp.suffix_dist, dx, dy)
        } else {
            let rx = cp.world_pos.0 - x;
            let ry = cp.world_pos.1 - y;
            let d = (rx * rx + ry * ry).sqrt();
            if d > 1e-5 {
                (d + cp.suffix_dist, rx / d, ry / d)
            } else {
                (cp.suffix_dist, 0.0, 0.0)
            }
        }
    }
}
