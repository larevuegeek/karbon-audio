use super::*;
use crate::decoder::bit_reader::BitReader;

/// IID nul et cohérence totale : les deux canaux reçoivent le mono, sans décorrélé.
#[test]
fn neutral_parameters_copy_the_mono_signal() {
    let tables = tables();
    for (row, quant) in [(7usize, "grossier"), (7 + 23, "fin")] {
        let [h11, h12, h21, h22] = tables.mix_a[row][0];
        assert!((h11 - 1.0).abs() < 1e-6 && (h12 - 1.0).abs() < 1e-6, "{quant}");
        assert!(h21.abs() < 1e-6 && h22.abs() < 1e-6, "{quant}");
    }
    // Les phases lissées sont unitaires.
    assert!(tables.smooth.iter().all(|[re, im]| ((re * re + im * im) - 1.0).abs() < 1e-5));
}

/// PS neutre : canaux gauche et droit identiques dès que les matrices sont établies, bandes
/// QMF hors banc hybride recopiées.
#[test]
fn neutral_stereo_processing_gives_identical_channels() {
    let mut decoder = PsDecoder::new();
    decoder.data.nr_iid_par = 20;
    decoder.data.nr_icc_par = 20;
    decoder.data.num_env = 1;
    decoder.data.num_env_old = 1;
    decoder.data.border_position = [-1, 31, 0, 0, 0, 0];
    let mut state = 7u32;
    let mut frames: Vec<Box<[[Complex; 64]; X_SLOTS]>> = (0..4)
        .map(|_| {
            let mut frame = Box::new([[[0.0f32; 2]; 64]; X_SLOTS]);
            for row in frame.iter_mut() {
                for value in row.iter_mut().take(20) {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    *value = [(state >> 8) as f32 / 16_777_216.0 - 0.5, (state & 0xFF) as f32 / 256.0 - 0.5];
                }
            }
            frame
        })
        .collect();
    let original: Vec<_> = frames.iter().map(|frame| frame.clone()).collect();
    let mut right = Box::new([[[0.0f32; 2]; 64]; X_SLOTS]);
    for (index, frame) in frames.iter_mut().enumerate() {
        decoder.apply(frame, &mut right, 20);
        if index == 0 {
            // Première trame : matrices interpolées depuis zéro.
            continue;
        }
        // Canal gauche = h11 × mono + h21 × décorrélé, avec h11 = 1 et h21 = 0.
        for (slot, row) in frame.iter().enumerate().take(SLOTS) {
            assert_eq!(row[..64], right[slot][..64]);
        }
    }
    // Bandes QMF au-delà du banc hybride : recopiées telles quelles.
    for (frame, source) in frames.iter().zip(&original).skip(1) {
        for slot in 0..SLOTS {
            assert_eq!(frame[slot][10], source[slot][10]);
        }
    }
}

/// ps_data() aléatoires : jamais de panique, consommation bornée.
#[test]
fn survives_random_ps_data() {
    let mut data = PsData::default();
    let mut state = 0xDEAD_BEEFu32;
    for round in 0..20_000 {
        let length = 1 + round % 40;
        let bytes: Vec<u8> = (0..length)
            .map(|_| {
                state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (state >> 16) as u8
            })
            .collect();
        let mut reader = BitReader::new(&bytes);
        let budget = (round * 7) % (length * 8 + 1);
        let consumed = data.read(&mut reader, budget);
        assert!(consumed <= budget);
        assert!(data.num_env <= PS_MAX_ENVELOPES);
    }
}
