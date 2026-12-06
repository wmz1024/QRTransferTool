use ct_qr::{decode_all, payload_capacity, render, Ecc, QrOptions};

fn frame_like(payload_len: usize) -> Vec<u8> {
    // Mimics a real bulk frame: 32 byte structured header + 4 byte FEC id + payload.
    let mut state: u32 = 0xC0FF_EE42;
    let mut frame = vec![0u8; 32];
    frame[0] = b'O';
    frame[1] = b'X';
    frame[2] = 1;
    frame[3] = 1;
    frame[4..8].copy_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
    frame[16..24].copy_from_slice(&8330u64.to_le_bytes());
    frame[24..26].copy_from_slice(&(payload_len as u16).to_le_bytes());
    frame[26] = 1;
    frame[27] = 1;
    for _ in 0..(payload_len + 4) {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        frame.push((state >> 24) as u8);
    }
    frame
}

/// Regression test: a frame that exactly fills the QR capacity must render and decode.
#[test]
fn full_capacity_frame_roundtrip() {
    let capacity = payload_capacity(30, Ecc::L);
    assert_eq!(capacity, 1732, "v30-L byte capacity");
    let frame = frame_like(capacity - 36);
    assert_eq!(frame.len(), capacity);

    let opts = QrOptions {
        ecc: Ecc::L,
        max_version: 30,
        module_px: 2,
        quiet: 4,
    };
    let img = render(&frame, &opts).expect("full capacity frame must render");
    let decoded = decode_all(&img);
    assert!(
        decoded.iter().any(|candidate| candidate == &frame),
        "decoded {} payloads of lengths {:?}",
        decoded.len(),
        decoded.iter().map(Vec::len).collect::<Vec<_>>()
    );
}

#[test]
fn arange_of_sizes_roundtrip() {
    for size in [10usize, 300, 900, 1696] {
        let payload: Vec<u8> = (0..size).map(|i| ((i * 91 + 7) % 256) as u8).collect();
        let opts = QrOptions {
            ecc: Ecc::L,
            max_version: 30,
            module_px: 2,
            quiet: 4,
        };
        let img = render(&payload, &opts).expect("render");
        let decoded = decode_all(&img);
        assert!(
            decoded.iter().any(|candidate| candidate == &payload),
            "size {size} did not roundtrip"
        );
    }
}
