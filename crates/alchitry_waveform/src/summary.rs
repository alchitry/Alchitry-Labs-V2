use crate::{
    packed_bits::BitState,
    value::{SignalValueKind, Transition},
};

/// Number of transitions stored per immutable structural-sharing block (power of 2).
pub const TRANSITION_BLOCK_SIZE: usize = 1024;
pub(crate) const TRANSITION_BLOCK_SHIFT: usize = 10;
pub(crate) const TRANSITION_BLOCK_MASK: usize = TRANSITION_BLOCK_SIZE - 1;
/// Number of transitions summarized per fine-grained subchunk within a block.
pub const TRANSITION_SUBCHUNK_SIZE: usize = 64;
pub(crate) const TRANSITION_SUBCHUNK_SHIFT: usize = 6;
/// Number of blocks summarized per top-level super-block (`32 * 1024 = 32,768` transitions).
pub(crate) const SUPER_BLOCK_STRIDE: usize = 32;

const _: () = assert!(TRANSITION_BLOCK_SIZE == (1usize << TRANSITION_BLOCK_SHIFT));
const _: () = assert!(TRANSITION_BLOCK_MASK == TRANSITION_BLOCK_SIZE - 1);
const _: () = assert!(TRANSITION_SUBCHUNK_SIZE == (1usize << TRANSITION_SUBCHUNK_SHIFT));
const _: () = assert!(TRANSITION_BLOCK_SIZE.is_multiple_of(TRANSITION_SUBCHUNK_SIZE));
const _: () = assert!(SUPER_BLOCK_STRIDE >= 2);

/// Precomputed exact summary over a contiguous range of transitions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransitionRangeSummary {
    pub(crate) start_time_ps: u64,
    pub(crate) end_time_ps: u64,
    pub(crate) min_unsigned: f64,
    pub(crate) max_unsigned: f64,
    pub(crate) min_signed: f64,
    pub(crate) max_signed: f64,
    /// Maximum time gap (`t[i+1].time_ps - t[i].time_ps`) between consecutive
    /// transitions inside this summarized range.
    pub(crate) max_gap_ps: u64,
    pub(crate) bits_or: u64,
    pub(crate) bits_and: u64,
    pub(crate) has_exact_u64_bits: bool,
    pub(crate) has_numeric: bool,
    pub(crate) has_x: bool,
    pub(crate) has_z: bool,
    pub(crate) has_invalid_numeric: bool,
}

impl TransitionRangeSummary {
    #[inline]
    pub fn from_transition(t: &Transition) -> Self {
        Self::from_parts(t.time_ps, &t.value)
    }

    #[inline]
    pub(crate) fn from_parts(time_ps: u64, value: &SignalValueKind) -> Self {
        let u = value.to_f64(false).filter(|v| v.is_finite());
        let s = value.to_f64(true).filter(|v| v.is_finite());
        let has_numeric = u.is_some() && s.is_some();
        let u64_val = value.to_u64();
        Self {
            start_time_ps: time_ps,
            end_time_ps: time_ps,
            min_unsigned: u.unwrap_or(f64::INFINITY),
            max_unsigned: u.unwrap_or(f64::NEG_INFINITY),
            min_signed: s.unwrap_or(f64::INFINITY),
            max_signed: s.unwrap_or(f64::NEG_INFINITY),
            max_gap_ps: 0,
            bits_or: u64_val.unwrap_or(0),
            bits_and: u64_val.unwrap_or(u64::MAX),
            has_exact_u64_bits: u64_val.is_some(),
            has_numeric,
            has_x: value.has_x(),
            has_z: value.has_z(),
            has_invalid_numeric: !has_numeric,
        }
    }

    #[inline]
    pub fn merge_transition(&mut self, t: &Transition) {
        self.merge_parts(t.time_ps, &t.value);
    }

    #[inline]
    pub(crate) fn merge_parts(&mut self, time_ps: u64, value: &SignalValueKind) {
        if time_ps >= self.end_time_ps {
            self.max_gap_ps = self.max_gap_ps.max(time_ps - self.end_time_ps);
            self.end_time_ps = time_ps;
        } else if time_ps < self.start_time_ps {
            self.start_time_ps = time_ps;
        }
        if let (Some(u), Some(s)) = (
            value.to_f64(false).filter(|v| v.is_finite()),
            value.to_f64(true).filter(|v| v.is_finite()),
        ) {
            self.min_unsigned = self.min_unsigned.min(u);
            self.max_unsigned = self.max_unsigned.max(u);
            self.min_signed = self.min_signed.min(s);
            self.max_signed = self.max_signed.max(s);
            self.has_numeric = true;
        } else {
            self.has_invalid_numeric = true;
        }
        if let Some(v) = value.to_u64() {
            self.bits_or |= v;
            self.bits_and &= v;
        } else {
            self.has_exact_u64_bits = false;
        }
        if value.has_x() {
            self.has_x = true;
        }
        if value.has_z() {
            self.has_z = true;
        }
    }

    #[inline]
    pub fn merge(&mut self, other: &Self) {
        if other.start_time_ps >= self.end_time_ps {
            self.max_gap_ps = self.max_gap_ps.max(other.start_time_ps - self.end_time_ps);
        }
        self.max_gap_ps = self.max_gap_ps.max(other.max_gap_ps);
        if other.start_time_ps < self.start_time_ps {
            self.start_time_ps = other.start_time_ps;
        }
        if other.end_time_ps > self.end_time_ps {
            self.end_time_ps = other.end_time_ps;
        }
        if other.has_numeric {
            self.min_unsigned = self.min_unsigned.min(other.min_unsigned);
            self.max_unsigned = self.max_unsigned.max(other.max_unsigned);
            self.min_signed = self.min_signed.min(other.min_signed);
            self.max_signed = self.max_signed.max(other.max_signed);
            self.has_numeric = true;
        }
        if self.has_exact_u64_bits && other.has_exact_u64_bits {
            self.bits_or |= other.bits_or;
            self.bits_and &= other.bits_and;
        } else {
            self.has_exact_u64_bits = false;
        }
        self.has_x |= other.has_x;
        self.has_z |= other.has_z;
        self.has_invalid_numeric |= other.has_invalid_numeric;
    }

    #[inline]
    pub fn start_time_ps(&self) -> u64 {
        self.start_time_ps
    }

    #[inline]
    pub fn end_time_ps(&self) -> u64 {
        self.end_time_ps
    }

    #[inline]
    pub fn max_gap_ps(&self) -> u64 {
        self.max_gap_ps
    }

    #[inline]
    pub fn bits_or(&self) -> u64 {
        self.bits_or
    }

    #[inline]
    pub fn bits_and(&self) -> u64 {
        self.bits_and
    }

    #[inline]
    pub fn has_exact_u64_bits(&self) -> bool {
        self.has_exact_u64_bits
    }

    /// Returns `true` when every transition in the summarized range is provably
    /// an exact `<= 64`-bit two-state value that never changes across the range.
    #[inline]
    pub fn is_constant_u64(&self) -> bool {
        self.has_exact_u64_bits && self.bits_or == self.bits_and
    }

    #[inline]
    pub fn has_numeric(&self) -> bool {
        self.has_numeric
    }

    #[inline]
    pub fn has_x(&self) -> bool {
        self.has_x
    }

    #[inline]
    pub fn has_z(&self) -> bool {
        self.has_z
    }

    #[inline]
    pub fn has_invalid_numeric(&self) -> bool {
        self.has_invalid_numeric
    }

    #[inline]
    pub fn numeric_range(&self, signed: bool) -> Option<(f64, f64)> {
        if !self.has_numeric {
            return None;
        }
        if signed {
            Some((self.min_signed, self.max_signed))
        } else {
            Some((self.min_unsigned, self.max_unsigned))
        }
    }

    /// Summarizes bit `bit_pos` (`0..64`) across the transition range in O(1).
    /// - `Some(Some(BitState::Zero | One))`: constant across the entire range.
    /// - `Some(None)`: toggled between 0 and 1 within the range.
    /// - `None`: range has non-2-state or `> 64`-bit values (caller should inspect transitions).
    #[inline]
    pub fn summarize_bit(&self, bit_pos: u32) -> Option<Option<BitState>> {
        if !self.has_exact_u64_bits || bit_pos >= 64 {
            return None;
        }
        let mask = 1u64 << bit_pos;
        let ever_one = (self.bits_or & mask) != 0;
        let always_one = (self.bits_and & mask) != 0;
        match (ever_one, always_one) {
            (false, _) => Some(Some(BitState::Zero)),
            (true, true) => Some(Some(BitState::One)),
            (true, false) => Some(None),
        }
    }
}
