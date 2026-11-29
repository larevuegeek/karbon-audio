use super::*;
use crate::decoder::{AudioBlock, AudioPlanes, AudioSpec, SampleFormat};
use crate::output::sample_converter::SampleConverter;
use crate::output::{HardwareFormat, dop_pcm_rate};

const DSD64: u32 = 2_822_400;

fn dsd_block(planes: &[Vec<u8>]) -> AudioBlock<'_> {
    AudioBlock {
        spec: AudioSpec { sample_rate: DSD64, channels: planes.len() as u16, format: SampleFormat::Dsd },
        frames: planes[0].len() * 8,
        planes: AudioPlanes::Dsd(planes),
    }
}

#[test]
fn frequence_porteuse_dop() {
    assert_eq!(dop_pcm_rate(DSD64), 176_400);
    assert_eq!(dop_pcm_rate(DSD64 * 2), 352_800);
    assert_eq!(dop_pcm_rate(DSD64 * 4), 705_600);
}

#[test]
fn encode_deux_octets_par_mot_avec_marqueurs_alternes() {
    let planes = vec![vec![0xA1, 0xA2, 0xA3, 0xA4], vec![0xB1, 0xB2, 0xB3, 0xB4]];
    let block = dsd_block(&planes);
    let mut encoder = DopEncoder::new(2, HardwareSample::S24Packed).unwrap();
    let mut out = [0; 12];
    assert_eq!(encoder.encode(&block, 0, &mut out).unwrap(), (32, 2));
    // Mot 24 bits = marqueur | premier octet | second octet, écrit en petit-boutiste.
    assert_eq!(out, [0xA2, 0xA1, 0x05, 0xB2, 0xB1, 0x05, 0xA4, 0xA3, 0xFA, 0xB4, 0xB3, 0xFA]);
}

#[test]
fn marqueurs_continus_d_un_bloc_a_l_autre() {
    let planes = vec![vec![0x11, 0x22]];
    let block = dsd_block(&planes);
    let mut encoder = DopEncoder::new(1, HardwareSample::S24Packed).unwrap();
    let mut out = [0; 3];
    let markers: Vec<u8> = (0..5)
        .map(|_| {
            encoder.encode(&block, 0, &mut out).unwrap();
            out[2]
        })
        .collect();
    assert_eq!(markers, [0x05, 0xFA, 0x05, 0xFA, 0x05]);
    encoder.reset();
    encoder.encode(&block, 0, &mut out).unwrap();
    assert_eq!(out[2], DOP_MARKER_FIRST);
}

#[test]
fn conteneurs_32_bits() {
    let planes = vec![vec![0x12, 0x34]];
    let block = dsd_block(&planes);
    let mut out = [0; 4];
    // WASAPI : 24 utiles en haut du mot.
    DopEncoder::new(1, HardwareSample::S32Le).unwrap().encode(&block, 0, &mut out).unwrap();
    assert_eq!(out, [0x00, 0x34, 0x12, 0x05]);
    // ALSA S24_LE : 24 utiles en bas du mot.
    DopEncoder::new(1, HardwareSample::S24In32Low).unwrap().encode(&block, 0, &mut out).unwrap();
    assert_eq!(out, [0x34, 0x12, 0x05, 0x00]);
}

#[test]
fn octet_orphelin_complete_par_le_bloc_suivant() {
    let first = vec![vec![0xA1, 0xA2, 0xA3], vec![0xB1, 0xB2, 0xB3]];
    let second = vec![vec![0xA4, 0xA5, 0xA6], vec![0xB4, 0xB5, 0xB6]];
    let mut encoder = DopEncoder::new(2, HardwareSample::S24Packed).unwrap();
    let mut out = [0; 12];
    // 3 octets : un mot complet, le troisième attend.
    assert_eq!(encoder.encode(&dsd_block(&first), 0, &mut out).unwrap(), (24, 1));
    assert_eq!(out[..6], [0xA2, 0xA1, 0x05, 0xB2, 0xB1, 0x05]);
    // Bloc suivant : l'orphelin A3 s'apparie avec A4, puis A5 A6.
    assert_eq!(encoder.encode(&dsd_block(&second), 0, &mut out).unwrap(), (24, 2));
    assert_eq!(out, [0xA4, 0xA3, 0xFA, 0xB4, 0xB3, 0xFA, 0xA6, 0xA5, 0x05, 0xB6, 0xB5, 0x05]);
}

#[test]
fn s_arrete_quand_la_sortie_est_pleine() {
    let planes = vec![vec![1, 2, 3, 4, 5, 6]];
    let block = dsd_block(&planes);
    let mut encoder = DopEncoder::new(1, HardwareSample::S24Packed).unwrap();
    let mut out = [0; 3];
    assert_eq!(encoder.encode(&block, 0, &mut out).unwrap(), (16, 1));
    assert_eq!(out, [2, 1, 0x05]);
    assert_eq!(encoder.encode(&block, 16, &mut out).unwrap(), (16, 1));
    assert_eq!(out, [4, 3, 0xFA]);
    assert!(encoder.encode(&block, 4, &mut out).is_err(), "décalage non aligné sur un octet");
}

#[test]
fn silence_dop_garde_les_marqueurs() {
    let mut encoder = DopEncoder::new(2, HardwareSample::S24Packed).unwrap();
    let mut out = [0; 12];
    encoder.silence(&mut out);
    assert_eq!(out, [0x69, 0x69, 0x05, 0x69, 0x69, 0x05, 0x69, 0x69, 0xFA, 0x69, 0x69, 0xFA]);
}

#[test]
fn refuse_les_conteneurs_trop_etroits() {
    assert!(DopEncoder::new(2, HardwareSample::S16Le).is_err());
    assert!(DopEncoder::new(2, HardwareSample::F32Le).is_err());
}

#[test]
fn convertisseur_complet_en_dop() {
    let planes = vec![vec![0xAB, 0xCD, 0xEF, 0x01]];
    let block = dsd_block(&planes);
    let format = HardwareFormat {
        sample_rate: dop_pcm_rate(DSD64),
        channels: 1,
        sample: HardwareSample::S32Le,
        valid_bits: 24,
        exclusive: true,
        bit_perfect: true,
        dop: true,
        period_frames: 2,
        buffer_frames: 2,
        note: None,
    };
    let mut converter = SampleConverter::new(block.spec, &format).unwrap();
    let mut out = [0; 8];
    assert_eq!(converter.convert(&block, 0, &mut out).unwrap(), (32, 2));
    assert_eq!(out, [0, 0xCD, 0xAB, 0x05, 0, 0x01, 0xEF, 0xFA]);
    converter.silence(&mut out);
    assert_eq!(out, [0, 0x69, 0x69, 0x05, 0, 0x69, 0x69, 0xFA]);
}
