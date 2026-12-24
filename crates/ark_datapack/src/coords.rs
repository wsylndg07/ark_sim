use serde::{Deserialize, Serialize};

/// Facing direction on the Arknights grid.
/// Convention: +x is Right (east/increasing col), +y is Up (north/increasing row).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum Direction {
    #[serde(alias = "up", alias = "UP")]
    Up,
    #[serde(alias = "down", alias = "DOWN")]
    Down,
    #[serde(alias = "left", alias = "LEFT")]
    Left,
    #[default]
    #[serde(alias = "right", alias = "RIGHT")]
    Right,
}

impl Direction {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "up" => Some(Self::Up),
            "down" => Some(Self::Down),
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Up => "Up",
            Self::Down => "Down",
            Self::Left => "Left",
            Self::Right => "Right",
        }
    }

    pub fn as_maa_str(self) -> &'static str {
        match self {
            Self::Up => "Up",
            Self::Down => "Down",
            Self::Left => "Left",
            Self::Right => "Right",
        }
    }
}

/// Convert discrete tile `(col, row)` to world center `(x, y)`.
#[inline]
pub const fn tile_to_world(col: i32, row: i32) -> (f32, f32) {
    (col as f32 + 0.5, row as f32 + 0.5)
}

/// Convert world position `(x, y)` to discrete tile `(col, row)`.
#[inline]
pub fn world_to_tile(x: f32, y: f32) -> (i32, i32) {
    (x.floor() as i32, y.floor() as i32)
}

/// Rotate a local range offset `(dx, dy)` defined for `Direction::Right`
/// into world tile offset according to unit facing direction.
#[inline]
pub const fn rotate_offset(dx: i32, dy: i32, dir: Direction) -> (i32, i32) {
    match dir {
        Direction::Right => (dx, dy),
        Direction::Left => (-dx, -dy),
        Direction::Up => (-dy, dx),
        Direction::Down => (dy, -dx),
    }
}

/// Convert internal `(col, row)` to MAA / map.ark-nights.com `[x, y]`.
#[inline]
pub const fn tile_to_maa(col: i32, row: i32) -> [i32; 2] {
    [col, row]
}

/// Convert MAA / map.ark-nights.com `[x, y]` to internal `(col, row)`.
#[inline]
pub const fn maa_to_tile(pos: [i32; 2]) -> (i32, i32) {
    (pos[0], pos[1])
}
