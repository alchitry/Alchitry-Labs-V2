//! Host driver, Protocol v2 wire definitions, word-oriented transport trait,
//! and sparse/streaming sample decoders for the Alchitry in-chip hardware
//! debugger (`Debug/dbg_*`).

pub mod decoder;
pub mod protocol;
pub mod transport;

pub use decoder::{
    DEFAULT_MAX_SPARSE_TRANSITIONS, DecodedCapture, DecodedOverflowGap, DecodedSample,
    StreamingCaptureDecoder, compute_compactor_routing, decode_capture_sparse,
    encode_compactor_config, pow2_pack_params,
};
pub use protocol::{
    BYTE_TOK_FULL, BYTE_TOK_KEYFRAME, BYTE_TOK_KEYFRAME_PREV, BYTE_TOK_PAD, BYTE_TOK_TRIG,
    CAP_DECIMATION, CAP_FLEX_BYTE, CAP_FLEX_POW2, CAP_HOLDOFF, CAP_INLINE_TRIG, CAP_PRETRIGGER,
    CAP_RLE_BYTE_STREAM, CAP_RLE_DELTA, CAP_RLE_WORD, CAP_STREAMING, CTRL_ARM, CTRL_FORCE_TRIGGER,
    CTRL_RLE_ENABLE, CTRL_STOP, CTRL_STREAM_MODE, CaptureState, CoreInfo, CoreStatus, MAGIC_VER,
    MICRO_FRAME_BYTES, MicroFrame, PROTOCOL_VERSION, REG_CAPS, REG_CTRL, REG_DECIM_CFG,
    REG_DROPPED_TOTAL, REG_GAP_DELTA, REG_GAP_INFO, REG_GAP_LEN, REG_GEOMETRY, REG_MAGIC_VER,
    REG_PACK_CFG, REG_RAM_INFO, REG_SAMPLE_CNT_HI, REG_SAMPLE_CNT_LO, REG_SCHEMA_HI, REG_SCHEMA_LO,
    REG_STATUS, REG_TRIG_CFG, REG_TRIG_POS_LO, REG_WRITE_PTR, RawGapRecord, SLOTS_PER_FRAME,
    STREAM_SYNC_BYTE, TriggerRule, WORD_RLE_TRIG_MARKER, encode_basic_trigger_rules,
    pack_byte_aligned_bits, parse_micro_frames,
};
pub use transport::{
    DEFAULT_DEBUG_TCK_HZ, DebugClient, DebugTransport, JtagDebugTransport, MAX_JTAG_BURST_FRAMES,
    StreamBurst,
};

#[cfg(test)]
mod tests {
    use super::*;

    fn status_done(wrapped: bool, wptr: u16, sample_count: u64, trig_pos: u32) -> CoreStatus {
        CoreStatus {
            state: CaptureState::Done,
            wrapped,
            overflow_seen: false,
            has_data: true,
            write_ptr: wptr,
            sample_count,
            trigger_pos: trig_pos,
            dropped_cycles: 0,
        }
    }

    fn info_for(
        probe_width: u16,
        capture_width: u16,
        ram_width: u8,
        ram_depth: u16,
        page_words: u8,
        capabilities: u32,
    ) -> CoreInfo {
        CoreInfo {
            protocol_version: PROTOCOL_VERSION,
            schema_hash: 0x1234_5678_9ABC_DEF0,
            probe_width,
            capture_width,
            trigger_width: probe_width,
            ram_width,
            ram_depth,
            page_words,
            capabilities,
        }
    }

    #[test]
    fn byte_aligned_config_packs_trigger_and_compactor_daisy_chain_cleanly() {
        // 4 signals x 3 bits = 12 bits -> 2 bytes; compactor for W=4 has 2*4 - 3 = 5 bits -> 1 byte
        let rules = [
            TriggerRule::Low,     // 001 -> bits [2:0]
            TriggerRule::High,    // 010 -> bits [5:3]
            TriggerRule::Rising,  // 011 -> bits [8:6]
            TriggerRule::AnyEdge, // 101 -> bits [11:9]
        ];
        let mask = [false, true, false, true];
        let bytes = encode_compactor_config(&rules, &mask, 4).unwrap();
        assert_eq!(bytes.len(), 3); // 2 trig bytes + 1 comp byte

        // Simulate hardware byte-wide right-shift daisy chain: host -> comp[8] -> trig[16]
        let mut comp_reg: u8 = 0;
        let mut trig_reg: u16 = 0;
        for byte in bytes {
            let comp_out = comp_reg;
            comp_reg = byte;
            trig_reg = (u16::from(comp_out) << 8) | (trig_reg >> 8);
        }

        assert_eq!(trig_reg & 0x7, u16::from(TriggerRule::Low.code()));
        assert_eq!((trig_reg >> 3) & 0x7, u16::from(TriggerRule::High.code()));
        assert_eq!((trig_reg >> 6) & 0x7, u16::from(TriggerRule::Rising.code()));
        assert_eq!(
            (trig_reg >> 9) & 0x7,
            u16::from(TriggerRule::AnyEdge.code())
        );

        let expected_comp = compute_compactor_routing(&mask, 4).unwrap();
        for (i, &bit) in expected_comp.iter().enumerate() {
            assert_eq!(((comp_reg >> i) & 1) != 0, bit);
        }
    }

    #[test]
    fn micro_frame_parser_extracts_sparse_and_full_slots() {
        let mut frame = [0u8; MICRO_FRAME_BYTES];
        frame[0] = STREAM_SYNC_BYTE;
        frame[1..5].copy_from_slice(&0x1122_3344u32.to_le_bytes());
        frame[21..25].copy_from_slice(&0x5566_7788u32.to_le_bytes());
        frame[57..61].copy_from_slice(&0x99AA_BBCCu32.to_le_bytes());
        let mask: u16 = (1 << 0) | (1 << 5) | (1 << 14);
        frame[61..63].copy_from_slice(&mask.to_le_bytes());
        frame[63] = (0x3 << 4) | 0x7;

        let parsed = parse_micro_frames(&frame).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].words, vec![0x1122_3344, 0x5566_7788, 0x99AA_BBCC]);
        assert_eq!(parsed[0].valid_mask, mask);
        assert_eq!(parsed[0].flags, 0x3);
        assert_eq!(parsed[0].seq, 0x7);
    }

    #[test]
    fn decode_raw_fixed_handles_multiword_and_circular_wrap_with_trigger() {
        let info = info_for(40, 40, 40, 4, 0, CAP_STREAMING | CAP_PRETRIGGER);
        let status = status_done(true, 2, 100, 98);
        let raw = vec![
            0x0000_0001,
            0xFFFF_FF12,
            0x0000_0002,
            0x0000_0034,
            0x0000_0003,
            0x0000_0056,
            0x0000_0004,
            0x0000_0078,
        ];
        let mask = vec![true; 40];
        let decoded = decode_capture_sparse(&info, &mask, &raw, &status).unwrap();
        assert_eq!(decoded.samples.len(), 4);
        assert_eq!(decoded.samples[0].cycle, 96);
        assert_eq!(decoded.samples[0].words, vec![0x0000_0001, 0x0000_0012]);
        assert_eq!(decoded.trigger_index, Some(2));
        assert_eq!(decoded.samples[2].cycle, 98);
        assert_eq!(decoded.samples[2].slice_u64(32, 8), 0x56);
    }

    #[test]
    fn decode_word_rle_with_pow2_lanes_and_inline_trigger_marker() {
        // PROBE_WIDTH=16, 2 bits enabled (bits 2 and 9) -> k_pow2=2 -> 8 samples per 16b word
        let info = info_for(
            16,
            16,
            24,
            256,
            0,
            CAP_FLEX_POW2 | CAP_RLE_WORD | CAP_INLINE_TRIG | CAP_STREAMING | CAP_PRETRIGGER,
        );
        let mut mask = vec![false; 16];
        mask[2] = true;
        mask[9] = true;
        let status = status_done(true, 4, 48, 0);

        // Leading orphan RLE_LONG ignored; Word A (8 samples) + RLE_LONG(2) -> 24 samples,
        // then TRIG_MARKER + Word B -> trigger lands at cycle 24! Then RLE_LONG(2) -> total 48.
        let stream = vec![
            0x8000_0005,          // orphan RLE_LONG ignored
            0x0000_5555,          // Word A (bit2=1, bit9=0 across all 8 lanes)
            0x8000_0002,          // repeat A 2x (cycles 8..24)
            WORD_RLE_TRIG_MARKER, // inline trigger marker!
            0x0000_AAAA,          // Word B (bit2=0, bit9=1 across all 8 lanes) -> cycle 24
            0x8000_0002,          // repeat B 2x (cycles 32..48)
        ];

        let decoded = decode_capture_sparse(&info, &mask, &stream, &status).unwrap();
        assert_eq!(decoded.captured_cycle_count(), 48);
        let ti = decoded
            .trigger_index
            .expect("expected inline trigger_index");
        assert_eq!(decoded.samples[ti].cycle, 24);
        assert!(!decoded.samples[ti].bit(2));
        assert!(decoded.samples[ti].bit(9));
        assert!(decoded.samples[0].bit(2));
        assert!(!decoded.samples[0].bit(9));
    }

    #[test]
    fn decode_paged_byte_stream_with_delta_rle_keyframe_prev_nop_and_inline_trig() {
        // 32-bit capture (4 bytes), Byte-Exact with 24 active bits (3 bytes -> mask_bytes=0)
        // Wait: num_bytes = 4 -> mask_bytes = 0 (inline 4-bit mask in 0xC* byte).
        let info = info_for(
            32,
            32,
            64, // 8 bytes/BRAM word
            32,
            16, // 16 words/page = 128 bytes/page
            CAP_FLEX_BYTE
                | CAP_RLE_BYTE_STREAM
                | CAP_RLE_DELTA
                | CAP_INLINE_TRIG
                | CAP_STREAMING
                | CAP_PRETRIGGER,
        );
        let mut mask = vec![false; 32];
        for m in &mut mask[0..24] {
            *m = true;
        }

        // Build 1 page of byte tokens:
        //   0xE0, 0x11, 0x22, 0x33  -> cycle 0: 0x332211
        //   0x04                    -> Short RLE (5 repeats -> cycles 1..=5: 0x332211)
        //   0xE1, 0xC1, 0xAA        -> Trig + Delta(mask=0b0001, byte0=0xAA) -> cycle 6: 0x3322AA (TRIGGER!)
        //   0x81, 0x00, 0x00, 0x00  -> Long RLE (run_m1=1 -> 2 repeats -> cycles 7..=8: 0x3322AA)
        //   0xFF, 0xFF              -> NOP padding
        //   0xD0, 0x44, 0x55, 0x66  -> cycle 9: 0x665544
        let mut page = vec![
            BYTE_TOK_KEYFRAME,
            0x11,
            0x22,
            0x33,
            0x04,
            BYTE_TOK_TRIG,
            0xC1,
            0xAA,
            0x81,
            0x00,
            0x00,
            0x00,
            BYTE_TOK_PAD,
            BYTE_TOK_PAD,
            BYTE_TOK_FULL,
            0x44,
            0x55,
            0x66,
        ];
        // Pad to 8-byte BRAM word boundary with 0xFF
        while !page.len().is_multiple_of(8) {
            page.push(BYTE_TOK_PAD);
        }
        let words: Vec<u32> = page
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes)
            .collect();
        let status = status_done(false, (page.len() / 8) as u16, 10, 0);

        let decoded = decode_capture_sparse(&info, &mask, &words, &status).unwrap();
        assert_eq!(decoded.captured_cycle_count(), 10);
        assert_eq!(decoded.samples[0].cycle, 0);
        assert_eq!(decoded.samples[0].slice_u64(0, 24), 0x332211);
        let ti = decoded.trigger_index.expect("expected 0xE1 trigger_index");
        assert_eq!(decoded.samples[ti].cycle, 6);
        assert_eq!(decoded.samples[ti].slice_u64(0, 24), 0x3322AA);
        assert_eq!(decoded.samples.last().unwrap().cycle, 9);
        assert_eq!(decoded.samples.last().unwrap().slice_u64(0, 24), 0x665544);

        // Verify incremental StreamingCaptureDecoder matches word-by-word!
        let mut sdec = StreamingCaptureDecoder::new(&info, &mask, 1000).unwrap();
        for &w in &words {
            sdec.push_words(&[w]);
        }
        let snap = sdec.snapshot(&status);
        assert_eq!(snap.samples, decoded.samples);
        assert_eq!(snap.trigger_index, decoded.trigger_index);
    }

    #[test]
    fn decode_keyframe_prev_restores_baseline_without_emitting_cycle() {
        let info = info_for(
            16,
            16,
            32,
            32,
            16,
            CAP_RLE_BYTE_STREAM | CAP_RLE_DELTA | CAP_STREAMING | CAP_PRETRIGGER,
        );
        let mask = vec![true; 16];
        // Page starts with KEYFRAME_PREV (0xE2, 0x34, 0x12) + Short RLE (2 repeats -> cycles 0..=1 = 0x1234)
        // + Full (0xD0, 0x78, 0x56) -> cycle 2 = 0x5678.
        let mut bytes = vec![
            BYTE_TOK_KEYFRAME_PREV,
            0x34,
            0x12,
            0x01, // 2 repeats of 0x1234
            BYTE_TOK_FULL,
            0x78,
            0x56,
            BYTE_TOK_PAD,
        ];
        while !bytes.len().is_multiple_of(4) {
            bytes.push(BYTE_TOK_PAD);
        }
        let words: Vec<u32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes)
            .collect();
        let status = status_done(false, 2, 3, 0);
        let decoded = decode_capture_sparse(&info, &mask, &words, &status).unwrap();
        // Wait: KEYFRAME_PREV alone sets prev_samples without pushing to buf; RLE advance_repeat
        // on empty buf only works if a sample was pushed! Let's check that behavior!
        // When KEYFRAME_PREV starts a page after circular wrap, buf may be empty on the FIRST
        // page of a wrapped capture — let's make sure RLE after KEYFRAME_PREV emits the sample!
        assert_eq!(decoded.captured_cycle_count(), 3);
        assert_eq!(decoded.samples[0].slice_u64(0, 16), 0x1234);
        assert_eq!(decoded.samples.last().unwrap().slice_u64(0, 16), 0x5678);
    }

    #[test]
    fn decode_raw_byte_exact_aligns_across_circular_wrap_with_non_divisor_active_bytes() {
        // 32b probe, 24b active (3 bytes/sample) packed into 32b (4 bytes/entry) BRAM words.
        // Write 5 words (20 bytes = 6 full 3B samples + 2B partial):
        //   S0=[01,02,03], S1=[04,05,06], S2=[07,08,09], S3=[0A,0B,0C], S4=[0D,0E,0F], S5=[10,11,12], S6_lo=[13,14]
        // Circular RAM_DEPTH=4 wrapped -> oldest entry is Word 1 (bytes 4..7 = [05,06,07,08]).
        // first_entry = 5 - 4 = 1 -> rem = (1*4)%3 = 1 -> skip_bytes = 2 -> starts cleanly at S2=[07,08,09]!
        let info = info_for(
            32,
            32,
            32,
            4,
            0,
            CAP_FLEX_BYTE | CAP_STREAMING | CAP_PRETRIGGER,
        );
        let mut mask = vec![false; 32];
        for m in &mut mask[0..24] {
            *m = true;
        }
        let all_bytes: Vec<u8> = (1u8..=20u8).collect();
        let all_words: Vec<u32> = all_bytes
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes)
            .collect();
        // Retained window in BRAM after wrap: words [1, 2, 3, 4]
        let retained = &all_words[1..5];
        let status = status_done(true, 1, 5, 2);

        let decoded = decode_capture_sparse(&info, &mask, retained, &status).unwrap();
        // Available bytes after skipping 2: 16 - 2 = 14 -> 4 full 3-byte samples (S2, S3, S4, S5)!
        assert_eq!(decoded.samples.len(), 4);
        assert_eq!(decoded.samples[0].slice_u64(0, 24), 0x090807);
        assert_eq!(decoded.samples[1].slice_u64(0, 24), 0x0C0B0A);
        assert_eq!(decoded.samples[2].slice_u64(0, 24), 0x0F0E0D);
        assert_eq!(decoded.samples[3].slice_u64(0, 24), 0x121110);
    }

    #[test]
    fn butterfly_compactor_routing_is_collision_free_for_arbitrary_masks() {
        for (w, indices) in [
            (16usize, vec![1usize, 3, 7, 14, 15]),
            (16, vec![0, 15]),
            (16, (0..16).collect()),
            (64, vec![2, 5, 17, 31, 32, 47, 62, 63]),
            (64, (0..64).step_by(3).collect()),
        ] {
            let mut mask = vec![false; w];
            for &i in &indices {
                mask[i] = true;
            }
            let routing = compute_compactor_routing(&mask, w).unwrap();

            let mut wires: Vec<Option<usize>> = (0..w).map(|i| mask[i].then_some(i)).collect();
            let stages = (usize::BITS - (w - 1).leading_zeros()) as usize;
            let mut cursor = 0usize;
            for s in 0..stages {
                let stride = 1usize << s;
                let mux_count = w - stride;
                let sel = &routing[cursor..cursor + mux_count];
                cursor += mux_count;

                let mut next = wires.clone();
                for i in 0..mux_count {
                    next[i] = if sel[i] { wires[i + stride] } else { wires[i] };
                }
                wires = next;
            }
            assert_eq!(cursor, routing.len());
            let compacted: Vec<usize> = wires[..indices.len()]
                .iter()
                .map(|v| v.expect("expected active bit at compacted position"))
                .collect();
            assert_eq!(compacted, indices);
        }
    }

    #[test]
    fn byte_stream_decoder_resyncs_on_corrupt_delta_header_and_mask() {
        // 48-bit capture (num_bytes = 6, mask_bytes = 1):
        //   - valid delta header byte must be 0xC0 and mask bits [7:6] must be 0.
        let info = info_for(
            48,
            48,
            64,
            32,
            16,
            CAP_RLE_BYTE_STREAM | CAP_RLE_DELTA | CAP_STREAMING | CAP_PRETRIGGER,
        );
        let mask = vec![true; 48];
        let mut sdec = StreamingCaptureDecoder::new(&info, &mask, 1000).unwrap();

        let mut bytes = vec![
            0xC5, // invalid non-0xC0 delta header for mask_bytes == 1 (1B discard)
            BYTE_TOK_KEYFRAME,
            0x66,
            0x55,
            0x44,
            0x33,
            0x22,
            0x11,
            0xC0,
            0xFF, // out-of-range mask bits 6..7 -> 0xC0 discarded, 0xFF is NOP pad
            BYTE_TOK_KEYFRAME,
            0xAA,
            0xBB,
            0xCC,
            0xDD,
            0xEE,
            0x01,
        ];
        while !bytes.len().is_multiple_of(4) {
            bytes.push(BYTE_TOK_PAD);
        }
        let words: Vec<u32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes)
            .collect();
        sdec.push_words(&words);
        let snap = sdec.snapshot(&status_done(false, 4, 2, 0));
        assert_eq!(snap.samples.len(), 2);
        assert_eq!(snap.samples[0].slice_u64(0, 48), 0x1122_3344_5566);
        assert_eq!(snap.samples[1].slice_u64(0, 48), 0x01EE_DDCC_BBAA);
    }

    #[test]
    fn streaming_decoder_aligns_resumed_samples_across_raw_pow2_word_rle_and_byte_delta_gaps() {
        // 1. (PowerOfTwo, Off): 4 samples/word (k=2 in CW=8), gap lands MID-WORD at sample index 2!
        let info_p2 = info_for(8, 8, 8, 64, 0, CAP_FLEX_POW2 | CAP_STREAMING);
        let mut mask_p2 = vec![false; 8];
        mask_p2[0] = true;
        mask_p2[1] = true;
        let mut dec_p2 = StreamingCaptureDecoder::new(&info_p2, &mask_p2, 1000).unwrap();
        dec_p2.push_gap_events(&[RawGapRecord {
            accepted_delta: 2,
            dropped_cycles: 500,
        }]);
        // Word 0 holds 4 lanes: [0b01, 0b10, 0b11, 0b00] -> cycles 0, 1, [gap 2..502], 502, 503
        dec_p2.push_words(&[0b00_11_10_01u32]);
        let snap_p2 = dec_p2.snapshot(&status_done(false, 1, 1, 0));
        assert_eq!(
            snap_p2.overflow_gaps,
            vec![DecodedOverflowGap {
                start_cycle: 2,
                end_cycle: 502,
                dropped_cycles: 500,
            }]
        );
        assert_eq!(snap_p2.dropped_cycles, 500);
        assert_eq!(snap_p2.samples.len(), 4);
        assert_eq!(
            (snap_p2.samples[0].cycle, snap_p2.samples[0].slice_u64(0, 2)),
            (0, 0b01)
        );
        assert_eq!(
            (snap_p2.samples[1].cycle, snap_p2.samples[1].slice_u64(0, 2)),
            (1, 0b10)
        );
        assert_eq!(
            (snap_p2.samples[2].cycle, snap_p2.samples[2].slice_u64(0, 2)),
            (502, 0b11)
        );
        assert_eq!(
            (snap_p2.samples[3].cycle, snap_p2.samples[3].slice_u64(0, 2)),
            (503, 0b00)
        );

        // 2. (None, Word): 100,000-cycle identical RLE run split right through the middle by a
        //    50,000-cycle gap, followed by a value transition.
        let info_wr = info_for(
            16,
            16,
            24,
            64,
            0,
            CAP_RLE_WORD | CAP_INLINE_TRIG | CAP_STREAMING,
        );
        let mask_16 = vec![true; 16];
        let mut dec_wr = StreamingCaptureDecoder::new(&info_wr, &mask_16, 1000).unwrap();
        dec_wr.push_gap_events(&[RawGapRecord {
            accepted_delta: 40_000,
            dropped_cycles: 50_000,
        }]);
        // 1 initial sample (0x1234) + RLE_LONG(99,999) + 1 changed sample (0x5678)
        // Decoded indices: 0..39,999 -> cycles 0..39,999; gap [40,000..90,000);
        // decoded 40,000..99,999 -> cycles 90,000..149,999; decoded 100,000 (0x5678) -> cycle 150,000!
        dec_wr.push_words(&[0x0000_1234, 0x8000_0000 | 99_999, 0x0000_5678]);
        let snap_wr = dec_wr.snapshot(&status_done(false, 3, 3, 0));
        assert_eq!(
            snap_wr.overflow_gaps,
            vec![DecodedOverflowGap {
                start_cycle: 40_000,
                end_cycle: 90_000,
                dropped_cycles: 50_000,
            }]
        );
        assert_eq!(snap_wr.samples.len(), 3);
        assert_eq!(
            (
                snap_wr.samples[0].cycle,
                snap_wr.samples[0].slice_u64(0, 16)
            ),
            (0, 0x1234)
        );
        // Forced sample right at gap.end_cycle (90,000) so waveform cleanly exits X even when value matches!
        assert_eq!(
            (
                snap_wr.samples[1].cycle,
                snap_wr.samples[1].slice_u64(0, 16)
            ),
            (90_000, 0x1234)
        );
        assert_eq!(
            (
                snap_wr.samples[2].cycle,
                snap_wr.samples[2].slice_u64(0, 16)
            ),
            (150_000, 0x5678)
        );
        assert_eq!(snap_wr.captured_cycle_count(), 150_001);

        // 3. (ByteExact, Byte): rollover checkpoint (len=0) + split >32-bit gap merging into u64!
        let info_br = info_for(
            16,
            16,
            32,
            64,
            16,
            CAP_FLEX_BYTE | CAP_RLE_BYTE_STREAM | CAP_RLE_DELTA | CAP_STREAMING,
        );
        let mut dec_br = StreamingCaptureDecoder::new(&info_br, &mask_16, 1000).unwrap();
        dec_br.push_gap_events(&[
            RawGapRecord {
                accepted_delta: 2,
                dropped_cycles: 0, // checkpoint only (no gap emitted)
            },
            RawGapRecord {
                accepted_delta: 1,
                dropped_cycles: u32::MAX,
            },
            RawGapRecord {
                accepted_delta: 0,
                dropped_cycles: 100, // merged at same decoded sample 3!
            },
        ]);
        // Decoded 0: 0xAA01, decoded 1: delta 0xAA02, decoded 2: delta 0xAA03,
        // [merged gap at decoded 3 of u32::MAX + 100], decoded 3: delta 0xAA04
        let mut bytes = vec![
            BYTE_TOK_KEYFRAME,
            0x01,
            0xAA,
            0xC1,
            0x02,
            0xC1,
            0x03,
            0xC1,
            0x04,
        ];
        while !bytes.len().is_multiple_of(4) {
            bytes.push(BYTE_TOK_PAD);
        }
        let words: Vec<u32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes)
            .collect();
        dec_br.push_words(&words);
        let snap_br = dec_br.snapshot(&status_done(false, 3, 3, 0));
        let expected_drop = u64::from(u32::MAX) + 100;
        assert_eq!(
            snap_br.overflow_gaps,
            vec![DecodedOverflowGap {
                start_cycle: 3,
                end_cycle: 3 + expected_drop,
                dropped_cycles: expected_drop,
            }]
        );
        assert_eq!(snap_br.dropped_cycles, expected_drop);
        assert_eq!(snap_br.samples[3].cycle, 3 + expected_drop);
        assert_eq!(snap_br.samples[3].slice_u64(0, 16), 0xAA04);
    }

    #[test]
    fn streaming_decoder_non_uniform_multilane_repeat_splits_and_prunes_across_gaps() {
        // (PowerOfTwo, Word): 2 active bits packed into 8b => 4 lanes/word.
        // Non-uniform alternating lanes: [0b01, 0b10, 0b11, 0b00] = 0b00_11_10_01 = 0x39.
        let info = info_for(
            8,
            8,
            16,
            64,
            0,
            CAP_FLEX_POW2 | CAP_RLE_WORD | CAP_INLINE_TRIG | CAP_STREAMING,
        );
        let mut mask = vec![false; 8];
        mask[0] = true;
        mask[1] = true;

        // Small max_transitions=8 exercises both post-gap skip > 0 handling and evicted gap pruning.
        let mut dec = StreamingCaptureDecoder::new(&info, &mask, 8).unwrap();
        // Gap 1 at decoded sample 6 (mid-word inside repeat): drops 100 cycles -> [6..106)
        // Gap 2 at decoded sample 26 (20 accepted samples later, mid-word): drops 200 cycles -> [126..326)
        dec.push_gap_events(&[
            RawGapRecord {
                accepted_delta: 6,
                dropped_cycles: 100,
            },
            RawGapRecord {
                accepted_delta: 20,
                dropped_cycles: 200,
            },
        ]);
        // Initial word (4 samples: decoded 0..3) + RLE_LONG(9 repeated words = 36 samples: decoded 4..39)
        // Total decoded samples = 40 -> total wall cycles = 40 + 100 + 200 = 340 (cycles 0..339).
        dec.push_words(&[0x0000_0039, 0x8000_0000 | 9]);

        let snap = dec.snapshot(&status_done(false, 2, 2, 0));
        // Total dropped count across the session stays exact even after Gap 1 is pruned by eviction.
        assert_eq!(dec.resolved_dropped_cycles(), 300);
        // Retained window covers the tail of the stream (after Gap 2 at [126..326)):
        // Gap 1 ([6..106)) was evicted and pruned; Gap 2 or samples strictly after 326 remain cleanly aligned.
        let last = snap.samples.last().expect("non-empty tail samples");
        assert_eq!(last.cycle, 339);
        assert_eq!(last.slice_u64(0, 2), 0b00); // decoded sample 39 -> lane 3 = 0b00
        // No sample timestamp may ever fall inside either dropped interval [6..106) or [126..326).
        for s in &snap.samples {
            assert!(
                !(6..106).contains(&s.cycle) && !(126..326).contains(&s.cycle),
                "sample at cycle {} illegally landed inside a dropped gap",
                s.cycle
            );
        }

        // Now verify exact mid-word split without eviction (large cap = 1000):
        let mut dec_full = StreamingCaptureDecoder::new(&info, &mask, 1000).unwrap();
        dec_full.push_gap_events(&[RawGapRecord {
            accepted_delta: 6,
            dropped_cycles: 100,
        }]);
        // 1 initial word (decoded 0..3) + 2 repeated words (decoded 4..11)
        // Decoded 0..5 -> wall 0..5; Gap [6..106); Decoded 6..11 -> wall 106..111.
        dec_full.push_words(&[0x0000_0039, 0x8000_0000 | 2]);
        let snap_full = dec_full.snapshot(&status_done(false, 2, 2, 0));
        assert_eq!(
            snap_full.overflow_gaps,
            vec![DecodedOverflowGap {
                start_cycle: 6,
                end_cycle: 106,
                dropped_cycles: 100,
            }]
        );
        let expected: Vec<(u64, u64)> = vec![
            (0, 0b01),
            (1, 0b10),
            (2, 0b11),
            (3, 0b00),
            (4, 0b01),
            (5, 0b10),
            (106, 0b11),
            (107, 0b00),
            (108, 0b01),
            (109, 0b10),
            (110, 0b11),
            (111, 0b00),
        ];
        let actual: Vec<(u64, u64)> = snap_full
            .samples
            .iter()
            .map(|s| (s.cycle, s.slice_u64(0, 2)))
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn compactor_config_supports_partial_and_zero_trigger_widths() {
        let mask_16 = vec![true; 16];
        let rules_4 = vec![
            TriggerRule::High,
            TriggerRule::Low,
            TriggerRule::Rising,
            TriggerRule::Falling,
        ];
        // Partial trigger subset (4 trigger bits on 16-bit bus): 2 trigger bytes + 7 compactor bytes = 9 bytes.
        let partial = encode_compactor_config(&rules_4, &mask_16, 16).unwrap();
        let trig_only = encode_basic_trigger_rules(&rules_4);
        assert_eq!(trig_only.len(), 2);
        assert_eq!(partial.len(), 9);
        assert_eq!(&partial[..2], trig_only.as_slice());

        // Zero trigger bits (TW == 0) on 16-bit bus: 0 trigger bytes + 7 compactor bytes = 7 bytes.
        let zero_trig = encode_compactor_config(&[], &mask_16, 16).unwrap();
        assert_eq!(zero_trig.len(), 7);
        assert_eq!(zero_trig, partial[2..]);

        // Reject more trigger rules than probe bits.
        let too_many = vec![TriggerRule::High; 17];
        assert!(encode_compactor_config(&too_many, &mask_16, 16).is_err());

        // Verify 10b/10b/10b REG_GEOMETRY unpacking.
        let geom: u32 = (6 << 20) | (14 << 10) | 16;
        assert_eq!(geom & 0x3FF, 16);
        assert_eq!((geom >> 10) & 0x3FF, 14);
        assert_eq!((geom >> 20) & 0x3FF, 6);
    }

    #[test]
    fn streaming_decoder_incremental_drain_preserves_gaps_across_bursts() {
        // (PowerOfTwo, Word): 2 active bits packed into 16b => 8 lanes/word.
        let info = info_for(
            16,
            16,
            24,
            64,
            0,
            CAP_FLEX_POW2 | CAP_RLE_WORD | CAP_INLINE_TRIG | CAP_STREAMING,
        );
        let mut mask = vec![false; 16];
        mask[0] = true;
        mask[1] = true;

        let mut dec = StreamingCaptureDecoder::new(&info, &mask, 1024).unwrap();
        let mut samples = Vec::new();
        let mut gaps = Vec::new();

        // Burst 1: 8 samples of 0b11 at cycles 0..7, then incrementally drain samples.
        dec.push_words(&[0x0000_FFFF]);
        assert_eq!(dec.drain_incremental(&mut samples), Some(7));
        dec.drain_incremental_gaps(&mut gaps);
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].cycle, 0);
        assert_eq!(samples[0].slice_u64(0, 2), 0b11);
        assert!(gaps.is_empty());

        // Burst 2: overflow gap of 50 cycles at decoded sample 8, followed by resumed word
        // with the SAME value (0b11). The gap must NOT be pruned when buf.samples was drained,
        // and the resumed sample at cycle 58 must be forced so the waveform exits X back to 0b11.
        samples.clear();
        gaps.clear();
        dec.push_gap_events(&[RawGapRecord {
            accepted_delta: 8,
            dropped_cycles: 50,
        }]);
        dec.push_words(&[0x0000_FFFF]);
        assert_eq!(dec.drain_incremental(&mut samples), Some(65));
        dec.drain_incremental_gaps(&mut gaps);
        assert_eq!(
            gaps,
            vec![DecodedOverflowGap {
                start_cycle: 8,
                end_cycle: 58,
                dropped_cycles: 50,
            }]
        );
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].cycle, 58);
        assert_eq!(samples[0].slice_u64(0, 2), 0b11);
        assert_eq!(dec.resolved_dropped_cycles(), 50);

        // Burst 3: draining again without new events yields empty gaps.
        gaps.clear();
        dec.drain_incremental_gaps(&mut gaps);
        assert!(gaps.is_empty());
    }
}
