use serde::{Deserialize, Serialize};

pub const TICK_RATE: u32 = 30;
pub const TICK_RATE_F32: f32 = 30.0_f32;
/// Exact IEEE-754 float32 representation of 1.0 / 30.0 (0.033333335).
pub const UNITY_DT: f32 = 1.0_f32 / 30.0_f32;
pub const MIN_ATTACK_INTERVAL_SEC: f32 = 0.067_f32;
pub const MIN_ASPD: f32 = 20.0_f32;
pub const MAX_ASPD: f32 = 600.0_f32;

/// Clock precision mode (Section 4.1).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClockMode {
    /// Default production mode: Unity float32 dt accumulation + banker's rounding.
    #[default]
    UnityF32,
    /// Integer tick countdown (zero accumulation drift) for differential comparison.
    ExactTick,
}

/// Rounding rule used when snapping float seconds/frames to integer ticks.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoundingMode {
    /// Unity C# Mathf.Round (banker's rounding: round ties to even, e.g. 24.5 -> 24).
    #[default]
    HalfToEven,
    /// Traditional round half away from zero (e.g. 24.5 -> 25).
    HalfAwayFromZero,
}

#[inline]
pub fn round_frames(value: f32, rounding: RoundingMode) -> u32 {
    let r = match rounding {
        RoundingMode::HalfToEven => value.round_ties_even(),
        RoundingMode::HalfAwayFromZero => value.round(),
    };
    r.max(0.0) as u32
}

/// Exact attack interval frame alignment formula (Section 4.2):
///   M_aspd = clamp(ASPD, 20, 600) / 100
///   T_theory = max(0.067, (T_base + delta_T) / M_aspd)
///   N_atk = max(1, round(T_theory * 30))
#[inline]
pub fn calc_attack_interval_frames(
    base_interval: f32,
    interval_delta: f32,
    aspd: f32,
    rounding: RoundingMode,
) -> u32 {
    let m_aspd = aspd.clamp(MIN_ASPD, MAX_ASPD) / 100.0_f32;
    let t_theory = ((base_interval + interval_delta) / m_aspd).max(MIN_ATTACK_INTERVAL_SEC);
    round_frames(t_theory * TICK_RATE_F32, rounding).max(1)
}

/// Windup frame alignment (Section 4.3):
///   N_windup = max(1, round(F_windup_base / M_aspd))
#[inline]
pub fn calc_windup_frames(base_windup_frames: f32, aspd: f32, rounding: RoundingMode) -> u32 {
    let m_aspd = aspd.clamp(MIN_ASPD, MAX_ASPD) / 100.0_f32;
    round_frames(base_windup_frames / m_aspd, rounding).max(1)
}

/// Total animation frame count scaled by ASPD (for backswing duration).
#[inline]
pub fn calc_total_anim_frames(base_total_frames: f32, aspd: f32, rounding: RoundingMode) -> u32 {
    let m_aspd = aspd.clamp(MIN_ASPD, MAX_ASPD) / 100.0_f32;
    round_frames(base_total_frames / m_aspd, rounding).max(1)
}

/// Dual-mode countdown timer (`Copy`, 8 bytes).
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct SimTimer {
    pub ticks: u32,
    pub secs_f32: f32,
}

impl SimTimer {
    #[inline]
    pub fn from_seconds(secs: f32, mode: ClockMode, rounding: RoundingMode) -> Self {
        if secs <= 0.0 {
            return Self { ticks: 0, secs_f32: 0.0 };
        }
        let ticks = round_frames(secs * TICK_RATE_F32, rounding);
        let secs_f32 = match mode {
            ClockMode::UnityF32 => secs,
            ClockMode::ExactTick => ticks as f32 / TICK_RATE_F32,
        };
        Self { ticks, secs_f32 }
    }

    #[inline]
    pub fn is_active(&self, mode: ClockMode) -> bool {
        match mode {
            ClockMode::UnityF32 => self.secs_f32 > 0.0,
            ClockMode::ExactTick => self.ticks > 0,
        }
    }

    /// Advance one tick. Returns `true` on the exact frame the timer transitions to expired.
    #[inline]
    pub fn tick(&mut self, mode: ClockMode) -> bool {
        match mode {
            ClockMode::UnityF32 => {
                if self.secs_f32 <= 0.0 {
                    return false;
                }
                self.secs_f32 -= UNITY_DT;
                if self.ticks > 0 {
                    self.ticks -= 1;
                }
                if self.secs_f32 <= 0.0 {
                    self.secs_f32 = 0.0;
                    self.ticks = 0;
                    true
                } else {
                    false
                }
            }
            ClockMode::ExactTick => {
                if self.ticks == 0 {
                    return false;
                }
                self.ticks -= 1;
                self.secs_f32 = self.ticks as f32 / TICK_RATE_F32;
                self.ticks == 0
            }
        }
    }

    #[inline]
    pub fn remaining_ticks(&self, mode: ClockMode) -> u32 {
        match mode {
            ClockMode::UnityF32 => {
                if self.secs_f32 <= 0.0 {
                    0
                } else {
                    (self.secs_f32 * TICK_RATE_F32).ceil() as u32
                }
            }
            ClockMode::ExactTick => self.ticks,
        }
    }
}
