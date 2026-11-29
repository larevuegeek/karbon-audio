use super::*;
use crate::decoder::{AudioBlock, AudioPlanes, AudioSpec, SampleFormat};
use crate::output::{HardwareFormat, HardwareSample};

fn spec(channels: u16, format: SampleFormat) -> AudioSpec {
    AudioSpec { sample_rate: 44_100, channels, format }
}

fn hardware(channels: u16, sample: HardwareSample) -> HardwareFormat {
    HardwareFormat {
        sample_rate: 44_100,
        channels,
        sample,
        valid_bits: 24,
        exclusive: true,
        bit_perfect: true,
        dop: false,
        period_frames: 64,
        buffer_frames: 64,
        note: None,
    }
}

/// Convertit tout le bloc entier et renvoie les octets produits.
fn convert_int(bits: u8, planes: &[Vec<i32>], sample: HardwareSample) -> Vec<u8> {
    let channels = planes.len() as u16;
    let source = spec(channels, SampleFormat::Int { bits });
    let block = AudioBlock { spec: source, frames: planes[0].len(), planes: AudioPlanes::Int(planes) };
    let mut converter = SampleConverter::new(source, &hardware(channels, sample)).unwrap();
    let mut out = vec![0xAA; block.frames * sample.bytes() * planes.len()];
    let (consumed, written) = converter.convert(&block, 0, &mut out).unwrap();
    assert_eq!((consumed, written), (block.frames, block.frames));
    out
}

fn convert_float(planes: &[Vec<f32>], sample: HardwareSample) -> Vec<u8> {
    let channels = planes.len() as u16;
    let source = spec(channels, SampleFormat::Float);
    let block = AudioBlock { spec: source, frames: planes[0].len(), planes: AudioPlanes::Float(planes) };
    let mut converter = SampleConverter::new(source, &hardware(channels, sample)).unwrap();
    let mut out = vec![0xAA; block.frames * sample.bytes() * planes.len()];
    converter.convert(&block, 0, &mut out).unwrap();
    out
}

#[test]
fn entrelace_16_bits_sans_modification() {
    let planes = vec![vec![1, -2, 0x7FFF], vec![-32768, 0x1234, 0]];
    let out = convert_int(16, &planes, HardwareSample::S16Le);
    let samples: Vec<i16> = out.chunks(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    assert_eq!(samples, [1, -32768, -2, 0x1234, 0x7FFF, 0]);
}

#[test]
fn elargit_16_bits_en_ajoutant_des_zeros() {
    let planes = vec![vec![0x1234, -1]];
    assert_eq!(convert_int(16, &planes, HardwareSample::S24Packed), [0x00, 0x34, 0x12, 0x00, 0xFF, 0xFF]);
    assert_eq!(convert_int(16, &planes, HardwareSample::S32Le), [0, 0, 0x34, 0x12, 0, 0, 0xFF, 0xFF]);
    assert_eq!(convert_int(16, &planes, HardwareSample::S24In32Low), [0x00, 0x34, 0x12, 0x00, 0x00, 0xFF, 0xFF, 0xFF]);
}

#[test]
fn convertit_24_bits_vers_chaque_conteneur() {
    let planes = vec![vec![0x123456, -2, 0x7FFFFF, -0x800000]];
    assert_eq!(
        convert_int(24, &planes, HardwareSample::S24Packed),
        [0x56, 0x34, 0x12, 0xFE, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F, 0x00, 0x00, 0x80]
    );
    // WASAPI « 24 dans 32 » : les 24 bits utiles en haut du mot.
    let wasapi = convert_int(24, &planes, HardwareSample::S32Le);
    let words: Vec<i32> = wasapi.chunks(4).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
    assert_eq!(words, [0x12345600, -0x200, 0x7FFFFF00, i32::MIN]);
    // ALSA S24_LE : aligné en bas, signe étendu dans l'octet de poids fort.
    let alsa = convert_int(24, &planes, HardwareSample::S24In32Low);
    let words: Vec<i32> = alsa.chunks(4).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
    assert_eq!(words, [0x123456, -2, 0x7FFFFF, -0x800000]);
}

#[test]
fn reduit_24_vers_16_bits_par_troncature() {
    let planes = vec![vec![0x123456, -1]];
    let out = convert_int(24, &planes, HardwareSample::S16Le);
    assert_eq!(out, [0x34, 0x12, 0xFF, 0xFF]);
}

#[test]
fn profondeurs_atypiques_alignees_a_gauche() {
    assert_eq!(convert_int(8, &[vec![0x7F, -128]], HardwareSample::S16Le), [0x00, 0x7F, 0x00, 0x80]);
    assert_eq!(convert_int(12, &[vec![0x7FF]], HardwareSample::S16Le), [0xF0, 0x7F]);
    let out = convert_int(32, &[vec![i32::MIN, i32::MAX]], HardwareSample::S32Le);
    assert_eq!(out, [0, 0, 0, 0x80, 0xFF, 0xFF, 0xFF, 0x7F]);
}

#[test]
fn flottant_exact_pour_tout_entier_de_24_bits() {
    let values: Vec<i32> = (-0x800000..=0x7FFFFF).step_by(4099).chain([-0x800000, 0x7FFFFF, -1, 1]).collect();
    let out = convert_int(24, std::slice::from_ref(&values), HardwareSample::F32Le);
    for (bytes, &value) in out.chunks(4).zip(&values) {
        let sample = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        assert_eq!(sample * 8_388_608.0, value as f32, "valeur {value}");
        assert_eq!((sample * 8_388_608.0) as i32, value);
    }
}

#[test]
fn quantifie_les_flottants_avec_arrondi_et_saturation() {
    let planes = vec![vec![0.5, -1.0, 1.0, 2.0, -3.0, 0.000_02]];
    let out = convert_float(&planes, HardwareSample::S16Le);
    let samples: Vec<i16> = out.chunks(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    assert_eq!(samples, [16_384, -32_768, 32_767, 32_767, -32_768, 1]);
    let packed = convert_float(&[vec![0.5]], HardwareSample::S24Packed);
    assert_eq!(packed, [0x00, 0x00, 0x40]);
    let same = convert_float(&[vec![0.123, -0.75]], HardwareSample::F32Le);
    assert_eq!(same, [0.123f32.to_le_bytes(), (-0.75f32).to_le_bytes()].concat());
}

#[test]
fn respecte_le_decalage_et_la_place_disponible() {
    let planes = vec![(0..10).collect::<Vec<i32>>(), (100..110).collect::<Vec<i32>>()];
    let source = spec(2, SampleFormat::Int { bits: 16 });
    let block = AudioBlock { spec: source, frames: 10, planes: AudioPlanes::Int(&planes) };
    let mut converter = SampleConverter::new(source, &hardware(2, HardwareSample::S16Le)).unwrap();
    let mut out = vec![0; 4 * 4];
    assert_eq!(converter.convert(&block, 3, &mut out).unwrap(), (4, 4));
    let samples: Vec<i16> = out.chunks(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    assert_eq!(samples, [3, 103, 4, 104, 5, 105, 6, 106]);
    // Fin de bloc : seules les trames restantes sont produites.
    assert_eq!(converter.convert(&block, 8, &mut out).unwrap(), (2, 2));
    assert_eq!(converter.convert(&block, 10, &mut out).unwrap(), (0, 0));
}

#[test]
fn ordre_des_canaux_en_5_1() {
    let planes: Vec<Vec<i32>> = (0..6).map(|channel| vec![channel * 10, channel * 10 + 1]).collect();
    let out = convert_int(16, &planes, HardwareSample::S16Le);
    let samples: Vec<i16> = out.chunks(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    assert_eq!(samples, [0, 10, 20, 30, 40, 50, 1, 11, 21, 31, 41, 51]);
}

#[test]
fn refuse_les_flux_incompatibles() {
    let stereo = spec(2, SampleFormat::Int { bits: 16 });
    assert!(SampleConverter::new(stereo, &hardware(6, HardwareSample::S16Le)).is_err());
    let dsd = spec(2, SampleFormat::Dsd);
    let error = SampleConverter::new(dsd, &hardware(2, HardwareSample::S24Packed)).err().unwrap();
    assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
    let mut dop = hardware(2, HardwareSample::S24Packed);
    dop.dop = true;
    assert!(SampleConverter::new(stereo, &dop).is_err());
    // Bloc à une autre fréquence que celle de l'ouverture (entier ou flottant : accepté).
    let mut converter = SampleConverter::new(stereo, &hardware(2, HardwareSample::S16Le)).unwrap();
    let planes = vec![vec![0i32; 4]; 2];
    let other = AudioBlock { spec: AudioSpec { sample_rate: 48_000, ..stereo }, frames: 4, planes: AudioPlanes::Int(&planes) };
    assert!(converter.convert(&other, 0, &mut [0; 16]).is_err());
    let floats = vec![vec![0.5f32; 4]; 2];
    let float_block = AudioBlock { spec: spec(2, SampleFormat::Float), frames: 4, planes: AudioPlanes::Float(&floats) };
    let mut out = [0u8; 16];
    converter.convert(&float_block, 0, &mut out).unwrap();
    assert_eq!(i16::from_le_bytes([out[0], out[1]]), 16_384);
}

#[test]
fn silence_pcm_a_zero() {
    let source = spec(2, SampleFormat::Int { bits: 24 });
    let mut converter = SampleConverter::new(source, &hardware(2, HardwareSample::S24Packed)).unwrap();
    let mut out = [0xAA; 12];
    converter.silence(&mut out);
    assert_eq!(out, [0; 12]);
}

#[test]
fn tpdf_dither_decorrelates_rounding_without_bias() {
    // Un quart de LSB 16 bits : arrondi simple → toujours 0 ; avec dither → moyenne 0,25 LSB.
    let value = 0.25 / 32_768.0;
    let planes = vec![vec![value as f32; 20_000]];
    let source = spec(1, SampleFormat::Float);
    let block = AudioBlock { spec: source, frames: 20_000, planes: AudioPlanes::Float(&planes) };
    let mut out = vec![0u8; 40_000];
    let mut plain = SampleConverter::new(source, &hardware(1, HardwareSample::S16Le)).unwrap();
    plain.convert(&block, 0, &mut out).unwrap();
    assert!(out.chunks(2).all(|pair| i16::from_le_bytes([pair[0], pair[1]]) == 0));
    let mut dithered = SampleConverter::new(source, &hardware(1, HardwareSample::S16Le)).unwrap();
    dithered.set_dither(true);
    dithered.convert(&block, 0, &mut out).unwrap();
    let samples: Vec<i16> = out.chunks(2).map(|pair| i16::from_le_bytes([pair[0], pair[1]])).collect();
    let mean = samples.iter().map(|&sample| f64::from(sample)).sum::<f64>() / samples.len() as f64;
    assert!((mean - 0.25).abs() < 0.03, "moyenne {mean}");
    assert!(samples.iter().all(|&sample| (-1..=2).contains(&sample)), "bruit borné à ±1 LSB");
    // Entiers : jamais de dither (bit-perfect).
    let ints = vec![vec![12_345i32; 100]];
    let int_source = spec(1, SampleFormat::Int { bits: 16 });
    let int_block = AudioBlock { spec: int_source, frames: 100, planes: AudioPlanes::Int(&ints) };
    let mut converter = SampleConverter::new(int_source, &hardware(1, HardwareSample::S16Le)).unwrap();
    converter.set_dither(true);
    let mut int_out = vec![0u8; 200];
    converter.convert(&int_block, 0, &mut int_out).unwrap();
    assert!(int_out.chunks(2).all(|pair| i16::from_le_bytes([pair[0], pair[1]]) == 12_345));
}
