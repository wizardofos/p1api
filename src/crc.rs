//! CRC16 as used by DSMR 5.0.2 (section 6.2 of the P1 companion standard).
//!
//! Polynomial x^16 + x^15 + x^2 + 1 (0x8005), computed LSB first (so the
//! reflected polynomial 0xA001 is used), initial value 0, no final XOR.
//! This is the variant commonly known as CRC-16/ARC.

const POLY_REFLECTED: u16 = 0xA001;

/// Lookup table built at compile time.
const TABLE: [u16; 256] = build_table();

const fn build_table() -> [u16; 256] {
    let mut table = [0u16; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u16;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ POLY_REFLECTED } else { crc >> 1 };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

/// Compute the DSMR CRC16 over `data`.
pub fn crc16(data: &[u8]) -> u16 {
    data.iter()
        .fold(0u16, |crc, &b| (crc >> 8) ^ TABLE[((crc ^ b as u16) & 0xFF) as usize])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_check_value() {
        // Published check value for CRC-16/ARC.
        assert_eq!(crc16(b"123456789"), 0xBB3D);
    }

    #[test]
    fn empty_input_is_zero() {
        assert_eq!(crc16(b""), 0);
    }

    #[test]
    fn bitwise_matches_table() {
        fn bitwise(data: &[u8]) -> u16 {
            let mut crc = 0u16;
            for &b in data {
                crc ^= b as u16;
                for _ in 0..8 {
                    crc = if crc & 1 != 0 { (crc >> 1) ^ POLY_REFLECTED } else { crc >> 1 };
                }
            }
            crc
        }
        let data = b"/ISk5\\2MT382-1000\r\n\r\n1-3:0.2.8(50)\r\n!";
        assert_eq!(crc16(data), bitwise(data));
    }
}
