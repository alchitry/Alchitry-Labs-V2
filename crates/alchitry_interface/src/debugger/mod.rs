//! Host driver, wire protocol, and sample decoders for the Alchitry in-chip
//! hardware debugger (`Debug/dbg_*`).

pub mod decoder;
pub mod protocol;
pub mod transport;

pub use decoder::{
    DEFAULT_MAX_SPARSE_TRANSITIONS, DecodedCapture, DecodedSample, StreamingCaptureDecoder,
    balanced_pack_params, compute_compactor_routing, decode_balanced_stream,
    decode_balanced_stream_sparse, decode_full_paged_bitstream, decode_full_paged_bitstream_sparse,
    decode_full_raw_bitstream, decode_full_raw_bitstream_sparse, decode_simple_raw,
    decode_simple_raw_sparse, encode_balanced_config, encode_full_config,
};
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
pub use transport::{
    DEFAULT_DEBUG_TCK_HZ, DEFAULT_DEBUG_UART_BAUD, DebugClient, DebugTransport, JtagDebugTransport,
    UartDebugTransport,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usb::serial::SerialDevice;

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
    fn decode_balanced_stream_unpacks_pow2_lanes_inline_runs_and_long_rle() {
        // PROBE_WIDTH=16, 2 bits enabled (bits 2 and 9) -> k_pow2=2 -> 8 samples per 16b word
        let mut mask = vec![false; 16];
        mask[2] = true;
        mask[9] = true;

        let status = CoreStatus {
            state: CaptureState::Done,
            wrapped: true,
            overflow_seen: false,
            fifo_avail_words: 4,
            write_ptr: 4,
            last_fill: 0,
            sample_count: 48,
            trigger_pos: 0,
            dropped_cycles: 0,
        };

        // Leading orphan RLE_LONG (after circular wrap) must be ignored safely.
        // Word A = 0x5555 (every lane has bit0=1, bit1=0 -> orig bit 2 = 1, bit 9 = 0)
        // Word B = 0xAAAA with inline_run=2 (repeats Word A twice before Word B)
        // Trailing RLE_LONG count=2 (repeats Word B twice)
        // Total packed words = 1 (A) + 2 (A) + 1 (B) + 2 (B) = 6 words = 48 samples!
        let stream = vec![
            0x8000_0005, // orphan RLE_LONG ignored
            0x0000_5555, // Word A
            0x0200_AAAA, // inline_run=2 of A, then Word B
            0x8000_0002, // RLE_LONG count=2 of B
        ];

        let decoded = decode_balanced_stream(16, &mask, &stream, &status).unwrap();
        assert_eq!(decoded.samples.len(), 48);
        for s in &decoded.samples[0..24] {
            assert!(s.bit(2));
            assert!(!s.bit(9));
        }
        for s in &decoded.samples[24..48] {
            assert!(!s.bit(2));
            assert!(s.bit(9));
        }
    }

    #[test]
    fn decode_full_raw_and_paged_bitstream_with_sparse_byte_delta() {
        // Helper bit writer (LSB-first into Vec<u32>)
        struct BitWriter {
            words: Vec<u32>,
            bit_pos: usize,
        }
        impl BitWriter {
            fn new() -> Self {
                Self {
                    words: Vec::new(),
                    bit_pos: 0,
                }
            }
            fn push_bits(&mut self, val: u64, count: usize) {
                for i in 0..count {
                    let limb = self.bit_pos / 32;
                    let off = self.bit_pos % 32;
                    if limb >= self.words.len() {
                        self.words.push(0);
                    }
                    if ((val >> i) & 1) != 0 {
                        self.words[limb] |= 1u32 << off;
                    }
                    self.bit_pos += 1;
                }
            }
        }

        let status = CoreStatus {
            state: CaptureState::Done,
            wrapped: false,
            overflow_seen: false,
            fifo_avail_words: 0,
            write_ptr: 0,
            last_fill: 0,
            sample_count: 0,
            trigger_pos: 0,
            dropped_cycles: 0,
        };

        // 1. Exact non-power-of-2 3-bit raw packing
        let mut mask3 = vec![false; 10];
        mask3[1] = true;
        mask3[4] = true;
        mask3[9] = true;
        let mut rw = BitWriter::new();
        for v in 0u64..8 {
            rw.push_bits(v, 3);
        }
        let raw_dec = decode_full_raw_bitstream(10, &mask3, 24, &rw.words, &status).unwrap();
        assert_eq!(raw_dec.samples.len(), 8);
        for (i, s) in raw_dec.samples.iter().enumerate() {
            assert_eq!(s.bit(1), (i & 1) != 0);
            assert_eq!(s.bit(4), (i & 2) != 0);
            assert_eq!(s.bit(9), (i & 4) != 0);
        }

        // 2. Paged bitstream with Keyframe (11100), Short RLE (10), Sparse-Byte Delta (11101),
        //    Long RLE (110), and all-1s EOP (1111) padding on 16 active bits (2 active bytes)
        let mask16 = vec![true; 16];
        let ram_width = 32usize;
        let page_words = 4usize; // 128 bits per page
        let mut pw = BitWriter::new();

        // Keyframe (11100 LSB-first = 0b00111 -> bits 1,1,1,0,0), seq=0x0042 (15b), data=0x1234 (16b)
        pw.push_bits(0b00111, 5);
        pw.push_bits(0x0042, 15);
        pw.push_bits(0x1234, 16);

        // Short RLE (10 LSB-first = 0b01 -> bits 1,0), r_m1=2 => 3 repeats of 0x1234
        pw.push_bits(0b01, 2);
        pw.push_bits(2, 4);

        // Sparse-Byte Delta (11101 LSB-first = 0b10111 -> bits 1,1,1,0,1), byte_mask=0b10 (high byte changed), new byte=0xAB => 0xAB34
        pw.push_bits(0b10111, 5);
        pw.push_bits(0b10, 2);
        pw.push_bits(0xAB, 8);

        // Long RLE (110 LSB-first = 0b011 -> bits 1,1,0), r_m1=1 => 2 repeats of 0xAB34
        pw.push_bits(0b011, 3);
        pw.push_bits(1, 12);

        // Raw sample (0 + 16b): 0xCAFE
        pw.push_bits(0, 1);
        pw.push_bits(0xCAFE, 16);

        // Fill remaining bits of page with all 1s (EOP sentinel 1111...)
        while pw.bit_pos < ram_width * page_words {
            pw.push_bits(1, 1);
        }

        let paged_dec =
            decode_full_paged_bitstream(16, ram_width, page_words, &mask16, &pw.words, &status)
                .unwrap();
        // 1 (keyframe) + 3 (short RLE) + 1 (delta) + 2 (long RLE) + 1 (raw) = 8 samples
        assert_eq!(paged_dec.samples.len(), 8);
        assert_eq!(paged_dec.samples[0].slice_u64(0, 16), 0x1234);
        assert_eq!(paged_dec.samples[3].slice_u64(0, 16), 0x1234);
        assert_eq!(paged_dec.samples[4].slice_u64(0, 16), 0xAB34);
        assert_eq!(paged_dec.samples[6].slice_u64(0, 16), 0xAB34);
        assert_eq!(paged_dec.samples[7].slice_u64(0, 16), 0xCAFE);
    }

    #[test]
    fn uart_debug_transport_round_trips_protocol_over_serial_device() {
        struct MockUartFpga {
            rx_queue: std::collections::VecDeque<u8>,
            written: Vec<u8>,
            regs: std::collections::HashMap<u8, u32>,
            last_cfg: Vec<u8>,
            stream_words: std::collections::VecDeque<u32>,
        }

        impl MockUartFpga {
            fn handle_tx(&mut self, bytes: &[u8]) {
                self.written.extend_from_slice(bytes);
                let mut i = 0;
                while i < bytes.len() {
                    let cmd = bytes[i];
                    i += 1;
                    match cmd & 0xC0 {
                        0x00 => self.rx_queue.push_back(0x3A), // STATUS / FLUSH
                        0x40 => {
                            let addr = bytes[i];
                            i += 1;
                            let val = *self.regs.get(&addr).unwrap_or(&0);
                            self.rx_queue.extend(val.to_le_bytes());
                        }
                        0x80 => {
                            let addr = bytes[i];
                            let val = u32::from_le_bytes([
                                bytes[i + 1],
                                bytes[i + 2],
                                bytes[i + 3],
                                bytes[i + 4],
                            ]);
                            i += 5;
                            self.regs.insert(addr, val);
                            self.rx_queue.push_back(0x3A);
                        }
                        0xC0 => {
                            if (cmd & 0x20) == 0 {
                                let len = usize::from(u16::from_le_bytes([bytes[i], bytes[i + 1]]));
                                i += 2;
                                self.last_cfg = bytes[i..i + len].to_vec();
                                i += len;
                                self.rx_queue.push_back(0x3A);
                            } else {
                                let frames = usize::from(bytes[i]);
                                i += 1;
                                for seq in 0..frames {
                                    let mut frame = [0u8; MICRO_FRAME_BYTES];
                                    frame[0] = STREAM_SYNC_BYTE;
                                    let mut vmask = 0u16;
                                    for slot in 0..SLOTS_PER_FRAME {
                                        if let Some(w) = self.stream_words.pop_front() {
                                            frame[1 + slot * 4..1 + slot * 4 + 4]
                                                .copy_from_slice(&w.to_le_bytes());
                                            vmask |= 1u16 << slot;
                                        }
                                    }
                                    frame[61..63].copy_from_slice(&vmask.to_le_bytes());
                                    frame[63] = (0x3 << 4) | ((seq as u8) & 0x0F);
                                    self.rx_queue.extend(frame);
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        impl SerialDevice for MockUartFpga {
            fn set_baudrate(&mut self, baud: u32) -> crate::Result<u32> {
                Ok(baud)
            }
            fn set_dtr_rts(&mut self, _dtr: bool, _rts: bool) -> crate::Result<()> {
                Ok(())
            }
            fn set_timeouts(&mut self, _read_ms: u32, _write_ms: u32) -> crate::Result<()> {
                Ok(())
            }
            fn write_data(&mut self, data: &[u8]) -> crate::Result<usize> {
                self.handle_tx(data);
                Ok(data.len())
            }
            fn read_data_with_timeout(&mut self, data: &mut [u8]) -> crate::Result<usize> {
                let n = data.len().min(self.rx_queue.len());
                for slot in data.iter_mut().take(n) {
                    *slot = self.rx_queue.pop_front().unwrap();
                }
                Ok(n)
            }
            fn read_data(&mut self, data: &mut [u8]) -> crate::Result<usize> {
                self.read_data_with_timeout(data)
            }
            fn flush_read_buffer(&mut self) -> crate::Result<()> {
                self.rx_queue.clear();
                Ok(())
            }
        }

        let mut regs = std::collections::HashMap::new();
        regs.insert(REG_MAGIC_VER, MAGIC_VER);
        regs.insert(REG_SCHEMA_LO, 0xAAAA_BBBB);
        regs.insert(REG_SCHEMA_HI, 0xCCCC_DDDD);
        regs.insert(
            REG_GEOMETRY,
            (u32::from(PROFILE_SIMPLE) << 24) | (8 << 12) | 8,
        );
        regs.insert(REG_RAM_INFO, (8 << 24) | (16 << 8));
        regs.insert(REG_CAPS, CAP_STREAMING | CAP_PRETRIGGER);
        regs.insert(REG_STATUS, (3 << 16) | 0x03);
        regs.insert(REG_WRITE_PTR, 3);
        regs.insert(REG_SAMPLE_CNT_LO, 3);
        regs.insert(REG_TRIG_POS_LO, 1);

        let serial = MockUartFpga {
            rx_queue: std::collections::VecDeque::new(),
            written: Vec::new(),
            regs,
            last_cfg: Vec::new(),
            stream_words: std::collections::VecDeque::from(vec![0x11, 0x22, 0x33]),
        };

        let transport = UartDebugTransport::new(serial, DEFAULT_DEBUG_UART_BAUD).unwrap();
        let mut client = DebugClient::new(transport);
        let info = client.discover().unwrap();
        assert_eq!(info.profile, DebugProfile::Simple);
        assert_eq!(info.probe_width, 8);

        client
            .configure_basic_capture(&[TriggerRule::High, TriggerRule::DontCare], 2, 0, 0)
            .unwrap();
        assert!(!client.transport().serial().last_cfg.is_empty());

        client.arm(false).unwrap();
        let (status, words) = client.drain_capture(&info).unwrap();
        assert_eq!(words, vec![0x11, 0x22, 0x33]);
        assert_eq!(status.trigger_pos, 1);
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

    #[test]
    fn decode_full_paged_bitstream_decodes_short_and_partial_pages() {
        struct BitWriter {
            words: Vec<u32>,
            bit_pos: usize,
        }
        impl BitWriter {
            fn new() -> Self {
                Self {
                    words: Vec::new(),
                    bit_pos: 0,
                }
            }
            fn push_bits(&mut self, val: u64, count: usize) {
                for i in 0..count {
                    let limb = self.bit_pos / 32;
                    let off = self.bit_pos % 32;
                    if limb >= self.words.len() {
                        self.words.push(0);
                    }
                    if ((val >> i) & 1) != 0 {
                        self.words[limb] |= 1u32 << off;
                    }
                    self.bit_pos += 1;
                }
            }
        }

        // Short capture: only 2 BRAM words written (< page_words = 8), 32-bit RAM width.
        // Keyframe (20 + 8 = 28b) + Raw sample (1 + 8 = 9b) + EOP 1-padding to 64 bits.
        let mask8 = vec![true; 8];
        let mut bw = BitWriter::new();
        bw.push_bits(0b00111, 5);
        bw.push_bits(0, 15);
        bw.push_bits(0x42, 8);
        bw.push_bits(0, 1);
        bw.push_bits(0x99, 8);
        while bw.bit_pos < 64 {
            bw.push_bits(1, 1);
        }

        let status = CoreStatus {
            state: CaptureState::Done,
            wrapped: false,
            overflow_seen: false,
            fifo_avail_words: 0,
            write_ptr: 2,
            last_fill: 0,
            sample_count: 2,
            trigger_pos: 1,
            dropped_cycles: 0,
        };

        let dec = decode_full_paged_bitstream(8, 32, 8, &mask8, &bw.words, &status).unwrap();
        assert_eq!(
            dec.samples.len(),
            2,
            "short capture (< page_words) must not be discarded"
        );
        assert_eq!(dec.samples[0].slice_u64(0, 8), 0x42);
        assert_eq!(dec.samples[1].slice_u64(0, 8), 0x99);

        // Truncated Sparse-Byte Delta at the end of a partial page must not push a half-mutated sample.
        let mask24 = vec![true; 24];
        let mut trunc_bw = BitWriter::new();
        trunc_bw.push_bits(0b00111, 5);
        trunc_bw.push_bits(0, 15);
        trunc_bw.push_bits(0x12_3456, 24); // 44 bits
        // Start a 2-byte delta (mask = 0b011 -> expects 16 bits of payload), leaving only 4 bits for byte 1 before bit 64
        trunc_bw.push_bits(0b10111, 5); // 49 bits
        trunc_bw.push_bits(0b011, 3); // 52 bits
        trunc_bw.push_bits(0xAB, 8); // 60 bits
        trunc_bw.push_bits(0x0C, 4); // 64 bits (second byte truncated after 4 bits!)
        assert_eq!(trunc_bw.bit_pos, 64);
        let trunc_dec =
            decode_full_paged_bitstream(24, 32, 8, &mask24, &trunc_bw.words, &status).unwrap();
        assert_eq!(
            trunc_dec.samples.len(),
            1,
            "truncated delta token must not emit a corrupted partial sample"
        );
        assert_eq!(trunc_dec.samples[0].slice_u64(0, 24), 0x12_3456);
    }

    #[test]
    fn decode_full_paged_bitstream_aligns_to_oldest_intact_page_after_circular_wrap() {
        struct BitWriter {
            words: Vec<u32>,
            bit_pos: usize,
        }
        impl BitWriter {
            fn new() -> Self {
                Self {
                    words: Vec::new(),
                    bit_pos: 0,
                }
            }
            fn push_bits(&mut self, val: u64, count: usize) {
                for i in 0..count {
                    let limb = self.bit_pos / 32;
                    let off = self.bit_pos % 32;
                    if limb >= self.words.len() {
                        self.words.push(0);
                    }
                    if ((val >> i) & 1) != 0 {
                        self.words[limb] |= 1u32 << off;
                    }
                    self.bit_pos += 1;
                }
            }
        }

        // RAM_DEPTH = 8, PAGE_WORDS = 4, RAM_WIDTH = 32, wrapped = true, write_ptr = 2.
        // Readout starts at BRAM[2]:
        //   Readout entries 0..2 (64 bits): orphaned tail of overwritten Page 0 (garbage / non-EOP zeros)
        //   Readout entries 2..6 (128 bits): intact Page 1 starting with Keyframe(0xA5) + Raw(0x5A) + EOP
        //   Readout entries 6..8 (64 bits): partial Page 2 starting with Keyframe(0xCC) + EOP
        let mut bw = BitWriter::new();
        // 64 bits of orphaned headless data (all zeros -> would decode as fake 0-samples if not skipped!)
        bw.push_bits(0, 64);

        // Intact Page 1 at bit 64..192
        bw.push_bits(0b00111, 5);
        bw.push_bits(1, 15);
        bw.push_bits(0xA5, 8);
        bw.push_bits(0, 1);
        bw.push_bits(0x5A, 8);
        while bw.bit_pos < 192 {
            bw.push_bits(1, 1);
        }

        // Partial Page 2 at bit 192..256
        bw.push_bits(0b00111, 5);
        bw.push_bits(2, 15);
        bw.push_bits(0xCC, 8);
        while bw.bit_pos < 256 {
            bw.push_bits(1, 1);
        }

        let status = CoreStatus {
            state: CaptureState::Done,
            wrapped: true,
            overflow_seen: false,
            fifo_avail_words: 0,
            write_ptr: 2,
            last_fill: 0,
            sample_count: 10,
            trigger_pos: 9,
            dropped_cycles: 0,
        };
        let mask8 = vec![true; 8];
        let dec = decode_full_paged_bitstream(8, 32, 4, &mask8, &bw.words, &status).unwrap();
        let vals: Vec<u64> = dec.samples.iter().map(|s| s.slice_u64(0, 8)).collect();
        assert_eq!(vals, vec![0xA5, 0x5A, 0xCC]);
    }

    #[test]
    fn decode_simple_raw_omits_trigger_index_when_not_in_done_state() {
        let status = CoreStatus {
            state: CaptureState::Idle,
            wrapped: false,
            overflow_seen: false,
            fifo_avail_words: 0,
            write_ptr: 2,
            last_fill: 0,
            sample_count: 2,
            trigger_pos: 0,
            dropped_cycles: 0,
        };
        let decoded = decode_simple_raw(8, &[0x11, 0x22], &status).unwrap();
        assert_eq!(decoded.trigger_index, None);
    }

    #[test]
    fn drain_capture_uses_tight_gearbox_word_count_for_full_profile() {
        struct CountingTransport {
            stream_words: std::collections::VecDeque<u32>,
            frames_requested: usize,
        }
        impl DebugTransport for CountingTransport {
            fn status(&mut self) -> crate::Result<u8> {
                Ok(0x3A)
            }
            fn flush_stream(&mut self) -> crate::Result<()> {
                Ok(())
            }
            fn read_reg(&mut self, addr: u8) -> crate::Result<u32> {
                Ok(match addr {
                    REG_STATUS => 0x03, // DONE, wrapped=false
                    REG_WRITE_PTR => 16,
                    REG_SAMPLE_CNT_LO => 16,
                    _ => 0,
                })
            }
            fn write_reg(&mut self, _addr: u8, _value: u32) -> crate::Result<()> {
                Ok(())
            }
            fn shift_config(&mut self, _bytes: &[u8]) -> crate::Result<()> {
                Ok(())
            }
            fn read_stream_frames(&mut self, frame_count: usize) -> crate::Result<Vec<MicroFrame>> {
                self.frames_requested += frame_count;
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

        // 16 entries of 36-bit BRAM = 576 bits = exactly 18 x 32-bit gearbox words (2 micro-frames).
        let info = CoreInfo {
            protocol_version: 1,
            schema_hash: 0,
            profile: DebugProfile::Full,
            probe_width: 16,
            capture_width: 16,
            ram_width: 36,
            ram_depth: 64,
            page_words: 16,
            capabilities: CAP_COMPACTOR | CAP_BIT_EXACT | CAP_BITSTREAM_RLE,
        };
        let transport = CountingTransport {
            stream_words: (0..18u32).collect(),
            frames_requested: 0,
        };
        let mut client = DebugClient::new(transport);
        let (_st, words) = client.drain_capture(&info).unwrap();
        assert_eq!(words.len(), 18);
        assert!(
            client.transport().frames_requested <= 4,
            "Full drain_capture requested {} frames instead of stopping at 18 gearbox words",
            client.transport().frames_requested
        );
    }

    #[test]
    fn streaming_balanced_handles_ten_seconds_of_unchanging_rle_in_o1_memory() {
        // 16-bit Balanced core with 2 active bits (bits 0 and 1): k_pow2 = 2, samples_per_word = 8.
        let info = CoreInfo {
            protocol_version: 1,
            schema_hash: 0,
            profile: DebugProfile::Balanced,
            probe_width: 16,
            capture_width: 16,
            ram_width: 24,
            ram_depth: 256,
            page_words: 0,
            capabilities: CAP_COMPACTOR | CAP_POW2_PACK | CAP_WORD_RLE | CAP_STREAMING,
        };
        let mut mask = vec![false; 16];
        mask[0] = true;
        mask[1] = true;

        let mut dec =
            StreamingCaptureDecoder::new(&info, &mask, true, DEFAULT_MAX_SPARSE_TRANSITIONS)
                .unwrap();

        // Word 0: all 8 lanes have both bits stuck at 1 (0xFFFF).
        // Followed by 10 seconds @ 100 MHz = 1,000,000,000 cycles = 125,000,000 packed words total
        // (1 initial word + 124,999,999 repeated words via heartbeat RLE_LONG packets).
        dec.push_words(&[0x0000_FFFF]);
        let heartbeat_words: u32 = 8_192; // 65,536 cycles per heartbeat
        let full_heartbeats = 124_999_999u32 / heartbeat_words;
        let rem_words = 124_999_999u32 % heartbeat_words;
        let mut packets = vec![0x8000_0000 | heartbeat_words; full_heartbeats as usize];
        if rem_words > 0 {
            packets.push(0x8000_0000 | rem_words);
        }
        // Push in irregular chunks to verify incremental state across polls.
        for chunk in packets.chunks(137) {
            dec.push_words(chunk);
        }

        let status = CoreStatus {
            state: CaptureState::Streaming,
            wrapped: true,
            overflow_seen: false,
            fifo_avail_words: 0,
            write_ptr: 17,
            last_fill: 0,
            sample_count: 1_000_000_000,
            trigger_pos: 0,
            dropped_cycles: 0,
        };
        let snap = dec.snapshot(&status);
        assert_eq!(snap.samples.len(), 2);
        assert_eq!(snap.samples[0].cycle, 0);
        assert_eq!(snap.samples[0].slice_u64(0, 2), 0b11);
        assert_eq!(snap.samples[1].cycle, 999_999_999);
        assert_eq!(snap.samples[1].slice_u64(0, 2), 0b11);
        assert_eq!(snap.captured_cycle_count(), 1_000_000_000);

        // Also verify multi-word Balanced packets (probe_width = 32 > 24) split across chunks.
        let info32 = CoreInfo {
            probe_width: 32,
            capture_width: 32,
            ram_width: 40,
            ..info
        };
        let mut mask32 = vec![false; 32];
        mask32[0] = true;
        mask32[31] = true;
        // 2 active bits -> k_pow2 = 2, samples_per_word = 16.
        let mut dec32 =
            StreamingCaptureDecoder::new(&info32, &mask32, true, DEFAULT_MAX_SPARSE_TRANSITIONS)
                .unwrap();
        // Header word alone in poll 1, payload word in poll 2, then RLE_LONG of 100 words in poll 3.
        dec32.push_words(&[0x0000_0000]);
        assert!(!dec32.has_samples());
        dec32.push_words(&[0xFFFF_FFFF]);
        dec32.push_words(&[0x8000_0000 | 100]);
        let snap32 = dec32.snapshot(&status);
        assert_eq!(snap32.samples.len(), 2);
        assert_eq!(snap32.captured_cycle_count(), 101 * 16);
        assert!(snap32.samples[0].bit(0));
        assert!(snap32.samples[0].bit(31));
        assert!(!snap32.samples[0].bit(15));
    }

    #[test]
    fn streaming_full_paged_ignores_write_ptr_and_peeks_partial_pages() {
        struct BitWriter {
            words: Vec<u32>,
            bit_pos: usize,
        }
        impl BitWriter {
            fn new() -> Self {
                Self {
                    words: Vec::new(),
                    bit_pos: 0,
                }
            }
            fn push_bits(&mut self, val: u64, count: usize) {
                for i in 0..count {
                    let limb = self.bit_pos / 32;
                    let off = self.bit_pos % 32;
                    if limb >= self.words.len() {
                        self.words.push(0);
                    }
                    if ((val >> i) & 1) != 0 {
                        self.words[limb] |= 1u32 << off;
                    }
                    self.bit_pos += 1;
                }
            }
        }

        let info = CoreInfo {
            protocol_version: 1,
            schema_hash: 0,
            profile: DebugProfile::Full,
            probe_width: 8,
            capture_width: 8,
            ram_width: 36,
            ram_depth: 64,
            page_words: 4, // 144 bits per page
            capabilities: CAP_COMPACTOR | CAP_BIT_EXACT | CAP_BITSTREAM_RLE | CAP_STREAMING,
        };
        let mut mask = vec![false; 8];
        mask[2] = true;
        mask[5] = true;

        let page_bits = 4 * 36; // 144 bits
        let mut pw = BitWriter::new();
        // Build 5 pages of 2 bits stuck at 1 (1 keyframe + 8 long-RLE tokens of 4096 cycles each per page).
        // Each page = 22b keyframe + 8 * 15b long RLE = 142 bits + 2 bits of 1-padding = 144 bits.
        // Cycles per page = 1 + 8 * 4096 = 32,769 cycles.
        for page_seq in 0u64..5 {
            let page_start = pw.bit_pos;
            pw.push_bits(0b00111, 5); // Keyframe 11100
            pw.push_bits(page_seq, 15);
            pw.push_bits(0b11, 2); // Both active bits = 1
            for _ in 0..8 {
                pw.push_bits(0b011, 3); // Long RLE 110
                pw.push_bits(4095, 12); // 4096 repeats
            }
            while pw.bit_pos < page_start + page_bits {
                pw.push_bits(1, 1);
            }
        }

        let mut dec =
            StreamingCaptureDecoder::new(&info, &mask, true, DEFAULT_MAX_SPARSE_TRANSITIONS)
                .unwrap();

        // Simulate circular BRAM FIFO status where write_ptr wrapped back to 1.
        let wrapped_status = CoreStatus {
            state: CaptureState::Streaming,
            wrapped: true,
            overflow_seen: false,
            fifo_avail_words: 0,
            write_ptr: 1,
            last_fill: 0,
            sample_count: 5 * 32_769,
            trigger_pos: 0,
            dropped_cycles: 0,
        };

        // Feed only the first 2 words (64 bits < 144-bit page) -> partial page peek must already decode!
        dec.push_words(&pw.words[..2]);
        let partial_snap = dec.snapshot(&wrapped_status);
        assert_eq!(partial_snap.samples.len(), 2);
        assert!(partial_snap.samples[0].bit(2));
        assert!(partial_snap.samples[0].bit(5));
        assert_eq!(partial_snap.captured_cycle_count(), 1 + 2 * 4096);

        // Feed the rest one word at a time -> all 5 pages decode with zero truncation or double counting!
        for w in &pw.words[2..] {
            dec.push_words(&[*w]);
        }
        let full_snap = dec.snapshot(&wrapped_status);
        assert_eq!(full_snap.samples.len(), 2);
        assert_eq!(full_snap.samples[0].cycle, 0);
        assert_eq!(full_snap.samples[1].cycle, 5 * 32_769 - 1);
        assert_eq!(full_snap.captured_cycle_count(), 5 * 32_769);
    }

    #[test]
    fn streaming_full_paged_resyncs_to_keyframe_after_fifo_overflow_drop() {
        struct BitWriter {
            words: Vec<u32>,
            bit_pos: usize,
        }
        impl BitWriter {
            fn new() -> Self {
                Self {
                    words: Vec::new(),
                    bit_pos: 0,
                }
            }
            fn push_bits(&mut self, val: u64, count: usize) {
                for i in 0..count {
                    let limb = self.bit_pos / 32;
                    let off = self.bit_pos % 32;
                    if limb >= self.words.len() {
                        self.words.push(0);
                    }
                    if ((val >> i) & 1) != 0 {
                        self.words[limb] |= 1u32 << off;
                    }
                    self.bit_pos += 1;
                }
            }
        }

        let info = CoreInfo {
            protocol_version: 1,
            schema_hash: 0,
            profile: DebugProfile::Full,
            probe_width: 8,
            capture_width: 8,
            ram_width: 36,
            ram_depth: 64,
            page_words: 4, // 144 bits per page
            capabilities: CAP_COMPACTOR | CAP_BIT_EXACT | CAP_BITSTREAM_RLE | CAP_STREAMING,
        };
        let mut mask = vec![false; 8];
        mask[0] = true;
        mask[1] = true;

        let page_bits = 4 * 36;
        let mut pw = BitWriter::new();

        // Page 0: intact, both pins = 0b11.
        let p0 = pw.bit_pos;
        pw.push_bits(0b00111, 5); // Keyframe 11100
        pw.push_bits(0, 15);
        pw.push_bits(0b11, 2);
        pw.push_bits(0b011, 3); // Long RLE
        pw.push_bits(99, 12); // 100 repeats
        while pw.bit_pos < p0 + page_bits {
            pw.push_bits(1, 1);
        }

        // Simulate FIFO overflow: 2 non-keyframe garbage BRAM words (2 * 36 = 72 bits) dropped mid-page!
        pw.push_bits(0x0000_0000, 36);
        pw.push_bits(0x0000_0000, 36);

        // Page 2: intact after overflow, pin 0 flips to 0 (0b10), then flips to 0b01.
        let p2 = pw.bit_pos;
        pw.push_bits(0b00111, 5); // Keyframe 11100
        pw.push_bits(2, 15);
        pw.push_bits(0b10, 2);
        pw.push_bits(0, 1); // Raw sample 0 + 2b01
        pw.push_bits(0b01, 2);
        while pw.bit_pos < p2 + page_bits {
            pw.push_bits(1, 1);
        }

        let mut dec =
            StreamingCaptureDecoder::new(&info, &mask, true, DEFAULT_MAX_SPARSE_TRANSITIONS)
                .unwrap();
        dec.push_words(&pw.words);

        let status = CoreStatus {
            state: CaptureState::Streaming,
            wrapped: false,
            overflow_seen: true,
            fifo_avail_words: 0,
            write_ptr: 0,
            last_fill: 0,
            sample_count: 0,
            trigger_pos: 0,
            dropped_cycles: 2,
        };
        let snap = dec.snapshot(&status);
        // Must have decoded Page 0 (0b11), skipped the 2 misaligned words, re-locked onto
        // Page 2 Keyframe (0b10), and captured the subsequent pin transition (0b01)!
        assert_eq!(snap.samples.len(), 3);
        assert_eq!(snap.samples[0].slice_u64(0, 2), 0b11);
        assert_eq!(snap.samples[1].slice_u64(0, 2), 0b10);
        assert_eq!(snap.samples[2].slice_u64(0, 2), 0b01);
    }

    #[test]
    fn sparse_simple_and_balanced_decoders_preserve_trigger_and_bound_alternating_rle() {
        // 1. Simple sparse preserves exact trigger index even on constant value.
        let status = CoreStatus {
            state: CaptureState::Done,
            wrapped: false,
            overflow_seen: false,
            fifo_avail_words: 0,
            write_ptr: 6,
            last_fill: 0,
            sample_count: 106,
            trigger_pos: 103,
            dropped_cycles: 0,
        };
        let raw = vec![0x5, 0x5, 0x5, 0x5, 0x5, 0x5];
        let simple = decode_simple_raw_sparse(8, &raw, &status).unwrap();
        assert_eq!(simple.captured_cycle_count(), 6);
        let trig_idx = simple.trigger_index.expect("trigger sample preserved");
        assert_eq!(simple.samples[trig_idx].cycle, 103);
        assert_eq!(simple.samples[trig_idx].words, vec![0x5]);

        // 2. Balanced sparse caps huge repeating non-uniform multi-lane RLE runs cleanly.
        let mask = vec![true, true, false, false, false, false, false, false];
        // 8-bit Balanced with 2 active bits -> 4 lanes/word.
        // 0x66 = lanes [10, 01, 10, 01] (alternating every cycle!).
        // Repeating 100,000,000 times must finish immediately and stay bounded by DEFAULT_MAX_SPARSE_TRANSITIONS.
        let stream = vec![0x0000_0066, 0x8000_0000 | 100_000_000];
        let bal = decode_balanced_stream_sparse(8, &mask, &stream, &status).unwrap();
        assert!(bal.samples.len() <= DEFAULT_MAX_SPARSE_TRANSITIONS + 1);
        assert_eq!(bal.samples.last().unwrap().cycle, (100_000_001u64 * 4) - 1);
    }
}
