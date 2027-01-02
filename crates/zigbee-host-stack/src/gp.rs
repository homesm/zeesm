//! Green Power device frames (GPDF) as the radio hears them: the GP stub NWK header of a
//! SrcID GPD (Green Power Basic 1.1.2, A.1.4.1) and maintenance frames (A.1.4.2.1), such as
//! the Channel Request a GPD sends while it looks for the network's channel. Security is
//! checked by the sink or proxy that holds the GPD's key; this layer only separates the fields.

/// A GPDF a SrcID-addressed GPD sent, or a maintenance frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gpdf {
    /// The SrcID; 0 for a maintenance frame, which carries none (A.1.4.1.4).
    pub source: u32,
    /// A maintenance frame (frame type 0b01): no SrcID, never protected.
    pub maintenance: bool,
    /// The MAC sequence number (the duplicate filter's counter at security level 0).
    pub sequence: u8,
    pub auto_commissioning: bool,
    /// Security level 0, 2 or 3 (level 1 is reserved and refused).
    pub level: u8,
    /// The SecurityKey sub-field: an individual key.
    pub key_bit: bool,
    pub rx_after_tx: bool,
    /// The security frame counter (levels 2 and 3).
    pub counter: Option<u32>,
    /// GPD command and payload as sent: encrypted at level 3.
    pub command: u8,
    pub payload: Vec<u8>,
    /// The MIC (levels 2 and 3), in transmission order as a little-endian value.
    pub mic: Option<u32>,
}

/// Whether a MAC data payload is a GPDF: its NWK frame control names protocol version 3.
pub fn is_gpdf(payload: &[u8]) -> bool {
    payload.first().is_some_and(|fc| (fc >> 2) & 0x0f == 3)
}

/// Separate a data GPDF from a SrcID GPD, or an unprotected maintenance frame. Other
/// application IDs, frames sent to a GPD, the reserved security level, protected maintenance
/// frames and truncated frames are refused.
pub fn decode(payload: &[u8], sequence: u8) -> Option<Gpdf> {
    let (&control, mut rest) = payload.split_first()?;
    if !is_gpdf(payload) {
        return None;
    }
    if control & 0x03 == 0x01 {
        return maintenance(control, rest, sequence);
    }
    if control & 0x03 != 0 {
        return None;
    }
    let extended = if control & 0x80 != 0 {
        let (&e, tail) = rest.split_first()?;
        rest = tail;
        e
    } else {
        0
    };
    // ApplicationID 0 (SrcID) and direction from the GPD only.
    if extended & 0x07 != 0 || extended & 0x80 != 0 {
        return None;
    }
    let level = (extended >> 3) & 0x03;
    if level == 1 {
        return None;
    }
    let source = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?);
    rest = &rest[4..];
    let counter = if level >= 2 {
        let c = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?);
        rest = &rest[4..];
        Some(c)
    } else {
        None
    };
    let mic = if level >= 2 {
        let at = rest.len().checked_sub(4)?;
        let m = u32::from_le_bytes(rest[at..].try_into().ok()?);
        rest = &rest[..at];
        Some(m)
    } else {
        None
    };
    let (&command, data) = rest.split_first()?;
    Some(Gpdf {
        source,
        maintenance: false,
        sequence,
        auto_commissioning: control & 0x40 != 0,
        level,
        key_bit: extended & 0x20 != 0,
        rx_after_tx: extended & 0x40 != 0,
        counter,
        command,
        payload: data.to_vec(),
        mic,
    })
}
/// A maintenance frame (A.1.4.2.1): neither a SrcID nor security fields; an extended frame
/// control, when present, names ApplicationID 0, no security and the direction from the GPD.
fn maintenance(control: u8, mut rest: &[u8], sequence: u8) -> Option<Gpdf> {
    let mut rx_after_tx = false;
    if control & 0x80 != 0 {
        let (&extended, tail) = rest.split_first()?;
        if extended & 0x07 != 0 || extended & 0x18 != 0 || extended & 0x80 != 0 {
            return None;
        }
        rx_after_tx = extended & 0x40 != 0;
        rest = tail;
    }
    let (&command, data) = rest.split_first()?;
    Some(Gpdf {
        source: 0,
        maintenance: true,
        sequence,
        auto_commissioning: control & 0x40 != 0,
        level: 0,
        key_bit: false,
        rx_after_tx,
        counter: None,
        command,
        payload: data.to_vec(),
        mic: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_frames_separate_and_others_are_refused() {
        // GP Basic A.1.5.4.2: level 2, SrcID 0x87654321, counter 2, Off, MIC CF787E72.
        let frame = [
            0x8c, 0x10, 0x21, 0x43, 0x65, 0x87, 0x02, 0, 0, 0, 0x20, 0xcf, 0x78, 0x7e, 0x72,
        ];
        let g = decode(&frame, 9).unwrap();
        assert_eq!((g.source, g.level, g.counter), (0x8765_4321, 2, Some(2)));
        assert_eq!((g.command, g.payload.as_slice()), (0x20, &[][..]));
        assert_eq!(g.mic, Some(u32::from_le_bytes([0xcf, 0x78, 0x7e, 0x72])));
        assert!(!g.key_bit && !g.auto_commissioning && g.sequence == 9);
        // Without the extended frame control: level 0, a Toggle with no MIC.
        let plain = decode(&[0x0c, 0x01, 0x02, 0x03, 0x04, 0x22], 5).unwrap();
        assert_eq!((plain.level, plain.command, plain.mic), (0, 0x22, None));
        // A Channel Request maintenance frame (frame type 0b01, auto-commissioning clear):
        // no SrcID, the command and its payload.
        let request = decode(&[0x0d, 0xe3, 0x84], 0x31).unwrap();
        assert!(request.maintenance && request.source == 0);
        assert_eq!(
            (request.command, request.payload.as_slice()),
            (0xe3, &[0x84][..])
        );
        assert_eq!(
            (request.level, request.counter, request.sequence),
            (0, None, 0x31)
        );
        // With an extended frame control naming RxAfterTx.
        let listening = decode(&[0x8d, 0x40, 0xe3, 0x21], 1).unwrap();
        assert!(listening.maintenance && listening.rx_after_tx);
        // Protected maintenance frames, IEEE-addressed GPDs, frames to a GPD, level 1 and
        // ordinary Zigbee NWK frames are refused.
        assert!(decode(&[0x8d, 0x10, 0xe3, 0x21], 0).is_none());
        assert!(decode(&[0x0d], 0).is_none());
        assert!(decode(&[0x8c, 0x02, 1, 2, 3, 4, 0x22], 0).is_none());
        assert!(decode(&[0x8c, 0x80, 1, 2, 3, 4, 0x22], 0).is_none());
        assert!(decode(&[0x8c, 0x08, 1, 2, 3, 4, 0x22], 0).is_none());
        assert!(decode(&[0x08, 0x02, 0, 0], 0).is_none());
        assert!(decode(&frame[..12], 0).is_none());
    }
}
