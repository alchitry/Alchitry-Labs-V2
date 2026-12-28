//! Host driver, wire protocol, and sample decoders for the Alchitry in-chip
//! hardware debugger (`Debug/dbg_*`).

pub mod decoder;
pub mod protocol;
pub mod transport;

pub use decoder::{DecodedCapture, DecodedSample, compute_compactor_routing, decode_simple_raw};
pub use protocol::{
    CAP_ADV_TRIGGER, CAP_BIT_EXACT, CAP_BITSTREAM_RLE, CAP_COMPACTOR, CAP_POW2_PACK,
    CAP_PRETRIGGER, CAP_STREAMING, CAP_WORD_RLE, CTRL_ARM, CTRL_FORCE_TRIGGER, CTRL_RAW_BYPASS,
    CTRL_RLE_ENABLE, CTRL_STOP, CTRL_STREAM_MODE, CaptureState, CoreInfo, CoreStatus, DebugProfile,
    MAGIC_VER, MICRO_FRAME_BYTES, MicroFrame, PROFILE_BALANCED, PROFILE_FULL, PROFILE_SIMPLE,
    PROTOCOL_VERSION, REG_CAPS, REG_CTRL, REG_DECIM_CFG, REG_DROPPED_TOTAL, REG_GEOMETRY,
    REG_MAGIC_VER, REG_PACK_CFG, REG_RAM_INFO, REG_SAMPLE_CNT_HI, REG_SAMPLE_CNT_LO, REG_SCHEMA_HI,
    REG_SCHEMA_LO, REG_STATUS, REG_TRIG_CFG, REG_TRIG_POS_LO, REG_WRITE_PTR, SLOTS_PER_FRAME,
    STREAM_SYNC_BYTE, TriggerRule, encode_basic_trigger_rules, pack_serial_config_bits,
    parse_micro_frames,
};
pub use transport::{DEFAULT_DEBUG_TCK_HZ, DebugClient, DebugTransport, JtagDebugTransport};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_serial_config_bits_places_leading_padding_for_right_shift_regs() {
        // 4 signals x 3 bits = 12 bits -> 2 bytes (4 leading padding zeros)
        let rules = [
            TriggerRule::Low,     // 001 -> bits [2:0]
            TriggerRule::High,    // 010 -> bits [5:3]
            TriggerRule::Rising,  // 011 -> bits [8:6]
            TriggerRule::AnyEdge, // 101 -> bits [11:9]
        ];
        let bytes = encode_basic_trigger_rules(&rules);
        assert_eq!(bytes.len(), 2);

        // Simulate a 12-bit right-shift register receiving all 16 bits LSB-first
        let mut reg: u16 = 0;
        for byte in bytes {
            for bit in 0..8 {
                let din = u16::from((byte >> bit) & 1);
                reg = (din << 11) | (reg >> 1);
            }
        }
        assert_eq!(reg & 0x7, TriggerRule::Low.code() as u16);
        assert_eq!((reg >> 3) & 0x7, TriggerRule::High.code() as u16);
        assert_eq!((reg >> 6) & 0x7, TriggerRule::Rising.code() as u16);
        assert_eq!((reg >> 9) & 0x7, TriggerRule::AnyEdge.code() as u16);
    }

    #[test]
    fn micro_frame_parser_extracts_sparse_and_full_slots() {
        let mut frame = [0u8; MICRO_FRAME_BYTES];
        frame[0] = STREAM_SYNC_BYTE;
        // Populate slots 0, 5, 14
        frame[1..5].copy_from_slice(&0x1122_3344u32.to_le_bytes());
        frame[21..25].copy_from_slice(&0x5566_7788u32.to_le_bytes());
        frame[57..61].copy_from_slice(&0x99AA_BBCCu32.to_le_bytes());
        let mask: u16 = (1 << 0) | (1 << 5) | (1 << 14);
        frame[61..63].copy_from_slice(&mask.to_le_bytes());
        frame[63] = (0x3 << 4) | 0x7; // flags=3, seq=7

        let parsed = parse_micro_frames(&frame).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].words, vec![0x1122_3344, 0x5566_7788, 0x99AA_BBCC]);
        assert_eq!(parsed[0].valid_mask, mask);
        assert_eq!(parsed[0].flags, 0x3);
        assert_eq!(parsed[0].seq, 0x7);
    }

    #[test]
    fn decode_simple_raw_handles_multiword_and_circular_wrap() {
        let status = CoreStatus {
            state: CaptureState::Done,
            wrapped: true,
            overflow_seen: false,
            fifo_avail_words: 8,
            write_ptr: 2,
            last_fill: 0,
            sample_count: 100,
            trigger_pos: 98,
            dropped_cycles: 0,
        };
        // 4 samples of 40-bit probe width (2 x u32 per sample)
        let raw = vec![
            0x0000_0001,
            0xFFFF_FF12, // top 24 bits masked off
            0x0000_0002,
            0x0000_0034,
            0x0000_0003,
            0x0000_0056,
            0x0000_0004,
            0x0000_0078,
        ];
        let decoded = decode_simple_raw(40, &raw, &status).unwrap();
        assert_eq!(decoded.samples.len(), 4);
        assert_eq!(decoded.samples[0].cycle, 96);
        assert_eq!(decoded.samples[0].words, vec![0x0000_0001, 0x0000_0012]);
        assert_eq!(decoded.trigger_index, Some(2));
        assert_eq!(decoded.samples[2].cycle, 98);
        assert_eq!(decoded.samples[2].slice_u64(32, 8), 0x56);
    }

    #[test]
    fn butterfly_compactor_routing_is_collision_free_for_arbitrary_masks() {
        // Test several non-trivial masks on W = 16 and W = 64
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

            // Simulate the exact hardware butterfly mux network on unique bit-ids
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
    fn debug_client_discovers_arms_and_drains_capture() {
        struct MockTransport {
            regs: std::collections::HashMap<u8, u32>,
            stream_words: std::collections::VecDeque<u32>,
            last_cfg: Vec<u8>,
            flushed: bool,
        }

        impl DebugTransport for MockTransport {
            fn status(&mut self) -> crate::Result<u8> {
                Ok(0x3A) // flags=3 (DONE), alive nibble=0xA
            }

            fn flush_stream(&mut self) -> crate::Result<()> {
                self.flushed = true;
                Ok(())
            }

            fn read_reg(&mut self, addr: u8) -> crate::Result<u32> {
                Ok(*self.regs.get(&addr).unwrap_or(&0))
            }

            fn write_reg(&mut self, addr: u8, value: u32) -> crate::Result<()> {
                self.regs.insert(addr, value);
                Ok(())
            }

            fn shift_config(&mut self, bytes: &[u8]) -> crate::Result<()> {
                self.last_cfg = bytes.to_vec();
                Ok(())
            }

            fn read_stream_frames(&mut self, frame_count: usize) -> crate::Result<Vec<MicroFrame>> {
                let mut frames = Vec::new();
                for seq in 0..frame_count {
                    let mut words = Vec::new();
                    let mut mask = 0u16;
                    for slot in 0..SLOTS_PER_FRAME {
                        if let Some(w) = self.stream_words.pop_front() {
                            words.push(w);
                            mask |= 1u16 << slot;
                        }
                    }
                    frames.push(MicroFrame {
                        words,
                        valid_mask: mask,
                        flags: 3,
                        seq: (seq as u8) & 0x0F,
                    });
                }
                Ok(frames)
            }
        }

        let mut regs = std::collections::HashMap::new();
        regs.insert(REG_MAGIC_VER, MAGIC_VER);
        regs.insert(REG_SCHEMA_LO, 0xCAFE_BABE);
        regs.insert(REG_SCHEMA_HI, 0x1234_5678);
        regs.insert(
            REG_GEOMETRY,
            (u32::from(PROFILE_SIMPLE) << 24) | (16 << 12) | 16,
        );
        regs.insert(REG_RAM_INFO, (16 << 24) | (32 << 8));
        regs.insert(REG_CAPS, CAP_STREAMING | CAP_PRETRIGGER);
        regs.insert(REG_STATUS, (4 << 16) | 0x03); // avail=4, DONE, wrapped=0
        regs.insert(REG_WRITE_PTR, 4);
        regs.insert(REG_SAMPLE_CNT_LO, 4);
        regs.insert(REG_TRIG_POS_LO, 1);

        let mock = MockTransport {
            regs,
            stream_words: std::collections::VecDeque::from(vec![10, 11, 12, 13]),
            last_cfg: Vec::new(),
            flushed: false,
        };
        let mut client = DebugClient::new(mock);

        let info = client.discover().unwrap();
        assert_eq!(info.profile, DebugProfile::Simple);
        assert_eq!(info.schema_hash, 0x1234_5678_CAFE_BABE);
        assert_eq!(info.probe_width, 16);
        assert_eq!(info.ram_depth, 32);

        client
            .configure_basic_capture(&[TriggerRule::Rising, TriggerRule::DontCare], 2, 0, 0)
            .unwrap();
        assert!(!client.transport().last_cfg.is_empty());

        client.arm(false).unwrap();
        assert!(client.transport().flushed);

        let (status, words) = client.drain_capture(&info).unwrap();
        let decoded = decode_simple_raw(usize::from(info.probe_width), &words, &status).unwrap();
        assert_eq!(decoded.samples.len(), 4);
        assert_eq!(decoded.trigger_index, Some(1));
        assert_eq!(decoded.samples[0].slice_u64(0, 16), 10);
        assert_eq!(decoded.samples[3].slice_u64(0, 16), 13);
    }
}
