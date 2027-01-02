use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use lucid_sv::{NameMap, SignalName};
use num_bigint::{BigInt, BigUint};
use wellen::TimescaleUnit;

use crate::{
    loader::{
        MAX_EXPANDED_ARRAY_ELEMS, convert_to_ps, default_radix_for, detect_clock_period_ps,
        expand_layout_children, extract_rising_edges, is_clock_signal, slice_transitions,
    },
    transitions::slice_signal_value,
    *,
};

struct TempVcd {
    dir: PathBuf,
    path: PathBuf,
}

impl TempVcd {
    fn write(file_name: &str, contents: impl AsRef<[u8]>) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("alchitry-wave-test-{}-{id}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(file_name);
        fs::write(&path, contents).unwrap();
        Self { dir, path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempVcd {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

const COUNTER_VCD: &str = r#"$timescale 1ns $end
$scope module TOP $end
$scope module counter $end
$var wire 1 ! clk $end
$var wire 1 " rst $end
$var wire 16 # grid $end
$var wire 4 $ D_ctr_q $end
$var wire 4 % D_ctr_d $end
$upscope $end
$upscope $end
$enddefinitions $end
#0
0!
1"
b0000000000000000 #
b0000 $
b0001 %
#5
1!
#10
0!
0"
b0000000100000010 #
b0001 $
b0010 %
#15
1!
#20
0!
b0000001100000100 #
b0010 $
b0011 %
#25
1!
#30
0!
"#;

fn counter_ports() -> Vec<PortShape> {
    vec![
        PortShape {
            lucid_name: "clk".to_owned(),
            sv_name: "clk".to_owned(),
            direction: "input".to_owned(),
            signed: false,
            bits: 1,
            layout: Layout::Bits,
        },
        PortShape {
            lucid_name: "rst".to_owned(),
            sv_name: "rst".to_owned(),
            direction: "input".to_owned(),
            signed: false,
            bits: 1,
            layout: Layout::Bits,
        },
        PortShape {
            lucid_name: "grid".to_owned(),
            sv_name: "grid".to_owned(),
            direction: "output".to_owned(),
            signed: false,
            bits: 16,
            layout: Layout::Array {
                len: 2,
                stride: 8,
                elem: Box::new(Layout::Bits),
            },
        },
    ]
}

fn counter_name_map() -> NameMap {
    NameMap {
        sv_modules: Vec::new(),
        modules: vec![lucid_sv::ModuleName {
            lucid_module: "counter".to_owned(),
            lucid_file: "counter.luc".to_owned(),
            sv_module: "counter".to_owned(),
            sv_file: "counter.sv".to_owned(),
            signals: vec![
                SignalName {
                    lucid_name: "ctr.q".to_owned(),
                    sv_name: "D_ctr_q".to_owned(),
                    kind: "DffQ".to_owned(),
                    start: 0,
                    end: 5,
                    shape: None,
                    dims: Vec::new(),
                    signed: false,
                },
                SignalName {
                    lucid_name: "ctr.d".to_owned(),
                    sv_name: "D_ctr_d".to_owned(),
                    kind: "DffD".to_owned(),
                    start: 6,
                    end: 11,
                    shape: None,
                    dims: Vec::new(),
                    signed: false,
                },
            ],
            instances: Vec::new(),
            timing_constraints: Vec::new(),
        }],
    }
}

fn make_signal(
    name: &str,
    bits: u32,
    signed: bool,
    is_clock: bool,
    transitions: impl Into<WaveTransitions>,
) -> WaveSignal {
    let transitions = transitions.into();
    WaveSignal {
        id: format!("sig/{name}"),
        name: name.to_owned(),
        full_path: format!("top.{name}"),
        bits,
        signed,
        role: if is_clock {
            SignalRole::Clock
        } else {
            SignalRole::Internal
        },
        is_clock,
        default_radix: default_radix_for(bits, signed),
        transitions,
        children: Vec::new(),
    }
}

#[test]
fn formats_time_units_cleanly() {
    assert_eq!(format_time_ps(0), "0 ns");
    assert_eq!(format_time_ps(500), "500 ps");
    assert_eq!(format_time_ps(999), "999 ps");
    assert_eq!(format_time_ps(1_000), "1 ns");
    assert_eq!(format_time_ps(10_000), "10 ns");
    assert_eq!(format_time_ps(12_500), "12.5 ns");
    assert_eq!(format_time_ps(999_999), "999.999 ns");
    assert_eq!(format_time_ps(1_000_000), "1 µs");
    assert_eq!(format_time_ps(1_250_000), "1.25 µs");
    assert_eq!(format_time_ps(1_000_000_000), "1 ms");
    assert_eq!(format_time_ps(1_500_000_000), "1.5 ms");
    assert_eq!(format_time_ps(2_000_000_000), "2 ms");
    assert_eq!(format_time_ps(1_000_000_000_000), "1 s");
    assert_eq!(format_time_ps(2_500_000_000_000), "2.5 s");
}

#[test]
fn convert_to_ps_handles_all_timescale_units_factors_none_and_saturation() {
    assert_eq!(convert_to_ps(42, None), 42);
    let ts = |factor, unit| Some(wellen::Timescale { factor, unit });
    assert_eq!(convert_to_ps(5, ts(1, TimescaleUnit::PicoSeconds)), 5);
    assert_eq!(convert_to_ps(5, ts(10, TimescaleUnit::PicoSeconds)), 50);
    assert_eq!(convert_to_ps(3, ts(1, TimescaleUnit::NanoSeconds)), 3_000);
    assert_eq!(convert_to_ps(3, ts(10, TimescaleUnit::NanoSeconds)), 30_000);
    assert_eq!(
        convert_to_ps(2, ts(1, TimescaleUnit::MicroSeconds)),
        2_000_000
    );
    assert_eq!(
        convert_to_ps(2, ts(1, TimescaleUnit::MilliSeconds)),
        2_000_000_000
    );
    assert_eq!(
        convert_to_ps(2, ts(1, TimescaleUnit::Seconds)),
        2_000_000_000_000
    );
    assert_eq!(convert_to_ps(2_500, ts(1, TimescaleUnit::FemtoSeconds)), 2);
    assert_eq!(
        convert_to_ps(3_000_000, ts(1, TimescaleUnit::AttoSeconds)),
        3
    );
    assert_eq!(
        convert_to_ps(4_000_000_000, ts(1, TimescaleUnit::ZeptoSeconds)),
        4
    );
    assert_eq!(convert_to_ps(77, ts(10, TimescaleUnit::Unknown)), 77);
    // Zero factor clamps to 1; huge values saturate instead of overflowing.
    assert_eq!(convert_to_ps(5, ts(0, TimescaleUnit::NanoSeconds)), 5_000);
    assert_eq!(
        convert_to_ps(u64::MAX, ts(10, TimescaleUnit::Seconds)),
        u64::MAX
    );
}

#[test]
fn formats_two_state_bits_across_hex_dec_signed_and_binary() {
    let val = SignalValueKind::bits("11111011");
    assert_eq!(val.format(ValueRadix::Hex, false), "0xFB");
    assert_eq!(val.format(ValueRadix::UnsignedDec, false), "251");
    assert_eq!(val.format(ValueRadix::SignedDec, true), "-5");
    assert_eq!(val.format(ValueRadix::Binary, false), "0b11111011");
    assert_eq!(val.format(ValueRadix::Analog, false), "251");
    assert_eq!(val.format(ValueRadix::Analog, true), "-5");

    // >64-bit hex value (72 bits = 18 nibbles).
    let wide = SignalValueKind::bits(&format!("1010{}", "0".repeat(64) + "1101"));
    assert_eq!(wide.format(ValueRadix::Hex, false), "0xA0000000000000000D");
}

#[test]
fn formats_ascii_bit_strings() {
    let ascii = SignalValueKind::bits("0100100001101001");
    assert_eq!(ascii.format(ValueRadix::Ascii, false), "\"Hi\"");

    // Non-printable bytes become `.`, and spaces stay visible.
    let non_printable = SignalValueKind::bits("000000000010000001111111");
    assert_eq!(non_printable.format(ValueRadix::Ascii, false), "\". .\"");

    // <8-bit values or four-state values fall back to hex.
    let narrow = SignalValueKind::bits("0101");
    assert_eq!(narrow.format(ValueRadix::Ascii, false), "0x5");
    let unknown = SignalValueKind::bits("01001000xxxxxxxx");
    assert_eq!(unknown.format(ValueRadix::Ascii, false), "0x48XX");
}

#[test]
fn detects_and_formats_four_state_x_and_z_values() {
    let unknown = SignalValueKind::bits("0101xxxx");
    assert!(unknown.has_x());
    assert!(!unknown.has_z());
    assert!(!unknown.is_all_z());
    assert!(!unknown.is_two_state());
    assert_eq!(unknown.format(ValueRadix::Hex, false), "0x5X");
    assert_eq!(unknown.format(ValueRadix::UnsignedDec, false), "0x5X");
    assert_eq!(unknown.format(ValueRadix::SignedDec, true), "0x5X");
    assert_eq!(unknown.format(ValueRadix::Analog, false), "0x5X");

    let high_z = SignalValueKind::bits("zzzzzzzz");
    assert!(!high_z.has_x());
    assert!(high_z.has_z());
    assert!(high_z.is_all_z());
    assert!(!high_z.is_two_state());
    assert_eq!(high_z.format(ValueRadix::Hex, false), "0xZZ");

    // Partial-Z nibble formats as lowercase `z`; mixed `xz` nibble formats as `X`.
    let partial_and_mixed = SignalValueKind::bits("01z0xz01");
    assert!(partial_and_mixed.has_x());
    assert!(partial_and_mixed.has_z());
    assert!(!partial_and_mixed.is_all_z());
    assert_eq!(partial_and_mixed.format(ValueRadix::Hex, false), "0xzX");
}

#[test]
fn bit_state_and_signal_value_kind_helpers_cover_all_variants() {
    assert_eq!(BitState::from_char('0'), BitState::Zero);
    assert_eq!(BitState::from_char('l'), BitState::Zero);
    assert_eq!(BitState::from_char('L'), BitState::Zero);
    assert_eq!(BitState::from_char('1'), BitState::One);
    assert_eq!(BitState::from_char('h'), BitState::One);
    assert_eq!(BitState::from_char('H'), BitState::One);
    assert_eq!(BitState::from_char('z'), BitState::Z);
    assert_eq!(BitState::from_char('Z'), BitState::Z);
    assert_eq!(BitState::from_char('x'), BitState::X);
    assert_eq!(BitState::from_char('?'), BitState::X);

    let bit_zero = SignalValueKind::Bit(BitState::Zero);
    let bit_one = SignalValueKind::Bit(BitState::One);
    let bit_x = SignalValueKind::Bit(BitState::X);
    let bit_z = SignalValueKind::Bit(BitState::Z);
    assert!(bit_zero.is_two_state());
    assert!(bit_one.is_two_state());
    assert!(bit_x.has_x());
    assert!(!bit_x.is_two_state());
    assert!(bit_z.has_z());
    assert!(bit_z.is_all_z());
    assert_eq!(bit_zero.to_f64(false), Some(0.0));
    assert_eq!(bit_one.to_f64(false), Some(1.0));
    assert_eq!(bit_x.to_f64(false), None);
    assert_eq!(bit_z.to_f64(false), None);
    assert_eq!(bit_one.format(ValueRadix::Hex, false), "1");

    let real = SignalValueKind::Real(3.125);
    assert!(real.is_two_state());
    assert!(!real.has_x());
    assert!(!real.has_z());
    assert_eq!(real.to_f64(false), Some(3.125));
    assert_eq!(real.format(ValueRadix::Hex, false), "3.1250");

    let text = SignalValueKind::Text("IDLE".into());
    assert!(!text.is_two_state());
    assert_eq!(text.to_f64(false), None);
    assert_eq!(text.format(ValueRadix::Hex, false), "IDLE");

    let empty = SignalValueKind::bits("");
    assert!(!empty.is_all_z());
    assert_eq!(empty.to_f64(false), None);
    assert_eq!(empty.format(ValueRadix::Hex, false), "");

    // >64-bit unsigned and signed conversion to f64.
    let big_unsigned = SignalValueKind::bits(&format!("1{}", "0".repeat(64)));
    assert_eq!(big_unsigned.to_f64(false), Some(2f64.powi(64)));
    let big_signed = SignalValueKind::bits(&"1".repeat(70));
    assert_eq!(big_signed.to_f64(true), Some(-1.0));
}

#[test]
fn wave_signal_queries_value_at_edges_and_numeric_range() {
    let empty = make_signal("empty", 1, false, false, Vec::new());
    assert_eq!(empty.value_at(0), None);
    assert_eq!(empty.prev_edge(10), None);
    assert_eq!(empty.next_edge(0), None);
    assert_eq!(empty.numeric_range(), None);

    let sig = make_signal(
        "bus",
        8,
        true,
        false,
        vec![
            Transition {
                time_ps: 10,
                value: SignalValueKind::bits("11111100"), // -4
            },
            Transition {
                time_ps: 20,
                value: SignalValueKind::bits("xxxxxxxx"),
            },
            Transition {
                time_ps: 30,
                value: SignalValueKind::bits("00000111"), // 7
            },
        ],
    );
    assert_eq!(sig.value_at(9), None);
    assert_eq!(sig.value_at(10), sig.transitions.raw_view().value_at(0));
    assert_eq!(sig.value_at(15), sig.transitions.raw_view().value_at(0));
    assert_eq!(sig.value_at(20), sig.transitions.raw_view().value_at(1));
    assert_eq!(sig.value_at(100), sig.transitions.raw_view().value_at(2));

    assert_eq!(sig.prev_edge(10), None);
    assert_eq!(sig.prev_edge(11), Some(10));
    assert_eq!(sig.prev_edge(20), Some(10));
    assert_eq!(sig.prev_edge(31), Some(30));

    assert_eq!(sig.next_edge(0), Some(10));
    assert_eq!(sig.next_edge(10), Some(20));
    assert_eq!(sig.next_edge(25), Some(30));
    assert_eq!(sig.next_edge(30), None);

    assert_eq!(sig.numeric_range(), Some((-4.0, 7.0)));

    let unsigned_sig = make_signal("u", 8, false, false, sig.transitions.clone());
    assert_eq!(unsigned_sig.numeric_range(), Some((7.0, 252.0)));

    let bit_sig = make_signal(
        "b",
        1,
        false,
        false,
        vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::Bit(BitState::Z),
            },
            Transition {
                time_ps: 5,
                value: SignalValueKind::Bit(BitState::One),
            },
            Transition {
                time_ps: 10,
                value: SignalValueKind::Bit(BitState::Zero),
            },
        ],
    );
    assert_eq!(bit_sig.numeric_range(), Some((0.0, 1.0)));

    let real_sig = make_signal(
        "r",
        64,
        false,
        false,
        vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::Real(f64::NAN),
            },
            Transition {
                time_ps: 5,
                value: SignalValueKind::Real(-2.5),
            },
            Transition {
                time_ps: 10,
                value: SignalValueKind::Real(f64::INFINITY),
            },
            Transition {
                time_ps: 15,
                value: SignalValueKind::Real(4.25),
            },
        ],
    );
    assert_eq!(real_sig.numeric_range(), Some((-2.5, 4.25)));

    let all_x = make_signal(
        "x",
        4,
        false,
        false,
        vec![Transition {
            time_ps: 0,
            value: SignalValueKind::bits("xxxx"),
        }],
    );
    assert_eq!(all_x.numeric_range(), None);
}

#[test]
fn layout_struct_and_array_expansion_and_bit_slicing_cover_edge_cases() {
    assert_eq!(
        PackedBits::from_bit_str_normalized("101", 3).to_bit_string(),
        "101"
    );
    assert_eq!(
        PackedBits::from_bit_str_normalized("101", 5).to_bit_string(),
        "00101"
    );
    assert_eq!(
        PackedBits::from_bit_str_normalized("110101", 4).to_bit_string(),
        "0101"
    );

    // Struct with 1-bit flag (lsb 0), zero-width field (skipped), 4-bit signed field (lsb 1),
    // and nested 2x2-bit array (lsb 5). Total = 9 bits.
    let parent_transitions = WaveTransitions::from_vec(vec![
        Transition {
            time_ps: 0,
            value: SignalValueKind::bits("100111101"),
        },
        // Only the flag changes (bit 0: 1 -> 0); upper bits stay identical to test dedup.
        Transition {
            time_ps: 10,
            value: SignalValueKind::bits("100111100"),
        },
    ]);
    let layout = Layout::Struct {
        members: vec![
            ("flag".to_owned(), 0, 1, false, Layout::Bits),
            ("empty".to_owned(), 1, 0, false, Layout::Bits),
            ("delta".to_owned(), 1, 4, true, Layout::Bits),
            (
                "pair".to_owned(),
                5,
                4,
                false,
                Layout::Array {
                    len: 2,
                    stride: 2,
                    elem: Box::new(Layout::Bits),
                },
            ),
        ],
    };

    let children = expand_layout_children(
        "ports/pkt",
        "top.pkt",
        "pkt",
        &layout,
        0,
        9,
        false,
        SignalRole::Output,
        &parent_transitions,
    );
    assert_eq!(children.len(), 3);
    assert_eq!(children[0].name, "flag");
    assert_eq!(children[0].transitions.transition_count(), 2);
    assert_eq!(
        children[0].transitions.raw_view().value_at(0),
        Some(SignalValueKind::Bit(BitState::One))
    );
    assert_eq!(
        children[0].transitions.raw_view().value_at(1),
        Some(SignalValueKind::Bit(BitState::Zero))
    );

    // `delta` didn't change at t=10: zero-copy slice reports static and yields 1 deduplicated transition.
    assert_eq!(children[1].name, "delta");
    assert!(children[1].signed);
    assert_eq!(children[1].default_radix, ValueRadix::SignedDec);
    assert!(children[1].is_static());
    assert!(children[1].transitions.is_slice());
    assert_eq!(children[1].transitions.memory_bytes(), 0);
    assert_eq!(children[1].transitions.transition_count(), 1);
    assert_eq!(children[1].transitions.iter().count(), 1);
    assert_eq!(
        children[1].transitions.raw_view().value_at(0),
        Some(SignalValueKind::bits("1110"))
    );

    assert_eq!(children[2].name, "pair");
    assert_eq!(children[2].children.len(), 2);
    assert_eq!(
        children[2].children[0].transitions.raw_view().value_at(0),
        Some(SignalValueKind::bits("01"))
    );
    assert_eq!(
        children[2].children[1].transitions.raw_view().value_at(0),
        Some(SignalValueKind::bits("10"))
    );

    // Array edge cases: len == 0, stride == 0, len > 32 -> no children.
    for degenerate in [
        Layout::Array {
            len: 0,
            stride: 4,
            elem: Box::new(Layout::Bits),
        },
        Layout::Array {
            len: 2,
            stride: 0,
            elem: Box::new(Layout::Bits),
        },
        Layout::Array {
            len: MAX_EXPANDED_ARRAY_ELEMS + 1,
            stride: 1,
            elem: Box::new(Layout::Bits),
        },
    ] {
        assert!(
            expand_layout_children(
                "p",
                "top.p",
                "p",
                &degenerate,
                0,
                64,
                false,
                SignalRole::Output,
                &parent_transitions,
            )
            .is_empty()
        );
    }

    // Array with stride == 1 produces Bit values, and signed propagates to Bits elements.
    let bit_array = Layout::Array {
        len: 2,
        stride: 1,
        elem: Box::new(Layout::Bits),
    };
    let single_parent = WaveTransitions::from_vec(vec![Transition {
        time_ps: 0,
        value: SignalValueKind::bits("10"),
    }]);
    let bit_children = expand_layout_children(
        "p",
        "top.p",
        "p",
        &bit_array,
        0,
        2,
        true,
        SignalRole::Input,
        &single_parent,
    );
    assert_eq!(bit_children.len(), 2);
    assert!(bit_children[0].signed);
    assert_eq!(
        bit_children[0].transitions.raw_view().value_at(0),
        Some(SignalValueKind::Bit(BitState::Zero))
    );
    assert_eq!(
        bit_children[1].transitions.raw_view().value_at(0),
        Some(SignalValueKind::Bit(BitState::One))
    );

    // Out-of-bounds slice returns empty.
    assert!(slice_transitions(&parent_transitions, 9, 8, 2).is_empty());
    assert!(slice_transitions(&parent_transitions, 9, 0, 0).is_empty());
}

#[test]
fn loaded_waveform_from_groups_clamps_duration_prunes_empty_and_finds_nested_clock() {
    let clock_transitions = vec![
        Transition {
            time_ps: 0,
            value: SignalValueKind::Bit(BitState::Zero),
        },
        Transition {
            time_ps: 5,
            value: SignalValueKind::Bit(BitState::One),
        },
        Transition {
            time_ps: 10,
            value: SignalValueKind::Bit(BitState::Zero),
        },
        Transition {
            time_ps: 15,
            value: SignalValueKind::Bit(BitState::One),
        },
    ];
    let nested_clk = make_signal("clk", 1, false, true, clock_transitions);
    let groups = vec![
        WaveGroup {
            id: "empty".to_owned(),
            label: "Empty".to_owned(),
            default_expanded: false,
            signals: Vec::new(),
            subgroups: Vec::new(),
        },
        WaveGroup {
            id: "parent".to_owned(),
            label: "Parent".to_owned(),
            default_expanded: true,
            signals: Vec::new(),
            subgroups: vec![WaveGroup {
                id: "parent/child".to_owned(),
                label: "Child".to_owned(),
                default_expanded: false,
                signals: vec![nested_clk],
                subgroups: Vec::new(),
            }],
        },
    ];
    let wave = LoadedWaveform::from_groups(0, groups);
    assert_eq!(wave.end_time_ps, 1);
    assert_eq!(wave.duration_ps(), 1);
    assert_eq!(wave.groups.len(), 1);
    assert_eq!(wave.groups[0].id, "parent");
    assert_eq!(wave.clock_period_ps, Some(10));
    assert_eq!(wave.clock_rising_edges_ps, vec![5, 15]);

    let no_clock = LoadedWaveform::from_groups(
        100,
        vec![WaveGroup {
            id: "g".to_owned(),
            label: "G".to_owned(),
            default_expanded: true,
            signals: vec![make_signal("data", 8, false, false, Vec::new())],
            subgroups: Vec::new(),
        }],
    );
    assert_eq!(no_clock.clock_period_ps, None);
    assert!(no_clock.clock_rising_edges_ps.is_empty());
}

#[test]
fn clock_detection_and_rising_edge_helpers_handle_periodic_non_periodic_and_x_transitions() {
    let periodic: Vec<Transition> = (0..8)
        .map(|i| Transition {
            time_ps: i * 5,
            value: SignalValueKind::Bit(if i % 2 == 0 {
                BitState::Zero
            } else {
                BitState::One
            }),
        })
        .collect();
    let periodic_wt = WaveTransitions::from_vec(periodic.clone());
    let periodic_short = WaveTransitions::from_vec(periodic[..3].to_vec());
    // Periodic signal with non-clock name is still detected as a clock.
    assert!(is_clock_signal("osc_out", &periodic_wt));
    // Too few edges -> not a clock.
    assert!(!is_clock_signal("clk", &periodic_short));
    // Multi-bit transitions -> not a clock.
    let multibit = WaveTransitions::from_vec(
        (0..8)
            .map(|i| Transition {
                time_ps: i * 5,
                value: SignalValueKind::bits(&format!("{:02b}", i % 2)),
            })
            .collect(),
    );
    assert!(!is_clock_signal("clk", &multibit));

    // Non-periodic toggles on non-clock-named signal are rejected.
    let aperiodic = WaveTransitions::from_vec(
        [0, 2, 10, 11, 50, 55, 120, 130]
            .into_iter()
            .enumerate()
            .map(|(i, time_ps)| Transition {
                time_ps,
                value: SignalValueKind::Bit(if i % 2 == 0 {
                    BitState::Zero
                } else {
                    BitState::One
                }),
            })
            .collect(),
    );
    assert!(!is_clock_signal("data_valid", &aperiodic));

    // extract_rising_edges ignores X -> 1 and counts only 0 -> 1.
    let with_x = vec![
        Transition {
            time_ps: 0,
            value: SignalValueKind::Bit(BitState::X),
        },
        Transition {
            time_ps: 5,
            value: SignalValueKind::Bit(BitState::One),
        },
        Transition {
            time_ps: 10,
            value: SignalValueKind::Bit(BitState::Zero),
        },
        Transition {
            time_ps: 15,
            value: SignalValueKind::Bit(BitState::One),
        },
        Transition {
            time_ps: 20,
            value: SignalValueKind::Bit(BitState::Zero),
        },
        Transition {
            time_ps: 25,
            value: SignalValueKind::Bit(BitState::One),
        },
        Transition {
            time_ps: 30,
            value: SignalValueKind::Bit(BitState::Zero),
        },
        Transition {
            time_ps: 55,
            value: SignalValueKind::Bit(BitState::One),
        },
        Transition {
            time_ps: 60,
            value: SignalValueKind::Bit(BitState::Zero),
        },
        Transition {
            time_ps: 65,
            value: SignalValueKind::Bit(BitState::One),
        },
    ];
    let with_x_wt = WaveTransitions::from_vec(with_x.clone());
    let with_x_short = WaveTransitions::from_vec(with_x[..4].to_vec());
    assert_eq!(extract_rising_edges(&with_x_wt), vec![15, 25, 55, 65]);
    // Periods between rising edges: [10, 30, 10] -> median is 10.
    assert_eq!(detect_clock_period_ps(&with_x_wt), Some(10));
    // Fewer than 2 rising edges -> None.
    assert_eq!(detect_clock_period_ps(&with_x_short), None);
}

#[test]
fn loads_vcd_and_unwraps_top_scope() {
    let vcd = TempVcd::write("sample.vcd", COUNTER_VCD);
    let ports = counter_ports();
    let loaded = load_waveform(
        vcd.path(),
        &WaveformLoadOptions {
            style: ScopeStyle::Dut,
            target_module: Some("counter"),
            ports: &ports,
            name_map: None,
            sim_time_ps_hint: 30_000,
        },
    )
    .unwrap();

    assert_eq!(loaded.end_time_ps, 30_000);
    let ports_group = &loaded.groups[0];
    assert_eq!(ports_group.label, "Ports");
    assert!(ports_group.default_expanded);
    assert_eq!(ports_group.signals.len(), 3);
    assert_eq!(ports_group.signals[0].full_path, "counter.clk");
}

#[test]
fn detects_clock_period_and_rising_edges_from_vcd() {
    let vcd = TempVcd::write("clock.vcd", COUNTER_VCD);
    let ports = counter_ports();
    let loaded = load_waveform(
        vcd.path(),
        &WaveformLoadOptions {
            style: ScopeStyle::Dut,
            target_module: Some("counter"),
            ports: &ports,
            name_map: None,
            sim_time_ps_hint: 30_000,
        },
    )
    .unwrap();

    assert_eq!(loaded.clock_period_ps, Some(10_000));
    assert_eq!(loaded.clock_rising_edges_ps, vec![5_000, 15_000, 25_000]);
    assert!(loaded.groups[0].signals[0].is_clock);
    assert_eq!(loaded.groups[0].signals[0].role, SignalRole::Clock);
}

#[test]
fn expands_array_port_layout_and_slices_element_transitions() {
    let vcd = TempVcd::write("array.vcd", COUNTER_VCD);
    let ports = counter_ports();
    let loaded = load_waveform(
        vcd.path(),
        &WaveformLoadOptions {
            style: ScopeStyle::Dut,
            target_module: Some("counter"),
            ports: &ports,
            name_map: None,
            sim_time_ps_hint: 30_000,
        },
    )
    .unwrap();

    let grid = &loaded.groups[0].signals[2];
    assert_eq!(grid.children.len(), 2);
    assert_eq!(grid.children[0].name, "grid[0]");
    assert_eq!(grid.children[1].name, "grid[1]");
    assert_eq!(
        grid.children[0]
            .value_at(10_000)
            .unwrap()
            .format(ValueRadix::Hex, false),
        "0x02"
    );
    assert_eq!(
        grid.children[1]
            .value_at(10_000)
            .unwrap()
            .format(ValueRadix::Hex, false),
        "0x01"
    );
}

#[test]
fn maps_internal_signal_names_and_pairs_dff_d_under_q() {
    let vcd = TempVcd::write("dff.vcd", COUNTER_VCD);
    let ports = counter_ports();
    let name_map = counter_name_map();
    let loaded = load_waveform(
        vcd.path(),
        &WaveformLoadOptions {
            style: ScopeStyle::Dut,
            target_module: Some("counter"),
            ports: &ports,
            name_map: Some(&name_map),
            sim_time_ps_hint: 30_000,
        },
    )
    .unwrap();

    let internal = &loaded.groups[1];
    assert_eq!(internal.label, "Internal (DFF / Sig)");
    assert!(!internal.default_expanded);
    assert_eq!(internal.signals.len(), 1);
    assert_eq!(internal.signals[0].name, "ctr.q");
    assert_eq!(internal.signals[0].children.len(), 1);
    assert_eq!(internal.signals[0].children[0].name, "ctr.d");
}

#[test]
fn unwraps_verilator_sv_dump_wrapper_for_sv_benches() {
    let vcd = TempVcd::write(
        "sv_tb.vcd",
        r#"$timescale 1ns $end
$scope module TOP $end
$scope module alchitry_sv_dump $end
$scope module tb $end
$var wire 1 ! clk $end
$var wire 1 " done $end
$scope module dut $end
$var wire 4 # D_ctr_q $end
$upscope $end
$upscope $end
$upscope $end
$upscope $end
$enddefinitions $end
#0
0!
0"
b0000 #
#5
1!
#10
0!
1"
b0001 #
"#,
    );

    let loaded = load_waveform(
        vcd.path(),
        &WaveformLoadOptions {
            style: ScopeStyle::Testbench,
            target_module: Some("counter_tb"),
            ports: &[],
            name_map: None,
            sim_time_ps_hint: 10_000,
        },
    )
    .unwrap();

    assert_eq!(loaded.groups[0].label, "Testbench (tb)");
    assert_eq!(loaded.groups[0].signals.len(), 2);
    assert_eq!(loaded.groups[1].label, "dut");
    assert_eq!(loaded.groups[1].signals.len(), 1);
}

#[test]
fn load_waveform_reports_errors_for_missing_corrupt_and_empty_scope_files() {
    let missing = PathBuf::from("/tmp/alchitry-nonexistent-waveform-does-not-exist.vcd");
    assert!(load_waveform(&missing, &WaveformLoadOptions::default()).is_err());

    let corrupt = TempVcd::write("corrupt.vcd", b"not a valid vcd or fst binary\x00\xff");
    assert!(load_waveform(corrupt.path(), &WaveformLoadOptions::default()).is_err());

    let no_scopes = TempVcd::write("empty.vcd", "$timescale 1ns $end\n$enddefinitions $end\n");
    let err = load_waveform(no_scopes.path(), &WaveformLoadOptions::default()).unwrap_err();
    assert!(err.contains("no signal scopes"), "unexpected error: {err}");
}

#[test]
fn load_waveform_collapses_deltas_filters_duplicates_and_decodes_real_and_string_vars() {
    let vcd = TempVcd::write(
        "types.vcd",
        r#"$timescale 1ns $end
$scope module dut $end
$var wire 4 ! val $end
$var real 64 " temp $end
$var string 1 # state $end
$var wire 1 $ __Vcellinp__clk $end
$var wire 1 % _MP_width $end
$upscope $end
$enddefinitions $end
#0
b0001 !
b0010 !
r1.5 "
sIDLE #
0$
0%
#10
b0010 !
r2.25 "
sRUN #
#20
b0011 !
"#,
    );

    let loaded = load_waveform(
        vcd.path(),
        &WaveformLoadOptions {
            style: ScopeStyle::Dut,
            target_module: Some("dut"),
            ports: &[],
            name_map: None,
            sim_time_ps_hint: 0,
        },
    )
    .unwrap();

    assert_eq!(loaded.groups[0].label, "Signals (dut)");
    let signals = &loaded.groups[0].signals;
    // Internal simulator vars `__V...` and `_MP_...` must be filtered out.
    assert_eq!(signals.len(), 3);

    let val = &signals[0];
    assert_eq!(val.name, "val");
    // Delta at #0 collapses to b0010, consecutive duplicate at #10 is filtered, leaving #0 and #20.
    let val_raw = val.transitions.raw_view();
    assert_eq!(val.transitions.transition_count(), 2);
    assert_eq!(val_raw.time_at(0), Some(0));
    assert_eq!(val_raw.value_at(0), Some(SignalValueKind::bits("0010")));
    assert_eq!(val_raw.time_at(1), Some(20_000));
    assert_eq!(val_raw.value_at(1), Some(SignalValueKind::bits("0011")));

    let temp = &signals[1];
    let temp_raw = temp.transitions.raw_view();
    assert_eq!(temp_raw.value_at(0), Some(SignalValueKind::Real(1.5)));
    assert_eq!(temp_raw.value_at(1), Some(SignalValueKind::Real(2.25)));

    let state = &signals[2];
    let state_raw = state.transitions.raw_view();
    assert_eq!(
        state_raw.value_at(0),
        Some(SignalValueKind::Text("IDLE".into()))
    );
    assert_eq!(
        state_raw.value_at(1),
        Some(SignalValueKind::Text("RUN".into()))
    );
}

#[test]
fn root_scope_selection_skips_glbl_and_unit_and_respects_target_module() {
    let vcd = TempVcd::write(
        "multi_top.vcd",
        r#"$timescale 1ns $end
$scope module glbl $end
$var wire 1 ! GSR $end
$upscope $end
$scope module $unit $end
$var wire 1 " helper $end
$upscope $end
$scope module alpha $end
$var wire 1 # a $end
$upscope $end
$scope module beta $end
$var wire 1 $ b $end
$upscope $end
$enddefinitions $end
#0
0!
0"
1#
0$
"#,
    );

    // Without target_module, `glbl` and `$unit` are skipped in favor of `alpha`.
    let default_root = load_waveform(vcd.path(), &WaveformLoadOptions::default()).unwrap();
    assert_eq!(default_root.groups[0].label, "Signals (alpha)");

    // Explicit target_module selects `beta`.
    let targeted = load_waveform(
        vcd.path(),
        &WaveformLoadOptions {
            target_module: Some("beta"),
            ..WaveformLoadOptions::default()
        },
    )
    .unwrap();
    assert_eq!(targeted.groups[0].label, "Signals (beta)");
}

#[test]
fn dut_submodules_testbench_auto_expand_and_unpaired_dff_d_visibility() {
    let vcd = TempVcd::write(
        "hierarchy.vcd",
        r#"$timescale 1ns $end
$scope module tb $end
$scope module dut $end
$var wire 4 ! D_orphan_d $end
$upscope $end
$upscope $end
$enddefinitions $end
#0
b0101 !
"#,
    );
    let name_map = NameMap {
        sv_modules: Vec::new(),
        modules: vec![lucid_sv::ModuleName {
            lucid_module: "dut".to_owned(),
            lucid_file: "dut.luc".to_owned(),
            sv_module: "dut".to_owned(),
            sv_file: "dut.sv".to_owned(),
            signals: vec![SignalName {
                lucid_name: "orphan.d".to_owned(),
                sv_name: "D_orphan_d".to_owned(),
                kind: "DffD".to_owned(),
                start: 0,
                end: 8,
                shape: None,
                dims: Vec::new(),
                signed: false,
            }],
            instances: Vec::new(),
            timing_constraints: Vec::new(),
        }],
    };

    // Testbench with empty top auto-expands its first child DUT group, and unpaired `.d` remains visible.
    let tb_wave = load_waveform(
        vcd.path(),
        &WaveformLoadOptions {
            style: ScopeStyle::Testbench,
            target_module: Some("tb"),
            ports: &[],
            name_map: Some(&name_map),
            sim_time_ps_hint: 10_000,
        },
    )
    .unwrap();
    assert_eq!(tb_wave.groups.len(), 1);
    assert_eq!(tb_wave.groups[0].label, "dut");
    assert!(tb_wave.groups[0].default_expanded);
    assert_eq!(tb_wave.groups[0].signals.len(), 1);
    assert_eq!(tb_wave.groups[0].signals[0].name, "orphan.d");

    // ScopeStyle::Dut with empty ports places child scopes inside a collapsed `Submodules` group.
    let dut_wave = load_waveform(
        vcd.path(),
        &WaveformLoadOptions {
            style: ScopeStyle::Dut,
            target_module: Some("tb"),
            ports: &[],
            name_map: Some(&name_map),
            sim_time_ps_hint: 10_000,
        },
    )
    .unwrap();
    assert_eq!(dut_wave.groups.len(), 1);
    assert_eq!(dut_wave.groups[0].label, "Submodules");
    assert!(!dut_wave.groups[0].default_expanded);
    assert_eq!(dut_wave.groups[0].subgroups[0].label, "dut");
}

#[test]
fn port_shape_and_layout_round_trip_through_json() {
    let shape = PortShape {
        lucid_name: "frame".to_owned(),
        sv_name: "M_frame".to_owned(),
        direction: "output".to_owned(),
        signed: false,
        bits: 24,
        layout: Layout::Array {
            len: 2,
            stride: 12,
            elem: Box::new(Layout::Struct {
                members: vec![
                    ("valid".to_owned(), 0, 1, false, Layout::Bits),
                    ("sample".to_owned(), 1, 11, true, Layout::Bits),
                ],
            }),
        },
    };
    let json = serde_json::to_string(&shape).unwrap();
    assert!(json.contains("\"kind\":\"array\""));
    assert!(json.contains("\"kind\":\"struct\""));
    assert!(json.contains("\"kind\":\"bits\""));
    let decoded: PortShape = serde_json::from_str(&json).unwrap();
    assert_eq!(decoded, shape);
}

#[test]
fn enum_state_table_decodes_and_looks_up_states() {
    let table = EnumStateTable::new(
        "States",
        vec![
            (0, "IDLE".to_owned()),
            (1, "START_BIT".to_owned()),
            (2, "DATA".to_owned()),
            (3, "STOP_BIT".to_owned()),
        ],
    );

    let v0 = SignalValueKind::bits("00");
    let v2 = SignalValueKind::bits("10");
    let vx = SignalValueKind::bits("1x");
    let v_unknown = SignalValueKind::bits("101");

    assert_eq!(
        v0.format_with_enum(ValueRadix::Enum, false, Some(&table)),
        "IDLE"
    );
    assert_eq!(
        v2.format_with_enum(ValueRadix::Enum, false, Some(&table)),
        "DATA"
    );
    assert_eq!(
        v2.format_with_enum(ValueRadix::Hex, false, Some(&table)),
        "0x2"
    );
    assert_eq!(
        v2.format_with_enum(ValueRadix::UnsignedDec, false, Some(&table)),
        "2"
    );
    // X/Z or unmapped integer values gracefully fall back to numeric formatting.
    assert_eq!(
        vx.format_with_enum(ValueRadix::Enum, false, Some(&table)),
        "0xX"
    );
    assert_eq!(
        v_unknown.format_with_enum(ValueRadix::Enum, false, Some(&table)),
        "5"
    );
    // 1-bit 2-state FSM values decode cleanly too.
    assert_eq!(
        SignalValueKind::Bit(BitState::One).format_with_enum(ValueRadix::Enum, false, Some(&table)),
        "START_BIT"
    );

    assert_eq!(table.lookup_name("DATA"), Some(2));
    assert_eq!(table.lookup_name("start_bit"), Some(1));
    assert_eq!(table.lookup_name("States.STOP_BIT"), Some(3));
    assert_eq!(table.lookup_name("Other.IDLE"), None);
    assert_eq!(table.lookup_name("UNKNOWN"), None);
}

#[test]
fn value_search_parses_hex_bin_dec_signed_bits_and_fsm_names() {
    let table = EnumStateTable::new(
        "State",
        vec![
            (0, "IDLE".to_owned()),
            (1, "TX_BYTE".to_owned()),
            (2, "DONE".to_owned()),
        ],
    );

    assert_eq!(parse_value_query("   ", Some(&table)), None);
    assert_eq!(
        parse_value_query("0x1A", None),
        Some(ValueSearchQuery::Unsigned(BigUint::from(0x1Au32)))
    );
    assert_eq!(
        parse_value_query("0b1010", None),
        Some(ValueSearchQuery::Unsigned(BigUint::from(10u32)))
    );
    assert_eq!(
        parse_value_query("42", None),
        Some(ValueSearchQuery::Unsigned(BigUint::from(42u32)))
    );
    assert_eq!(
        parse_value_query("-5", None),
        Some(ValueSearchQuery::Signed(BigInt::from(-5)))
    );
    assert_eq!(
        parse_value_query("X", None),
        Some(ValueSearchQuery::FourState(BitState::X))
    );
    assert_eq!(
        parse_value_query("z", None),
        Some(ValueSearchQuery::FourState(BitState::Z))
    );
    assert_eq!(
        parse_value_query("tx_byte", Some(&table)),
        Some(ValueSearchQuery::Unsigned(BigUint::from(1u32)))
    );
    assert_eq!(
        parse_value_query("State.DONE", Some(&table)),
        Some(ValueSearchQuery::Unsigned(BigUint::from(2u32)))
    );
    assert_eq!(
        parse_value_query("0b10x1", None),
        Some(ValueSearchQuery::BitPattern("10x1".to_owned()))
    );

    let sig = make_signal(
        "state.q",
        4,
        false,
        false,
        vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::bits("0000"),
            },
            Transition {
                time_ps: 10_000,
                value: SignalValueKind::bits("0001"),
            },
            Transition {
                time_ps: 20_000,
                value: SignalValueKind::bits("0010"),
            },
            Transition {
                time_ps: 30_000,
                value: SignalValueKind::bits("0001"),
            },
            Transition {
                time_ps: 40_000,
                value: SignalValueKind::bits("10x1"),
            },
            Transition {
                time_ps: 50_000,
                value: SignalValueKind::bits("zzzz"),
            },
        ],
    );

    let q_tx = parse_value_query("TX_BYTE", Some(&table)).unwrap();
    assert_eq!(sig.matching_transitions(&q_tx), vec![10_000, 30_000]);
    assert_eq!(sig.next_value_match(0, &q_tx), Some(10_000));
    assert_eq!(sig.next_value_match(10_000, &q_tx), Some(30_000));
    assert_eq!(sig.next_value_match(30_000, &q_tx), None);
    assert_eq!(sig.prev_value_match(35_000, &q_tx), Some(30_000));
    assert_eq!(sig.prev_value_match(30_000, &q_tx), Some(10_000));
    assert_eq!(sig.prev_value_match(10_000, &q_tx), None);

    let q_hex = parse_value_query("0x2", None).unwrap();
    assert_eq!(sig.matching_transitions(&q_hex), vec![20_000]);

    let q_x = parse_value_query("X", None).unwrap();
    assert_eq!(sig.matching_transitions(&q_x), vec![40_000]);

    let q_z = parse_value_query("Z", None).unwrap();
    assert_eq!(sig.matching_transitions(&q_z), vec![50_000]);

    let q_pat = parse_value_query("0b10x1", None).unwrap();
    assert_eq!(sig.matching_transitions(&q_pat), vec![40_000]);

    // Signed negative search on signed bus.
    let signed_sig = make_signal(
        "delta",
        8,
        true,
        false,
        vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::bits("00000101"), // +5
            },
            Transition {
                time_ps: 10_000,
                value: SignalValueKind::bits("11111011"), // -5
            },
        ],
    );
    let q_neg = parse_value_query("-5", None).unwrap();
    assert_eq!(signed_sig.matching_transitions(&q_neg), vec![10_000]);
}

#[test]
fn loaded_waveform_from_hardware_capture_builds_transitions_trigger_and_overflow_gaps() {
    let specs = vec![
        HardwareSignalSpec {
            name: "flag".to_owned(),
            full_path: "top.flag".to_owned(),
            lsb: 0,
            width: 1,
            signed: false,
            default_radix: ValueRadix::Binary,
        },
        HardwareSignalSpec {
            name: "ctr".to_owned(),
            full_path: "top.ctr".to_owned(),
            lsb: 1,
            width: 4,
            signed: false,
            default_radix: ValueRadix::Hex,
        },
    ];
    // Cycles 100..=103:
    // 100: flag=0, ctr=0x1
    // 101: flag=0, ctr=0x2  (flag unchanged -> no duplicate transition)
    // 102: flag=1, ctr=0x2  (ctr unchanged -> no duplicate transition; trigger here!)
    // 103: flag=1, ctr=0xF
    let s0 = [0x02u32];
    let s1 = [0x04u32];
    let s2 = [0x05u32];
    let s3 = [0x1Fu32];
    let samples: Vec<(u64, &[u32])> = vec![(100, &s0), (101, &s1), (102, &s2), (103, &s3)];
    let gaps = vec![OverflowGap {
        start_time_ps: 20_000,
        end_time_ps: 30_000,
        dropped_cycles: 7,
    }];

    let wf = LoadedWaveform::from_hardware_capture(&specs, &samples, 10_000, Some(102), gaps);
    assert_eq!(wf.end_time_ps, 40_000);
    assert_eq!(wf.clock_period_ps, Some(10_000));
    assert_eq!(wf.clock_rising_edges_ps, vec![0, 10_000, 20_000, 30_000]);
    assert_eq!(
        wf.trigger_marker,
        Some(TriggerMarker {
            time_ps: 20_000,
            label: Some("Trigger".to_owned()),
        })
    );
    assert_eq!(wf.overflow_gaps.len(), 1);
    assert_eq!(wf.overflow_gaps[0].dropped_cycles, 7);

    let sigs = &wf.groups[0].signals;
    assert_eq!(sigs.len(), 2);
    let sig0_raw = sigs[0].transitions.raw_view();
    assert_eq!(sigs[0].transitions.transition_count(), 2); // 0 at t=0, 1 at t=20_000
    assert_eq!(sig0_raw.time_at(1), Some(20_000));
    assert_eq!(
        sig0_raw.value_at(1),
        Some(SignalValueKind::Bit(BitState::One))
    );
    let sig1_raw = sigs[1].transitions.raw_view();
    assert_eq!(sigs[1].transitions.transition_count(), 3); // 0001, 0010, 1111
    assert_eq!(sig1_raw.value_at(2), Some(SignalValueKind::bits("1111")));
}

#[test]
fn hardware_capture_marks_dropped_gap_as_unknown_and_resumes_aligned() {
    let specs = vec![
        HardwareSignalSpec {
            name: "bit0".to_owned(),
            full_path: "top.bit0".to_owned(),
            lsb: 0,
            width: 1,
            signed: false,
            default_radix: ValueRadix::Binary,
        },
        HardwareSignalSpec {
            name: "bus".to_owned(),
            full_path: "top.bus".to_owned(),
            lsb: 0,
            width: 4,
            signed: false,
            default_radix: ValueRadix::Hex,
        },
    ];
    // Pre-drop sample at cycle 0 (0x5), gap across [10..60), resumed sample at cycle 60 ALSO 0x5!
    let s_same = [0x05u32];
    let s_next = [0x0Au32];
    let samples: Vec<(u64, &[u32])> = vec![(0, &s_same), (60, &s_same), (61, &s_next)];
    let gaps = vec![OverflowGap {
        start_time_ps: 10 * 10_000,
        end_time_ps: 60 * 10_000,
        dropped_cycles: 50,
    }];

    let wf = LoadedWaveform::from_hardware_capture(&specs, &samples, 10_000, None, gaps.clone());
    assert_eq!(wf.end_time_ps, 62 * 10_000);
    let bit0 = wf.groups[0].signals[0].transitions.raw_view();
    assert_eq!(bit0.len(), 4);
    assert_eq!(
        (bit0.time_at(0), bit0.value_at(0)),
        (Some(0), Some(SignalValueKind::Bit(BitState::One)))
    );
    assert_eq!(
        (bit0.time_at(1), bit0.value_at(1)),
        (Some(100_000), Some(SignalValueKind::Bit(BitState::X)))
    );
    assert_eq!(
        (bit0.time_at(2), bit0.value_at(2)),
        (Some(600_000), Some(SignalValueKind::Bit(BitState::One)))
    );
    assert_eq!(
        (bit0.time_at(3), bit0.value_at(3)),
        (Some(610_000), Some(SignalValueKind::Bit(BitState::Zero)))
    );
    let bus = wf.groups[0].signals[1].transitions.raw_view();
    assert_eq!(bus.len(), 4);
    assert_eq!(
        (bus.time_at(1), bus.value_at(1)),
        (Some(100_000), Some(SignalValueKind::bits("XXXX")))
    );
    assert_eq!(
        (bus.time_at(2), bus.value_at(2)),
        (Some(600_000), Some(SignalValueKind::bits("0101")))
    );

    // StreamingWaveformBuilder must produce the exact same transitions with push_unknown_gap.
    let mut sb = StreamingWaveformBuilder::new(specs, 10_000, 1024);
    sb.push_sample(0, &s_same);
    sb.push_unknown_gap(10, 60);
    sb.push_sample(60, &s_same);
    sb.push_sample(61, &s_next);
    let swf = sb.snapshot(&[], None, gaps);
    assert_eq!(swf.end_time_ps, 62 * 10_000);
    let sbit0 = swf.groups[0].signals[0].transitions.raw_view();
    assert_eq!(sbit0.len(), 4);
    assert_eq!(
        (sbit0.time_at(1), sbit0.value_at(1)),
        (Some(100_000), Some(SignalValueKind::Bit(BitState::X)))
    );
    assert_eq!(
        (sbit0.time_at(2), sbit0.value_at(2)),
        (Some(600_000), Some(SignalValueKind::Bit(BitState::One)))
    );
}

#[test]
fn from_hardware_capture_handles_u64_max_span_out_of_window_trigger_and_unsorted_samples() {
    let specs = vec![HardwareSignalSpec {
        name: "sig".to_owned(),
        full_path: "top.sig".to_owned(),
        lsb: 0,
        width: 1,
        signed: false,
        default_radix: ValueRadix::Binary,
    }];
    let s0 = [0u32];
    let s1 = [1u32];

    // 1. Empty samples must not fabricate non-empty signal groups with 0 transitions
    let empty_wf = LoadedWaveform::from_hardware_capture(&specs, &[], 10_000, Some(5), Vec::new());
    assert!(empty_wf.groups.is_empty());
    assert_eq!(empty_wf.trigger_marker, None);

    // 2. Full u64::MAX cycle span must not panic with `+ 1` overflow
    let max_samples: Vec<(u64, &[u32])> = vec![(0, &s0), (u64::MAX, &s1)];
    let max_wf = LoadedWaveform::from_hardware_capture(&specs, &max_samples, 1, None, vec![]);
    assert_eq!(max_wf.end_time_ps, u64::MAX);

    // 3. Out-of-window trigger_cycle (before first_cycle or after last_cycle) must be None,
    //    not clamped to time_ps = 0!
    let win_samples: Vec<(u64, &[u32])> = vec![(100, &s0), (101, &s1)];
    let before_wf =
        LoadedWaveform::from_hardware_capture(&specs, &win_samples, 10_000, Some(50), vec![]);
    assert_eq!(before_wf.trigger_marker, None);
    let after_wf =
        LoadedWaveform::from_hardware_capture(&specs, &win_samples, 10_000, Some(200), vec![]);
    assert_eq!(after_wf.trigger_marker, None);

    // 4. Unsorted and duplicate cycles must produce strictly increasing transition timestamps
    let unsorted: Vec<(u64, &[u32])> = vec![(20, &s1), (10, &s0), (10, &s1)];
    let sorted_wf = LoadedWaveform::from_hardware_capture(&specs, &unsorted, 10_000, None, vec![]);
    let tr = &sorted_wf.groups[0].signals[0].transitions;
    let tr_raw = tr.raw_view();
    assert!(
        (1..tr_raw.len()).all(|i| tr_raw.time_at(i - 1) < tr_raw.time_at(i)),
        "transitions must have strictly increasing time_ps: {tr:?}"
    );
}

#[test]
fn expands_multibit_signal_into_individual_bit_traces_with_dedup_and_4state() {
    let bus = WaveSignal {
        id: "ports/bus".to_owned(),
        name: "bus".to_owned(),
        full_path: "top.bus".to_owned(),
        bits: 4,
        signed: false,
        role: SignalRole::Output,
        is_clock: false,
        default_radix: ValueRadix::Hex,
        transitions: vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::bits("01x1"),
            },
            Transition {
                time_ps: 10,
                value: SignalValueKind::bits("z101"),
            },
            Transition {
                time_ps: 20,
                value: SignalValueKind::bits("10"), // narrow -> "0010"
            },
        ]
        .into(),
        children: Vec::new(),
    };

    assert!(bus.can_expand_bits());
    let bits = bus.expand_bits();
    assert_eq!(bits.len(), 4);

    // Bit 0 (LSB): 1 @ 0 (dedup at 10), 0 @ 20
    assert_eq!(bits[0].id, "ports/bus/[0]");
    assert_eq!(bits[0].name, "bus[0]");
    assert_eq!(bits[0].full_path, "top.bus[0]");
    assert_eq!(bits[0].bits, 1);
    assert!(!bits[0].is_static());
    assert_eq!(
        bits[0].transitions,
        vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::Bit(BitState::One)
            },
            Transition {
                time_ps: 20,
                value: SignalValueKind::Bit(BitState::Zero)
            },
        ]
    );

    // Bit 1: X @ 0, 0 @ 10, 1 @ 20
    assert_eq!(
        bits[1].transitions,
        vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::Bit(BitState::X)
            },
            Transition {
                time_ps: 10,
                value: SignalValueKind::Bit(BitState::Zero)
            },
            Transition {
                time_ps: 20,
                value: SignalValueKind::Bit(BitState::One)
            },
        ]
    );

    // Bit 2: 1 @ 0 (dedup at 10), 0 @ 20
    assert_eq!(bits[2].transitions.transition_count(), 2);
    assert_eq!(
        bits[2].transitions.raw_view().value_at(0),
        Some(SignalValueKind::Bit(BitState::One))
    );
    assert_eq!(
        bits[2].transitions.raw_view().value_at(1),
        Some(SignalValueKind::Bit(BitState::Zero))
    );

    // Bit 3 (MSB): 0 @ 0, Z @ 10, 0 @ 20
    assert_eq!(
        bits[3].transitions,
        vec![
            Transition {
                time_ps: 0,
                value: SignalValueKind::Bit(BitState::Zero)
            },
            Transition {
                time_ps: 10,
                value: SignalValueKind::Bit(BitState::Z)
            },
            Transition {
                time_ps: 20,
                value: SignalValueKind::Bit(BitState::Zero)
            },
        ]
    );

    // slice_bit matches expand_bits exactly and rejects out-of-range indices.
    for (idx, expanded) in bits.iter().enumerate() {
        let sliced = bus.slice_bit(idx as u32).unwrap();
        assert_eq!(sliced.id, expanded.id);
        assert_eq!(sliced.name, expanded.name);
        assert_eq!(sliced.transitions, expanded.transitions);
    }
    assert!(bus.slice_bit(4).is_none());

    // 1-bit signals, signals with structural children, Real/Text, and >256-bit buses are not bit-expandable.
    assert!(!bits[0].can_expand_bits());
    let mut with_children = bus.clone();
    with_children.children.push(bits[0].clone());
    assert!(!with_children.can_expand_bits());

    let mut real_sig = bus.clone();
    real_sig.transitions = vec![Transition {
        time_ps: 0,
        value: SignalValueKind::Real(1.25),
    }]
    .into();
    assert!(!real_sig.can_expand_bits());

    let mut huge_sig = bus.clone();
    huge_sig.bits = MAX_EXPANDABLE_BIT_CHILDREN + 1;
    assert!(!huge_sig.can_expand_bits());
}

#[test]
fn compact_u64_values_match_bits_formatting_numeric_and_bit_ops() {
    let u = SignalValueKind::from_u64(0xFB, 8);
    let b = SignalValueKind::Bits(PackedBits::from_bit_str("11111011"));
    assert!(matches!(u, SignalValueKind::U64 { .. }));
    assert!(matches!(b, SignalValueKind::Bits(_)));
    assert_eq!(u, b);
    assert_eq!(b, u);
    assert_eq!(u.to_u64(), Some(0xFB));
    assert_eq!(u.to_f64(false), Some(251.0));
    assert_eq!(u.to_f64(true), Some(-5.0));
    assert_eq!(u.format(ValueRadix::Hex, false), "0xFB");
    assert_eq!(u.format(ValueRadix::UnsignedDec, false), "251");
    assert_eq!(u.format(ValueRadix::SignedDec, true), "-5");
    assert_eq!(u.format(ValueRadix::Binary, false), "0b11111011");
    assert_eq!(u.bit_at(0), Some(BitState::One));
    assert_eq!(u.bit_at(2), Some(BitState::Zero));
    assert_eq!(u.bit_at(7), Some(BitState::One));

    let ascii = SignalValueKind::from_u64(0x4869, 16);
    assert_eq!(ascii.format(ValueRadix::Ascii, false), "\"Hi\"");
}

#[test]
fn wave_transitions_hierarchical_summaries_are_exact_across_super_blocks() {
    // 40,000 transitions spans 40 blocks and >1 super-block (32 blocks).
    let n = 40_000usize;
    let mut raw = Vec::with_capacity(n);
    for i in 0..n {
        let value = if i == 17_777 {
            SignalValueKind::bits("0000xxxx")
        } else if i == 35_123 {
            SignalValueKind::from_u64(250, 8) // unsigned max 250, signed -6
        } else if i == 12_345 {
            SignalValueKind::from_u64(128, 8) // signed min -128
        } else {
            SignalValueKind::from_u64((i % 100) as u64, 8)
        };
        raw.push(Transition {
            time_ps: (i as u64) * 10,
            value,
        });
    }
    let series = WaveTransitions::from_vec(raw);
    let view = series.raw_view();
    assert_eq!(view.len(), n);
    assert_eq!(view.partition_point_time_le(17_777 * 10), 17_778);
    assert_eq!(view.partition_point_time_lt(17_777 * 10), 17_777);

    let global = series.global_summary().unwrap();
    assert_eq!(global.numeric_range(false), Some((0.0, 250.0)));
    assert_eq!(global.numeric_range(true), Some((-128.0, 99.0)));
    assert!(global.has_x());
    assert!(global.has_invalid_numeric());

    // Range covering the single X glitch in the middle of multiple blocks must detect it exactly.
    let glitch_range = view.summarize_index_range(500, 39_000).unwrap();
    assert!(glitch_range.has_x());
    assert_eq!(glitch_range.numeric_range(false), Some((0.0, 250.0)));
    assert_eq!(glitch_range.numeric_range(true), Some((-128.0, 99.0)));

    // Range before the glitch must report no X.
    let clean_range = view.summarize_index_range(100, 12_000).unwrap();
    assert!(!clean_range.has_x());
    assert!(!clean_range.has_invalid_numeric());
    assert_eq!(clean_range.numeric_range(false), Some((0.0, 99.0)));
}

#[test]
fn streaming_waveform_builder_matches_batch_and_shares_unchanged_tracks() {
    let specs = vec![
        HardwareSignalSpec {
            name: "flag".to_owned(),
            full_path: "top.flag".to_owned(),
            lsb: 0,
            width: 1,
            signed: false,
            default_radix: ValueRadix::Binary,
        },
        HardwareSignalSpec {
            name: "counter".to_owned(),
            full_path: "top.counter".to_owned(),
            lsb: 1,
            width: 8,
            signed: false,
            default_radix: ValueRadix::Hex,
        },
    ];

    let mut builder = StreamingWaveformBuilder::new(specs.clone(), 10_000, 2_048);
    let mut samples_owned = Vec::new();
    for c in 0..1_500u64 {
        let flag = u32::from(c == 0); // changes only at cycle 0 -> stays static after cycle 1
        let ctr = ((c & 0xFF) as u32) << 1;
        let words = vec![flag | ctr];
        builder.push_sample(c, &words);
        samples_owned.push((c, words));
    }

    let snap1 = builder.snapshot(&[], None, Vec::new());
    let slices: Vec<(u64, &[u32])> = samples_owned
        .iter()
        .map(|(c, w)| (*c, w.as_slice()))
        .collect();
    let batch = LoadedWaveform::from_hardware_capture(&specs, &slices, 10_000, None, Vec::new());

    assert_eq!(snap1.end_time_ps, batch.end_time_ps);
    assert_eq!(snap1.duration_ps(), batch.duration_ps());
    assert_eq!(
        snap1.groups[0].signals[0].transitions,
        batch.groups[0].signals[0].transitions
    );
    assert_eq!(
        snap1.groups[0].signals[1].transitions,
        batch.groups[0].signals[1].transitions
    );

    // Push more cycles where only `counter` changes: `flag` must structurally share its block Arc.
    let flag_key_before = snap1.groups[0].signals[0].transitions.cache_key();
    builder.push_sample(1_500, &[0xAA << 1]);
    builder.advance_to_cycle(2_000);
    let snap2 = builder.snapshot(&[], None, Vec::new());
    assert_eq!(
        snap2.groups[0].signals[0].transitions.cache_key(),
        flag_key_before,
        "unchanged signal should reuse its immutable transition Arc across streaming frames"
    );
    assert_eq!(snap2.end_time_ps, 2_001 * 10_000);

    // Trigger rolling eviction (> 2_048 transitions) and verify start_time_ps advances cleanly.
    for c in 2_001..5_500u64 {
        builder.push_sample(c, &[((c & 0xFF) as u32) << 1]);
    }
    let snap3 = builder.snapshot(&[], None, Vec::new());
    assert!(
        snap3.start_time_ps > 0,
        "evicted rolling stream should advance start_time_ps"
    );
    assert_eq!(snap3.end_time_ps, 5_500 * 10_000);
    assert_eq!(
        snap3.duration_ps(),
        snap3.end_time_ps - snap3.start_time_ps,
        "duration_ps() should return elapsed window span for non-zero start_time_ps"
    );
}

#[test]
fn transition_range_summary_summarize_bit_handles_constant_toggling_and_non_2state() {
    // Bit 0 always 0, bit 1 always 1, bit 2 toggles 0/1, bit 3 always 1 then 0.
    let values = [0b1010u64, 0b1110, 0b0010, 0b0110];
    let transitions: Vec<Transition> = values
        .iter()
        .enumerate()
        .map(|(i, &v)| Transition {
            time_ps: (i as u64) * 10,
            value: SignalValueKind::from_u64(v, 4),
        })
        .collect();
    let series = WaveTransitions::from_vec(transitions);
    let summary = series.global_summary().unwrap();

    assert_eq!(summary.summarize_bit(0), Some(Some(BitState::Zero)));
    assert_eq!(summary.summarize_bit(1), Some(Some(BitState::One)));
    assert_eq!(summary.summarize_bit(2), Some(None));
    assert_eq!(summary.summarize_bit(3), Some(None));
    assert_eq!(summary.summarize_bit(64), None);

    // Subrange [0..2] has bit 3 constant 1, bit 2 toggling.
    let head = series.raw_view().summarize_index_range(0, 2).unwrap();
    assert_eq!(head.summarize_bit(3), Some(Some(BitState::One)));
    assert_eq!(head.summarize_bit(2), Some(None));

    // 4-state X/Z disables O(1) 2-state bit summary and returns None so caller inspects transitions.
    let with_x = WaveTransitions::from_vec(vec![
        Transition {
            time_ps: 0,
            value: SignalValueKind::from_u64(0b0010, 4),
        },
        Transition {
            time_ps: 10,
            value: SignalValueKind::bits("00x0"),
        },
    ]);
    assert_eq!(with_x.global_summary().unwrap().summarize_bit(1), None);
}

#[test]
fn wave_transitions_advance_dense_index_leaps_super_blocks_and_stops_at_wide_gap() {
    // Build 40,000 transitions (> 1 super-block of 32,768) with 10 ps spacing everywhere
    // EXCEPT a wide 500 ps gap between transition 34_123 and 34_124.
    let n = 40_000usize;
    let gap_idx = 34_123usize;
    let mut raw = Vec::with_capacity(n);
    let mut t = 0u64;
    for i in 0..n {
        raw.push(Transition {
            time_ps: t,
            value: SignalValueKind::from_u64((i & 0xFF) as u64, 8),
        });
        t += if i == gap_idx { 500 } else { 10 };
    }
    let series = WaveTransitions::from_vec(raw);
    let view = series.raw_view();

    // max_gap_ps = 100 ps should leap straight across the first super-block, then stop
    // cleanly at `gap_idx` without skipping over the 500 ps gap.
    assert_eq!(view.advance_dense_index(0, n, 100), gap_idx);

    // Starting right after the wide gap should advance all the way to the end of the dense run.
    assert_eq!(view.advance_dense_index(gap_idx + 1, n, 100), n - 1);

    // With a threshold larger than 500 ps, the entire series is skipped in O(log N).
    assert_eq!(view.advance_dense_index(0, n, 1_000), n - 1);

    // Respects end_idx bound even when transitions after end_idx are dense.
    assert_eq!(view.advance_dense_index(5, 33_000, 100), 32_999);
}

#[test]
fn loads_four_state_multibit_vcd_transitioning_to_asymmetric_two_state_values() {
    // Multi-bit VCD signal with x/z forces wellen 4-state storage (be_bytes() == None),
    // exercising the BitVecRef::get_bit(bit_i) two-state fast path on asymmetric values.
    let vcd = TempVcd::write(
        "four_state_bus.vcd",
        "\
$timescale 1ns $end
$scope module tb $end
$var wire 4 ! bus [3:0] $end
$upscope $end
$enddefinitions $end
#0
bxxxx !
#10
b0001 !
#20
b1000 !
#30
b10z0 !
#40
b0101 !
",
    );
    let wave = load_waveform(vcd.path(), &WaveformLoadOptions::default()).unwrap();
    let bus = &wave.groups[0].signals[0];
    assert_eq!(bus.name, "bus");
    assert_eq!(bus.bits, 4);

    assert_eq!(bus.value_at(0), Some(SignalValueKind::bits("xxxx")));
    assert_eq!(
        bus.value_at(10_000),
        Some(SignalValueKind::from_u64(0b0001, 4))
    );
    assert_eq!(bus.value_at(10_000).and_then(|v| v.to_u64()), Some(1));
    assert_eq!(
        bus.value_at(20_000),
        Some(SignalValueKind::from_u64(0b1000, 4))
    );
    assert_eq!(bus.value_at(20_000).and_then(|v| v.to_u64()), Some(8));
    assert_eq!(bus.value_at(30_000), Some(SignalValueKind::bits("10z0")));
    assert_eq!(
        bus.value_at(40_000),
        Some(SignalValueKind::from_u64(0b0101, 4))
    );
    assert_eq!(bus.value_at(40_000).and_then(|v| v.to_u64()), Some(5));
}

#[test]
fn columnar_transition_block_round_trips_all_types_and_slashes_memory() {
    let n = 10_000usize;

    // 1. 1-bit two-state clock with delta timestamps: ~4.125 B + ~1.33 B summary = < 6.5 B/transition.
    let bit2_raw: Vec<Transition> = (0..n)
        .map(|i| Transition {
            time_ps: (i as u64) * 5_000,
            value: SignalValueKind::Bit(if i % 2 == 0 {
                BitState::Zero
            } else {
                BitState::One
            }),
        })
        .collect();
    let bit2 = WaveTransitions::from_vec(bit2_raw.clone());
    assert_eq!(bit2, bit2_raw);
    assert!(
        bit2.memory_bytes() < n * 7,
        "1-bit 2-state columnar storage should be < 7 B/transition (got {} B for {n})",
        bit2.memory_bytes()
    );
    let bit2_view = bit2.raw_view();
    assert_eq!(bit2_view.partition_point_time_le(25_000), 6);
    assert_eq!(bit2_view.partition_point_time_lt(25_000), 5);
    assert_eq!(bit2_view.bit_at(5, 0), Some(BitState::One));
    assert_eq!(bit2_view.bit_at(6, 0), Some(BitState::Zero));

    // 2. 1-bit four-state signal (0/1/X/Z packed 2 bits/transition).
    let bit4_raw: Vec<Transition> = (0..256)
        .map(|i| Transition {
            time_ps: (i as u64) * 100,
            value: SignalValueKind::Bit(match i % 4 {
                0 => BitState::Zero,
                1 => BitState::One,
                2 => BitState::X,
                _ => BitState::Z,
            }),
        })
        .collect();
    let bit4 = WaveTransitions::from_vec(bit4_raw.clone());
    assert_eq!(bit4, bit4_raw);
    let bit4_view = bit4.raw_view();
    assert_eq!(bit4_view.bit_at(2, 0), Some(BitState::X));
    assert_eq!(bit4_view.bit_at(3, 0), Some(BitState::Z));

    // 3. 8-bit, 16-bit, 32-bit, 64-bit, Real, and wide-span (> u32::MAX ps) AbsoluteU64 blocks.
    let u8_raw: Vec<Transition> = (0..n)
        .map(|i| Transition {
            time_ps: (i as u64) * 10_000,
            value: SignalValueKind::from_u64((i & 0xFF) as u64, 8),
        })
        .collect();
    let u8_series = WaveTransitions::from_vec(u8_raw.clone());
    assert_eq!(u8_series, u8_raw);
    assert!(
        u8_series.memory_bytes() < n * 8,
        "8-bit columnar storage should be < 8 B/transition (got {} B for {n})",
        u8_series.memory_bytes()
    );
    let u8_view = u8_series.raw_view();
    assert_eq!(u8_view.to_f64_at(255, false), Some(255.0));
    assert_eq!(u8_view.to_f64_at(255, true), Some(-1.0));
    assert_eq!(u8_view.bit_at(0b1010_0100, 2), Some(BitState::One));
    assert_eq!(u8_view.bit_at(0b1010_0100, 0), Some(BitState::Zero));

    let u16_raw: Vec<Transition> = (0..32)
        .map(|i| Transition {
            time_ps: (i as u64) * 1_000,
            value: SignalValueKind::from_u64((i as u64) * 513, 12),
        })
        .collect();
    assert_eq!(WaveTransitions::from_vec(u16_raw.clone()), u16_raw);

    let u32_raw: Vec<Transition> = (0..32)
        .map(|i| Transition {
            time_ps: (i as u64) * 1_000,
            value: SignalValueKind::from_u64(0x1234_0000 + i as u64, 32),
        })
        .collect();
    assert_eq!(WaveTransitions::from_vec(u32_raw.clone()), u32_raw);

    // Wide timestamp span (> u32::MAX ps in a single block) exercises AbsoluteU64 fallback.
    let wide_time_raw = vec![
        Transition {
            time_ps: 0,
            value: SignalValueKind::from_u64(0xDEAD_BEEF_CAFE_0001, 64),
        },
        Transition {
            time_ps: u64::from(u32::MAX) + 50_000,
            value: SignalValueKind::from_u64(0xDEAD_BEEF_CAFE_0002, 64),
        },
        Transition {
            time_ps: u64::from(u32::MAX) * 2 + 100_000,
            value: SignalValueKind::from_u64(0xDEAD_BEEF_CAFE_0003, 64),
        },
    ];
    let wide_time = WaveTransitions::from_vec(wide_time_raw.clone());
    assert_eq!(wide_time, wide_time_raw);
    let wide_time_view = wide_time.raw_view();
    assert_eq!(
        wide_time_view.partition_point_time_le(u64::from(u32::MAX) + 50_000),
        2
    );
    assert_eq!(
        wide_time_view.partition_point_time_lt(u64::from(u32::MAX) + 50_000),
        1
    );

    // Real column round-trip + to_f64_at.
    let real_raw = vec![
        Transition {
            time_ps: 0,
            value: SignalValueKind::Real(-1.25),
        },
        Transition {
            time_ps: 100,
            value: SignalValueKind::Real(3.5),
        },
    ];
    let real_series = WaveTransitions::from_vec(real_raw.clone());
    assert_eq!(real_series, real_raw);
    assert_eq!(real_series.raw_view().to_f64_at(1, false), Some(3.5));
}

#[test]
fn load_waveform_lazily_decodes_collapsed_submodules_on_demand() {
    let vcd = TempVcd::write(
        "lazy_submodules.vcd",
        "\
$timescale 1ns $end
$scope module top $end
  $var wire 1 ! clk $end
  $var wire 8 \" led [7:0] $end
  $var reg 8 # internal_cnt [7:0] $end
  $scope module sub_a $end
$var wire 8 $ alpha [7:0] $end
$var wire 8 % beta [7:0] $end
  $upscope $end
  $scope module sub_b $end
$var wire 8 & gamma [7:0] $end
  $upscope $end
$upscope $end
$enddefinitions $end
#0
0!
b00000000 \"
b00000001 #
b00010000 $
b00100000 %
b00110000 &
#5
1!
#10
0!
b00000001 \"
b00000010 #
b00010001 $
b00100001 %
#15
1!
#20
0!
#25
1!
#30
0!
",
    );
    let ports = vec![
        PortShape {
            lucid_name: "clk".to_owned(),
            sv_name: "clk".to_owned(),
            direction: "input".to_owned(),
            signed: false,
            bits: 1,
            layout: Layout::Bits,
        },
        PortShape {
            lucid_name: "led".to_owned(),
            sv_name: "led".to_owned(),
            direction: "output".to_owned(),
            signed: false,
            bits: 8,
            layout: Layout::Bits,
        },
    ];
    let wave = load_waveform(
        vcd.path(),
        &WaveformLoadOptions {
            style: ScopeStyle::Dut,
            target_module: Some("top"),
            ports: &ports,
            name_map: None,
            sim_time_ps_hint: 0,
        },
    )
    .unwrap();

    // Root ports are eagerly loaded and clock period is detected immediately.
    assert_eq!(wave.clock_period_ps, Some(10_000));
    let ports_group = wave.groups.iter().find(|g| g.id == "ports").unwrap();
    assert!(
        ports_group
            .signals
            .iter()
            .all(|s| s.transitions.is_loaded())
    );

    // Collapsed internal group and all submodule signals must stay unloaded (0 transition bytes).
    let internal_group = wave.groups.iter().find(|g| g.id == "internal").unwrap();
    let internal_cnt = &internal_group.signals[0];
    assert!(internal_cnt.transitions.is_lazy());
    assert!(!internal_cnt.transitions.is_loaded());
    assert_eq!(internal_cnt.transitions.memory_bytes(), 0);
    // Checking can_expand_bits() must not force lazy decoding.
    assert!(internal_cnt.can_expand_bits());
    assert!(!internal_cnt.transitions.is_loaded());

    let subs_group = wave.groups.iter().find(|g| g.id == "submodules").unwrap();
    let sub_a = &subs_group.subgroups[0];
    let sub_b = &subs_group.subgroups[1];
    let alpha = &sub_a.signals[0];
    let beta = &sub_a.signals[1];
    let gamma = &sub_b.signals[0];
    assert!(!alpha.transitions.is_loaded());
    assert!(!beta.transitions.is_loaded());
    assert!(!gamma.transitions.is_loaded());
    assert_eq!(alpha.transitions.memory_bytes(), 0);

    // Accessing `alpha` decodes ONLY `alpha`, leaving `beta`, `gamma`, and `internal_cnt` unloaded.
    assert_eq!(
        alpha.value_at(10_000),
        Some(SignalValueKind::from_u64(0x11, 8))
    );
    assert!(!alpha.is_static());
    assert!(alpha.transitions.is_loaded());
    assert!(alpha.transitions.memory_bytes() > 0);
    assert!(!beta.transitions.is_loaded());
    assert!(!gamma.transitions.is_loaded());
    assert!(!internal_cnt.transitions.is_loaded());

    // `gamma` only ever had 1 value -> lazy `is_static()` returns true on demand.
    assert!(gamma.is_static());
    assert!(gamma.transitions.is_loaded());
    assert_eq!(gamma.value_at(0), Some(SignalValueKind::from_u64(0x30, 8)));
}

#[test]
fn zero_copy_struct_and_array_slices_share_parent_without_duplicating_memory() {
    // 4,096 transitions on a 24-bit packed struct:
    // - `fast` (lsb 0, 8 bits): increments every transition
    // - `slow` (lsb 8, 8 bits): changes every 1,000 transitions
    // - `const_arr` (lsb 16, 2 x 4 bits): stays constant `[0xA, 0x5]`
    let n = 4_096usize;
    let raw: Vec<Transition> = (0..n)
        .map(|i| {
            let fast = (i & 0xFF) as u64;
            let slow = ((i / 1_000) & 0xFF) as u64;
            let arr = 0x5Au64; // [0]=0xA, [1]=0x5
            Transition {
                time_ps: (i as u64) * 10,
                value: SignalValueKind::from_u64(fast | (slow << 8) | (arr << 16), 24),
            }
        })
        .collect();
    let parent = WaveTransitions::from_vec(raw);
    assert!(parent.memory_bytes() > 0);

    let layout = Layout::Struct {
        members: vec![
            ("fast".to_owned(), 0, 8, false, Layout::Bits),
            ("slow".to_owned(), 8, 8, false, Layout::Bits),
            (
                "const_arr".to_owned(),
                16,
                8,
                false,
                Layout::Array {
                    len: 2,
                    stride: 4,
                    elem: Box::new(Layout::Bits),
                },
            ),
        ],
    };
    let children = expand_layout_children(
        "ports/pkt",
        "top.pkt",
        "pkt",
        &layout,
        0,
        24,
        false,
        SignalRole::Output,
        &parent,
    );
    assert_eq!(children.len(), 3);
    let fast = &children[0];
    let slow = &children[1];
    let arr = &children[2];
    let arr0 = &arr.children[0];
    let arr1 = &arr.children[1];

    // Every direct and nested child must own 0 transition bytes (100% shared with parent).
    for child in [fast, slow, arr, arr0, arr1] {
        assert!(child.transitions.is_slice());
        assert_eq!(child.transitions.memory_bytes(), 0);
    }

    // Exact values, staticness, deduplicated iteration, and edge navigation.
    assert!(!fast.is_static());
    assert!(!slow.is_static());
    assert!(arr.is_static());
    assert!(arr0.is_static());
    assert!(arr1.is_static());
    assert_eq!(
        arr0.value_at(25_000),
        Some(SignalValueKind::from_u64(0xA, 4))
    );
    assert_eq!(
        arr1.value_at(25_000),
        Some(SignalValueKind::from_u64(0x5, 4))
    );
    assert_eq!(arr0.transitions.iter().count(), 1);
    assert_eq!(slow.transitions.iter().count(), 5); // changes at 0, 1000, 2000, 3000, 4000
    assert_eq!(slow.next_edge(0), Some(10_000));
    assert_eq!(slow.next_edge(10_000), Some(20_000));
    assert_eq!(slow.prev_edge(15_000), Some(10_000));
    assert_eq!(slow.prev_edge(10_000), Some(0));

    // Hierarchical summaries on constant slice ranges are exact in O(1).
    let slow_mid = slow
        .transitions
        .raw_view()
        .summarize_index_range(1_000, 2_000)
        .unwrap();
    assert_eq!(slow_mid.bits_or(), 1);
    assert_eq!(slow_mid.bits_and(), 1);
    assert_eq!(slow_mid.numeric_range(false), Some((1.0, 1.0)));
}

#[test]
fn packed_two_bit_wide_and_four_state_storage_slashes_memory_and_round_trips() {
    // SignalValueKind stays compact (24 bytes, down from 32 bytes).
    assert_eq!(std::mem::size_of::<SignalValueKind>(), 24);

    // <=64-bit 4-state PackedBits stays completely inline (0 heap bytes).
    let inline_64 = PackedBits::from_bit_str(&format!("10xz{}", "01xz".repeat(15)));
    assert_eq!(inline_64.width(), 64);
    assert_eq!(inline_64.heap_bytes(), 0);
    assert!(inline_64.has_x());
    assert!(inline_64.has_z());
    assert!(!inline_64.is_all_z());
    assert!(!inline_64.is_two_state());
    assert_eq!(inline_64.bit_at(0), BitState::Z);
    assert_eq!(inline_64.bit_at(1), BitState::X);
    assert_eq!(inline_64.bit_at(2), BitState::One);
    assert_eq!(inline_64.bit_at(3), BitState::Zero);
    assert_eq!(inline_64.bit_at(63), BitState::One);
    assert_eq!(inline_64.bit_at(64), BitState::Zero);

    // Partial-byte all-Z checks (width not a multiple of 4).
    let all_z_5 = PackedBits::from_bit_str("zzzzz");
    assert!(all_z_5.is_all_z());
    assert!(all_z_5.has_z());
    assert!(!all_z_5.has_x());
    assert_eq!(
        SignalValueKind::Bits(all_z_5).format(ValueRadix::Hex, false),
        "0xZZ"
    );

    // >64-bit 128-bit PackedBits uses exact 32 heap bytes (2 bits/bit vs 128 B ASCII).
    let wide_2state_str = format!("1010{}1101", "0".repeat(120));
    let wide_2state = PackedBits::from_bit_str(&wide_2state_str);
    assert_eq!(wide_2state.width(), 128);
    assert_eq!(wide_2state.heap_bytes(), 32);
    assert!(wide_2state.is_two_state());
    assert!(!wide_2state.has_x());
    assert!(!wide_2state.has_z());
    assert_eq!(wide_2state.to_u64(), None);
    assert_eq!(wide_2state.to_bit_string(), wide_2state_str);
    let wide_val = SignalValueKind::Bits(wide_2state);
    assert_eq!(
        wide_val.format(ValueRadix::Hex, false),
        "0xA000000000000000000000000000000D"
    );
    assert_eq!(
        wide_val.format(ValueRadix::Binary, false),
        format!("0b{wide_2state_str}")
    );
    assert!(wide_val.matches_query(
        &parse_value_query("0xA000000000000000000000000000000D", None).unwrap(),
        false
    ));

    // 128-bit 4-state columnar block: 4,096 transitions must stay < 40 B/transition
    // (4 B delta time + 32 B packed 2-bit data + ~1.3 B summaries vs 168 B/transition before).
    let n = 4_096usize;
    let mut wide_transitions = Vec::with_capacity(n);
    for i in 0..n {
        let pat = match i % 4 {
            0 => format!("1010{}0011", "0".repeat(120)),
            1 => format!("xxxx{}zzzz", "10".repeat(60)),
            2 => format!("0101{}1100", "1".repeat(120)),
            _ => "z".repeat(128),
        };
        wide_transitions.push(Transition {
            time_ps: (i as u64) * 1_000,
            value: SignalValueKind::bits(&pat),
        });
    }
    let wide_series = WaveTransitions::from_vec(wide_transitions);
    let wide_bpt = wide_series.memory_bytes() as f64 / n as f64;
    assert!(
        wide_bpt < 40.0,
        "128-bit 4-state bus should be < 40 B/transition (was {wide_bpt:.2})"
    );
    let wide_view = wide_series.raw_view();
    assert_eq!(
        wide_view
            .value_at(0)
            .unwrap()
            .format(ValueRadix::Hex, false),
        "0xA0000000000000000000000000000003"
    );
    assert!(wide_view.value_at(1).unwrap().has_x());
    assert!(wide_view.value_at(1).unwrap().has_z());
    assert!(wide_view.value_at(3).unwrap().is_all_z());
    assert_eq!(wide_view.bit_at(1, 0), Some(BitState::Z));
    assert_eq!(wide_view.bit_at(1, 127), Some(BitState::X));

    // Zero-copy slice of a 128-bit Packed4State series extracts exact lower and upper halves.
    let low_slice = wide_series.slice_bits(128, 0, 8);
    let high_slice = wide_series.slice_bits(128, 120, 8);
    assert_eq!(low_slice.memory_bytes(), 0);
    let low_view = low_slice.raw_view();
    let high_view = high_slice.raw_view();
    assert_eq!(
        low_view.value_at(0),
        Some(SignalValueKind::from_u64(0x03, 8))
    );
    assert_eq!(
        high_view.value_at(0),
        Some(SignalValueKind::from_u64(0xA0, 8))
    );
    assert_eq!(
        high_view.value_at(1),
        Some(SignalValueKind::bits("xxxx1010"))
    );
    assert!(low_view.value_at(3).unwrap().is_all_z());

    // 8-bit mixed 2-state + 4-state block packs into Packed4State at 2 B/transition
    // (< 9 B/transition total vs 48 B/transition before) and decodes 2-state entries as U64.
    let mut mixed_8 = Vec::with_capacity(n);
    for i in 0..n {
        let value = if i % 256 == 0 {
            SignalValueKind::bits("0000xxxx")
        } else {
            SignalValueKind::from_u64((i & 0xFF) as u64, 8)
        };
        mixed_8.push(Transition {
            time_ps: (i as u64) * 500,
            value,
        });
    }
    let mixed_series = WaveTransitions::from_vec(mixed_8);
    let mixed_bpt = mixed_series.memory_bytes() as f64 / n as f64;
    assert!(
        mixed_bpt < 9.0,
        "8-bit mixed 4-state bus should be < 9 B/transition (was {mixed_bpt:.2})"
    );
    let mixed_view = mixed_series.raw_view();
    assert_eq!(
        mixed_view.value_at(0),
        Some(SignalValueKind::bits("0000xxxx"))
    );
    assert_eq!(
        mixed_view.value_at(5),
        Some(SignalValueKind::U64 { value: 5, width: 8 })
    );
    assert_eq!(mixed_view.to_f64_at(0, false), None);
    assert_eq!(mixed_view.to_f64_at(255, true), Some(-1.0));
    assert_eq!(mixed_view.to_f64_at(255, false), Some(255.0));

    // Direct VCD decoding of wide (>64-bit) 2-state and 4-state signals via wellen.
    let vcd = r#"$timescale 1ns $end
$scope module TOP $end
$scope module wide_dut $end
$var wire 128 ! wide_bus $end
$var wire 8 " state_bus $end
$upscope $end
$upscope $end
$enddefinitions $end
#0
bxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx !
bxxxx0101 "
#10
b10100000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000001101 !
b10100101 "
#20
bzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz !
bzzzzzzzz "
"#;
    let file = TempVcd::write("wide_4state.vcd", vcd);
    let wf = load_waveform(
        file.path(),
        &WaveformLoadOptions {
            style: ScopeStyle::Dut,
            target_module: Some("wide_dut"),
            ports: &[],
            name_map: None,
            sim_time_ps_hint: 0,
        },
    )
    .unwrap();
    let wide_sig = wf
        .groups
        .iter()
        .flat_map(|g| g.signals.iter())
        .find(|s| s.name == "wide_bus")
        .unwrap();
    let state_sig = wf
        .groups
        .iter()
        .flat_map(|g| g.signals.iter())
        .find(|s| s.name == "state_bus")
        .unwrap();
    assert!(wide_sig.value_at(0).unwrap().has_x());
    assert_eq!(
        wide_sig
            .value_at(10_000)
            .unwrap()
            .format(ValueRadix::Hex, false),
        "0xA000000000000000000000000000000D"
    );
    assert!(wide_sig.value_at(20_000).unwrap().is_all_z());
    assert_eq!(
        state_sig
            .value_at(0)
            .unwrap()
            .format(ValueRadix::Hex, false),
        "0xX5"
    );
    assert_eq!(
        state_sig.value_at(10_000),
        Some(SignalValueKind::U64 {
            value: 0xA5,
            width: 8
        })
    );
    assert!(state_sig.value_at(20_000).unwrap().is_all_z());
}

#[test]
fn bit_slice_wide_and_four_state_summaries_never_miss_pulses_or_xz() {
    // 128-bit parent with 1,000 transitions where upper slice [120..128) pulses at index 1
    // and goes X at index 3 (both between old stride samples).
    let mut transitions = Vec::with_capacity(1_000);
    for i in 0..1_000usize {
        let hi = match i {
            1 => "11111111", // 255 pulse at index 1
            3 => "xxxx0000", // X glitch at index 3
            _ => "00000001", // steady 1 everywhere else
        };
        let lo = format!("{:08b}", (i & 0xFF) as u8);
        let full = format!("{hi}{}{lo}", "0".repeat(112));
        transitions.push(Transition {
            time_ps: (i as u64) * 10,
            value: SignalValueKind::bits(&full),
        });
    }
    let parent = WaveTransitions::from_vec(transitions);
    let hi_slice = parent.slice_bits(128, 120, 8);

    // Must never falsely mark toggling/X slice as static.
    assert!(!hi_slice.is_static_series());
    let range = hi_slice.raw_view().summarize_index_range(0, 1_000).unwrap();
    assert!(range.has_x());
    assert!(range.has_invalid_numeric());
    assert!(!range.has_exact_u64_bits());
    assert_eq!(range.numeric_range(false), Some((1.0, 255.0)));

    let global = hi_slice.global_summary().unwrap();
    assert!(global.has_x());
    assert_eq!(global.numeric_range(false), Some((1.0, 255.0)));

    // >4,096 transitions on a 4-state parent with a single pulse at index 1:
    // global_summary() and is_static_series() stay exact, while bounded summarize_index_range
    // must never falsely claim has_exact_u64_bits == true or hide parent has_x/has_z.
    let big_n = 5_000usize;
    let mut big_4state = Vec::with_capacity(big_n);
    for i in 0..big_n {
        let value = match i {
            1 => SignalValueKind::bits("01010000"), // upper nibble pulses to 0x5
            2 => SignalValueKind::bits("0000xxxx"), // lower nibble goes X
            _ => SignalValueKind::from_u64((i & 0x0F) as u64, 8),
        };
        big_4state.push(Transition {
            time_ps: (i as u64) * 10,
            value,
        });
    }
    let big_parent = WaveTransitions::from_vec(big_4state);
    let upper_nibble = big_parent.slice_bits(8, 4, 4);
    assert!(!upper_nibble.is_static_series());
    let big_global = upper_nibble.global_summary().unwrap();
    assert_eq!(big_global.numeric_range(false), Some((0.0, 5.0)));
    assert!(!big_global.has_x());
    let big_range = upper_nibble
        .raw_view()
        .summarize_index_range(0, big_n)
        .unwrap();
    assert!(!big_range.has_exact_u64_bits());
    assert!(big_range.has_x());
    assert!(big_range.has_invalid_numeric());
}

#[test]
fn bit_at_out_of_bounds_parity_and_non_nibble_wide_packed_bits() {
    // bit_at parity across U8, U16, U32, U64, Packed4State, Generic, and BitSliceTrack:
    // multi-bit vectors read BitState::Zero at bit_pos >= width, matching SignalValueKind::bit_at.
    let u8_series = WaveTransitions::from_vec(vec![Transition {
        time_ps: 0,
        value: SignalValueKind::from_u64(0xA5, 8),
    }]);
    let packed_series = WaveTransitions::from_vec(vec![
        Transition {
            time_ps: 0,
            value: SignalValueKind::from_u64(0xA5, 8),
        },
        Transition {
            time_ps: 10,
            value: SignalValueKind::bits("1010xxxx"),
        },
    ]);
    let generic_series = WaveTransitions::from_vec(vec![
        Transition {
            time_ps: 0,
            value: SignalValueKind::from_u64(0xA5, 8),
        },
        Transition {
            time_ps: 10,
            value: SignalValueKind::Text("MIXED".into()),
        },
    ]);
    let slice_4 = u8_series.slice_bits(8, 0, 4);
    let slice_1 = u8_series.slice_bits(8, 0, 1);

    assert_eq!(u8_series.raw_view().bit_at(0, 10), Some(BitState::Zero));
    assert_eq!(packed_series.raw_view().bit_at(0, 10), Some(BitState::Zero));
    assert_eq!(
        generic_series.raw_view().bit_at(0, 10),
        Some(BitState::Zero)
    );
    assert_eq!(slice_4.raw_view().bit_at(0, 10), Some(BitState::Zero));
    // 1-bit slices match SignalValueKind::Bit::bit_at (None for bit_pos > 0).
    assert_eq!(slice_1.raw_view().bit_at(0, 0), Some(BitState::One));
    assert_eq!(slice_1.raw_view().bit_at(0, 1), None);
    // slice_signal_value on 1-bit value with lsb > 0 yields Zero.
    assert_eq!(
        slice_signal_value(&SignalValueKind::Bit(BitState::One), 4, 1, 1),
        SignalValueKind::Bit(BitState::Zero)
    );

    // Non-multiple-of-4 >64-bit widths (65-bit and 70-bit).
    let u65_str = format!("1{}1", "0".repeat(63)); // 2^64 + 1
    let u65 = SignalValueKind::bits(&u65_str);
    assert_eq!(u65.to_u64(), None);
    assert_eq!(u65.format(ValueRadix::Hex, false), "0x10000000000000001");
    assert_eq!(
        u65.format(ValueRadix::UnsignedDec, false),
        "18446744073709551617"
    );
    assert!(u65.matches_query(
        &parse_value_query("18446744073709551617", None).unwrap(),
        false
    ));

    let s70_neg1 = SignalValueKind::bits(&"1".repeat(70)); // -1 in 70-bit two's complement
    assert_eq!(s70_neg1.format(ValueRadix::SignedDec, true), "-1");
    assert_eq!(s70_neg1.to_f64(true), Some(-1.0));
    assert!(s70_neg1.matches_query(&parse_value_query("-1", None).unwrap(), true));

    let s70_neg5 = SignalValueKind::bits(&format!("{}1011", "1".repeat(66))); // -5
    assert_eq!(s70_neg5.format(ValueRadix::SignedDec, true), "-5");
    assert_eq!(s70_neg5.to_f64(true), Some(-5.0));
    assert!(s70_neg5.matches_query(&parse_value_query("-5", None).unwrap(), true));
}

#[test]
fn lazy_internal_clock_detection_and_background_batch_preload() {
    let mut vcd = String::from(
        "$timescale 1ns $end\n\
         $scope module dut $end\n\
         $var wire 8 ! data $end\n\
         $var wire 1 \" osc_out $end\n\
         $var wire 1 # sub_data $end\n\
         $scope module u_sub $end\n\
         $var wire 1 $ sub_clk $end\n\
         $upscope $end\n\
         $upscope $end\n\
         $enddefinitions $end\n",
    );
    for step in 0..14u64 {
        let t = step * 5;
        let bit = step & 1;
        let sub_data = usize::from(step == 7);
        vcd.push_str(&format!(
            "#{t}\nb{:08b} !\n{bit}\"\n{sub_data}#\n{bit}$\n",
            step & 0xFF
        ));
    }

    let temp = TempVcd::write("lazy_clock_batch.vcd", &vcd);
    let ports = vec![PortShape {
        lucid_name: "data".to_owned(),
        sv_name: "data".to_owned(),
        direction: "output".to_owned(),
        signed: false,
        bits: 8,
        layout: Layout::Bits,
    }];
    let wf = load_waveform(
        temp.path(),
        &WaveformLoadOptions {
            style: ScopeStyle::Dut,
            target_module: Some("dut"),
            ports: &ports,
            name_map: None,
            sim_time_ps_hint: 0,
        },
    )
    .expect("load VCD");

    let internal = wf
        .groups
        .iter()
        .find(|g| g.id == "internal")
        .expect("internal group");
    let osc_out = internal
        .signals
        .iter()
        .find(|s| s.name == "osc_out")
        .expect("osc_out signal");
    let sub_data = internal
        .signals
        .iter()
        .find(|s| s.name == "sub_data")
        .expect("sub_data signal");
    let sub_group = wf
        .groups
        .iter()
        .find(|g| g.id == "submodules")
        .expect("submodules group");
    let sub_clk = sub_group.subgroups[0]
        .signals
        .iter()
        .find(|s| s.name == "sub_clk")
        .expect("sub_clk signal");

    // `osc_out` and `sub_data` remain lazy (note: `sub_clk` may have been promoted by
    // fallback clock promotion since `ports` has no 1-bit clock).
    assert!(osc_out.transitions.is_lazy());
    assert!(!osc_out.is_loaded());
    assert!(!osc_out.is_clock_without_loading());
    assert_eq!(osc_out.is_static_if_loaded(), None);
    assert_eq!(osc_out.value_at_if_loaded(0), None);
    assert_eq!(osc_out.numeric_range_if_loaded(), None);
    assert!(!sub_data.is_loaded());

    // Claim background loads atomically (second claim returns false while in-flight).
    assert!(osc_out.transitions.try_claim_background_load());
    assert!(!osc_out.transitions.try_claim_background_load());
    assert!(osc_out.transitions.is_loading());
    assert!(sub_data.transitions.try_claim_background_load());

    let loaded_count = WaveTransitions::preload_many(&[
        osc_out.transitions.clone(),
        sub_data.transitions.clone(),
        sub_clk.transitions.clone(),
    ]);
    assert!(loaded_count >= 2);
    assert!(osc_out.is_loaded());
    assert!(!osc_out.transitions.is_loading());
    assert!(osc_out.is_clock());
    assert!(osc_out.is_clock_without_loading());
    assert_eq!(osc_out.role(), SignalRole::Clock);
    assert_eq!(osc_out.role_without_loading(), SignalRole::Clock);

    assert!(sub_data.is_loaded());
    assert!(!sub_data.is_clock());
    assert!(!sub_data.is_clock_without_loading());
    assert_eq!(sub_data.role(), SignalRole::Internal);
    assert_eq!(sub_data.is_static_if_loaded(), Some(false));
    assert!(sub_clk.is_clock());
}

#[test]
fn transitions_key_and_identity_distinguish_slices_and_load_state() {
    let parent = WaveTransitions::from_vec(vec![
        Transition {
            time_ps: 0,
            value: SignalValueKind::from_u64(0x1234, 16),
        },
        Transition {
            time_ps: 10,
            value: SignalValueKind::from_u64(0x5678, 16),
        },
    ]);
    let lo = parent.slice_bits(16, 0, 8);
    let hi = parent.slice_bits(16, 8, 8);
    let nested_hi = hi.slice_bits(8, 4, 4);

    // Sibling slices and parent must have distinct cache keys and identity matches.
    assert_ne!(parent.cache_key(), lo.cache_key());
    assert_ne!(parent.cache_key(), hi.cache_key());
    assert_ne!(lo.cache_key(), hi.cache_key());
    assert_ne!(hi.cache_key(), nested_hi.cache_key());

    let lo_id = lo.identity_id();
    assert!(lo_id.matches(&lo));
    assert!(!lo_id.matches(&hi));
    assert!(!lo_id.matches(&parent));
    assert!(!lo_id.matches(&nested_hi));

    // Nested slice exceeding inner slice width must clamp to empty (not bleed into parent bits).
    let oob = lo.slice_bits(16, 4, 8);
    assert!(oob.is_empty());

    // Lazy unloaded vs loaded keys and identity handles must differ so caches invalidate on load.
    let vcd = "$timescale 1ns $end\n\
               $scope module dut $end\n\
               $var wire 1 ! clk $end\n\
               $var wire 8 \" internal_bus $end\n\
               $upscope $end\n\
               $enddefinitions $end\n\
               #0\n0!\nb00000001 \"\n\
               #5\n1!\nb00000010 \"\n\
               #10\n0!\n#15\n1!\n#20\n0!\n";
    let temp = TempVcd::write("lazy_key_transition.vcd", vcd);
    let ports = vec![PortShape {
        lucid_name: "clk".to_owned(),
        sv_name: "clk".to_owned(),
        direction: "input".to_owned(),
        signed: false,
        bits: 1,
        layout: Layout::Bits,
    }];
    let wf = load_waveform(
        temp.path(),
        &WaveformLoadOptions {
            style: ScopeStyle::Dut,
            target_module: Some("dut"),
            ports: &ports,
            name_map: None,
            sim_time_ps_hint: 0,
        },
    )
    .expect("load VCD");

    let lazy_sig = &wf
        .groups
        .iter()
        .find(|g| g.id == "internal")
        .unwrap()
        .signals[0];
    assert!(!lazy_sig.is_loaded());
    let key_unloaded = lazy_sig.transitions.cache_key();
    let id_unloaded = lazy_sig.transitions.identity_id();
    assert!(id_unloaded.matches(&lazy_sig.transitions));
    assert!(
        !lazy_sig.is_loaded(),
        "cache_key/identity_id must not force load"
    );

    // Materialize via preload_many and confirm unloaded identity no longer matches.
    assert_eq!(
        WaveTransitions::preload_many(std::slice::from_ref(&lazy_sig.transitions)),
        1
    );
    assert!(lazy_sig.is_loaded());
    assert_ne!(lazy_sig.transitions.cache_key(), key_unloaded);
    assert!(!id_unloaded.matches(&lazy_sig.transitions));
    let id_loaded = lazy_sig.transitions.identity_id();
    assert!(id_loaded.matches(&lazy_sig.transitions));
}

#[test]
fn bit2_and_bit4_signed_to_f64_matches_signal_value_kind() {
    let bit2 = WaveTransitions::from_vec(vec![
        Transition {
            time_ps: 0,
            value: SignalValueKind::Bit(BitState::Zero),
        },
        Transition {
            time_ps: 10,
            value: SignalValueKind::Bit(BitState::One),
        },
    ]);
    let bit2_view = bit2.raw_view();
    assert_eq!(bit2_view.to_f64_at(0, false), Some(0.0));
    assert_eq!(bit2_view.to_f64_at(0, true), Some(0.0));
    assert_eq!(bit2_view.to_f64_at(1, false), Some(1.0));
    assert_eq!(bit2_view.to_f64_at(1, true), Some(-1.0));
    assert_eq!(
        bit2.global_summary().unwrap().numeric_range(true),
        Some((-1.0, 0.0))
    );

    let bit4 = WaveTransitions::from_vec(vec![
        Transition {
            time_ps: 0,
            value: SignalValueKind::Bit(BitState::Zero),
        },
        Transition {
            time_ps: 10,
            value: SignalValueKind::Bit(BitState::One),
        },
        Transition {
            time_ps: 20,
            value: SignalValueKind::Bit(BitState::X),
        },
        Transition {
            time_ps: 30,
            value: SignalValueKind::Bit(BitState::Z),
        },
    ]);
    let bit4_view = bit4.raw_view();
    assert_eq!(bit4_view.to_f64_at(0, true), Some(0.0));
    assert_eq!(bit4_view.to_f64_at(1, false), Some(1.0));
    assert_eq!(bit4_view.to_f64_at(1, true), Some(-1.0));
    assert_eq!(bit4_view.to_f64_at(2, true), None);
    assert_eq!(bit4_view.to_f64_at(3, false), None);
    assert_eq!(
        bit4.global_summary().unwrap().numeric_range(true),
        Some((-1.0, 0.0))
    );
}

#[test]
fn packed_bits_zero_alloc_to_f64_wide_parity_and_overflow() {
    let cases: &[(&str, f64, f64)] = &[
        // 65-bit: 2^64 + 1 (positive signed and unsigned)
        (
            "010000000000000000000000000000000000000000000000000000000000000001",
            (1u128 << 64) as f64,
            (1u128 << 64) as f64,
        ),
        // 65-bit: -2^64 (MSB=1, all zeros below)
        (
            "10000000000000000000000000000000000000000000000000000000000000000",
            (1u128 << 64) as f64,
            -((1u128 << 64) as f64),
        ),
        // 65-bit: -1
        (
            "11111111111111111111111111111111111111111111111111111111111111111",
            ((1u128 << 65) - 1) as f64,
            -1.0,
        ),
    ];
    for &(bits, expected_u, expected_s) in cases {
        let val = SignalValueKind::bits(bits);
        assert_eq!(val.to_f64(false), Some(expected_u), "unsigned {bits}");
        assert_eq!(val.to_f64(true), Some(expected_s), "signed {bits}");
        let series = WaveTransitions::from_vec(vec![Transition {
            time_ps: 0,
            value: val,
        }]);
        let view = series.raw_view();
        assert_eq!(view.to_f64_at(0, false), Some(expected_u));
        assert_eq!(view.to_f64_at(0, true), Some(expected_s));
    }

    // 100-bit exact parity against BigInt/BigUint.
    let s100_neg_max = format!("1{}", "0".repeat(99)); // -2^99
    let v_neg_max = SignalValueKind::bits(&s100_neg_max);
    assert_eq!(v_neg_max.to_f64(true), Some(-2.0_f64.powi(99)));
    assert_eq!(v_neg_max.to_f64(false), Some(2.0_f64.powi(99)));

    let s100_neg_small = format!("{}0101", "1".repeat(96)); // -11
    let v_neg_small = SignalValueKind::bits(&s100_neg_small);
    assert_eq!(v_neg_small.to_f64(true), Some(-11.0));

    // >1024-bit overflow returns INFINITY / NEG_INFINITY without panic.
    let huge_pos = SignalValueKind::bits(&format!("01{}", "0".repeat(2046))); // 2^2046
    assert_eq!(huge_pos.to_f64(false), Some(f64::INFINITY));
    assert_eq!(huge_pos.to_f64(true), Some(f64::INFINITY));
    let huge_neg = SignalValueKind::bits(&format!("1{}", "0".repeat(2047))); // -2^2047
    assert_eq!(huge_neg.to_f64(false), Some(f64::INFINITY));
    assert_eq!(huge_neg.to_f64(true), Some(f64::NEG_INFINITY));
    let huge_neg_one = SignalValueKind::bits(&"1".repeat(2048)); // -1 in 2048-bit two's complement
    assert_eq!(huge_neg_one.to_f64(true), Some(-1.0));
    assert_eq!(huge_neg_one.to_f64(false), Some(f64::INFINITY));

    // Contains X/Z -> None.
    let huge_x = SignalValueKind::bits(&format!("{}x{}", "0".repeat(100), "1".repeat(20)));
    assert_eq!(huge_x.to_f64(false), None);
    assert_eq!(huge_x.to_f64(true), None);
}

#[test]
fn streaming_same_timestamp_at_block_boundary_and_overlay_split() {
    let specs = vec![HardwareSignalSpec {
        name: "cnt".to_owned(),
        full_path: "top.cnt".to_owned(),
        lsb: 0,
        width: 16,
        signed: false,
        default_radix: ValueRadix::UnsignedDec,
    }];
    let mut builder = StreamingWaveformBuilder::new(specs.clone(), 10_000, 16_384);
    let mut raw_samples: Vec<(u64, Vec<u32>)> = Vec::new();

    // Fill exactly TRANSITION_BLOCK_SIZE (1,024) transitions.
    for c in 0..(TRANSITION_BLOCK_SIZE as u64) {
        let val = (c + 1) as u32;
        builder.push_sample(c, &[val]);
        raw_samples.push((c, vec![val]));
    }
    // Same-timestamp settled-delta overwrite at the exact block boundary (index 1,023).
    let boundary_cycle = (TRANSITION_BLOCK_SIZE - 1) as u64;
    builder.push_sample(boundary_cycle, &[0xBEEF]);
    raw_samples.push((boundary_cycle, vec![0xBEEF]));
    // Then revert that same timestamp back to the preceding transition's value!
    let prev_val = boundary_cycle as u32; // value at boundary_cycle - 1
    builder.push_sample(boundary_cycle, &[prev_val]);
    raw_samples.push((boundary_cycle, vec![prev_val]));
    // And advance to the next strictly later cycle.
    builder.push_sample(boundary_cycle + 1, &[0xCAFE]);
    raw_samples.push((boundary_cycle + 1, vec![0xCAFE]));

    let snap = builder.snapshot(&[], None, Vec::new());
    let sample_slices: Vec<(u64, &[u32])> = raw_samples
        .iter()
        .map(|(c, w)| (*c, w.as_slice()))
        .collect();
    let batch = LoadedWaveform::from_hardware_capture(&specs, &sample_slices, 10_000, None, vec![]);

    let snap_tr = &snap.groups[0].signals[0].transitions;
    let batch_tr = &batch.groups[0].signals[0].transitions;
    assert_eq!(snap_tr, batch_tr);
    let snap_view = snap_tr.raw_view();
    // Verify strictly increasing timestamps (no duplicate timestamp straddling a block boundary).
    for i in 1..snap_view.len() {
        assert!(
            snap_view.time_at(i).unwrap() > snap_view.time_at(i - 1).unwrap(),
            "duplicate or non-monotonic timestamp at index {i}"
        );
    }

    // Verify pending_tail overlay splitting when combined_tail > TRANSITION_BLOCK_SIZE.
    let mut pending_storage: Vec<(u64, [u32; 1])> = Vec::new();
    for k in 0..(TRANSITION_BLOCK_SIZE as u64 + 25) {
        let cycle = boundary_cycle + 2 + k;
        pending_storage.push((cycle, [(0x1000 + k) as u32]));
    }
    let pending_slices: Vec<(u64, &[u32])> = pending_storage
        .iter()
        .map(|(c, w)| (*c, w.as_slice()))
        .collect();
    let snap_overlay = builder.snapshot(&pending_slices, None, Vec::new());
    let overlay_tr = &snap_overlay.groups[0].signals[0].transitions;
    let overlay_view = overlay_tr.raw_view();
    assert_eq!(
        overlay_view.len(),
        snap_view.len() + TRANSITION_BLOCK_SIZE + 25
    );
    let last_t = overlay_view.time_at(overlay_view.len() - 1).unwrap();
    assert_eq!(
        overlay_view.partition_point_time_le(last_t),
        overlay_view.len()
    );
}

#[test]
fn slice_and_bit_edge_navigation_skips_multi_block_constant_spans() {
    let n = 70_000usize; // > 2 super-blocks (2 * 32,768)
    let mut transitions = Vec::with_capacity(n);
    for i in 0..n {
        let lo = (i & 0xFF) as u64;
        let hi = if i < 500 {
            0x01u64
        } else if i < 68_000 {
            0x02u64
        } else {
            0x12u64 // bit 12 (bit 4 of hi) flips at index 68_000
        };
        transitions.push(Transition {
            time_ps: (i as u64) * 10,
            value: SignalValueKind::from_u64((hi << 8) | lo, 16),
        });
    }
    let parent_tr = WaveTransitions::from_vec(transitions);
    let parent_sig = make_signal("bus", 16, false, false, parent_tr.clone());
    let hi_sig = make_signal("bus_hi", 8, false, false, parent_tr.slice_bits(16, 8, 8));

    // Real edges of `bus_hi`: t = 0, 5_000, 680_000.
    assert_eq!(hi_sig.prev_edge(0), None);
    assert_eq!(hi_sig.prev_edge(1), Some(0));
    assert_eq!(hi_sig.prev_edge(5_000), Some(0));
    assert_eq!(hi_sig.prev_edge(5_001), Some(5_000));
    assert_eq!(hi_sig.prev_edge(400_000), Some(5_000));
    assert_eq!(hi_sig.prev_edge(680_000), Some(5_000));
    assert_eq!(hi_sig.prev_edge(680_010), Some(680_000));
    assert_eq!(hi_sig.prev_edge(999_999), Some(680_000));

    assert_eq!(hi_sig.next_edge(0), Some(5_000));
    assert_eq!(hi_sig.next_edge(4_990), Some(5_000));
    assert_eq!(hi_sig.next_edge(5_000), Some(680_000));
    assert_eq!(hi_sig.next_edge(350_000), Some(680_000));
    assert_eq!(hi_sig.next_edge(680_000), None);

    // Bit 12 of `parent_sig` (and bit 4 of `hi_sig`): edges only at t = 0 and t = 680_000.
    assert_eq!(parent_sig.prev_bit_edge(680_000, 12), Some(0));
    assert_eq!(parent_sig.prev_bit_edge(680_010, 12), Some(680_000));
    assert_eq!(parent_sig.next_bit_edge(0, 12), Some(680_000));
    assert_eq!(parent_sig.next_bit_edge(680_000, 12), None);
    assert_eq!(hi_sig.prev_bit_edge(680_000, 4), Some(0));
    assert_eq!(hi_sig.next_bit_edge(0, 4), Some(680_000));

    // Constant-block skipping in BitSliceTrack::summarize_range gives exact min/max even across 70k items.
    let summary = hi_sig
        .transitions
        .raw_view()
        .summarize_index_range(0, n)
        .unwrap();
    assert_eq!(
        summary.numeric_range(false),
        Some((0x01 as f64, 0x12 as f64))
    );
}

#[test]
fn partition_point_time_from_and_unaligned_super_block_summaries() {
    let n = 40_000usize; // > 1 super-block (32,768)
    let mut transitions = Vec::with_capacity(n);
    let mut t = 100u64;
    for i in 0..n {
        let gap = ((i as u64 * 17) % 53) + 5;
        if i > 0 {
            t += gap;
        }
        let val = ((i as u64 * 131) ^ (i as u64 >> 3)) & 0xFFFF;
        transitions.push(Transition {
            time_ps: t,
            value: SignalValueKind::from_u64(val, 16),
        });
    }
    let series = WaveTransitions::from_vec(transitions.clone());
    let view = series.raw_view();

    // Verify partition_point_time_from across block boundaries for both inclusive & exclusive.
    for start in [0usize, 37, 1023, 1024, 2048, 32_767, 32_768, 39_999] {
        for probe_idx in [
            start,
            (start + 10).min(n - 1),
            (start + 1500).min(n - 1),
            n - 1,
        ] {
            let probe_t = transitions[probe_idx].time_ps;
            for inclusive in [false, true] {
                let got = view.partition_point_time_from(start, probe_t, inclusive);
                let expected = start
                    + transitions[start..].partition_point(|tr| {
                        if inclusive {
                            tr.time_ps <= probe_t
                        } else {
                            tr.time_ps < probe_t
                        }
                    });
                assert_eq!(
                    got, expected,
                    "start={start} probe_t={probe_t} inclusive={inclusive}"
                );
            }
        }
    }

    // Verify unaligned multi-block & super-block range summaries against brute force.
    for (s, e) in [(17, 38_911), (1_023, 33_793), (63, 2_100), (32_700, 39_999)] {
        let got = view.summarize_index_range(s, e).unwrap();
        let mut expected =
            TransitionRangeSummary::from_parts(transitions[s].time_ps, &transitions[s].value);
        for tr in &transitions[s + 1..e] {
            expected.merge_parts(tr.time_ps, &tr.value);
        }
        assert_eq!(
            got.start_time_ps(),
            expected.start_time_ps(),
            "range {s}..{e}"
        );
        assert_eq!(got.end_time_ps(), expected.end_time_ps(), "range {s}..{e}");
        assert_eq!(
            got.numeric_range(false),
            expected.numeric_range(false),
            "range {s}..{e}"
        );
        assert_eq!(
            got.numeric_range(true),
            expected.numeric_range(true),
            "range {s}..{e}"
        );
        assert_eq!(got.bits_or(), expected.bits_or(), "range {s}..{e}");
        assert_eq!(got.bits_and(), expected.bits_and(), "range {s}..{e}");
        assert_eq!(got.max_gap_ps(), expected.max_gap_ps(), "range {s}..{e}");
    }
}

#[test]
fn bit_slice_slow_cached_is_static_large_summary_and_deduped_preload_many() {
    // 1. B4 slow path: parent contains an X in upper nibble (disabling `has_exact_u64_bits`),
    // while lower nibble stays constant 0xA (`is_static() == true`) and middle nibble toggles (`false`).
    let mut transitions = Vec::with_capacity(5_000);
    for i in 0..5_000u64 {
        let mut s = String::from("0000");
        // Upper nibble [11:8]: X at transition 0 so parent is 4-state (`has_exact_u64_bits == false`).
        if i == 0 {
            s = "xxxx".to_owned();
        }
        // Middle nibble [7:4]: constant 0 for first 3 blocks (0..3072), then ramps in block 3..4.
        let mid = if i < 3_072 {
            0u8
        } else {
            ((i - 3_072) & 0xF) as u8
        };
        // Lower nibble [3:0]: always 0xA (static).
        let full = format!("{s}{mid:04b}1010");
        transitions.push(Transition {
            time_ps: i * 10,
            value: SignalValueKind::from_bit_str(&full, 12),
        });
    }
    let parent = WaveTransitions::from_vec(transitions);
    assert!(!parent.global_summary().unwrap().has_exact_u64_bits());

    let static_slice = parent.slice_bits(12, 0, 4);
    let toggling_slice = parent.slice_bits(12, 4, 4);
    assert!(static_slice.is_static_series());
    assert!(static_slice.is_static_series()); // cached hit
    assert!(!toggling_slice.is_static_series());
    assert!(!toggling_slice.is_static_series()); // cached hit

    // 2. B9: Large slice summary (>4096 transitions) with mixed constant and changing blocks.
    let summary = toggling_slice
        .raw_view()
        .summarize_index_range(0, 5_000)
        .unwrap();
    assert_eq!(summary.start_time_ps(), 0);
    assert_eq!(summary.end_time_ps(), 49_990);
    assert!(summary.has_numeric());
    let (min_u, max_u) = summary.numeric_range(false).unwrap();
    assert_eq!(min_u, 0.0);
    assert!(
        (1.0..=15.0).contains(&max_u),
        "mixed constant/changing slice summary must observe non-zero peak (got {max_u})"
    );

    // 3. Duplicate parent + sibling slice handles passed to `preload_many` load once cleanly.
    let vcd = concat!(
        "$timescale 1ns $end\n",
        "$scope module TOP $end\n",
        "$scope module dut $end\n",
        "$var wire 1 ! clk $end\n",
        "$var wire 8 \" secret $end\n",
        "$upscope $end\n",
        "$upscope $end\n",
        "$enddefinitions $end\n",
        "#0\n0!\nb00010010 \"\n",
        "#10\n1!\nb00110100 \"\n",
    );
    let temp = TempVcd::write("dedup_preload_many", vcd);
    let ports = vec![PortShape {
        lucid_name: "clk".to_owned(),
        sv_name: "clk".to_owned(),
        direction: "input".to_owned(),
        signed: false,
        bits: 1,
        layout: Layout::Bits,
    }];
    let wave = load_waveform(
        &temp.path,
        &WaveformLoadOptions {
            style: ScopeStyle::Dut,
            target_module: Some("dut"),
            ports: &ports,
            name_map: None,
            sim_time_ps_hint: 0,
        },
    )
    .unwrap();
    let secret = &wave
        .groups
        .iter()
        .find(|g| g.id == "internal")
        .unwrap()
        .signals[0];
    assert!(!secret.is_loaded());
    let lo = secret.transitions.slice_bits(8, 0, 4);
    let hi = secret.transitions.slice_bits(8, 4, 4);
    let loaded =
        WaveTransitions::preload_many(&[secret.transitions.clone(), lo.clone(), hi.clone()]);
    assert_eq!(loaded, 1);
    assert!(secret.is_loaded());
    assert!(lo.is_loaded());
    assert!(hi.is_loaded());
    assert_eq!(
        lo.raw_view().value_at(1),
        Some(SignalValueKind::from_u64(0x4, 4))
    );
    assert_eq!(
        hi.raw_view().value_at(1),
        Some(SignalValueKind::from_u64(0x3, 4))
    );
}

#[test]
fn raw_view_vs_logical_transition_count_and_last_on_bit_slices() {
    // Parent changes 4 times:
    // t=0:   hi=0x1, lo=0x0
    // t=10:  hi=0x1, lo=0x1 (only lo changes)
    // t=20:  hi=0x2, lo=0x1 (only hi changes)
    // t=30:  hi=0x2, lo=0x2 (trailing sibling-only change for hi)
    let parent = WaveTransitions::from_vec(vec![
        Transition {
            time_ps: 0,
            value: SignalValueKind::from_u64(0x10, 8),
        },
        Transition {
            time_ps: 10,
            value: SignalValueKind::from_u64(0x11, 8),
        },
        Transition {
            time_ps: 20,
            value: SignalValueKind::from_u64(0x21, 8),
        },
        Transition {
            time_ps: 30,
            value: SignalValueKind::from_u64(0x22, 8),
        },
    ]);

    let hi = parent.slice_bits(8, 4, 4);
    let const_bit = parent.slice_bits(8, 7, 1); // always 0

    // Raw view exposes parent-indexed samples (4 entries, last parent sample at t=30).
    let hi_raw = hi.raw_view();
    assert!(hi_raw.is_slice());
    assert_eq!(hi_raw.len(), 4);
    assert_eq!(hi_raw.last().map(|tr| tr.time_ps), Some(30));

    // Logical WaveTransitions API deduplicates sibling-only changes:
    // hi changed at t=0 (0x1) and t=20 (0x2); trailing parent event at t=30 is skipped.
    assert_eq!(hi.transition_count(), 2);
    assert_eq!(
        hi.first(),
        Some(Transition {
            time_ps: 0,
            value: SignalValueKind::from_u64(0x1, 4),
        })
    );
    assert_eq!(
        hi.last(),
        Some(Transition {
            time_ps: 20,
            value: SignalValueKind::from_u64(0x2, 4),
        })
    );

    // Static slice has raw len == 4, logical transition_count == 1, and last() == first().
    assert_eq!(const_bit.raw_view().len(), 4);
    assert_eq!(const_bit.transition_count(), 1);
    assert_eq!(const_bit.first(), const_bit.last());
    assert_eq!(
        const_bit.last(),
        Some(Transition {
            time_ps: 0,
            value: SignalValueKind::Bit(BitState::Zero),
        })
    );
}

#[test]
fn signal_value_kind_smart_constructors_canonicalize_u64_vs_bits() {
    // 1-bit constructors produce Bit.
    assert_eq!(
        SignalValueKind::bits("1"),
        SignalValueKind::Bit(BitState::One)
    );
    assert!(matches!(
        SignalValueKind::bits("x"),
        SignalValueKind::Bit(BitState::X)
    ));
    assert!(matches!(
        SignalValueKind::from_bit_str("0", 1),
        SignalValueKind::Bit(BitState::Zero)
    ));
    assert!(matches!(
        SignalValueKind::from_packed_bits(PackedBits::from_bit_str("z")),
        SignalValueKind::Bit(BitState::Z)
    ));

    // 2..=64-bit 2-state values canonicalize to U64.
    assert!(matches!(
        SignalValueKind::bits("1010"),
        SignalValueKind::U64 {
            value: 0b1010,
            width: 4
        }
    ));
    assert!(matches!(
        SignalValueKind::from_bit_str("101", 8),
        SignalValueKind::U64 {
            value: 0b101,
            width: 8
        }
    ));
    assert!(matches!(
        SignalValueKind::from_packed_bits(PackedBits::from_bit_str("11110000")),
        SignalValueKind::U64 {
            value: 0xF0,
            width: 8
        }
    ));
    assert!(matches!(
        SignalValueKind::from_u64(1, 1),
        SignalValueKind::Bit(BitState::One)
    ));

    // 4-state, >64-bit, and empty bit strings stay Bits.
    assert!(matches!(
        SignalValueKind::bits("10x0"),
        SignalValueKind::Bits(_)
    ));
    assert!(matches!(
        SignalValueKind::from_packed_bits(PackedBits::from_bit_str("10z0")),
        SignalValueKind::Bits(_)
    ));
    let wide65 = format!("1{}", "0".repeat(64));
    assert!(matches!(
        SignalValueKind::bits(&wide65),
        SignalValueKind::Bits(_)
    ));
    assert!(matches!(
        SignalValueKind::bits(""),
        SignalValueKind::Bits(_)
    ));
}

#[test]
fn transition_range_summary_accessors_report_exact_bounds_and_flags() {
    let constant = WaveTransitions::from_vec(vec![
        Transition {
            time_ps: 100,
            value: SignalValueKind::from_u64(0x5A, 8),
        },
        Transition {
            time_ps: 250,
            value: SignalValueKind::from_u64(0x5A, 8),
        },
    ]);
    let const_sum = constant.global_summary().unwrap();
    assert_eq!(const_sum.start_time_ps(), 100);
    assert_eq!(const_sum.end_time_ps(), 250);
    assert_eq!(const_sum.max_gap_ps(), 150);
    assert_eq!(const_sum.bits_or(), 0x5A);
    assert_eq!(const_sum.bits_and(), 0x5A);
    assert!(const_sum.has_exact_u64_bits());
    assert!(const_sum.is_constant_u64());
    assert!(const_sum.has_numeric());
    assert!(!const_sum.has_x());
    assert!(!const_sum.has_z());
    assert!(!const_sum.has_invalid_numeric());

    let mixed = WaveTransitions::from_vec(vec![
        Transition {
            time_ps: 0,
            value: SignalValueKind::from_u64(0x0F, 8),
        },
        Transition {
            time_ps: 50,
            value: SignalValueKind::bits("0000zzzz"),
        },
        Transition {
            time_ps: 200,
            value: SignalValueKind::bits("xxxx0000"),
        },
    ]);
    let mixed_sum = mixed.global_summary().unwrap();
    assert_eq!(mixed_sum.start_time_ps(), 0);
    assert_eq!(mixed_sum.end_time_ps(), 200);
    assert_eq!(mixed_sum.max_gap_ps(), 150);
    assert!(!mixed_sum.has_exact_u64_bits());
    assert!(!mixed_sum.is_constant_u64());
    assert!(mixed_sum.has_numeric());
    assert!(mixed_sum.has_x());
    assert!(mixed_sum.has_z());
    assert!(mixed_sum.has_invalid_numeric());
}

#[test]
fn sv_testbench_splits_dut_ports_and_propagates_signed_default_radix() {
    let vcd = TempVcd::write(
        "sv_tb_ports_signed.vcd",
        "\
$timescale 1ns $end
$scope module tb $end
$var wire 1 ! clk $end
$var integer 32 @ loop_i $end
$scope module u_dut $end
$var wire 1 ! clk $end
$var wire 8 # din $end
$var wire 8 $ dout $end
$var reg 8 % acc_signed $end
$upscope $end
$upscope $end
$enddefinitions $end
#0
0!
b00000000000000000000000000000000 @
b11111100 #
b00000010 $
b11111011 %
#10
1!
#20
0!
",
    );

    let name_map = NameMap {
        modules: Vec::new(),
        sv_modules: vec![lucid_sv::ModuleName {
            lucid_module: "u_dut".to_owned(),
            lucid_file: "source/dut.sv".to_owned(),
            sv_module: "u_dut".to_owned(),
            sv_file: "source/dut.sv".to_owned(),
            signals: vec![SignalName {
                lucid_name: "acc_signed".to_owned(),
                sv_name: "acc_signed".to_owned(),
                kind: "Logic".to_owned(),
                start: 0,
                end: 10,
                shape: None,
                dims: vec![8],
                signed: true,
            }],
            instances: Vec::new(),
            timing_constraints: Vec::new(),
        }],
    };

    let ports = vec![
        PortShape {
            lucid_name: "clk".to_owned(),
            sv_name: "clk".to_owned(),
            direction: "input".to_owned(),
            signed: false,
            bits: 1,
            layout: Layout::Bits,
        },
        PortShape {
            lucid_name: "din".to_owned(),
            sv_name: "din".to_owned(),
            direction: "input".to_owned(),
            signed: true,
            bits: 8,
            layout: Layout::Bits,
        },
        PortShape {
            lucid_name: "dout".to_owned(),
            sv_name: "dout".to_owned(),
            direction: "output".to_owned(),
            signed: false,
            bits: 8,
            layout: Layout::Bits,
        },
    ];

    let wave = load_waveform(
        vcd.path(),
        &WaveformLoadOptions {
            style: ScopeStyle::Testbench,
            target_module: Some("tb"),
            ports: &ports,
            name_map: Some(&name_map),
            sim_time_ps_hint: 0,
        },
    )
    .expect("load SV testbench VCD");

    // Testbench-level `integer` variable defaults to SignedDec.
    let tb_group = wave.groups.iter().find(|g| g.id == "top").unwrap();
    let loop_i = tb_group
        .signals
        .iter()
        .find(|s| s.name == "loop_i")
        .unwrap();
    assert!(loop_i.signed);
    assert_eq!(loop_i.default_radix, ValueRadix::SignedDec);

    // Matched DUT child scope is expanded and split into `Ports` and `Internal`.
    let dut_group = wave.groups.iter().find(|g| g.id == "sub/u_dut").unwrap();
    assert!(dut_group.default_expanded);
    let ports_sub = dut_group
        .subgroups
        .iter()
        .find(|g| g.id == "sub/u_dut/ports")
        .expect("Ports subgroup");
    assert!(ports_sub.default_expanded);
    let din = ports_sub.signals.iter().find(|s| s.name == "din").unwrap();
    assert_eq!(din.role, SignalRole::Input);
    assert!(din.signed);
    assert_eq!(din.default_radix, ValueRadix::SignedDec);
    let dout = ports_sub.signals.iter().find(|s| s.name == "dout").unwrap();
    assert_eq!(dout.role, SignalRole::Output);
    assert!(!dout.signed);

    let internal_sub = dut_group
        .subgroups
        .iter()
        .find(|g| g.id == "sub/u_dut/internal")
        .expect("Internal subgroup");
    let acc = internal_sub
        .signals
        .iter()
        .find(|s| s.name == "acc_signed")
        .unwrap();
    assert!(acc.signed);
    assert_eq!(acc.default_radix, ValueRadix::SignedDec);
}

#[test]
fn sv_testbench_preserves_parameterized_dut_port_width_without_truncation() {
    let vcd = TempVcd::write(
        "sv_tb_param_override.vcd",
        "\
$timescale 1ns $end
$scope module tb $end
$scope module dut $end
$var wire 1 ! clk $end
$var wire 16 # wide_in $end
$var wire 16 $ pkt_out $end
$upscope $end
$upscope $end
$enddefinitions $end
#0
0!
b1010101011001100 #
b1111000010100101 $
#10
1!
",
    );

    // Default-parameter PortShapes report 8 bits (e.g., W=8), while the testbench
    // instantiated the DUT with W=16 so the VCD has 16-bit signals.
    let default_ports = vec![
        PortShape {
            lucid_name: "clk".to_owned(),
            sv_name: "clk".to_owned(),
            direction: "input".to_owned(),
            signed: false,
            bits: 1,
            layout: Layout::Bits,
        },
        PortShape {
            lucid_name: "wide_in".to_owned(),
            sv_name: "wide_in".to_owned(),
            direction: "input".to_owned(),
            signed: true,
            bits: 8,
            layout: Layout::Bits,
        },
        PortShape {
            lucid_name: "pkt_out".to_owned(),
            sv_name: "pkt_out".to_owned(),
            direction: "output".to_owned(),
            signed: false,
            bits: 8,
            layout: Layout::Struct {
                members: vec![
                    ("hi".to_owned(), 4, 4, false, Layout::Bits),
                    ("lo".to_owned(), 0, 4, false, Layout::Bits),
                ],
            },
        },
    ];

    let wave = load_waveform(
        vcd.path(),
        &WaveformLoadOptions {
            style: ScopeStyle::Testbench,
            target_module: Some("tb"),
            ports: &default_ports,
            name_map: None,
            sim_time_ps_hint: 0,
        },
    )
    .expect("load parameterized SV testbench VCD");

    let dut_group = wave.groups.iter().find(|g| g.id == "sub/dut").unwrap();
    let ports_sub = dut_group
        .subgroups
        .iter()
        .find(|g| g.id == "sub/dut/ports")
        .unwrap();

    let wide_in = ports_sub
        .signals
        .iter()
        .find(|s| s.name == "wide_in")
        .unwrap();
    assert_eq!(wide_in.bits, 16);
    assert_eq!(wide_in.role, SignalRole::Input);
    assert!(wide_in.signed);
    assert_eq!(wide_in.default_radix, ValueRadix::SignedDec);
    assert_eq!(
        wide_in.value_at(0),
        Some(SignalValueKind::bits("1010101011001100"))
    );

    let pkt_out = ports_sub
        .signals
        .iter()
        .find(|s| s.name == "pkt_out")
        .unwrap();
    assert_eq!(pkt_out.bits, 16);
    assert_eq!(pkt_out.role, SignalRole::Output);
    // Layout children must be skipped when actual width differs from default layout width.
    assert!(pkt_out.children.is_empty());
    assert_eq!(
        pkt_out.value_at(0),
        Some(SignalValueKind::bits("1111000010100101"))
    );
}
