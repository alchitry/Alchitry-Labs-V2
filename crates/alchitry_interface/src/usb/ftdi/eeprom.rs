use alchitry_boards::Board;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use rand::RngExt;

use crate::board::BoardHardwareExt;

/// Generates a random alphanumeric serial number suitable for FTDI EEPROMs.
pub fn generate_random_serial(length: usize) -> String {
    let mut rng = rand::rng();
    generate_random_serial_with_rng(length, &mut rng)
}

pub fn generate_random_serial_with_rng<R: RngExt + ?Sized>(length: usize, rng: &mut R) -> String {
    const CHAR_POOL: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    (0..length)
        .map(|_| {
            let idx = rng.random_range(0..CHAR_POOL.len());
            CHAR_POOL[idx] as char
        })
        .collect()
}

/// Generates FT2232H EEPROM configuration image with Xilinx JTAG signature in the user area.
///
/// Returns a Base64-encoded 2048-byte EEPROM image.
pub fn generate_eeprom(
    board: &str,
    description: Option<&str>,
    serial: Option<&str>,
    vendor: &str,
    manufacturer: &str,
) -> String {
    let description = description.unwrap_or(board);
    let owned_serial;
    let serial = match serial {
        Some(s) => s,
        None => {
            owned_serial = generate_random_serial(6);
            &owned_serial
        }
    };

    let mut buf = [0u8; 256];

    // Base FT2232H configuration header
    buf[0] = 0x08;
    buf[1] = 0x01; // Word 0: 0x0108
    buf[2] = 0x04;
    buf[3] = 0x03; // Word 1: VID = 0x0403
    buf[4] = 0x60;
    buf[5] = 0x10; // Word 2: PID = 0x6010
    buf[6] = 0x07;
    buf[7] = 0x00; // Word 3: bcdDevice = 0x0700 (FT2232H)
    buf[8] = 0x32;
    buf[9] = 0x80; // Word 4: Config = 0x8032
    buf[10] = 0x00;
    buf[11] = 0x08; // Word 5: 0x0800
    buf[12] = 0x00;
    buf[13] = 0x00; // Word 6: 0x0000

    // String descriptor layout calculation
    let mfg_offset = 0x9Ausize;
    let mfg_len = 2 + manufacturer.chars().count() * 2;

    let desc_offset = mfg_offset + mfg_len;
    let desc_len = 2 + description.chars().count() * 2;

    let serial_offset = desc_offset + desc_len;
    let serial_len = 2 + serial.chars().count() * 2;

    let end_offset = serial_offset + serial_len;
    assert!(
        end_offset + 2 <= 254,
        "EEPROM string descriptors exceed available 256-byte EEPROM space"
    );

    // Header pointers (Words 7, 8, 9)
    buf[14] = mfg_len as u8;
    buf[15] = mfg_offset as u8;
    buf[16] = desc_len as u8;
    buf[17] = desc_offset as u8;
    buf[18] = serial_len as u8;
    buf[19] = serial_offset as u8;

    // Word 0x0C: 0x5600
    buf[24] = 0x00;
    buf[25] = 0x56;

    // Xilinx User Area starting at Word 0x0D (byte offset 0x1A)
    let mut ua_data = vec![0x03u8, 0x00, 0x4A, 0x58];
    ua_data.extend_from_slice(vendor.as_bytes());
    ua_data.push(0);
    ua_data.extend_from_slice(board.as_bytes());
    ua_data.push(0);

    if ua_data.len() % 2 != 0 {
        ua_data.push(0);
    }
    assert!(
        0x1A + ua_data.len() <= mfg_offset,
        "EEPROM user area exceeds available space before string descriptors"
    );

    // Write User Area into buffer with 16-bit word byte swap
    for i in (0..ua_data.len()).step_by(2) {
        buf[0x1A + i] = ua_data[i + 1];
        buf[0x1A + i + 1] = ua_data[i];
    }

    fn write_string_desc(buf: &mut [u8; 256], offset: usize, s: &str) {
        let length = 2 + s.chars().count() * 2;
        buf[offset] = 0x03;
        buf[offset + 1] = length as u8;
        for (idx, ch) in s.chars().enumerate() {
            let code = ch as u32;
            buf[offset + 2 + idx * 2] = 0x00;
            buf[offset + 3 + idx * 2] = (code & 0xFF) as u8;
        }
    }

    write_string_desc(&mut buf, mfg_offset, manufacturer);
    write_string_desc(&mut buf, desc_offset, description);
    write_string_desc(&mut buf, serial_offset, serial);

    // Terminator at end of serial string descriptor
    buf[end_offset] = 0x03;
    buf[end_offset + 1] = 0x02;

    // 16-bit rotating checksum over words 0..126 (bytes 0..253)
    let mut checksum: u16 = 0xAAAA;
    for i in 0..127 {
        let word = u16::from(buf[i * 2]) | (u16::from(buf[i * 2 + 1]) << 8);
        checksum ^= word;
        checksum = checksum.rotate_left(1);
    }

    buf[254] = (checksum & 0xFF) as u8;
    buf[255] = ((checksum >> 8) & 0xFF) as u8;

    // FTDI EEPROMs repeat the 256-byte image across 2048 bytes (8x)
    let mut full_buffer = Vec::with_capacity(2048);
    for _ in 0..8 {
        full_buffer.extend_from_slice(&buf);
    }

    STANDARD.encode(&full_buffer)
}

/// Generates FT2232H EEPROM configuration image for a known `Board`.
pub fn generate_eeprom_for_board(
    board: Board,
    serial: Option<&str>,
    vendor: &str,
    manufacturer: &str,
) -> String {
    let prod = board
        .usb_descriptor()
        .product
        .unwrap_or_else(|| board.name());
    generate_eeprom(prod, Some(prod), serial, vendor, manufacturer)
}

#[cfg(test)]
mod tests {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;

    use super::{generate_eeprom, generate_random_serial};

    fn decode_first_page(encoded: &str) -> [u8; 256] {
        let decoded = STANDARD.decode(encoded).unwrap();
        assert_eq!(decoded.len(), 2048);
        decoded[..256].try_into().unwrap()
    }

    fn read_utf16_desc(img: &[u8; 256], offset: usize, len: usize) -> String {
        assert_eq!(img[offset], 0x03);
        assert_eq!(img[offset + 1] as usize, len);
        let char_count = (len - 2) / 2;
        (0..char_count)
            .map(|i| {
                assert_eq!(img[offset + 2 + i * 2], 0x00);
                img[offset + 3 + i * 2] as char
            })
            .collect()
    }

    #[test]
    fn eeprom_encodes_string_descriptors_terminator_and_default_description() {
        let encoded = generate_eeprom("MyBoard", None, Some("SER123"), "Vend", "MfgCo");
        let img = decode_first_page(&encoded);

        let mfg_len = img[14] as usize;
        let mfg_off = img[15] as usize;
        let desc_len = img[16] as usize;
        let desc_off = img[17] as usize;
        let serial_len = img[18] as usize;
        let serial_off = img[19] as usize;

        assert_eq!(mfg_off, 0x9A);
        assert_eq!(read_utf16_desc(&img, mfg_off, mfg_len), "MfgCo");
        assert_eq!(read_utf16_desc(&img, desc_off, desc_len), "MyBoard");
        assert_eq!(read_utf16_desc(&img, serial_off, serial_len), "SER123");

        // Terminator right after serial descriptor.
        let end_off = serial_off + serial_len;
        assert_eq!(&img[end_off..end_off + 2], &[0x03, 0x02]);
    }

    #[test]
    fn eeprom_auto_generates_serial_and_handles_odd_and_even_user_area_padding() {
        // Odd total length before padding: 4 (header) + 3 ("Ven") + 1 + 2 ("Bd") + 1 = 11 -> padded to 12.
        let odd_img = decode_first_page(&generate_eeprom("Bd", Some("Desc"), None, "Ven", "Mfg"));
        let serial_len = odd_img[18] as usize;
        let serial_off = odd_img[19] as usize;
        let auto_serial = read_utf16_desc(&odd_img, serial_off, serial_len);
        assert_eq!(auto_serial.len(), 6);
        assert!(auto_serial.chars().all(|c| c.is_ascii_alphanumeric()));

        // Verify swapped 16-bit words for odd user area: [0x03,0x00, 0x4A,0x58, 'V','e','n',0,'B','d',0,0]
        assert_eq!(
            &odd_img[0x1A..0x1A + 12],
            &[
                0x00, 0x03, 0x58, 0x4A, b'e', b'V', 0, b'n', b'd', b'B', 0, 0
            ]
        );

        // Even total length: 4 + 4 ("Vend") + 1 + 2 ("Bd") + 1 = 12 (no extra padding byte).
        let even_img = decode_first_page(&generate_eeprom(
            "Bd",
            Some("Desc"),
            Some("S1"),
            "Vend",
            "Mfg",
        ));
        assert_eq!(
            &even_img[0x1A..0x1A + 12],
            &[
                0x00, 0x03, 0x58, 0x4A, b'e', b'V', b'd', b'n', b'B', 0, 0, b'd'
            ]
        );

        assert_eq!(generate_random_serial(0), "");
        assert_eq!(generate_random_serial(12).len(), 12);
    }
}
