use ark_datapack::{DamageType, ModifierLayer};

/// Accumulator implementing the exact Arknights stat multiplier hierarchy (Section 6.1):
///   Final = ((Base + DirectAdd) * (1 + sum(DirectMul)) + max(Inspire)) * prod(1 + FinalMul) + FinalAdd
#[derive(Copy, Clone, Debug)]
pub struct StatAccum {
    pub base: f32,
    pub direct_add: f32,
    pub direct_mul: f32,
    pub inspire_max: f32,
    pub final_mul: f32,
    pub final_add: f32,
}

impl StatAccum {
    #[inline]
    pub const fn new(base: f32) -> Self {
        Self {
            base,
            direct_add: 0.0,
            direct_mul: 0.0,
            inspire_max: 0.0,
            final_mul: 1.0,
            final_add: 0.0,
        }
    }

    #[inline]
    pub fn apply(&mut self, layer: ModifierLayer, value: f32) {
        match layer {
            ModifierLayer::DirectAdd => self.direct_add += value,
            ModifierLayer::DirectMul => self.direct_mul += value,
            ModifierLayer::Inspire => {
                if value > self.inspire_max {
                    self.inspire_max = value;
                }
            }
            ModifierLayer::FinalMul => self.final_mul *= 1.0 + value,
            ModifierLayer::FinalAdd => self.final_add += value,
        }
    }

    #[inline]
    pub fn finish(self) -> f32 {
        (((self.base + self.direct_add) * (1.0 + self.direct_mul)) + self.inspire_max)
            * self.final_mul
            + self.final_add
    }
}

/// Compact per-unit cached effective stats recomputed only when `stats_dirty` is set.
#[derive(Copy, Clone, Debug, Default)]
pub struct EffectiveStats {
    pub max_hp: f32,
    pub atk: f32,
    pub def: f32,
    pub res: f32,
    pub aspd: f32,
    pub interval_delta: f32,
    pub move_speed: f32,
    pub atk_scale: f32,
    pub flat_def_ignore: f32,
    pub pct_def_ignore: f32,
    pub flat_res_ignore: f32,
    pub pct_res_ignore: f32,
    pub dmg_amp: f32,
    pub sanctuary: f32,
    pub splash_radius: f32,
    pub block_cnt: i16,
    pub taunt_level: i16,
    pub multi_target: u8,
    pub damage_type: DamageType,
    /// Packed boolean flags: bit0 = stop_attack, bit1 = block_all_target, bit2 = use_skill_range
    pub flags: u8,
}

impl EffectiveStats {
    pub const FLAG_STOP_ATTACK: u8 = 1 << 0;
    pub const FLAG_BLOCK_ALL_TARGET: u8 = 1 << 1;
    pub const FLAG_USE_SKILL_RANGE: u8 = 1 << 2;

    #[inline]
    pub const fn stop_attack(&self) -> bool {
        (self.flags & Self::FLAG_STOP_ATTACK) != 0
    }
    #[inline]
    pub const fn block_all_target(&self) -> bool {
        (self.flags & Self::FLAG_BLOCK_ALL_TARGET) != 0
    }
    #[inline]
    pub const fn use_skill_range(&self) -> bool {
        (self.flags & Self::FLAG_USE_SKILL_RANGE) != 0
    }
}

/// Damage calculation parameters passed into `compute_damage`.
#[derive(Copy, Clone, Debug, Default)]
pub struct DamageParams {
    pub damage_type: DamageType,
    pub atk: f32,
    pub atk_scale: f32,
    pub target_def: f32,
    pub target_res: f32,
    pub flat_def_ignore: f32,
    pub pct_def_ignore: f32,
    pub flat_res_ignore: f32,
    pub pct_res_ignore: f32,
    pub target_fragile: f32,
    pub dmg_amp: f32,
    pub target_sanctuary: f32,
}

/// Exact Arknights damage formula (Section 6.2).
#[inline]
pub fn compute_damage(p: &DamageParams) -> f32 {
    let atk = (p.atk * p.atk_scale).max(0.0);
    if p.damage_type == DamageType::Heal {
        return atk;
    }

    let raw = match p.damage_type {
        DamageType::Physical => {
            let def_eff =
                ((p.target_def - p.flat_def_ignore) * (1.0 - p.pct_def_ignore.clamp(0.0, 1.0)))
                    .max(0.0);
            (atk - def_eff).max(0.05 * atk)
        }
        DamageType::Arts => {
            let res_eff = ((p.target_res - p.flat_res_ignore)
                * (1.0 - p.pct_res_ignore.clamp(0.0, 1.0)))
            .clamp(0.0, 100.0);
            (atk * (1.0 - res_eff * 0.01)).max(0.05 * atk)
        }
        DamageType::True => atk,
        DamageType::Heal => unreachable!(),
    };

    let fragile_mult = 1.0 + p.target_fragile.max(0.0);
    let amp_mult = if p.dmg_amp <= 0.0 { 1.0 } else { p.dmg_amp };
    let sanc_mult = if p.damage_type == DamageType::True {
        1.0
    } else {
        (1.0 - p.target_sanctuary.clamp(0.0, 1.0)).max(0.0)
    };

    (raw * fragile_mult * amp_mult * sanc_mult).max(0.0)
}
