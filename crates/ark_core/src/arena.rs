use serde::{Deserialize, Serialize};

/// Lightweight generational handle preventing dangling references and ABA bugs.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct UnitHandle {
    pub index: u16,
    pub gen: u16,
}

impl UnitHandle {
    pub const INVALID: Self = Self {
        index: u16::MAX,
        gen: 0,
    };

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.index != u16::MAX
    }
}

/// Zero-allocation register-sized iterator over a snapshotted occupancy bitmask.
#[derive(Copy, Clone, Debug)]
pub struct ActiveBitmask {
    w0: u64,
    w1: u64,
}

impl Iterator for ActiveBitmask {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        if self.w0 != 0 {
            let bit = self.w0.trailing_zeros() as usize;
            self.w0 &= self.w0 - 1;
            return Some(bit);
        }
        if self.w1 != 0 {
            let bit = 64 + self.w1.trailing_zeros() as usize;
            self.w1 &= self.w1 - 1;
            return Some(bit);
        }
        None
    }
}

/// Fixed-capacity generational arena with bitmask occupancy (`N <= 128`).
/// Pure flat value type with zero heap allocation and O(1) alloc/free/lookup.
#[derive(Clone, Debug)]
pub struct FixedArena<T: Copy, const N: usize> {
    pub slots: [T; N],
    pub generations: [u16; N],
    pub occupied: [u64; 2],
    pub len: u16,
}

impl<T: Copy + Default, const N: usize> Default for FixedArena<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Copy + Default, const N: usize> FixedArena<T, N> {
    pub fn new() -> Self {
        assert!(N <= 128, "FixedArena supports N <= 128");
        Self {
            slots: [T::default(); N],
            generations: [1u16; N],
            occupied: [0u64; 2],
            len: 0,
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len as usize
    }

    #[inline]
    pub fn is_occupied(&self, idx: usize) -> bool {
        if idx >= N {
            return false;
        }
        ((self.occupied[idx >> 6] >> (idx & 63)) & 1) != 0
    }

    #[inline]
    pub fn alloc(&mut self, value: T) -> Option<UnitHandle> {
        let idx = self.find_free()?;
        self.slots[idx] = value;
        self.occupied[idx >> 6] |= 1u64 << (idx & 63);
        self.len += 1;
        Some(UnitHandle {
            index: idx as u16,
            gen: self.generations[idx],
        })
    }

    #[inline]
    fn find_free(&self) -> Option<usize> {
        let w0_free = !self.occupied[0];
        if w0_free != 0 {
            let i = w0_free.trailing_zeros() as usize;
            if i < N {
                return Some(i);
            }
        }
        if N > 64 {
            let w1_free = !self.occupied[1];
            if w1_free != 0 {
                let i = 64 + w1_free.trailing_zeros() as usize;
                if i < N {
                    return Some(i);
                }
            }
        }
        None
    }

    #[inline]
    pub fn free(&mut self, handle: UnitHandle) -> Option<T> {
        let idx = handle.index as usize;
        if idx >= N || !self.is_occupied(idx) || self.generations[idx] != handle.gen {
            return None;
        }
        let val = self.slots[idx];
        self.occupied[idx >> 6] &= !(1u64 << (idx & 63));
        self.generations[idx] = self.generations[idx].wrapping_add(1).max(1);
        self.len -= 1;
        Some(val)
    }

    #[inline]
    pub fn get(&self, handle: UnitHandle) -> Option<&T> {
        let idx = handle.index as usize;
        if idx >= N || !self.is_occupied(idx) || self.generations[idx] != handle.gen {
            return None;
        }
        Some(&self.slots[idx])
    }

    #[inline]
    pub fn get_mut(&mut self, handle: UnitHandle) -> Option<&mut T> {
        let idx = handle.index as usize;
        if idx >= N || !self.is_occupied(idx) || self.generations[idx] != handle.gen {
            return None;
        }
        Some(&mut self.slots[idx])
    }

    #[inline]
    pub fn is_alive(&self, handle: UnitHandle) -> bool {
        let idx = handle.index as usize;
        idx < N && self.is_occupied(idx) && self.generations[idx] == handle.gen
    }

    /// Snapshot active handles into a caller-provided stack buffer; returns count written.
    #[inline]
    pub fn collect_handles(&self, out: &mut [UnitHandle; N]) -> usize {
        let mut count = 0usize;
        let mut w0 = self.occupied[0];
        while w0 != 0 {
            let bit = w0.trailing_zeros() as usize;
            if bit < N {
                out[count] = UnitHandle {
                    index: bit as u16,
                    gen: self.generations[bit],
                };
                count += 1;
            }
            w0 &= w0 - 1;
        }
        if N > 64 {
            let mut w1 = self.occupied[1];
            while w1 != 0 {
                let bit = 64 + w1.trailing_zeros() as usize;
                if bit < N {
                    out[count] = UnitHandle {
                        index: bit as u16,
                        gen: self.generations[bit],
                    };
                    count += 1;
                }
                w1 &= w1 - 1;
            }
        }
        count
    }

    #[inline]
    pub fn active_mask(&self) -> ActiveBitmask {
        ActiveBitmask {
            w0: self.occupied[0],
            w1: if N > 64 { self.occupied[1] } else { 0 },
        }
    }

    #[inline]
    pub fn handle_at(&self, idx: usize) -> UnitHandle {
        UnitHandle {
            index: idx as u16,
            gen: self.generations[idx],
        }
    }

    #[inline]
    pub fn clear(&mut self) {
        for idx in 0..N {
            if self.is_occupied(idx) {
                self.generations[idx] = self.generations[idx].wrapping_add(1).max(1);
            }
        }
        self.occupied = [0u64; 2];
        self.len = 0;
    }
}
