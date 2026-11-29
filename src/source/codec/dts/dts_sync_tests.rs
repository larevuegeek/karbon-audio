use super::*;

#[test]
fn normalizes_every_packing_back_to_the_16_bit_big_endian_stream() {
    let stream: Vec<u8> = (0..7 * 40).map(|index| (index * 73 + 5) as u8).collect();
    for packing in [
        DtsPacking::Be16,
        DtsPacking::Le16,
        DtsPacking::Be14,
        DtsPacking::Le14,
    ] {
        let container = pack_dts_stream(&stream, packing);
        assert_eq!(container.len(), packing.container_len(stream.len()));
        let mut output = vec![0; stream.len()];
        assert_eq!(packing.normalize(&container, &mut output), stream.len());
        assert_eq!(output, stream, "{packing:?}");
        // Sortie plus courte : remplie sans dépassement.
        let mut short = vec![0; 11];
        assert_eq!(
            packing.normalize(&container, &mut short),
            if packing.is_14bit() { 11 } else { 10 }
        );
        assert_eq!(short[..10], stream[..10]);
    }
}

const FIXTURE: &[u8] = include_bytes!("../../../decoder/dts/dts_fixture_51.dts");
const FRAME: usize = 2012;

fn packed_frames(packing: DtsPacking, count: usize) -> Vec<u8> {
    FIXTURE
        .chunks(FRAME)
        .take(count)
        .flat_map(|frame| pack_dts_stream(frame, packing))
        .collect()
}

#[test]
fn reads_frame_information_in_every_packing() {
    for packing in [
        DtsPacking::Be16,
        DtsPacking::Le16,
        DtsPacking::Be14,
        DtsPacking::Le14,
    ] {
        let bytes = packed_frames(packing, 1);
        let info = read_dts_frame_info(&bytes).unwrap();
        assert_eq!(info.packing, packing);
        assert_eq!(info.samples, 512);
        assert_eq!(info.sample_rate, 48_000);
        assert_eq!(info.container_len, bytes.len());
        assert_eq!(read_dts_frame_info(&bytes[..23]), None);
    }
    // Champ SHORT altéré : trame de terminaison refusée.
    let mut bytes = FIXTURE[..32].to_vec();
    bytes[4] &= 0x81;
    assert_eq!(read_dts_frame_info(&bytes), None);
}

#[test]
fn confirms_a_sequence_of_four_frames_after_leading_bytes() {
    for packing in [
        DtsPacking::Be16,
        DtsPacking::Le16,
        DtsPacking::Be14,
        DtsPacking::Le14,
    ] {
        let mut window = vec![0x11; 301];
        window.extend(packed_frames(packing, 5));
        assert_eq!(
            find_dts_frame_sequence(&window, 4096),
            DtsSequence::Found {
                offset: 301,
                packing
            }
        );
        // Trois trames seulement : confirmation impossible dans cette fenêtre.
        let short = &window[..301 + 3 * packing.container_len(FRAME) + 10];
        assert!(matches!(
            find_dts_frame_sequence(short, 4096),
            DtsSequence::NeedMoreData { len } if len > short.len()
        ));
        // Première trame hors de la zone de recherche.
        assert_eq!(find_dts_frame_sequence(&window, 300), DtsSequence::Absent);
    }
}

#[test]
fn tolerates_zero_padding_and_extension_substreams_but_not_other_bytes() {
    let mut window = Vec::new();
    for frame in FIXTURE.chunks(FRAME).take(4) {
        window.extend(frame);
        window.extend([0; 36]);
        // Sous-flux d'extension de 64 octets (en-tête court).
        window.extend([0x64, 0x58, 0x20, 0x25]);
        window.extend((63u64 << 29).to_be_bytes());
        window.extend([0x5A; 52]);
    }
    let offset = DtsSequence::Found {
        offset: 0,
        packing: DtsPacking::Be16,
    };
    assert_eq!(find_dts_frame_sequence(&window, 1), offset);
    window[FRAME + 36] = 0x65;
    assert_eq!(find_dts_frame_sequence(&window, 1), DtsSequence::Absent);
    // Bruit sans synchronisation.
    let noise: Vec<u8> = (0..20_000u32)
        .map(|index: u32| (index.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    assert_eq!(find_dts_frame_sequence(&noise, 4096), DtsSequence::Absent);
}
