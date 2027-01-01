use crate::{
    packed_bits::{
        BitState, PackedBits, packed_byte_len, packed_slice_bit_code, packed_slice_to_f64,
        packed_slice_to_u64, write_packed_bit_code, write_u64_to_packed_slice,
    },
    summary::{TRANSITION_SUBCHUNK_SHIFT, TRANSITION_SUBCHUNK_SIZE, TransitionRangeSummary},
    value::{SignalValueKind, Transition, sign_extend_u64},
};

/// Shared same-timestamp deduplication helper used by FST/VCD loading and hardware
/// streaming builders.
///
/// Updates in-place when `time_ps` matches the last entry (popping if the settled
/// delta value returns to the preceding transition's value) and drops consecutive
/// duplicate values.
pub(crate) fn push_dedup_transition(
    transitions: &mut Vec<Transition>,
    time_ps: u64,
    value: SignalValueKind,
    prev_block: Option<&TransitionBlock>,
) -> bool {
    if let Some(last) = transitions.last_mut() {
        debug_assert!(
            time_ps >= last.time_ps,
            "transition timestamps must be monotonic ({time_ps} < {})",
            last.time_ps
        );
        if last.time_ps == time_ps {
            if last.value == value {
                return false;
            }
            last.value = value;
            let prev_same = if transitions.len() >= 2 {
                transitions[transitions.len() - 2].value == transitions[transitions.len() - 1].value
            } else {
                prev_block.is_some_and(|b| b.last_value_eq(&transitions[0].value))
            };
            if prev_same {
                transitions.pop();
            }
            return true;
        }
        if last.value == value {
            return false;
        }
    } else if let Some(prev) = prev_block {
        debug_assert!(
            prev.last_time_ps().is_none_or(|t| time_ps >= t),
            "transition timestamps must be monotonic across blocks"
        );
        if prev.last_value_eq(&value) {
            return false;
        }
    }

    transitions.push(Transition { time_ps, value });
    true
}

/// Compact timestamp storage for a [`TransitionBlock`].
///
/// Uses relative 32-bit picosecond deltas (`4 B/transition`) whenever a block's
/// span is monotonic and fits in `u32::MAX` ps (~4.29 ms per 1,024-transition block),
/// falling back to `u64` (`8 B/transition`) for wider sparse blocks.
#[derive(Clone, Debug)]
enum BlockTimes {
    DeltaU32 { base_time_ps: u64, deltas: Vec<u32> },
    AbsoluteU64(Vec<u64>),
}

impl BlockTimes {
    fn from_transitions(transitions: &[Transition]) -> Self {
        let len = transitions.len();
        if len == 0 {
            return Self::AbsoluteU64(Vec::new());
        }
        let base = transitions[0].time_ps;
        let mut monotonic = true;
        let mut prev = base;
        for t in &transitions[1..] {
            if t.time_ps < prev {
                monotonic = false;
                break;
            }
            prev = t.time_ps;
        }
        if monotonic && prev.saturating_sub(base) <= u64::from(u32::MAX) {
            let mut deltas = Vec::with_capacity(len);
            for t in transitions {
                deltas.push((t.time_ps - base) as u32);
            }
            Self::DeltaU32 {
                base_time_ps: base,
                deltas,
            }
        } else {
            let mut times = Vec::with_capacity(len);
            for t in transitions {
                times.push(t.time_ps);
            }
            Self::AbsoluteU64(times)
        }
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::DeltaU32 { deltas, .. } => deltas.len(),
            Self::AbsoluteU64(times) => times.len(),
        }
    }

    #[inline]
    fn get(&self, idx: usize) -> Option<u64> {
        match self {
            Self::DeltaU32 {
                base_time_ps,
                deltas,
            } => deltas
                .get(idx)
                .map(|&d| base_time_ps.saturating_add(u64::from(d))),
            Self::AbsoluteU64(times) => times.get(idx).copied(),
        }
    }

    #[inline]
    fn partition_point_from(&self, offset: usize, time_ps: u64, inclusive: bool) -> usize {
        match self {
            Self::DeltaU32 {
                base_time_ps,
                deltas,
            } => {
                let slice = &deltas[offset..];
                if slice.is_empty() {
                    return 0;
                }
                if inclusive {
                    if time_ps < *base_time_ps {
                        return 0;
                    }
                    let rel = time_ps - *base_time_ps;
                    if rel >= u64::from(u32::MAX) {
                        return slice.len();
                    }
                    let rel_u32 = rel as u32;
                    if slice[0] > rel_u32 {
                        0
                    } else {
                        slice.partition_point(|&d| d <= rel_u32)
                    }
                } else {
                    if time_ps <= *base_time_ps {
                        return 0;
                    }
                    let rel = time_ps - *base_time_ps;
                    if rel > u64::from(u32::MAX) {
                        return slice.len();
                    }
                    let rel_u32 = rel as u32;
                    if slice[0] >= rel_u32 {
                        0
                    } else {
                        slice.partition_point(|&d| d < rel_u32)
                    }
                }
            }
            Self::AbsoluteU64(times) => {
                let slice = &times[offset..];
                if slice.is_empty() {
                    return 0;
                }
                if inclusive {
                    if slice[0] > time_ps {
                        0
                    } else {
                        slice.partition_point(|&t| t <= time_ps)
                    }
                } else if slice[0] >= time_ps {
                    0
                } else {
                    slice.partition_point(|&t| t < time_ps)
                }
            }
        }
    }

    #[inline]
    fn heap_bytes(&self) -> usize {
        match self {
            Self::DeltaU32 { deltas, .. } => deltas.len() * std::mem::size_of::<u32>(),
            Self::AbsoluteU64(times) => times.len() * std::mem::size_of::<u64>(),
        }
    }
}

/// Compact typed value column for a [`TransitionBlock`].
#[derive(Clone, Debug)]
enum BlockValues {
    /// 1-bit two-state packed (1 bit per transition: 128 B per 1,024-transition block).
    Bit2 { data: Vec<u8>, len: usize },
    /// 1-bit four-state packed (2 bits per transition: 00=0, 01=1, 10=X, 11=Z).
    Bit4 { data: Vec<u8>, len: usize },
    /// 2..=8-bit two-state values (1 B/transition).
    U8 { width: u8, data: Vec<u8> },
    /// 9..=16-bit two-state values (2 B/transition).
    U16 { width: u8, data: Vec<u16> },
    /// 17..=32-bit two-state values (4 B/transition).
    U32 { width: u8, data: Vec<u32> },
    /// 33..=64-bit two-state values (8 B/transition).
    U64 { width: u8, data: Vec<u64> },
    /// Uniform-width `> 64`-bit or 4-state (`X`/`Z`) multi-bit values packed into a single
    /// contiguous byte buffer at exact 2 bits per logic bit (`00=0, 01=1, 10=X, 11=Z`, LSB-first).
    Packed4State {
        width: u32,
        bytes_per_val: usize,
        data: Vec<u8>,
    },
    /// IEEE-754 real values (8 B/transition).
    Real(Vec<f64>),
    /// Fallback for text, empty, or mixed-width/mixed-variant blocks.
    Generic(Vec<SignalValueKind>),
}

fn collect_u64_column<T>(transitions: &[Transition], map: impl Fn(u64) -> T) -> Vec<T> {
    let mut data = Vec::with_capacity(transitions.len());
    for t in transitions {
        if let Some(value) = t.value.to_u64() {
            data.push(map(value));
        }
    }
    data
}

impl BlockValues {
    fn from_transitions(transitions: Vec<Transition>) -> Self {
        let len = transitions.len();
        if len == 0 {
            return Self::Generic(Vec::new());
        }
        match &transitions[0].value {
            SignalValueKind::Bit(_) => {
                let mut all_bit = true;
                let mut all_two_state = true;
                for t in &transitions {
                    match t.value {
                        SignalValueKind::Bit(BitState::Zero | BitState::One) => {}
                        SignalValueKind::Bit(_) => all_two_state = false,
                        _ => {
                            all_bit = false;
                            break;
                        }
                    }
                }
                if all_bit && all_two_state {
                    let mut data = vec![0u8; len.div_ceil(8)];
                    for (i, t) in transitions.iter().enumerate() {
                        if matches!(t.value, SignalValueKind::Bit(BitState::One)) {
                            data[i >> 3] |= 1u8 << (i & 7);
                        }
                    }
                    return Self::Bit2 { data, len };
                }
                if all_bit {
                    let mut data = vec![0u8; len.div_ceil(4)];
                    for (i, t) in transitions.iter().enumerate() {
                        let code = match t.value {
                            SignalValueKind::Bit(b) => b.code(),
                            _ => BitState::X.code(),
                        };
                        write_packed_bit_code(&mut data, i, code);
                    }
                    return Self::Bit4 { data, len };
                }
            }
            SignalValueKind::U64 { .. } | SignalValueKind::Bits(_) => {
                let target_width = match &transitions[0].value {
                    SignalValueKind::U64 { width, .. } => u32::from(*width),
                    SignalValueKind::Bits(bits) => bits.width(),
                    _ => 0,
                };
                if target_width >= 2 {
                    let mut all_same_width = true;
                    let mut all_two_state_u64 = target_width <= 64;
                    for t in &transitions {
                        match &t.value {
                            SignalValueKind::U64 { width, .. }
                                if u32::from(*width) == target_width => {}
                            SignalValueKind::Bits(bits) if bits.width() == target_width => {
                                if all_two_state_u64 && !bits.is_two_state() {
                                    all_two_state_u64 = false;
                                }
                            }
                            _ => {
                                all_same_width = false;
                                all_two_state_u64 = false;
                                break;
                            }
                        }
                    }
                    if all_same_width && all_two_state_u64 {
                        let width = target_width as u8;
                        return if width <= 8 {
                            Self::U8 {
                                width,
                                data: collect_u64_column(&transitions, |v| v as u8),
                            }
                        } else if width <= 16 {
                            Self::U16 {
                                width,
                                data: collect_u64_column(&transitions, |v| v as u16),
                            }
                        } else if width <= 32 {
                            Self::U32 {
                                width,
                                data: collect_u64_column(&transitions, |v| v as u32),
                            }
                        } else {
                            Self::U64 {
                                width,
                                data: collect_u64_column(&transitions, |v| v),
                            }
                        };
                    }
                    if all_same_width {
                        let bytes_per_val = packed_byte_len(target_width);
                        let mut data = vec![0u8; len.saturating_mul(bytes_per_val)];
                        for (i, t) in transitions.iter().enumerate() {
                            let dst = &mut data[i * bytes_per_val..(i + 1) * bytes_per_val];
                            match &t.value {
                                SignalValueKind::U64 { value, .. } => {
                                    write_u64_to_packed_slice(*value, target_width, dst);
                                }
                                SignalValueKind::Bits(bits) => {
                                    dst.copy_from_slice(bits.as_packed_bytes());
                                }
                                _ => {}
                            }
                        }
                        return Self::Packed4State {
                            width: target_width,
                            bytes_per_val,
                            data,
                        };
                    }
                }
            }
            SignalValueKind::Real(_)
                if transitions
                    .iter()
                    .all(|t| matches!(t.value, SignalValueKind::Real(_))) =>
            {
                let mut data = Vec::with_capacity(len);
                for t in &transitions {
                    if let SignalValueKind::Real(r) = t.value {
                        data.push(r);
                    }
                }
                return Self::Real(data);
            }
            _ => {}
        }

        let mut values = Vec::with_capacity(len);
        for t in transitions {
            values.push(t.value);
        }
        Self::Generic(values)
    }

    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Bit2 { len, .. } | Self::Bit4 { len, .. } => *len,
            Self::U8 { data, .. } => data.len(),
            Self::U16 { data, .. } => data.len(),
            Self::U32 { data, .. } => data.len(),
            Self::U64 { data, .. } => data.len(),
            Self::Packed4State {
                bytes_per_val,
                data,
                ..
            } => data.len() / (*bytes_per_val).max(1),
            Self::Real(data) => data.len(),
            Self::Generic(data) => data.len(),
        }
    }

    #[inline]
    fn single_bit(&self, idx: usize) -> Option<BitState> {
        match self {
            Self::Bit2 { data, .. } => Some(if ((data[idx >> 3] >> (idx & 7)) & 1) != 0 {
                BitState::One
            } else {
                BitState::Zero
            }),
            Self::Bit4 { data, .. } => Some(BitState::from_code(packed_slice_bit_code(data, idx))),
            _ => None,
        }
    }

    #[inline]
    fn raw_u64(&self, idx: usize) -> Option<(u64, u8)> {
        match self {
            Self::U8 { width, data } => Some((u64::from(data[idx]), *width)),
            Self::U16 { width, data } => Some((u64::from(data[idx]), *width)),
            Self::U32 { width, data } => Some((u64::from(data[idx]), *width)),
            Self::U64 { width, data } => Some((data[idx], *width)),
            _ => None,
        }
    }

    #[inline]
    fn packed_slot(&self, idx: usize) -> Option<(u32, &[u8])> {
        match self {
            Self::Packed4State {
                width,
                bytes_per_val,
                data,
            } => {
                let base = idx * bytes_per_val;
                Some((*width, &data[base..base + bytes_per_val]))
            }
            _ => None,
        }
    }

    #[inline]
    fn get(&self, idx: usize) -> Option<SignalValueKind> {
        if idx >= self.len() {
            return None;
        }
        if let Some(bit) = self.single_bit(idx) {
            return Some(SignalValueKind::Bit(bit));
        }
        if let Some((value, width)) = self.raw_u64(idx) {
            return Some(SignalValueKind::U64 { value, width });
        }
        if let Some((width, slice)) = self.packed_slot(idx) {
            return Some(
                if width <= 64
                    && let Some(val) = packed_slice_to_u64(width, slice)
                {
                    SignalValueKind::U64 {
                        value: val,
                        width: width as u8,
                    }
                } else {
                    SignalValueKind::Bits(PackedBits::from_packed_slice(width, slice))
                },
            );
        }
        Some(match self {
            Self::Real(data) => SignalValueKind::Real(data[idx]),
            Self::Generic(data) => data[idx].clone(),
            _ => unreachable!(),
        })
    }

    #[inline]
    fn eq_at(&self, idx: usize, other: &SignalValueKind) -> bool {
        if idx >= self.len() {
            return false;
        }
        if let Some((width, slice)) = self.packed_slot(idx) {
            return match other {
                SignalValueKind::U64 {
                    value,
                    width: other_width,
                } => {
                    u32::from(*other_width) == width
                        && packed_slice_to_u64(width, slice) == Some(*value)
                }
                SignalValueKind::Bits(bits) => {
                    bits.width() == width && bits.as_packed_bytes() == slice
                }
                _ => false,
            };
        }
        match self {
            Self::Generic(data) => &data[idx] == other,
            _ => self.get(idx).is_some_and(|v| &v == other),
        }
    }

    #[inline]
    fn bit_at(&self, idx: usize, bit_pos: usize) -> Option<BitState> {
        if idx >= self.len() {
            return None;
        }
        if let Some(bit) = self.single_bit(idx) {
            return (bit_pos == 0).then_some(bit);
        }
        if let Some((value, width)) = self.raw_u64(idx) {
            if bit_pos >= usize::from(width) {
                return Some(BitState::Zero);
            }
            return Some(if ((value >> bit_pos) & 1) != 0 {
                BitState::One
            } else {
                BitState::Zero
            });
        }
        if let Some((width, slice)) = self.packed_slot(idx) {
            return if bit_pos < width as usize {
                Some(BitState::from_code(packed_slice_bit_code(slice, bit_pos)))
            } else {
                Some(BitState::Zero)
            };
        }
        match self {
            Self::Real(_) => None,
            Self::Generic(data) => data[idx].bit_at(bit_pos),
            _ => unreachable!(),
        }
    }

    #[inline]
    fn to_f64(&self, idx: usize, signed: bool) -> Option<f64> {
        if idx >= self.len() {
            return None;
        }
        if let Some(bit) = self.single_bit(idx) {
            return match bit {
                BitState::Zero => Some(0.0),
                BitState::One => Some(if signed { -1.0 } else { 1.0 }),
                BitState::X | BitState::Z => None,
            };
        }
        if let Some((value, width)) = self.raw_u64(idx) {
            return Some(if signed {
                sign_extend_u64(value, width) as f64
            } else {
                value as f64
            });
        }
        if let Some((width, slice)) = self.packed_slot(idx) {
            return packed_slice_to_f64(width, slice, signed);
        }
        match self {
            Self::Real(data) => Some(data[idx]),
            Self::Generic(data) => data[idx].to_f64(signed),
            _ => unreachable!(),
        }
    }

    #[inline]
    fn summarize_entry(&self, time_ps: u64, idx: usize) -> TransitionRangeSummary {
        match self {
            Self::Generic(data) => TransitionRangeSummary::from_parts(time_ps, &data[idx]),
            _ => {
                let val = self.get(idx).unwrap_or(SignalValueKind::Bit(BitState::X));
                TransitionRangeSummary::from_parts(time_ps, &val)
            }
        }
    }

    #[inline]
    fn merge_entry(&self, acc: &mut TransitionRangeSummary, time_ps: u64, idx: usize) {
        match self {
            Self::Generic(data) => acc.merge_parts(time_ps, &data[idx]),
            _ => {
                let val = self.get(idx).unwrap_or(SignalValueKind::Bit(BitState::X));
                acc.merge_parts(time_ps, &val);
            }
        }
    }

    #[inline]
    fn heap_bytes(&self) -> usize {
        match self {
            Self::Bit2 { data, .. }
            | Self::Bit4 { data, .. }
            | Self::U8 { data, .. }
            | Self::Packed4State { data, .. } => data.len(),
            Self::U16 { data, .. } => data.len() * std::mem::size_of::<u16>(),
            Self::U32 { data, .. } => data.len() * std::mem::size_of::<u32>(),
            Self::U64 { data, .. } => data.len() * std::mem::size_of::<u64>(),
            Self::Real(data) => data.len() * std::mem::size_of::<f64>(),
            Self::Generic(data) => {
                let base = data.len() * std::mem::size_of::<SignalValueKind>();
                let extra: usize = data
                    .iter()
                    .map(|v| match v {
                        SignalValueKind::Bits(bits) => bits.heap_bytes(),
                        SignalValueKind::Text(s) => s.len(),
                        _ => 0,
                    })
                    .sum();
                base + extra
            }
        }
    }
}

/// Immutable columnar block of up to [`TRANSITION_BLOCK_SIZE`] (1,024) transitions
/// with delta-compressed timestamps, typed value columns, and precomputed block/subchunk summaries.
#[derive(Clone, Debug)]
pub(crate) struct TransitionBlock {
    times: BlockTimes,
    values: BlockValues,
    pub(crate) summary: TransitionRangeSummary,
    pub(crate) subchunks: Vec<TransitionRangeSummary>,
}

impl TransitionBlock {
    pub(crate) fn from_vec(transitions: Vec<Transition>) -> Option<Self> {
        let first = transitions.first()?;
        let mut block_summary = TransitionRangeSummary::from_transition(first);
        let subchunk_count = transitions.len().div_ceil(TRANSITION_SUBCHUNK_SIZE);
        let mut subchunks = Vec::with_capacity(subchunk_count);
        for chunk in transitions.chunks(TRANSITION_SUBCHUNK_SIZE) {
            let mut sub = TransitionRangeSummary::from_transition(&chunk[0]);
            for t in &chunk[1..] {
                sub.merge_transition(t);
            }
            block_summary.merge(&sub);
            subchunks.push(sub);
        }
        let times = BlockTimes::from_transitions(&transitions);
        let values = BlockValues::from_transitions(transitions);
        Some(Self {
            times,
            values,
            summary: block_summary,
            subchunks,
        })
    }

    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.times.len()
    }

    #[inline]
    pub(crate) fn time_at(&self, idx: usize) -> Option<u64> {
        self.times.get(idx)
    }

    #[inline]
    pub(crate) fn last_time_ps(&self) -> Option<u64> {
        self.len().checked_sub(1).and_then(|i| self.times.get(i))
    }

    #[inline]
    pub(crate) fn value_at(&self, idx: usize) -> Option<SignalValueKind> {
        self.values.get(idx)
    }

    #[inline]
    pub(crate) fn bit_at(&self, idx: usize, bit_pos: usize) -> Option<BitState> {
        self.values.bit_at(idx, bit_pos)
    }

    #[inline]
    pub(crate) fn to_f64_at(&self, idx: usize, signed: bool) -> Option<f64> {
        self.values.to_f64(idx, signed)
    }

    #[inline]
    pub(crate) fn partition_point_from(
        &self,
        offset: usize,
        time_ps: u64,
        inclusive: bool,
    ) -> usize {
        self.times.partition_point_from(offset, time_ps, inclusive)
    }

    #[inline]
    pub(crate) fn last_value_eq(&self, value: &SignalValueKind) -> bool {
        self.len()
            .checked_sub(1)
            .is_some_and(|i| self.values.eq_at(i, value))
    }

    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.times.heap_bytes()
            + self.values.heap_bytes()
            + self.subchunks.len() * std::mem::size_of::<TransitionRangeSummary>()
    }

    pub(crate) fn summarize_local_range(
        &self,
        start: usize,
        end: usize,
    ) -> Option<TransitionRangeSummary> {
        let len = self.len();
        let start = start.min(len);
        let end = end.min(len);
        if start >= end {
            return None;
        }
        if start == 0 && end == len {
            return Some(self.summary);
        }
        if end - start <= TRANSITION_SUBCHUNK_SIZE {
            let mut acc = self.values.summarize_entry(self.times.get(start)?, start);
            for i in start + 1..end {
                if let Some(t) = self.times.get(i) {
                    self.values.merge_entry(&mut acc, t, i);
                }
            }
            return Some(acc);
        }

        let mut acc: Option<TransitionRangeSummary> = None;
        let mut merge_into = |s: TransitionRangeSummary| {
            if let Some(ref mut cur) = acc {
                cur.merge(&s);
            } else {
                acc = Some(s);
            }
        };

        let first_sub = start >> TRANSITION_SUBCHUNK_SHIFT;
        let last_sub = (end - 1) >> TRANSITION_SUBCHUNK_SHIFT;
        let first_sub_end = ((first_sub + 1) << TRANSITION_SUBCHUNK_SHIFT).min(end);

        if start == (first_sub << TRANSITION_SUBCHUNK_SHIFT)
            && first_sub_end == ((first_sub + 1) << TRANSITION_SUBCHUNK_SHIFT)
        {
            merge_into(self.subchunks[first_sub]);
        } else {
            let mut partial = self.values.summarize_entry(self.times.get(start)?, start);
            for i in start + 1..first_sub_end {
                if let Some(t) = self.times.get(i) {
                    self.values.merge_entry(&mut partial, t, i);
                }
            }
            merge_into(partial);
        }

        for sub in &self.subchunks[first_sub + 1..last_sub] {
            merge_into(*sub);
        }

        if last_sub > first_sub {
            let last_sub_start = last_sub << TRANSITION_SUBCHUNK_SHIFT;
            let last_sub_full_end = ((last_sub + 1) << TRANSITION_SUBCHUNK_SHIFT).min(len);
            if end == last_sub_full_end {
                merge_into(self.subchunks[last_sub]);
            } else {
                let mut partial = self
                    .values
                    .summarize_entry(self.times.get(last_sub_start)?, last_sub_start);
                for i in last_sub_start + 1..end {
                    if let Some(t) = self.times.get(i) {
                        self.values.merge_entry(&mut partial, t, i);
                    }
                }
                merge_into(partial);
            }
        }
        acc
    }
}
