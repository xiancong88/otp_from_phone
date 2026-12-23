//! Section 3: fragmentation over BLE GATT.
//!
//! Every GATT write or notification carries one packet:
//!
//! ```text
//! byte 0:   flags   bit0 = START, bit1 = END   (a single-packet message has both)
//! byte 1..: payload fragment
//! ```
//!
//! GATT delivers writes/notifications on one characteristic in order, so there is no sequence
//! number. A START while a message is in progress discards the partial message.

use thiserror::Error;

pub const FLAG_START: u8 = 0b01;
pub const FLAG_END: u8 = 0b10;

/// Largest reassembled message (a Noise message, i.e. ciphertext included).
pub const MAX_MESSAGE: usize = 4096;

/// A BLE packet with no negotiated MTU: the default ATT_MTU of 23 leaves 20 bytes of GATT payload.
pub const DEFAULT_PACKET_SIZE: usize = 20;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum FragError {
    #[error("message of {0} bytes exceeds the {MAX_MESSAGE} byte limit")]
    TooLarge(usize),
    #[error("empty packet")]
    EmptyPacket,
    #[error("continuation packet with no message in progress")]
    Orphan,
    #[error("packet size {0} is too small (need at least 2: header + 1 payload byte)")]
    PacketTooSmall(usize),
}

/// The longest value Bluetooth allows one write or notification to carry, whatever the MTU. Android
/// throws on anything longer.
const MAX_PACKET_SIZE: usize = 512;

/// GATT payload size available for one packet at a given ATT MTU (`MTU - 3`).
pub fn packet_size_for_mtu(att_mtu: usize) -> usize {
    att_mtu.saturating_sub(3).clamp(DEFAULT_PACKET_SIZE, MAX_PACKET_SIZE)
}

/// Split `msg` into packets of at most `packet_size` bytes each (header included).
pub fn fragment(msg: &[u8], packet_size: usize) -> Result<Vec<Vec<u8>>, FragError> {
    if packet_size < 2 {
        return Err(FragError::PacketTooSmall(packet_size));
    }
    if msg.len() > MAX_MESSAGE {
        return Err(FragError::TooLarge(msg.len()));
    }
    let chunk = packet_size - 1;
    if msg.is_empty() {
        return Ok(vec![vec![FLAG_START | FLAG_END]]);
    }
    let n = msg.len().div_ceil(chunk);
    Ok(msg
        .chunks(chunk)
        .enumerate()
        .map(|(i, c)| {
            let mut flags = 0;
            if i == 0 {
                flags |= FLAG_START;
            }
            if i == n - 1 {
                flags |= FLAG_END;
            }
            let mut p = Vec::with_capacity(c.len() + 1);
            p.push(flags);
            p.extend_from_slice(c);
            p
        })
        .collect())
}

/// Reassembles packets into messages. One per direction per link.
#[derive(Debug, Default)]
pub struct Reassembler {
    buf: Option<Vec<u8>>,
}

impl Reassembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Drop any partial message (call on disconnect).
    pub fn reset(&mut self) {
        self.buf = None;
    }

    /// Feed one packet. `Ok(Some(msg))` when a message completes.
    /// On any error the partial message is discarded.
    pub fn push(&mut self, packet: &[u8]) -> Result<Option<Vec<u8>>, FragError> {
        let (&flags, payload) = packet.split_first().ok_or(FragError::EmptyPacket)?;
        if flags & FLAG_START != 0 {
            self.buf = Some(Vec::new()); // discards any partial message
        }
        let buf = match self.buf.as_mut() {
            Some(b) => b,
            None => return Err(FragError::Orphan),
        };
        if buf.len() + payload.len() > MAX_MESSAGE {
            let total = buf.len() + payload.len();
            self.buf = None;
            return Err(FragError::TooLarge(total));
        }
        buf.extend_from_slice(payload);
        if flags & FLAG_END != 0 {
            Ok(self.buf.take())
        } else {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(msg: &[u8], size: usize) -> Vec<u8> {
        let mut r = Reassembler::new();
        let mut out = None;
        for p in fragment(msg, size).unwrap() {
            assert!(p.len() <= size);
            out = r.push(&p).unwrap();
        }
        out.unwrap()
    }

    #[test]
    fn single_packet_has_both_flags() {
        let p = fragment(b"hi", 20).unwrap();
        assert_eq!(p, vec![vec![0b11, b'h', b'i']]);
    }

    #[test]
    fn exact_vector_three_packets() {
        // 5 bytes at packet size 3 -> 2 payload bytes per packet.
        let p = fragment(&[1, 2, 3, 4, 5], 3).unwrap();
        assert_eq!(p, vec![vec![0b01, 1, 2], vec![0b00, 3, 4], vec![0b10, 5]]);
    }

    #[test]
    fn empty_message_is_one_packet() {
        assert_eq!(fragment(&[], 20).unwrap(), vec![vec![0b11]]);
        assert_eq!(roundtrip(&[], 20), Vec::<u8>::new());
    }

    #[test]
    fn roundtrip_many_sizes() {
        let msg: Vec<u8> = (0..4096u32).map(|i| (i * 7) as u8).collect();
        for size in [2, 3, 19, 20, 21, 185, 244, 517, 5000] {
            assert_eq!(roundtrip(&msg, size), msg, "size {size}");
        }
        for len in [0usize, 1, 18, 19, 20, 38, 39] {
            assert_eq!(roundtrip(&msg[..len], 20), &msg[..len]);
        }
    }

    #[test]
    fn too_large_both_directions() {
        assert_eq!(fragment(&vec![0; 4097], 20), Err(FragError::TooLarge(4097)));
        let mut r = Reassembler::new();
        // 4097 bytes streamed in: aborts on the packet that crosses the limit.
        let mut res = Ok(None);
        let mut first = true;
        for _ in 0..(4097usize.div_ceil(19)) {
            let mut p = vec![if first { FLAG_START } else { 0 }];
            p.extend_from_slice(&[0u8; 19]);
            first = false;
            res = r.push(&p);
            if res.is_err() {
                break;
            }
        }
        assert!(matches!(res, Err(FragError::TooLarge(_))));
        // After the abort, a continuation is an orphan.
        assert_eq!(r.push(&[0, 1]), Err(FragError::Orphan));
    }

    #[test]
    fn start_discards_partial() {
        let mut r = Reassembler::new();
        assert_eq!(r.push(&[FLAG_START, 1, 2]).unwrap(), None);
        // New message begins; the old fragment must not leak into it.
        assert_eq!(r.push(&[FLAG_START | FLAG_END, 9]).unwrap(), Some(vec![9]));
    }

    #[test]
    fn orphan_and_empty() {
        let mut r = Reassembler::new();
        assert_eq!(r.push(&[0, 1]), Err(FragError::Orphan));
        assert_eq!(r.push(&[FLAG_END, 1]), Err(FragError::Orphan));
        assert_eq!(r.push(&[]), Err(FragError::EmptyPacket));
    }

    #[test]
    fn mtu_math() {
        assert_eq!(packet_size_for_mtu(23), 20);
        assert_eq!(packet_size_for_mtu(247), 244);
        assert_eq!(packet_size_for_mtu(0), 20);
        assert_eq!(packet_size_for_mtu(517), 512); // the usual maximum: 514 would be refused
    }
}
