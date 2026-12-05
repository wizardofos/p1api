//! Splits a byte stream from the P1 port into complete telegrams.
//!
//! A telegram starts at `/` and ends with `!` followed by four hex CRC digits
//! and CR LF. Bytes before a `/` (for example a partial telegram received
//! when the port was opened mid-transmission) are discarded.

/// Upper bound for a buffered telegram. DSMR 5 telegrams are typically
/// under 2 KiB; a text message adds at most 2 KiB more.
pub const MAX_TELEGRAM_LEN: usize = 16 * 1024;

#[derive(Debug, Default)]
pub struct Framer {
    buf: Vec<u8>,
    /// Number of bytes dropped because they were outside a telegram or the
    /// buffer overflowed.
    pub discarded: u64,
}

impl Framer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed bytes; returns every complete telegram found so far.
    pub fn push(&mut self, data: &[u8]) -> Vec<Vec<u8>> {
        self.buf.extend_from_slice(data);
        let mut out = Vec::new();
        loop {
            // Drop everything before the start marker.
            match self.buf.iter().position(|&b| b == b'/') {
                Some(0) => {}
                Some(n) => {
                    self.discarded += n as u64;
                    self.buf.drain(..n);
                }
                None => {
                    self.discarded += self.buf.len() as u64;
                    self.buf.clear();
                    break;
                }
            }
            // A new '/' before the '!' means the previous telegram was cut off.
            let next_start = self.buf[1..].iter().position(|&b| b == b'/').map(|p| p + 1);
            let bang = self.buf.iter().position(|&b| b == b'!');
            match (bang, next_start) {
                (Some(b), Some(s)) if s < b => {
                    self.discarded += s as u64;
                    self.buf.drain(..s);
                    continue;
                }
                (None, Some(s)) => {
                    self.discarded += s as u64;
                    self.buf.drain(..s);
                    continue;
                }
                (Some(b), _) => {
                    // Wait for "!XXXX" plus the trailing CR LF.
                    let crc_end = b + 5;
                    if self.buf.len() < crc_end + 2 {
                        break;
                    }
                    let mut end = crc_end;
                    if self.buf[end] == b'\r' {
                        end += 1;
                    }
                    if self.buf.get(end) == Some(&b'\n') {
                        end += 1;
                    }
                    let telegram: Vec<u8> = self.buf.drain(..end).collect();
                    out.push(telegram);
                }
                (None, None) => {
                    if self.buf.len() > MAX_TELEGRAM_LEN {
                        self.discarded += self.buf.len() as u64;
                        self.buf.clear();
                    }
                    break;
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: &[u8] = b"/ABC5\\test\r\n\r\n1-3:0.2.8(50)\r\n!1234\r\n";

    #[test]
    fn single_telegram_in_one_chunk() {
        let mut f = Framer::new();
        let out = f.push(T);
        assert_eq!(out, vec![T.to_vec()]);
        assert_eq!(f.discarded, 0);
    }

    #[test]
    fn telegram_split_byte_by_byte() {
        let mut f = Framer::new();
        let mut out = Vec::new();
        for b in T {
            out.extend(f.push(&[*b]));
        }
        assert_eq!(out, vec![T.to_vec()]);
    }

    #[test]
    fn leading_garbage_is_discarded() {
        let mut f = Framer::new();
        let mut data = b"8(00002)\r\n!ABCD\r\n".to_vec();
        data.extend_from_slice(T);
        let out = f.push(&data);
        assert_eq!(out, vec![T.to_vec()]);
        assert!(f.discarded > 0);
    }

    #[test]
    fn two_telegrams_back_to_back() {
        let mut f = Framer::new();
        let mut data = T.to_vec();
        data.extend_from_slice(T);
        assert_eq!(f.push(&data).len(), 2);
    }

    #[test]
    fn truncated_telegram_is_dropped_when_next_starts() {
        let mut f = Framer::new();
        let mut data = b"/ABC5\\cut\r\n\r\n1-0:1.8".to_vec();
        data.extend_from_slice(T);
        assert_eq!(f.push(&data), vec![T.to_vec()]);
    }

    #[test]
    fn overflow_without_end_marker_is_cleared() {
        let mut f = Framer::new();
        let mut data = b"/".to_vec();
        data.extend(std::iter::repeat_n(b'x', MAX_TELEGRAM_LEN + 1));
        assert!(f.push(&data).is_empty());
        assert!(f.buf.is_empty());
    }
}
