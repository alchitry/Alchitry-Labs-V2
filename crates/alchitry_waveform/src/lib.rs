mod block;
mod loader;
mod packed_bits;
mod signal;
mod streaming;
mod summary;
mod transitions;
mod value;

#[cfg(test)]
mod tests;

pub use loader::{
    SV_DUMP_WRAPPER_INSTANCE, SV_DUMP_WRAPPER_MODULE, WaveformLoadOptions, load_waveform,
};
pub use packed_bits::{BitState, PackedBits};
pub use signal::{
    HardwareSignalSpec, Layout, LoadedWaveform, MAX_EXPANDABLE_BIT_CHILDREN, OverflowGap,
    PortShape, ScopeStyle, SignalRole, TriggerMarker, WaveGroup, WaveSignal,
    extract_hardware_signal_value, format_time_ps, hardware_overflow_gap,
};
pub use streaming::StreamingWaveformBuilder;
pub use summary::{TRANSITION_BLOCK_SIZE, TRANSITION_SUBCHUNK_SIZE, TransitionRangeSummary};
pub use transitions::{
    RawTransitionView, TransitionsId, TransitionsKey, WaveTransitions, WaveTransitionsIter,
};
pub use value::{
    EnumStateTable, SignalValueKind, Transition, ValueRadix, ValueSearchQuery, parse_value_query,
};
