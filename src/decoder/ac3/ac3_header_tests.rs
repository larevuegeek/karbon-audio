use super::*;

#[test]
fn reads_ac3_and_eac3_sync_headers() {
    let ac3 = parse_sync_header(include_bytes!("ac3_fixture_stereo.ac3")).unwrap();
    assert_eq!(
        (ac3.eac3, ac3.frame_len, ac3.sample_rate, ac3.acmod, ac3.lfe, ac3.blocks),
        (false, 768, 48_000, 2, false, 6)
    );
    let eac3 = parse_sync_header(include_bytes!("ac3_fixture_51.eac3")).unwrap();
    assert_eq!(
        (eac3.eac3, eac3.stream_type, eac3.acmod, eac3.lfe, eac3.blocks, eac3.bsid),
        (true, 0, 7, true, 6, 16)
    );
    assert_eq!(ACMOD_CHANNELS[usize::from(eac3.acmod)], 5);
}

#[test]
fn handles_reduced_rates_half_rate_bsid_and_rejects_reserved_values() {
    // E-AC-3, fscod = 3 : fscod2 = 1 (22,05 kHz), six blocs.
    let reduced = [0x0B, 0x77, 0x00, 0xFF, 0xD4, 0x80, 0, 0];
    let header = parse_sync_header(&reduced).unwrap();
    assert_eq!((header.sample_rate, header.blocks, header.rate_code), (22_050, 6, 1));
    // AC-3 bsid 9 : demi-fréquence.
    let half = [0x0B, 0x77, 0, 0, 0x1E, 9 << 3, 0x40, 0];
    assert_eq!(parse_sync_header(&half).unwrap().sample_rate, 24_000);
    for bad in [
        [0x0B, 0x77, 0, 0, 0xC0, 8 << 3, 0, 0],
        [0x0B, 0x77, 0, 0, 0x26, 8 << 3, 0, 0],
        [0x0B, 0x77, 0, 0, 0x1E, 17 << 3, 0, 0],
        [0x0B, 0x77, 0xC0, 0xFF, 0x34, 16 << 3, 0, 0],
        [0x0B, 0x77, 0x00, 0xFF, 0xF4, 16 << 3, 0, 0],
        [0x77, 0x0B, 0, 0, 0x1E, 8 << 3, 0, 0],
    ] {
        assert!(parse_sync_header(&bad).is_none(), "{bad:02X?}");
    }
    assert!(parse_sync_header(&[0x0B, 0x77, 0]).is_none());
}

#[test]
fn reads_lfe_flag_after_the_mix_levels_of_every_mode() {
    for acmod in 0..8u8 {
        for lfe in [false, true] {
            // cmixlev, surmixlev et dsurmod à 1 pour vérifier la position du bit lfeon.
            let mut bits: u16 = u16::from(acmod) << 13;
            let mut position = 13;
            let mut skip = |count: u32| {
                position -= count;
                bits |= ((1 << count) - 1) << position;
            };
            if acmod & 1 != 0 && acmod != 1 {
                skip(2);
            }
            if acmod & 4 != 0 {
                skip(2);
            }
            if acmod == 2 {
                skip(2);
            }
            if lfe {
                bits |= 1 << (position - 1);
            }
            let [high, low] = bits.to_be_bytes();
            let header = parse_sync_header(&[0x0B, 0x77, 0, 0, 0x1E, 8 << 3, high, low]).unwrap();
            assert_eq!((header.acmod, header.lfe), (acmod, lfe));
        }
    }
}
