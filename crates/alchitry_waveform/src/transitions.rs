use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use wellen::SignalRef;

use crate::{
    block::TransitionBlock,
    loader::{decode_wellen_signal_data, is_clock_signal},
    packed_bits::BitState,
    summary::{
        SUPER_BLOCK_STRIDE, TRANSITION_BLOCK_MASK, TRANSITION_BLOCK_SHIFT, TRANSITION_BLOCK_SIZE,
        TRANSITION_SUBCHUNK_SIZE, TransitionRangeSummary,
    },
    value::{SignalValueKind, Transition, mask_u64_width, sign_extend_u64},
};

/// Maximum changing transitions scanned exactly by [`BitSliceTrack::summarize_range`]
/// before falling back to bounded strided sampling to keep 144 FPS rendering O(1).
const SLICE_EXACT_SCAN_LIMIT: usize = 4_096;
/// Target sample budget when strided sampling a huge `BitSliceTrack` range.
const SLICE_SAMPLE_BUCKETS: usize = 256;

/// Shared compressed `wellen` backend kept alive only while lazy signals remain unloaded.
pub(crate) struct LazyWaveSource {
    wave: Mutex<Option<wellen::simple::Waveform>>,
    time_table_ps: Arc<[u64]>,
}

impl LazyWaveSource {
    pub(crate) fn new_pending(time_table_ps: Arc<[u64]>) -> Self {
        Self {
            wave: Mutex::new(None),
            time_table_ps,
        }
    }

    pub(crate) fn attach_wave(&self, wave: wellen::simple::Waveform) {
        *self.wave.lock().unwrap_or_else(|e| e.into_inner()) = Some(wave);
    }

    fn decode_one(&self, signal_ref: SignalRef, bits: u32) -> WaveTransitionsData {
        let mut guard = self.wave.lock().unwrap_or_else(|e| e.into_inner());
        let Some(wave) = guard.as_mut() else {
            return WaveTransitionsData::default();
        };
        wave.load_signals(&[signal_ref]);
        let decoded = wave
            .get_signal(signal_ref)
            .map(|signal| decode_wellen_signal_data(signal, bits, &self.time_table_ps))
            .unwrap_or_default();
        // Immediately release wellen's copy so we never hold duplicate decoded buffers in RAM.
        wave.unload_signals(&[signal_ref]);
        decoded
    }

    fn decode_batch(&self, tracks: &[Arc<LazySignalTrack>]) -> usize {
        struct ClearLoadingGuard<'a>(&'a [Arc<LazySignalTrack>]);
        impl Drop for ClearLoadingGuard<'_> {
            fn drop(&mut self) {
                for track in self.0 {
                    track.loading.store(false, Ordering::Release);
                }
            }
        }
        let _clear_guard = ClearLoadingGuard(tracks);

        if tracks.is_empty() {
            return 0;
        }
        let mut unique_tracks: Vec<&Arc<LazySignalTrack>> = Vec::with_capacity(tracks.len());
        let mut seen_tracks = std::collections::HashSet::with_capacity(tracks.len());
        let mut refs: Vec<SignalRef> = Vec::with_capacity(tracks.len());
        for track in tracks {
            if !track.is_loaded() && seen_tracks.insert(Arc::as_ptr(track) as usize) {
                unique_tracks.push(track);
                refs.push(track.signal_ref);
            }
        }
        if refs.is_empty() {
            return 0;
        }
        refs.sort_unstable();
        refs.dedup();

        let decoded_list: Vec<(Arc<LazySignalTrack>, WaveTransitionsData)> = {
            let mut guard = self.wave.lock().unwrap_or_else(|e| e.into_inner());
            let Some(wave) = guard.as_mut() else {
                return 0;
            };
            wave.load_signals_multi_threaded(&refs);
            let mut out = Vec::with_capacity(unique_tracks.len());
            for track in unique_tracks {
                if track.is_loaded() {
                    continue;
                }
                let data = wave
                    .get_signal(track.signal_ref)
                    .map(|signal| {
                        decode_wellen_signal_data(signal, track.bits, &self.time_table_ps)
                    })
                    .unwrap_or_default();
                out.push((Arc::clone(track), data));
            }
            wave.unload_signals(&refs);
            out
        };

        let mut newly_loaded = 0usize;
        for (track, data) in decoded_list {
            if track.install_decoded(data) {
                newly_loaded += 1;
            }
        }
        newly_loaded
    }
}

struct LazyLoadedTrack {
    data: WaveTransitionsData,
    is_clock: bool,
}

struct LazySignalTrack {
    source: Mutex<Option<Arc<LazyWaveSource>>>,
    signal_ref: SignalRef,
    bits: u32,
    is_bit_vector: bool,
    name: Box<str>,
    loading: AtomicBool,
    loaded: OnceLock<LazyLoadedTrack>,
}

impl LazySignalTrack {
    fn new(
        source: Arc<LazyWaveSource>,
        signal_ref: SignalRef,
        bits: u32,
        is_bit_vector: bool,
        name: String,
    ) -> Self {
        Self {
            source: Mutex::new(Some(source)),
            signal_ref,
            bits,
            is_bit_vector,
            name: name.into_boxed_str(),
            loading: AtomicBool::new(false),
            loaded: OnceLock::new(),
        }
    }

    #[inline]
    fn is_loaded(&self) -> bool {
        self.loaded.get().is_some()
    }

    #[inline]
    fn is_loading(&self) -> bool {
        !self.is_loaded() && self.loading.load(Ordering::Acquire)
    }

    #[inline]
    fn try_claim_background_load(&self) -> bool {
        if self.is_loaded() {
            return false;
        }
        !self.loading.swap(true, Ordering::AcqRel)
    }

    fn build_loaded(&self, data: WaveTransitionsData) -> LazyLoadedTrack {
        let is_clock = if self.bits == 1 {
            let tmp = WaveTransitions::from_data(data.clone());
            is_clock_signal(&self.name, &tmp)
        } else {
            false
        };
        LazyLoadedTrack { data, is_clock }
    }

    fn install_decoded(&self, data: WaveTransitionsData) -> bool {
        let built = self.build_loaded(data);
        let inserted = self.loaded.set(built).is_ok();
        self.loading.store(false, Ordering::Release);
        *self.source.lock().unwrap_or_else(|e| e.into_inner()) = None;
        inserted
    }

    #[inline]
    fn loaded_entry(&self) -> &LazyLoadedTrack {
        let mut initialized_here = false;
        let entry = self.loaded.get_or_init(|| {
            initialized_here = true;
            // OnceLock guarantees this initializer runs at most once on success;
            // clearing the source Arc only after `get_or_init` publishes `loaded`
            // prevents concurrent preloaders from observing a transient empty source.
            let source = self
                .source
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            let decoded = source
                .map(|src| src.decode_one(self.signal_ref, self.bits))
                .unwrap_or_default();
            self.build_loaded(decoded)
        });
        if initialized_here {
            self.loading.store(false, Ordering::Release);
            *self.source.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
        entry
    }

    #[inline]
    fn data(&self) -> &WaveTransitionsData {
        &self.loaded_entry().data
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
    cached_is_static: OnceLock<bool>,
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
        let val = self.parent.raw_view().value_at(idx)?;
        Some(slice_signal_value(
            &val,
            self.total_bits,
            self.lsb,
            self.width,
        ))
    }

    #[inline]
    fn bit_at(&self, idx: usize, bit_pos: usize) -> Option<BitState> {
        let parent_raw = self.parent.raw_view();
        if idx >= parent_raw.len() {
            return None;
        }
        if self.width <= 1 {
            return (bit_pos == 0)
                .then(|| parent_raw.bit_at(idx, self.lsb as usize))
                .flatten();
        }
        if bit_pos >= self.width as usize {
            return parent_raw
                .bit_at(idx, self.lsb as usize)
                .map(|_| BitState::Zero);
        }
        parent_raw.bit_at(idx, self.lsb as usize + bit_pos)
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
        let parent_raw = self.parent.raw_view();
        let parent_len = parent_raw.len();
        let start = start_idx.min(parent_len);
        let end = end_idx.min(parent_len);
        if start >= end {
            return None;
        }
        let parent_summary = parent_raw.summarize_index_range(start, end)?;

        // Fast O(1) path for <= 64-bit two-state slices: shift & mask bits_or / bits_and.
        if parent_summary.has_exact_u64_bits
            && self.width <= 64
            && self.lsb.saturating_add(self.width) <= 64
        {
            let mask = mask_u64_width(self.width as u8);
            let slice_or = (parent_summary.bits_or >> self.lsb) & mask;
            let slice_and = (parent_summary.bits_and >> self.lsb) & mask;
            if slice_or == slice_and {
                // Every transition in `[start..end)` has the exact same constant slice value.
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
            // Bits inside this slice toggled; `bits_or`, `bits_and`, `has_x`, and `has_z` are
            // exact from `parent_summary`. Compute exact numeric min/max while skipping constant
            // blocks in O(1), falling back to bounded sampling only if more than
            // `SLICE_EXACT_SCAN_LIMIT` non-constant transitions remain and `!exact_all`.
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
            let mut scanned = 0usize;
            let mut cursor = start;
            while cursor < end {
                let block_end = ((cursor >> TRANSITION_BLOCK_SHIFT) + 1) << TRANSITION_BLOCK_SHIFT;
                let chunk_end = block_end.min(end);
                if chunk_end - cursor >= TRANSITION_SUBCHUNK_SIZE
                    && let Some(cs) = parent_raw.summarize_index_range(cursor, chunk_end)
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
                let remaining = end - cursor;
                if !exact_all && scanned + (chunk_end - cursor) > SLICE_EXACT_SCAN_LIMIT {
                    let step = (remaining / SLICE_SAMPLE_BUCKETS).max(1);
                    let mut i = cursor;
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
                    break;
                }
                for i in cursor..chunk_end {
                    if let Some(val) = self.extract_value(i)
                        && let Some(raw) = val.to_u64()
                    {
                        observe_raw(raw);
                    }
                }
                scanned += chunk_end - cursor;
                cursor = chunk_end;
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
        let first_time = parent_raw.time_at(start)?;
        let mut acc = TransitionRangeSummary::from_parts(first_time, &first_val);
        let count = end - start;
        if exact_all || count <= SLICE_EXACT_SCAN_LIMIT {
            for i in (start + 1)..end {
                if let (Some(t), Some(v)) = (parent_raw.time_at(i), self.extract_value(i)) {
                    acc.merge_parts(t, &v);
                }
            }
        } else {
            // Bounded sampling for huge ranges: never claim exact bit summaries or
            // absence of X/Z/invalid states from strided samples.
            let step = (count / SLICE_SAMPLE_BUCKETS).max(1);
            let mut i = start + step;
            while i < end {
                if let (Some(t), Some(v)) = (parent_raw.time_at(i), self.extract_value(i)) {
                    acc.merge_parts(t, &v);
                }
                i += step;
            }
            if end - 1 > start
                && let (Some(t), Some(v)) =
                    (parent_raw.time_at(end - 1), self.extract_value(end - 1))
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
            .get_or_init(|| self.summarize_range_impl(0, self.parent.raw_view().len(), true))
    }

    fn is_static(&self) -> bool {
        *self.cached_is_static.get_or_init(|| {
            let len = self.parent.raw_view().len();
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
        })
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

#[derive(Clone, Debug)]
enum TransitionsIdRoot {
    Blocks(std::sync::Weak<[Arc<TransitionBlock>]>),
    Lazy(std::sync::Weak<LazySignalTrack>),
}

/// Slice- and lazy-aware weak identity handle to a [`WaveTransitions`] series for
/// ABA-safe render and value-search caches.
#[derive(Clone, Debug)]
pub struct TransitionsId {
    root: TransitionsIdRoot,
    slice: Option<(u32, u32)>,
}

impl TransitionsId {
    /// Returns the number of live strong references owning the underlying transition storage.
    #[inline]
    pub fn strong_count(&self) -> usize {
        match &self.root {
            TransitionsIdRoot::Blocks(weak) => weak.strong_count(),
            TransitionsIdRoot::Lazy(weak) => weak.strong_count(),
        }
    }

    /// Returns `true` if `transitions` refers to the exact same underlying storage, load state,
    /// and bit-slice range `(lsb, width)` as this identity handle.
    #[inline]
    pub fn matches(&self, transitions: &WaveTransitions) -> bool {
        let slice = transitions.slice_range();
        if self.slice != slice {
            return false;
        }
        match (&self.root, transitions.root_storage()) {
            (TransitionsIdRoot::Blocks(weak), WaveTransitionsStorage::Loaded(data)) => weak
                .upgrade()
                .is_some_and(|cached| Arc::ptr_eq(&cached, &data.blocks)),
            (TransitionsIdRoot::Blocks(weak), WaveTransitionsStorage::Lazy(track)) => {
                track.loaded.get().is_some_and(|loaded| {
                    weak.upgrade()
                        .is_some_and(|cached| Arc::ptr_eq(&cached, &loaded.data.blocks))
                })
            }
            (TransitionsIdRoot::Lazy(weak), WaveTransitionsStorage::Lazy(track)) => {
                !track.is_loaded()
                    && weak
                        .upgrade()
                        .is_some_and(|cached| Arc::ptr_eq(&cached, track))
            }
            _ => false,
        }
    }
}

/// Collision-free hash key identifying a [`WaveTransitions`] series (including its bit-slice
/// range and load state) without triggering lazy decoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TransitionsKey {
    root_ptr: usize,
    is_loaded: bool,
    slice: Option<(u32, u32)>,
}

/// O(1)-clonable, columnar block-chunked transition series with hierarchical LOD summaries,
/// optional lazy on-demand decoding from `wellen` FST/VCD files, and zero-copy bit-range slices.
///
/// Stores timestamps and values in separate typed columns (`DeltaU32`/`AbsoluteU64` ×
/// `Bit2`/`Bit4`/`U8`/`U16`/`U32`/`U64`/`Packed4State`/`Real`/`Generic`), providing 4×–10×
/// lower RAM usage alongside O(1) random access, L1-cache-hot O(log N) timestamp lookup, O(1)
/// global signed/unsigned numeric range, and O(1) structural sharing during live streaming.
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
        name: String,
    ) -> Self {
        Self {
            storage: WaveTransitionsStorage::Lazy(Arc::new(LazySignalTrack::new(
                source,
                signal_ref,
                bits,
                is_bit_vector,
                name,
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
            WaveTransitionsStorage::BitSlice(slice) => {
                if lsb.checked_add(width).is_none_or(|end| end > slice.width) {
                    return Self::default();
                }
                (
                    slice.parent.clone(),
                    slice.total_bits,
                    slice.lsb.saturating_add(lsb),
                )
            }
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
                cached_is_static: OnceLock::new(),
            })),
        }
    }

    #[inline]
    fn root_storage(&self) -> &WaveTransitionsStorage {
        match &self.storage {
            WaveTransitionsStorage::BitSlice(slice) => slice.parent.root_storage(),
            other => other,
        }
    }

    #[inline]
    fn slice_range(&self) -> Option<(u32, u32)> {
        match &self.storage {
            WaveTransitionsStorage::BitSlice(slice) => Some((slice.lsb, slice.width)),
            _ => None,
        }
    }

    #[inline]
    fn lazy_track(&self) -> Option<&Arc<LazySignalTrack>> {
        match self.root_storage() {
            WaveTransitionsStorage::Lazy(track) => Some(track),
            _ => None,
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
        self.lazy_track().is_some()
    }

    /// Returns `true` if transitions are currently materialized in memory (does not trigger loading).
    #[inline]
    pub fn is_loaded(&self) -> bool {
        match self.root_storage() {
            WaveTransitionsStorage::Loaded(_) => true,
            WaveTransitionsStorage::Lazy(track) => track.is_loaded(),
            WaveTransitionsStorage::BitSlice(_) => unreachable!(),
        }
    }

    /// Returns `true` if a background preload has been claimed for this unloaded lazy series.
    #[inline]
    pub fn is_loading(&self) -> bool {
        self.lazy_track().is_some_and(|track| track.is_loading())
    }

    /// Atomically claims background preload responsibility for an unloaded lazy series.
    ///
    /// Returns `true` at most once while unloaded so the UI can dispatch a single background
    /// decode batch without spawning duplicate jobs across consecutive frames.
    #[inline]
    pub fn try_claim_background_load(&self) -> bool {
        self.lazy_track()
            .is_some_and(|track| track.try_claim_background_load())
    }

    /// Decodes a batch of lazy [`WaveTransitions`] on the calling thread (intended for
    /// background worker threads), grouping signals by their shared `wellen` backend so
    /// FST/VCD decompression runs multi-threaded in a single pass and immediately unloads.
    pub fn preload_many(series: &[WaveTransitions]) -> usize {
        let mut by_source: HashMap<usize, (Arc<LazyWaveSource>, Vec<Arc<LazySignalTrack>>)> =
            HashMap::new();
        for item in series {
            let Some(track) = item.lazy_track() else {
                continue;
            };
            if track.is_loaded() {
                continue;
            }
            let source = track
                .source
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(src) = source {
                let key = Arc::as_ptr(&src) as usize;
                by_source
                    .entry(key)
                    .or_insert_with(|| (src, Vec::new()))
                    .1
                    .push(Arc::clone(track));
            } else {
                track.loading.store(false, Ordering::Release);
            }
        }
        let mut loaded = 0usize;
        for (_, (source, tracks)) in by_source {
            loaded += source.decode_batch(&tracks);
        }
        loaded
    }

    /// Returns the decoded clock classification for a lazy track, decoding it on demand if needed.
    #[inline]
    pub(crate) fn lazy_is_clock(&self) -> Option<bool> {
        match &self.storage {
            WaveTransitionsStorage::Lazy(track) => Some(track.loaded_entry().is_clock),
            _ => None,
        }
    }

    /// Returns the decoded clock classification for a loaded lazy track without triggering decode.
    #[inline]
    pub(crate) fn lazy_is_clock_if_loaded(&self) -> Option<bool> {
        match &self.storage {
            WaveTransitionsStorage::Lazy(track) => track.loaded.get().map(|entry| entry.is_clock),
            _ => None,
        }
    }

    /// Returns whether this series is static without triggering lazy decoding.
    #[inline]
    pub fn is_static_if_loaded(&self) -> Option<bool> {
        if !self.is_loaded() {
            return None;
        }
        Some(self.is_static_series())
    }

    /// If backed by an unloaded lazy track, returns whether its variable type is known to be
    /// a non-bit-vector (`Real`/`String`) without triggering signal decoding.
    #[inline]
    pub(crate) fn is_non_bit_vector_without_loading(&self) -> Option<bool> {
        let track = self.lazy_track()?;
        (!track.is_loaded()).then_some(!track.is_bit_vector)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.root_data().len == 0
    }

    /// Returns the number of logical (value-changing) transitions in this series.
    ///
    /// Runs in O(1) for regular series and static slices; deduplicates sibling-only
    /// timestamps for non-static zero-copy bit slices. For O(1) parent-indexed length
    /// during rendering or cache fingerprinting, use [`Self::raw_view`].
    #[inline]
    pub fn transition_count(&self) -> usize {
        let raw = self.raw_view();
        if !self.is_slice() {
            return raw.len();
        }
        if raw.is_empty() {
            return 0;
        }
        if self.is_static_series() {
            return 1;
        }
        self.iter().count()
    }

    /// Total heap memory in bytes owned directly by this transition series' blocks and
    /// summaries. Returns `0` for unloaded lazy signals and zero-copy bit-range slices.
    pub fn memory_bytes(&self) -> usize {
        match &self.storage {
            WaveTransitionsStorage::Loaded(data) => data.memory_bytes(),
            WaveTransitionsStorage::Lazy(track) => track
                .loaded
                .get()
                .map_or(0, |entry| entry.data.memory_bytes()),
            WaveTransitionsStorage::BitSlice(_) => 0,
        }
    }

    /// Collision-free identity key for render and search caches (does not trigger lazy loading).
    #[inline]
    pub fn cache_key(&self) -> TransitionsKey {
        let slice = self.slice_range();
        match self.root_storage() {
            WaveTransitionsStorage::Loaded(data) => TransitionsKey {
                root_ptr: Arc::as_ptr(&data.blocks) as *const () as usize,
                is_loaded: true,
                slice,
            },
            WaveTransitionsStorage::Lazy(track) => match track.loaded.get() {
                Some(entry) => TransitionsKey {
                    root_ptr: Arc::as_ptr(&entry.data.blocks) as *const () as usize,
                    is_loaded: true,
                    slice,
                },
                None => TransitionsKey {
                    root_ptr: Arc::as_ptr(track) as usize,
                    is_loaded: false,
                    slice,
                },
            },
            WaveTransitionsStorage::BitSlice(_) => unreachable!(),
        }
    }

    /// Slice- and lazy-aware weak identity handle for ABA-safe cache validation (does not
    /// trigger lazy loading).
    #[inline]
    pub fn identity_id(&self) -> TransitionsId {
        let slice = self.slice_range();
        let root = match self.root_storage() {
            WaveTransitionsStorage::Loaded(data) => {
                TransitionsIdRoot::Blocks(Arc::downgrade(&data.blocks))
            }
            WaveTransitionsStorage::Lazy(track) => match track.loaded.get() {
                Some(entry) => TransitionsIdRoot::Blocks(Arc::downgrade(&entry.data.blocks)),
                None => TransitionsIdRoot::Lazy(Arc::downgrade(track)),
            },
            WaveTransitionsStorage::BitSlice(_) => unreachable!(),
        };
        TransitionsId { root, slice }
    }

    #[inline]
    pub fn global_summary(&self) -> Option<TransitionRangeSummary> {
        match &self.storage {
            WaveTransitionsStorage::BitSlice(slice) => slice.global_summary(),
            _ => self.root_data().summary,
        }
    }

    /// Returns the first logical transition in this series, if non-empty.
    #[inline]
    pub fn first(&self) -> Option<Transition> {
        self.raw_view().first()
    }

    /// Returns the last logical (value-changing) transition in this series, if non-empty.
    ///
    /// Runs in O(1) for regular series and static slices; skips trailing sibling-only
    /// timestamps on zero-copy bit slices.
    #[inline]
    pub fn last(&self) -> Option<Transition> {
        let raw = self.raw_view();
        if !self.is_slice() {
            return raw.last();
        }
        if raw.is_empty() {
            return None;
        }
        if self.is_static_series() {
            return raw.first();
        }
        self.iter().next_back()
    }

    /// Returns a low-level parent-indexed view for O(1)/O(log N) rendering,
    /// binary search, and range-summary operations.
    #[inline]
    pub fn raw_view(&self) -> RawTransitionView<'_> {
        RawTransitionView(self)
    }

    /// Returns `true` if every transition in `[start_idx..end_idx)` is provably equal to
    /// `expected_u64` via O(1) hierarchical bitmask summaries (never scans transitions).
    #[inline]
    pub(crate) fn range_is_constant_u64(
        &self,
        start_idx: usize,
        end_idx: usize,
        expected_u64: u64,
    ) -> bool {
        match &self.storage {
            WaveTransitionsStorage::BitSlice(slice) => {
                if slice.width == 0
                    || slice.width > 64
                    || slice.lsb.saturating_add(slice.width) > 64
                {
                    return false;
                }
                let Some(s) = slice
                    .parent
                    .raw_view()
                    .summarize_index_range(start_idx, end_idx)
                else {
                    return false;
                };
                if !s.has_exact_u64_bits {
                    return false;
                }
                let mask = mask_u64_width(slice.width as u8);
                let c_or = (s.bits_or >> slice.lsb) & mask;
                let c_and = (s.bits_and >> slice.lsb) & mask;
                c_or == expected_u64 && c_and == expected_u64
            }
            _ => self
                .raw_view()
                .summarize_index_range(start_idx, end_idx)
                .is_some_and(|s| {
                    s.has_exact_u64_bits && s.bits_or == expected_u64 && s.bits_and == expected_u64
                }),
        }
    }

    /// Returns `true` if bit `bit_pos` (LSB = 0) across `[start_idx..end_idx)` is provably
    /// constant and equal to `expected_bit` via O(1) hierarchical bitmask summaries.
    #[inline]
    pub(crate) fn range_bit_is_constant(
        &self,
        start_idx: usize,
        end_idx: usize,
        bit_pos: usize,
        expected_bit: BitState,
    ) -> bool {
        if !matches!(expected_bit, BitState::Zero | BitState::One) {
            return false;
        }
        let (root_series, root_bit_pos) = match &self.storage {
            WaveTransitionsStorage::BitSlice(slice) => {
                if bit_pos >= slice.width as usize {
                    return false;
                }
                (&slice.parent, slice.lsb as usize + bit_pos)
            }
            _ => (self, bit_pos),
        };
        if root_bit_pos >= 64 {
            return false;
        }
        let Some(s) = root_series
            .raw_view()
            .summarize_index_range(start_idx, end_idx)
        else {
            return false;
        };
        if !s.has_exact_u64_bits {
            return false;
        }
        let bit_mask = 1u64 << root_bit_pos;
        match expected_bit {
            BitState::Zero => (s.bits_or & bit_mask) == 0,
            BitState::One => (s.bits_and & bit_mask) != 0,
            BitState::X | BitState::Z => false,
        }
    }

    /// Returns `true` if this series has 0 or 1 distinct values (handling zero-copy slices in O(1)).
    pub fn is_static_series(&self) -> bool {
        match &self.storage {
            WaveTransitionsStorage::BitSlice(slice) => slice.is_static(),
            _ => self.raw_view().len() <= 1,
        }
    }

    #[inline]
    pub fn iter(&self) -> WaveTransitionsIter<'_> {
        let raw = self.raw_view();
        raw.iter_range(0..raw.len())
    }
}

/// Low-level parent-indexed view over a [`WaveTransitions`] series for high-performance
/// rendering, binary search, and hierarchical LOD range summaries.
///
/// **Slice semantics:** For zero-copy bit slices ([`Self::is_slice`] is `true`), indices
/// address the underlying parent series. Returned values are sliced to this signal's bit
/// range, but adjacent indices may hold identical values when only sibling bits changed at
/// a timestamp. Prefer [`WaveTransitions::iter`], [`WaveTransitions::transition_count`], or
/// time-based [`crate::WaveSignal`] queries when you want deduplicated logical transitions.
#[derive(Clone, Copy, Debug)]
pub struct RawTransitionView<'a>(&'a WaveTransitions);

impl<'a> RawTransitionView<'a> {
    #[inline]
    pub fn is_slice(&self) -> bool {
        self.0.is_slice()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.0.root_data().len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.0.root_data().len == 0
    }

    /// Returns the timestamp at raw index `idx` in O(1) without decoding the value column.
    #[inline]
    pub fn time_at(&self, idx: usize) -> Option<u64> {
        let block_idx = idx >> TRANSITION_BLOCK_SHIFT;
        let local_idx = idx & TRANSITION_BLOCK_MASK;
        self.0.root_data().blocks.get(block_idx)?.time_at(local_idx)
    }

    /// Returns the value at raw index `idx` in O(1) without allocating for compact/numeric types.
    #[inline]
    pub fn value_at(&self, idx: usize) -> Option<SignalValueKind> {
        match &self.0.storage {
            WaveTransitionsStorage::BitSlice(slice) => slice.extract_value(idx),
            _ => {
                let block_idx = idx >> TRANSITION_BLOCK_SHIFT;
                let local_idx = idx & TRANSITION_BLOCK_MASK;
                self.0
                    .root_data()
                    .blocks
                    .get(block_idx)?
                    .value_at(local_idx)
            }
        }
    }

    /// Extracts bit `bit_pos` (LSB = 0) at raw index `idx` directly from the typed value column.
    #[inline]
    pub fn bit_at(&self, idx: usize, bit_pos: usize) -> Option<BitState> {
        match &self.0.storage {
            WaveTransitionsStorage::BitSlice(slice) => slice.bit_at(idx, bit_pos),
            _ => {
                let block_idx = idx >> TRANSITION_BLOCK_SHIFT;
                let local_idx = idx & TRANSITION_BLOCK_MASK;
                self.0
                    .root_data()
                    .blocks
                    .get(block_idx)?
                    .bit_at(local_idx, bit_pos)
            }
        }
    }

    /// Reads the numeric `f64` value at raw index `idx` directly from the typed value column.
    #[inline]
    pub fn to_f64_at(&self, idx: usize, signed: bool) -> Option<f64> {
        match &self.0.storage {
            WaveTransitionsStorage::BitSlice(slice) => slice.to_f64_at(idx, signed),
            _ => {
                let block_idx = idx >> TRANSITION_BLOCK_SHIFT;
                let local_idx = idx & TRANSITION_BLOCK_MASK;
                self.0
                    .root_data()
                    .blocks
                    .get(block_idx)?
                    .to_f64_at(local_idx, signed)
            }
        }
    }

    #[inline]
    pub fn get(&self, idx: usize) -> Option<Transition> {
        let time_ps = self.time_at(idx)?;
        let value = self.value_at(idx)?;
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

    /// Returns the first raw index `i` where `time_at(i) > time_ps` (matching
    /// `slice.partition_point(|t| t.time_ps <= time_ps)`).
    #[inline]
    pub fn partition_point_time_le(&self, time_ps: u64) -> usize {
        self.partition_point_time_from(0, time_ps, true)
    }

    /// Returns the first raw index `i` where `time_at(i) >= time_ps` (matching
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
        let data = self.0.root_data();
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
        let data = self.0.root_data();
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

    /// Computes a [`TransitionRangeSummary`] for raw indices `[start_idx..end_idx)` in
    /// bounded O(1)/O(log N) time using precomputed subchunk, block, and super-block summaries.
    ///
    /// For regular (non-slice) tracks and for [`WaveTransitions::global_summary`], all fields are
    /// exact. For zero-copy bit slices whose selected bits change across more than 4,096
    /// transitions within the queried range, numeric `min`/`max` uses bounded strided sampling
    /// (while `<= 64`-bit two-state `bits_or`/`bits_and` and `has_x`/`has_z` remain exact or
    /// conservative).
    pub fn summarize_index_range(
        &self,
        start_idx: usize,
        end_idx: usize,
    ) -> Option<TransitionRangeSummary> {
        if let WaveTransitionsStorage::BitSlice(slice) = &self.0.storage {
            return slice.summarize_range(start_idx, end_idx);
        }
        let data = self.0.root_data();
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

    /// Iterates deduplicated logical transitions falling within raw parent index range `range`.
    #[inline]
    pub fn iter_range(&self, range: std::ops::Range<usize>) -> WaveTransitionsIter<'a> {
        let len = self.len();
        let start = range.start.min(len);
        let end = range.end.min(len).max(start);
        let dedup_slice = self.is_slice();
        let prev_front_val = if dedup_slice && start > 0 {
            self.value_at(start - 1)
        } else {
            None
        };
        WaveTransitionsIter {
            raw: *self,
            front: start,
            back: end,
            dedup_slice,
            prev_front_val,
        }
    }
}

pub struct WaveTransitionsIter<'a> {
    raw: RawTransitionView<'a>,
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
            let item = self.raw.get(self.front)?;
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
            let item = self.raw.get(idx)?;
            if self.dedup_slice
                && idx > 0
                && self.raw.value_at(idx - 1).as_ref() == Some(&item.value)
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
        if !self.is_slice() && self.raw_view().len() != other.len() {
            return false;
        }
        self.iter().eq(other.iter().cloned())
    }
}

impl PartialEq<[Transition]> for WaveTransitions {
    fn eq(&self, other: &[Transition]) -> bool {
        if !self.is_slice() && self.raw_view().len() != other.len() {
            return false;
        }
        self.iter().eq(other.iter().cloned())
    }
}
