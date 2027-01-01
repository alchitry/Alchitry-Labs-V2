use std::sync::{Arc, Mutex, OnceLock};

use wellen::SignalRef;

use crate::{
    block::TransitionBlock,
    loader::decode_wellen_signal_data,
    packed_bits::BitState,
    summary::{
        SUPER_BLOCK_STRIDE, TRANSITION_BLOCK_MASK, TRANSITION_BLOCK_SHIFT, TRANSITION_BLOCK_SIZE,
        TRANSITION_SUBCHUNK_SIZE, TransitionRangeSummary,
    },
    value::{SignalValueKind, Transition, mask_u64_width, sign_extend_u64},
};

/// Shared compressed `wellen` backend kept alive only while lazy signals remain unloaded.
pub(crate) struct LazyWaveSource {
    pub(crate) wave: Mutex<wellen::simple::Waveform>,
    pub(crate) time_table_ps: Arc<[u64]>,
}

impl LazyWaveSource {
    fn decode_one(&self, signal_ref: SignalRef, bits: u32) -> WaveTransitionsData {
        let mut wave = self.wave.lock().unwrap_or_else(|e| e.into_inner());
        wave.load_signals(&[signal_ref]);
        let decoded = wave
            .get_signal(signal_ref)
            .map(|signal| decode_wellen_signal_data(signal, bits, &self.time_table_ps))
            .unwrap_or_default();
        // Immediately release wellen's copy so we never hold duplicate decoded buffers in RAM.
        wave.unload_signals(&[signal_ref]);
        decoded
    }
}

struct LazySignalTrack {
    source: Mutex<Option<Arc<LazyWaveSource>>>,
    signal_ref: SignalRef,
    bits: u32,
    is_bit_vector: bool,
    loaded: OnceLock<WaveTransitionsData>,
}

impl LazySignalTrack {
    fn new(
        source: Arc<LazyWaveSource>,
        signal_ref: SignalRef,
        bits: u32,
        is_bit_vector: bool,
    ) -> Self {
        Self {
            source: Mutex::new(Some(source)),
            signal_ref,
            bits,
            is_bit_vector,
            loaded: OnceLock::new(),
        }
    }

    #[inline]
    fn is_loaded(&self) -> bool {
        self.loaded.get().is_some()
    }

    #[inline]
    fn data(&self) -> &WaveTransitionsData {
        self.loaded.get_or_init(|| {
            // OnceLock guarantees this initializer runs at most once on success;
            // clearing the Arc after decoding releases the shared wellen backend
            // once all lazy signals load while staying retry-safe on unwind.
            let source = self
                .source
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let decoded = source
                .map(|src| src.decode_one(self.signal_ref, self.bits))
                .unwrap_or_default();
            *self.source.lock().unwrap_or_else(|e| e.into_inner()) = None;
            decoded
        })
    }
}

impl std::fmt::Debug for LazySignalTrack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LazySignalTrack")
            .field("bits", &self.bits)
            .field("loaded", &self.is_loaded())
            .finish()
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct WaveTransitionsData {
    blocks: Arc<[Arc<TransitionBlock>]>,
    super_blocks: Arc<[TransitionRangeSummary]>,
    len: usize,
    summary: Option<TransitionRangeSummary>,
}

impl WaveTransitionsData {
    pub(crate) fn from_vec(transitions: Vec<Transition>) -> Self {
        if transitions.is_empty() {
            return Self::default();
        }
        if transitions.len() <= TRANSITION_BLOCK_SIZE {
            let Some(block) = TransitionBlock::from_vec(transitions) else {
                return Self::default();
            };
            let len = block.len();
            let summary = block.summary;
            return Self {
                blocks: Arc::from([Arc::new(block)]),
                super_blocks: Arc::from([]),
                len,
                summary: Some(summary),
            };
        }
        let block_count = transitions.len().div_ceil(TRANSITION_BLOCK_SIZE);
        let mut blocks = Vec::with_capacity(block_count);
        let mut iter = transitions.into_iter();
        loop {
            let chunk: Vec<Transition> = iter.by_ref().take(TRANSITION_BLOCK_SIZE).collect();
            if chunk.is_empty() {
                break;
            }
            if let Some(block) = TransitionBlock::from_vec(chunk) {
                blocks.push(Arc::new(block));
            }
        }
        Self::from_blocks(blocks)
    }

    pub(crate) fn from_blocks(blocks: Vec<Arc<TransitionBlock>>) -> Self {
        if blocks.is_empty() {
            return Self::default();
        }
        let mut len = 0usize;
        let mut summary = blocks[0].summary;
        for (idx, block) in blocks.iter().enumerate() {
            len += block.len();
            if idx > 0 {
                summary.merge(&block.summary);
            }
        }
        let super_blocks: Arc<[TransitionRangeSummary]> = if blocks.len() >= SUPER_BLOCK_STRIDE {
            blocks
                .chunks(SUPER_BLOCK_STRIDE)
                .map(|chunk| {
                    let mut s = chunk[0].summary;
                    for b in &chunk[1..] {
                        s.merge(&b.summary);
                    }
                    s
                })
                .collect::<Vec<_>>()
                .into()
        } else {
            Arc::from([])
        };
        Self {
            blocks: blocks.into(),
            super_blocks,
            len,
            summary: Some(summary),
        }
    }

    fn memory_bytes(&self) -> usize {
        let blocks_table = self.blocks.len() * std::mem::size_of::<Arc<TransitionBlock>>();
        let super_table = self.super_blocks.len() * std::mem::size_of::<TransitionRangeSummary>();
        let per_block: usize = self
            .blocks
            .iter()
            .map(|b| std::mem::size_of::<TransitionBlock>() + b.heap_bytes())
            .sum();
        blocks_table + super_table + per_block
    }
}

/// Zero-copy bit-range slice view (`[lsb .. lsb + width)`) over a parent [`WaveTransitions`].
///
/// Nested struct/array slices are flattened directly onto the root parent so even deeply
/// nested children have O(1) indirection and allocate zero transition memory.
struct BitSliceTrack {
    parent: WaveTransitions,
    total_bits: u32,
    lsb: u32,
    width: u32,
    cached_summary: OnceLock<Option<TransitionRangeSummary>>,
}

impl std::fmt::Debug for BitSliceTrack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BitSliceTrack")
            .field("total_bits", &self.total_bits)
            .field("lsb", &self.lsb)
            .field("width", &self.width)
            .finish()
    }
}

impl BitSliceTrack {
    #[inline]
    fn extract_value(&self, idx: usize) -> Option<SignalValueKind> {
        let val = self.parent.value_at_index(idx)?;
        Some(slice_signal_value(
            &val,
            self.total_bits,
            self.lsb,
            self.width,
        ))
    }

    #[inline]
    fn bit_at(&self, idx: usize, bit_pos: usize) -> Option<BitState> {
        if idx >= self.parent.len() {
            return None;
        }
        if self.width <= 1 {
            return (bit_pos == 0)
                .then(|| self.parent.bit_at(idx, self.lsb as usize))
                .flatten();
        }
        if bit_pos >= self.width as usize {
            return self
                .parent
                .bit_at(idx, self.lsb as usize)
                .map(|_| BitState::Zero);
        }
        self.parent.bit_at(idx, self.lsb as usize + bit_pos)
    }

    #[inline]
    fn to_f64_at(&self, idx: usize, signed: bool) -> Option<f64> {
        self.extract_value(idx)?.to_f64(signed)
    }

    fn summarize_range(&self, start_idx: usize, end_idx: usize) -> Option<TransitionRangeSummary> {
        self.summarize_range_impl(start_idx, end_idx, false)
    }

    fn summarize_range_impl(
        &self,
        start_idx: usize,
        end_idx: usize,
        exact_all: bool,
    ) -> Option<TransitionRangeSummary> {
        const EXACT_SCAN_LIMIT: usize = 4_096;
        let parent_len = self.parent.len();
        let start = start_idx.min(parent_len);
        let end = end_idx.min(parent_len);
        if start >= end {
            return None;
        }
        let parent_summary = self.parent.summarize_index_range(start, end)?;

        // Fast O(1) path for <= 64-bit two-state slices: shift & mask bits_or / bits_and.
        if parent_summary.has_exact_u64_bits
            && self.width <= 64
            && self.lsb.saturating_add(self.width) <= 64
        {
            let mask = mask_u64_width(self.width as u8);
            let slice_or = (parent_summary.bits_or >> self.lsb) & mask;
            let slice_and = (parent_summary.bits_and >> self.lsb) & mask;
            if slice_or == slice_and {
                // Every transition in `[start..end)` has the exact same constant slice value!
                let u = slice_or as f64;
                let s = sign_extend_u64(slice_or, self.width as u8) as f64;
                return Some(TransitionRangeSummary {
                    start_time_ps: parent_summary.start_time_ps,
                    end_time_ps: parent_summary.end_time_ps,
                    min_unsigned: u,
                    max_unsigned: u,
                    min_signed: s,
                    max_signed: s,
                    max_gap_ps: parent_summary.max_gap_ps,
                    bits_or: slice_or,
                    bits_and: slice_and,
                    has_exact_u64_bits: true,
                    has_numeric: true,
                    has_x: false,
                    has_z: false,
                    has_invalid_numeric: false,
                });
            }
            // Bits inside this slice toggled; bits_or/bits_and/has_x/has_z are exact from
            // `parent_summary`. Compute exact numeric bounds (skipping constant 1,024-entry
            // blocks in O(1)) for exact/moderate ranges, falling back to strided sampling
            // for numeric min/max only on huge zoomed-out ranges.
            let (mut min_u, mut max_u) = (f64::INFINITY, f64::NEG_INFINITY);
            let (mut min_s, mut max_s) = (f64::INFINITY, f64::NEG_INFINITY);
            let mut observe_raw = |raw: u64| {
                let u = raw as f64;
                let s = sign_extend_u64(raw, self.width as u8) as f64;
                min_u = min_u.min(u);
                max_u = max_u.max(u);
                min_s = min_s.min(s);
                max_s = max_s.max(s);
            };
            let count = end - start;
            if exact_all || count <= EXACT_SCAN_LIMIT {
                let mut cursor = start;
                while cursor < end {
                    let block_end = ((cursor / TRANSITION_BLOCK_SIZE) + 1) * TRANSITION_BLOCK_SIZE;
                    let chunk_end = block_end.min(end);
                    if chunk_end - cursor >= 64
                        && let Some(cs) = self.parent.summarize_index_range(cursor, chunk_end)
                        && cs.has_exact_u64_bits
                    {
                        let c_or = (cs.bits_or >> self.lsb) & mask;
                        let c_and = (cs.bits_and >> self.lsb) & mask;
                        if c_or == c_and {
                            observe_raw(c_or);
                            cursor = chunk_end;
                            continue;
                        }
                    }
                    for i in cursor..chunk_end {
                        if let Some(val) = self.extract_value(i)
                            && let Some(raw) = val.to_u64()
                        {
                            observe_raw(raw);
                        }
                    }
                    cursor = chunk_end;
                }
            } else {
                let step = (count / 256).max(1);
                let mut i = start;
                while i < end {
                    if let Some(val) = self.extract_value(i)
                        && let Some(raw) = val.to_u64()
                    {
                        observe_raw(raw);
                    }
                    i += step;
                }
                if let Some(val) = self.extract_value(end - 1)
                    && let Some(raw) = val.to_u64()
                {
                    observe_raw(raw);
                }
            }
            return Some(TransitionRangeSummary {
                start_time_ps: parent_summary.start_time_ps,
                end_time_ps: parent_summary.end_time_ps,
                min_unsigned: min_u,
                max_unsigned: max_u,
                min_signed: min_s,
                max_signed: max_s,
                max_gap_ps: parent_summary.max_gap_ps,
                bits_or: slice_or,
                bits_and: slice_and,
                has_exact_u64_bits: true,
                has_numeric: min_u.is_finite(),
                has_x: false,
                has_z: false,
                has_invalid_numeric: false,
            });
        }

        // General path for wide (>64-bit) or 4-state parent ranges.
        let first_val = self.extract_value(start)?;
        let first_time = self.parent.time_at(start)?;
        let mut acc = TransitionRangeSummary::from_parts(first_time, &first_val);
        let count = end - start;
        if exact_all || count <= EXACT_SCAN_LIMIT {
            for i in (start + 1)..end {
                if let (Some(t), Some(v)) = (self.parent.time_at(i), self.extract_value(i)) {
                    acc.merge_parts(t, &v);
                }
            }
        } else {
            // Bounded sampling for huge ranges: never claim exact bit summaries or
            // absence of X/Z/invalid states from strided samples.
            let step = (count / 256).max(1);
            let mut i = start + step;
            while i < end {
                if let (Some(t), Some(v)) = (self.parent.time_at(i), self.extract_value(i)) {
                    acc.merge_parts(t, &v);
                }
                i += step;
            }
            if end - 1 > start
                && let (Some(t), Some(v)) =
                    (self.parent.time_at(end - 1), self.extract_value(end - 1))
            {
                acc.merge_parts(t, &v);
            }
            acc.has_exact_u64_bits = false;
            acc.has_x |= parent_summary.has_x;
            acc.has_z |= parent_summary.has_z;
            acc.has_invalid_numeric |= parent_summary.has_invalid_numeric;
        }
        acc.start_time_ps = parent_summary.start_time_ps;
        acc.end_time_ps = parent_summary.end_time_ps;
        acc.max_gap_ps = parent_summary.max_gap_ps;
        Some(acc)
    }

    fn global_summary(&self) -> Option<TransitionRangeSummary> {
        *self
            .cached_summary
            .get_or_init(|| self.summarize_range_impl(0, self.parent.len(), true))
    }

    fn is_static(&self) -> bool {
        let len = self.parent.len();
        if len <= 1 {
            return true;
        }
        // O(1) exact check when parent is <=64-bit two-state covering this slice.
        if let Some(parent_summary) = self.parent.global_summary()
            && parent_summary.has_exact_u64_bits
            && self.width <= 64
            && self.lsb.saturating_add(self.width) <= 64
        {
            let mask = mask_u64_width(self.width as u8);
            let slice_or = (parent_summary.bits_or >> self.lsb) & mask;
            let slice_and = (parent_summary.bits_and >> self.lsb) & mask;
            return slice_or == slice_and;
        }
        let Some(first) = self.extract_value(0) else {
            return true;
        };
        for i in 1..len {
            if self.extract_value(i).as_ref() != Some(&first) {
                return false;
            }
        }
        true
    }
}

#[inline]
pub(crate) fn slice_signal_value(
    value: &SignalValueKind,
    total_bits: u32,
    lsb: u32,
    width: u32,
) -> SignalValueKind {
    match value {
        SignalValueKind::U64 { value, .. } => {
            let shifted = if lsb >= 64 { 0 } else { value >> lsb };
            SignalValueKind::from_u64(shifted, width)
        }
        SignalValueKind::Bits(bits) => bits.slice(total_bits, lsb, width),
        SignalValueKind::Bit(bit) if width == 1 => {
            SignalValueKind::Bit(if lsb == 0 { *bit } else { BitState::Zero })
        }
        _ => SignalValueKind::Bit(BitState::X),
    }
}

#[derive(Clone, Debug)]
enum WaveTransitionsStorage {
    Loaded(WaveTransitionsData),
    Lazy(Arc<LazySignalTrack>),
    BitSlice(Arc<BitSliceTrack>),
}

impl Default for WaveTransitionsStorage {
    fn default() -> Self {
        Self::Loaded(WaveTransitionsData::default())
    }
}

/// Weak identity handle to a [`WaveTransitions`] block list for ABA-safe render caches.
pub type WaveTransitionsWeak = std::sync::Weak<[Arc<TransitionBlock>]>;

/// O(1)-clonable, columnar block-chunked transition series with hierarchical LOD summaries,
/// optional lazy on-demand decoding from `wellen` FST/VCD files, and zero-copy bit-range slices.
///
/// Stores timestamps and values in separate typed columns (`DeltaU32`/`AbsoluteU64` ×
/// `Bit2`/`Bit4`/`U8`/`U16`/`U32`/`U64`/`Real`/`Generic`), providing 4×–10× lower RAM usage
/// alongside O(1) random access, L1-cache-hot O(log N) timestamp lookup, O(1) global
/// signed/unsigned numeric range, and O(1) structural sharing during live streaming.
#[derive(Clone, Debug, Default)]
pub struct WaveTransitions {
    storage: WaveTransitionsStorage,
}

impl WaveTransitions {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn from_data(data: WaveTransitionsData) -> Self {
        Self {
            storage: WaveTransitionsStorage::Loaded(data),
        }
    }

    pub(crate) fn lazy(
        source: Arc<LazyWaveSource>,
        signal_ref: SignalRef,
        bits: u32,
        is_bit_vector: bool,
    ) -> Self {
        Self {
            storage: WaveTransitionsStorage::Lazy(Arc::new(LazySignalTrack::new(
                source,
                signal_ref,
                bits,
                is_bit_vector,
            ))),
        }
    }

    /// Creates a zero-copy bit-range slice view (`[lsb .. lsb + width)`) sharing this
    /// transition series without copying or duplicating transition blocks.
    pub fn slice_bits(&self, total_bits: u32, lsb: u32, width: u32) -> Self {
        if width == 0 || lsb.checked_add(width).is_none_or(|end| end > total_bits) {
            return Self::default();
        }
        // Flatten nested struct/array slices directly onto the root parent for O(1) indirection.
        let (root_parent, root_total_bits, root_lsb) = match &self.storage {
            WaveTransitionsStorage::BitSlice(slice) => (
                slice.parent.clone(),
                slice.total_bits,
                slice.lsb.saturating_add(lsb),
            ),
            _ => (self.clone(), total_bits, lsb),
        };
        if root_lsb
            .checked_add(width)
            .is_none_or(|end| end > root_total_bits)
        {
            return Self::default();
        }
        Self {
            storage: WaveTransitionsStorage::BitSlice(Arc::new(BitSliceTrack {
                parent: root_parent,
                total_bits: root_total_bits,
                lsb: root_lsb,
                width,
                cached_summary: OnceLock::new(),
            })),
        }
    }

    #[inline]
    fn root_data(&self) -> &WaveTransitionsData {
        match &self.storage {
            WaveTransitionsStorage::Loaded(data) => data,
            WaveTransitionsStorage::Lazy(track) => track.data(),
            WaveTransitionsStorage::BitSlice(slice) => slice.parent.root_data(),
        }
    }

    pub fn from_vec(transitions: Vec<Transition>) -> Self {
        Self::from_data(WaveTransitionsData::from_vec(transitions))
    }

    pub(crate) fn from_blocks(blocks: Vec<Arc<TransitionBlock>>) -> Self {
        Self::from_data(WaveTransitionsData::from_blocks(blocks))
    }

    /// Returns `true` if this series is a zero-copy bit-range slice over a parent signal.
    #[inline]
    pub fn is_slice(&self) -> bool {
        matches!(self.storage, WaveTransitionsStorage::BitSlice(_))
    }

    /// Returns `true` if this series is backed by a lazy waveform reader (whether or not
    /// it has been materialized yet).
    #[inline]
    pub fn is_lazy(&self) -> bool {
        match &self.storage {
            WaveTransitionsStorage::Lazy(_) => true,
            WaveTransitionsStorage::BitSlice(slice) => slice.parent.is_lazy(),
            WaveTransitionsStorage::Loaded(_) => false,
        }
    }

    /// Returns `true` if transitions are currently materialized in memory (does not trigger loading).
    #[inline]
    pub fn is_loaded(&self) -> bool {
        match &self.storage {
            WaveTransitionsStorage::Loaded(_) => true,
            WaveTransitionsStorage::Lazy(track) => track.is_loaded(),
            WaveTransitionsStorage::BitSlice(slice) => slice.parent.is_loaded(),
        }
    }

    /// If backed by an unloaded lazy track, returns whether its variable type is known to be
    /// a non-bit-vector (`Real`/`String`) without triggering signal decoding.
    #[inline]
    pub(crate) fn is_non_bit_vector_without_loading(&self) -> Option<bool> {
        match &self.storage {
            WaveTransitionsStorage::Lazy(track) if !track.is_loaded() => Some(!track.is_bit_vector),
            WaveTransitionsStorage::BitSlice(slice) => {
                slice.parent.is_non_bit_vector_without_loading()
            }
            _ => None,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.root_data().len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.root_data().len == 0
    }

    /// Total heap memory in bytes owned directly by this transition series' blocks and
    /// summaries. Returns `0` for unloaded lazy signals and zero-copy bit-range slices.
    pub fn memory_bytes(&self) -> usize {
        match &self.storage {
            WaveTransitionsStorage::Loaded(data) => data.memory_bytes(),
            WaveTransitionsStorage::Lazy(track) => track
                .loaded
                .get()
                .map_or(0, WaveTransitionsData::memory_bytes),
            WaveTransitionsStorage::BitSlice(_) => 0,
        }
    }

    /// Stable pointer identity of the underlying immutable block list for render caches.
    #[inline]
    pub fn identity_ptr(&self) -> usize {
        let base = Arc::as_ptr(&self.root_data().blocks) as *const () as usize;
        match &self.storage {
            WaveTransitionsStorage::BitSlice(slice) => {
                let tag = ((slice.lsb as usize) << 16) ^ (slice.width as usize);
                base.rotate_left(7) ^ tag.wrapping_mul(0x9E37_79B9)
            }
            _ => base,
        }
    }

    /// Weak handle to the underlying block list for ABA-safe cache validation.
    #[inline]
    pub fn downgrade(&self) -> std::sync::Weak<[Arc<TransitionBlock>]> {
        Arc::downgrade(&self.root_data().blocks)
    }

    #[inline]
    pub fn matches_weak(&self, weak: &std::sync::Weak<[Arc<TransitionBlock>]>) -> bool {
        weak.upgrade()
            .is_some_and(|cached| Arc::ptr_eq(&cached, &self.root_data().blocks))
    }

    #[inline]
    pub fn global_summary(&self) -> Option<TransitionRangeSummary> {
        match &self.storage {
            WaveTransitionsStorage::BitSlice(slice) => slice.global_summary(),
            _ => self.root_data().summary,
        }
    }

    /// Returns the timestamp at `idx` in O(1) without decoding the value column.
    #[inline]
    pub fn time_at(&self, idx: usize) -> Option<u64> {
        let block_idx = idx >> TRANSITION_BLOCK_SHIFT;
        let local_idx = idx & TRANSITION_BLOCK_MASK;
        self.root_data().blocks.get(block_idx)?.time_at(local_idx)
    }

    /// Returns the value at `idx` in O(1) without allocating for compact/numeric types.
    #[inline]
    pub fn value_at_index(&self, idx: usize) -> Option<SignalValueKind> {
        match &self.storage {
            WaveTransitionsStorage::BitSlice(slice) => slice.extract_value(idx),
            _ => {
                let block_idx = idx >> TRANSITION_BLOCK_SHIFT;
                let local_idx = idx & TRANSITION_BLOCK_MASK;
                self.root_data().blocks.get(block_idx)?.value_at(local_idx)
            }
        }
    }

    /// Extracts bit `bit_pos` (LSB = 0) at `idx` directly from the typed value column.
    #[inline]
    pub fn bit_at(&self, idx: usize, bit_pos: usize) -> Option<BitState> {
        match &self.storage {
            WaveTransitionsStorage::BitSlice(slice) => slice.bit_at(idx, bit_pos),
            _ => {
                let block_idx = idx >> TRANSITION_BLOCK_SHIFT;
                let local_idx = idx & TRANSITION_BLOCK_MASK;
                self.root_data()
                    .blocks
                    .get(block_idx)?
                    .bit_at(local_idx, bit_pos)
            }
        }
    }

    /// Reads the numeric `f64` value at `idx` directly from the typed value column.
    #[inline]
    pub fn to_f64_at(&self, idx: usize, signed: bool) -> Option<f64> {
        match &self.storage {
            WaveTransitionsStorage::BitSlice(slice) => slice.to_f64_at(idx, signed),
            _ => {
                let block_idx = idx >> TRANSITION_BLOCK_SHIFT;
                let local_idx = idx & TRANSITION_BLOCK_MASK;
                self.root_data()
                    .blocks
                    .get(block_idx)?
                    .to_f64_at(local_idx, signed)
            }
        }
    }

    #[inline]
    pub fn get(&self, idx: usize) -> Option<Transition> {
        let time_ps = self.time_at(idx)?;
        let value = self.value_at_index(idx)?;
        Some(Transition { time_ps, value })
    }

    #[inline]
    pub fn first(&self) -> Option<Transition> {
        self.get(0)
    }

    #[inline]
    pub fn last(&self) -> Option<Transition> {
        self.len().checked_sub(1).and_then(|i| self.get(i))
    }

    /// Returns the first index `i` where `time_at(i) > time_ps` (matching
    /// `slice.partition_point(|t| t.time_ps <= time_ps)`).
    #[inline]
    pub fn partition_point_time_le(&self, time_ps: u64) -> usize {
        self.partition_point_time_from(0, time_ps, true)
    }

    /// Returns the first index `i` where `time_at(i) >= time_ps` (matching
    /// `slice.partition_point(|t| t.time_ps < time_ps)`).
    #[inline]
    pub fn partition_point_time_lt(&self, time_ps: u64) -> usize {
        self.partition_point_time_from(0, time_ps, false)
    }

    /// Same as [`Self::partition_point_time_le`] (`inclusive == true`) or
    /// [`Self::partition_point_time_lt`] (`inclusive == false`), starting at `start_idx`.
    pub fn partition_point_time_from(
        &self,
        start_idx: usize,
        time_ps: u64,
        inclusive: bool,
    ) -> usize {
        let data = self.root_data();
        if start_idx >= data.len {
            return data.len;
        }
        let start_block = start_idx >> TRANSITION_BLOCK_SHIFT;
        let start_local = start_idx & TRANSITION_BLOCK_MASK;

        // Fast path for sequential column/bucket scans: check the current block
        // and immediate next block before binary-searching all remaining blocks.
        let block_idx = {
            let b0 = &data.blocks[start_block];
            let past_b0 = if inclusive {
                b0.summary.end_time_ps <= time_ps
            } else {
                b0.summary.end_time_ps < time_ps
            };
            if !past_b0 {
                start_block
            } else if start_block + 1 < data.blocks.len() {
                let b1 = &data.blocks[start_block + 1];
                let past_b1 = if inclusive {
                    b1.summary.end_time_ps <= time_ps
                } else {
                    b1.summary.end_time_ps < time_ps
                };
                if !past_b1 {
                    start_block + 1
                } else {
                    let rest = &data.blocks[start_block + 2..];
                    let rel = if inclusive {
                        rest.partition_point(|b| b.summary.end_time_ps <= time_ps)
                    } else {
                        rest.partition_point(|b| b.summary.end_time_ps < time_ps)
                    };
                    start_block + 2 + rel
                }
            } else {
                data.blocks.len()
            }
        };
        if block_idx >= data.blocks.len() {
            return data.len;
        }
        let block = &data.blocks[block_idx];
        let local_offset = if block_idx == start_block {
            start_local
        } else {
            0
        };
        let local_rel = block.partition_point_from(local_offset, time_ps, inclusive);
        (block_idx << TRANSITION_BLOCK_SHIFT) + local_offset + local_rel
    }

    /// Advances `idx` from `start_idx` (staying `< end_idx`) across contiguous dense
    /// regions where every transition's duration `t[i+1] - t[i] < max_gap_ps`,
    /// leaping across 32,768-transition super-blocks, 1,024-transition blocks, and
    /// 64-transition subchunks in O(log N) / O(1) time.
    pub fn advance_dense_index(&self, start_idx: usize, end_idx: usize, max_gap_ps: u64) -> usize {
        let data = self.root_data();
        let end_idx = end_idx.min(data.len);
        if max_gap_ps == 0 || start_idx + 1 >= end_idx {
            return start_idx.min(end_idx);
        }
        let mut idx = start_idx;
        let sb_size = SUPER_BLOCK_STRIDE * TRANSITION_BLOCK_SIZE;
        let sb_mask = sb_size - 1;
        let sub_mask = TRANSITION_SUBCHUNK_SIZE - 1;

        while idx + 1 < end_idx {
            // 1. Try skipping an entire 32,768-transition super-block.
            if (idx & sb_mask) == 0 && idx + sb_size < end_idx {
                let sb_idx = (idx >> TRANSITION_BLOCK_SHIFT) / SUPER_BLOCK_STRIDE;
                if let Some(sb) = data.super_blocks.get(sb_idx)
                    && sb.max_gap_ps < max_gap_ps
                    && let Some(next_time) = self.time_at(idx + sb_size)
                    && next_time.saturating_sub(sb.end_time_ps) < max_gap_ps
                {
                    idx += sb_size;
                    continue;
                }
            }

            // 2. Try skipping an entire 1,024-transition block.
            if (idx & TRANSITION_BLOCK_MASK) == 0 && idx + TRANSITION_BLOCK_SIZE < end_idx {
                let block_idx = idx >> TRANSITION_BLOCK_SHIFT;
                let block = &data.blocks[block_idx];
                if block.summary.max_gap_ps < max_gap_ps
                    && let Some(next_time) = self.time_at(idx + TRANSITION_BLOCK_SIZE)
                    && next_time.saturating_sub(block.summary.end_time_ps) < max_gap_ps
                {
                    idx += TRANSITION_BLOCK_SIZE;
                    continue;
                }
            }

            // 3. Try skipping a 64-transition subchunk.
            if (idx & sub_mask) == 0 && idx + TRANSITION_SUBCHUNK_SIZE < end_idx {
                let block_idx = idx >> TRANSITION_BLOCK_SHIFT;
                let sub_idx = (idx & TRANSITION_BLOCK_MASK) / TRANSITION_SUBCHUNK_SIZE;
                let block = &data.blocks[block_idx];
                if let Some(sub) = block.subchunks.get(sub_idx)
                    && sub.max_gap_ps < max_gap_ps
                    && let Some(next_time) = self.time_at(idx + TRANSITION_SUBCHUNK_SIZE)
                    && next_time.saturating_sub(sub.end_time_ps) < max_gap_ps
                {
                    idx += TRANSITION_SUBCHUNK_SIZE;
                    continue;
                }
            }

            // 4. Step one transition at a time until we either hit a wide transition
            //    or reach the next aligned subchunk boundary.
            let Some(cur_time) = self.time_at(idx) else {
                break;
            };
            let Some(next_time) = self.time_at(idx + 1) else {
                break;
            };
            if next_time.saturating_sub(cur_time) >= max_gap_ps {
                break;
            }
            idx += 1;
        }
        idx
    }

    /// Computes an exact [`TransitionRangeSummary`] for `[start_idx..end_idx)` in
    /// bounded O(1)/O(log N) time using precomputed subchunk, block, and super-block summaries.
    pub fn summarize_index_range(
        &self,
        start_idx: usize,
        end_idx: usize,
    ) -> Option<TransitionRangeSummary> {
        if let WaveTransitionsStorage::BitSlice(slice) = &self.storage {
            return slice.summarize_range(start_idx, end_idx);
        }
        let data = self.root_data();
        let start = start_idx.min(data.len);
        let end = end_idx.min(data.len);
        if start >= end {
            return None;
        }
        if start == 0 && end == data.len {
            return data.summary;
        }
        let first_block = start >> TRANSITION_BLOCK_SHIFT;
        let last_block = (end - 1) >> TRANSITION_BLOCK_SHIFT;
        if first_block == last_block {
            let local_start = start & TRANSITION_BLOCK_MASK;
            let local_end = end - (first_block << TRANSITION_BLOCK_SHIFT);
            return data.blocks[first_block].summarize_local_range(local_start, local_end);
        }

        let mut acc: Option<TransitionRangeSummary> = None;
        let mut merge_opt = |opt: Option<TransitionRangeSummary>| {
            if let Some(s) = opt {
                if let Some(ref mut cur) = acc {
                    cur.merge(&s);
                } else {
                    acc = Some(s);
                }
            }
        };

        // Partial leading block
        let first_local = start & TRANSITION_BLOCK_MASK;
        merge_opt(
            data.blocks[first_block]
                .summarize_local_range(first_local, data.blocks[first_block].len()),
        );

        // Full middle blocks (using super-blocks when spanning >= 32 blocks)
        let mut b = first_block + 1;
        let mid_end = last_block;
        if !data.super_blocks.is_empty() && mid_end > b {
            while b < mid_end && !b.is_multiple_of(SUPER_BLOCK_STRIDE) {
                merge_opt(Some(data.blocks[b].summary));
                b += 1;
            }
            while b + SUPER_BLOCK_STRIDE <= mid_end {
                merge_opt(Some(data.super_blocks[b / SUPER_BLOCK_STRIDE]));
                b += SUPER_BLOCK_STRIDE;
            }
        }
        while b < mid_end {
            merge_opt(Some(data.blocks[b].summary));
            b += 1;
        }

        // Partial trailing block
        let last_local_end = end - (last_block << TRANSITION_BLOCK_SHIFT);
        merge_opt(data.blocks[last_block].summarize_local_range(0, last_local_end));
        acc
    }

    /// Returns `true` if this series has 0 or 1 distinct values (handling zero-copy slices in O(1)).
    pub fn is_static_series(&self) -> bool {
        match &self.storage {
            WaveTransitionsStorage::BitSlice(slice) => slice.is_static(),
            _ => self.len() <= 1,
        }
    }

    #[inline]
    pub fn iter(&self) -> WaveTransitionsIter<'_> {
        self.iter_range(0..self.len())
    }

    #[inline]
    pub fn iter_range(&self, range: std::ops::Range<usize>) -> WaveTransitionsIter<'_> {
        let len = self.len();
        let start = range.start.min(len);
        let end = range.end.min(len).max(start);
        let dedup_slice = self.is_slice();
        let prev_front_val = if dedup_slice && start > 0 {
            self.value_at_index(start - 1)
        } else {
            None
        };
        WaveTransitionsIter {
            series: self,
            front: start,
            back: end,
            dedup_slice,
            prev_front_val,
        }
    }
}

pub struct WaveTransitionsIter<'a> {
    series: &'a WaveTransitions,
    front: usize,
    back: usize,
    dedup_slice: bool,
    prev_front_val: Option<SignalValueKind>,
}

impl Iterator for WaveTransitionsIter<'_> {
    type Item = Transition;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        while self.front < self.back {
            let item = self.series.get(self.front)?;
            self.front += 1;
            if self.dedup_slice {
                if self.prev_front_val.as_ref() == Some(&item.value) {
                    continue;
                }
                self.prev_front_val = Some(item.value.clone());
            }
            return Some(item);
        }
        None
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.back.saturating_sub(self.front);
        if self.dedup_slice {
            (0, Some(rem))
        } else {
            (rem, Some(rem))
        }
    }
}

impl DoubleEndedIterator for WaveTransitionsIter<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        while self.front < self.back {
            self.back -= 1;
            let idx = self.back;
            let item = self.series.get(idx)?;
            if self.dedup_slice
                && idx > 0
                && self.series.value_at_index(idx - 1).as_ref() == Some(&item.value)
            {
                continue;
            }
            return Some(item);
        }
        None
    }
}

impl<'a> IntoIterator for &'a WaveTransitions {
    type Item = Transition;
    type IntoIter = WaveTransitionsIter<'a>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl From<Vec<Transition>> for WaveTransitions {
    fn from(transitions: Vec<Transition>) -> Self {
        Self::from_vec(transitions)
    }
}

impl PartialEq for WaveTransitions {
    fn eq(&self, other: &Self) -> bool {
        if !self.is_slice() && !other.is_slice() {
            let a = self.root_data();
            let b = other.root_data();
            if a.len != b.len {
                return false;
            }
            if Arc::ptr_eq(&a.blocks, &b.blocks) {
                return true;
            }
        }
        self.iter().eq(other.iter())
    }
}

impl PartialEq<Vec<Transition>> for WaveTransitions {
    fn eq(&self, other: &Vec<Transition>) -> bool {
        if !self.is_slice() && self.len() != other.len() {
            return false;
        }
        self.iter().eq(other.iter().cloned())
    }
}

impl PartialEq<[Transition]> for WaveTransitions {
    fn eq(&self, other: &[Transition]) -> bool {
        if !self.is_slice() && self.len() != other.len() {
            return false;
        }
        self.iter().eq(other.iter().cloned())
    }
}
