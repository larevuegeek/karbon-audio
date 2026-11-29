use super::*;
use crate::decoder::opus::opus_silk_math::{
    lin2log, log2lin, lpc_inverse_pred_gain, sqrt_approx, sum_sqr_shift,
};
use crate::decoder::opus::opus_silk_indices::SilkIndices;
use crate::decoder::opus::opus_silk_nlsf::{MAX_LPC_ORDER, nlsf_unpack, nlsf2a};
use crate::decoder::opus::opus_silk_resampler::SilkResampler;
use crate::decoder::opus::opus_silk_tables::{SILK_NLSF_CB_NB_MB, SILK_NLSF_CB_WB};

/// Générateur pseudo-aléatoire déterministe (xorshift).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as u32
    }

    fn bytes(&mut self, out: &mut [u8]) {
        for b in out {
            *b = self.next() as u8;
        }
    }
}

fn control(channels_api: usize, channels_internal: usize, internal_rate: u32, payload_ms: u32) -> SilkControl {
    SilkControl { channels_api, channels_internal, internal_rate, payload_ms }
}

/// Décode un paquet complet (une ou plusieurs trames de 20 ms) ; rend les échantillons par canal.
fn decode_packet(decoder: &mut SilkDecoder, ctl: &SilkControl, packet: &[u8], output: &mut [i16]) -> usize {
    let mut range = OpusRangeDecoder::new(packet);
    let frames = (ctl.payload_ms / 20).max(1) as usize;
    let mut total = 0;
    for frame in 0..frames {
        let start = total * ctl.channels_api;
        let n = decoder.decode(ctl, 0, frame == 0, &mut range, &mut output[start..]).expect("décodage");
        total += n;
    }
    total
}

#[test]
fn synthetic_packets_decode_with_expected_length() {
    let mut rng = Rng(0x5eed);
    let mut packet = [0u8; 120];
    let mut output = vec![0i16; 2 * 2880];
    for &(rate, ms) in &[(8000, 10), (8000, 20), (12000, 10), (12000, 40), (16000, 20), (16000, 60)] {
        for channels_internal in 1..=2 {
            let mut decoder = SilkDecoder::new();
            let ctl = control(2, channels_internal, rate, ms);
            let mut energy = 0i64;
            for _ in 0..20 {
                rng.bytes(&mut packet);
                let n = decode_packet(&mut decoder, &ctl, &packet, &mut output);
                assert_eq!(n, 48 * ms as usize);
                energy += output[..2 * n].iter().map(|&s| i64::from(s).abs()).sum::<i64>();
            }
            assert!(energy > 0, "sortie nulle pour {rate} Hz, {ms} ms");
        }
    }
}

#[test]
fn packet_loss_concealment_and_lbrr_do_not_fail() {
    let mut rng = Rng(42);
    let mut packet = [0u8; 80];
    let mut output = vec![0i16; 960];
    let mut decoder = SilkDecoder::new();
    let ctl = control(1, 1, 16000, 20);
    for i in 0..200 {
        rng.bytes(&mut packet);
        let mut range = OpusRangeDecoder::new(&packet);
        let lost = [0, 0, 1, 1, 2][i % 5];
        let n = decoder.decode(&ctl, lost, true, &mut range, &mut output).expect("décodage");
        assert_eq!(n, 960);
    }
}

#[test]
fn random_calls_never_panic() {
    let mut rng = Rng(7);
    let mut data = [0u8; 300];
    let mut output = vec![0i16; 2000];
    let mut decoder = SilkDecoder::new();
    for _ in 0..5000 {
        let len = (rng.next() % 300) as usize;
        rng.bytes(&mut data[..len]);
        let mut range = OpusRangeDecoder::new(&data[..len]);
        let ctl = control(
            (rng.next() % 4) as usize,
            (rng.next() % 4) as usize,
            [8000, 12000, 16000, 24000, 0][(rng.next() % 5) as usize],
            [0, 10, 20, 40, 60, 30][(rng.next() % 6) as usize],
        );
        let out_len = (rng.next() % 2000) as usize;
        if rng.next().is_multiple_of(64) {
            decoder.reset();
        }
        let lost = (rng.next() % 4) as u8;
        let new_packet = !rng.next().is_multiple_of(3);
        let _ = decoder.decode(&ctl, lost, new_packet, &mut range, &mut output[..out_len]);
    }
}

#[test]
fn truncated_and_empty_packets_decode() {
    let mut rng = Rng(99);
    let mut packet = [0u8; 60];
    rng.bytes(&mut packet);
    let mut output = vec![0i16; 2 * 960];
    for len in 0..packet.len() {
        let mut decoder = SilkDecoder::new();
        let ctl = control(2, 2, 12000, 20);
        let n = decode_packet(&mut decoder, &ctl, &packet[..len], &mut output);
        assert_eq!(n, 960);
    }
}

#[test]
fn invalid_controls_are_rejected() {
    let mut decoder = SilkDecoder::new();
    let mut output = vec![0i16; 1920];
    let mut range = OpusRangeDecoder::new(&[]);
    let bad_size = decoder.decode(&control(1, 1, 16000, 30), 0, true, &mut range, &mut output);
    assert_eq!(bad_size, Err(SilkError::InvalidFrameSize));
    let bad_rate = decoder.decode(&control(1, 1, 44100, 20), 0, true, &mut range, &mut output);
    assert_eq!(bad_rate, Err(SilkError::InvalidSampleRate));
    let bad_channels = decoder.decode(&control(3, 1, 16000, 20), 0, true, &mut range, &mut output);
    assert_eq!(bad_channels, Err(SilkError::InvalidChannels));
    let small = decoder.decode(&control(2, 1, 16000, 20), 0, true, &mut range, &mut output[..1000]);
    assert_eq!(small, Err(SilkError::OutputTooSmall));
}

#[test]
fn resampler_preserves_dc_level() {
    for &(fs_in, fs_out) in
        &[(8000, 48000), (12000, 48000), (16000, 48000), (16000, 8000), (12000, 24000), (8000, 8000)]
    {
        let mut resampler = SilkResampler::new();
        assert!(resampler.init(fs_in, fs_out));
        let in_len = (fs_in / 100) as usize;
        let out_len = (fs_out / 100) as usize;
        let input = vec![8000i16; in_len];
        let mut output = vec![0i16; out_len];
        for _ in 0..10 {
            assert_eq!(resampler.process(&mut output, &input), out_len);
        }
        for &sample in &output {
            assert!((i32::from(sample) - 8000).abs() < 80, "{fs_in} → {fs_out} : {sample}");
        }
    }
}

#[test]
fn resampler_follows_sine() {
    // Sinus de 400 Hz à 16 kHz vers 48 kHz : comparaison au sinus idéal, retard compensé.
    let mut resampler = SilkResampler::new();
    assert!(resampler.init(16000, 48000));
    let mut output = vec![0i16; 4800];
    for block in 0..10 {
        let input: Vec<i16> = (0..160)
            .map(|i| {
                let t = (block * 160 + i) as f64 / 16000.0;
                (10000.0 * (2.0 * std::f64::consts::PI * 400.0 * t).sin()) as i16
            })
            .collect();
        resampler.process(&mut output[block * 480..(block + 1) * 480], &input);
    }
    let best = (0..60)
        .map(|delay| {
            (1000..4800)
                .map(|i| {
                    let t = (i as f64 - delay as f64) / 48000.0;
                    let ideal = 10000.0 * (2.0 * std::f64::consts::PI * 400.0 * t).sin();
                    (f64::from(output[i]) - ideal).abs()
                })
                .fold(0.0, f64::max)
        })
        .fold(f64::MAX, f64::min);
    assert!(best < 300.0, "écart maximal {best}");
}

#[test]
fn unsupported_resampling_ratio_is_refused() {
    let mut resampler = SilkResampler::new();
    assert!(!resampler.init(44100, 48000));
    assert!(!resampler.init(16000, 44100));
    let mut out = [0i16; 10];
    assert_eq!(resampler.process(&mut out, &[0; 10]), 0);
}

#[test]
fn log_and_lin_conversions_are_inverse() {
    for value in [1, 100, 65536, 1 << 20, 123_456_789] {
        let back = log2lin(lin2log(value));
        assert!((i64::from(back) - i64::from(value)).abs() <= i64::from(value) / 50 + 1, "{value} → {back}");
    }
    assert_eq!(log2lin(-1), 0);
    assert_eq!(sqrt_approx(0), 0);
    assert!((sqrt_approx(1 << 20) - 1024).abs() < 20);
    assert_eq!(sum_sqr_shift(&[]), (0, 0));
    assert_eq!(sum_sqr_shift(&[3, 4]), (25, 0));
}

#[test]
fn nlsf_tables_stay_in_bounds() {
    let mut ec_ix = [0i16; MAX_LPC_ORDER];
    let mut pred = [0u8; MAX_LPC_ORDER];
    for cb in [&SILK_NLSF_CB_NB_MB, &SILK_NLSF_CB_WB] {
        for index in 0..cb.n_vectors {
            nlsf_unpack(&mut ec_ix, &mut pred, cb, index);
            assert!(ec_ix[..cb.order].iter().all(|&i| (i as usize) < cb.ec_icdf.len()));
        }
    }
}

#[test]
fn nlsf2a_gives_stable_filters() {
    let mut rng = Rng(1234);
    for order in [10usize, 16] {
        for _ in 0..500 {
            let mut nlsf = [0i16; 16];
            for v in &mut nlsf[..order] {
                *v = (rng.next() % 32768) as i16;
            }
            nlsf[..order].sort_unstable();
            let mut a = [0i16; 16];
            nlsf2a(&mut a[..order], &nlsf[..order]);
            assert!(lpc_inverse_pred_gain(&a[..order]) > 0);
        }
    }
}

#[test]
fn reset_restores_initial_output() {
    let mut rng = Rng(5);
    let mut packet = [0u8; 100];
    rng.bytes(&mut packet);
    let ctl = control(2, 2, 16000, 20);
    let mut first = vec![0i16; 1920];
    let mut second = vec![0i16; 1920];
    let mut decoder = SilkDecoder::new();
    decode_packet(&mut decoder, &ctl, &packet, &mut first);
    let mut other = [0u8; 100];
    rng.bytes(&mut other);
    decode_packet(&mut decoder, &ctl, &other, &mut second);
    decoder.reset();
    decoder.stereo = Default::default();
    decoder.prev_decode_only_middle = false;
    decode_packet(&mut decoder, &ctl, &packet, &mut second);
    assert_eq!(first, second);
}

/// Paquets audio d'un fichier Ogg Opus (premier flux, sans contrôle des CRC).
fn ogg_audio_packets(data: &[u8]) -> Vec<Vec<u8>> {
    let (mut packets, mut current, mut position) = (Vec::new(), Vec::new(), 0);
    while position + 27 <= data.len() && &data[position..position + 4] == b"OggS" {
        let segments = usize::from(data[position + 26]);
        let mut body = position + 27 + segments;
        for &size in &data[position + 27..position + 27 + segments] {
            current.extend_from_slice(&data[body..body + usize::from(size)]);
            body += usize::from(size);
            if size < 255 {
                packets.push(std::mem::take(&mut current));
            }
        }
        position = body;
    }
    packets.split_off(2)
}

/// Indices comparés entre trame LBRR et trame principale : tous sauf les gains, la graine
/// et l'échelle LTP (codée seulement en codage indépendant) ; hauteur et LTP si voisée.
fn lbrr_fields(indices: &SilkIndices) -> (i8, i8, [i8; MAX_LPC_ORDER + 1], i8, i16, i8, i8, [i8; 4]) {
    let voiced = i32::from(indices.signal_type) == TYPE_VOICED;
    (
        indices.signal_type,
        indices.quant_offset_type,
        indices.nlsf_indices,
        indices.nlsf_interp_coef_q2,
        if voiced { indices.lag_index } else { 0 },
        if voiced { indices.contour_index } else { 0 },
        if voiced { indices.per_index } else { 0 },
        if voiced { indices.ltp_index } else { [0; 4] },
    )
}

/// Compare les indices LBRR de chaque paquet à ceux des trames principales du précédent
/// (paquets SILK ou hybrides d'une trame Opus) ; rend le nombre de trames comparées.
fn check_lbrr_indices(packets: &[Vec<u8>], name: &str) -> usize {
    let (mut primary, mut redundant) = (SilkDecoder::new(), SilkDecoder::new());
    let mut output = vec![0i16; MAX_OUTPUT_PER_CHANNEL * 2];
    let mut previous: Vec<[SilkIndices; 2]> = Vec::new();
    let mut compared = 0;
    for (number, packet) in packets.iter().enumerate() {
        let config = packet[0] >> 3;
        let channels = usize::from(packet[0] & 4 != 0) + 1;
        let (rate, frame_ms) = match config {
            0..=11 => ([8000, 12000, 16000][usize::from(config / 4)], [10, 20, 40, 60][usize::from(config % 4)]),
            12..=15 => (16000, [10, 20][usize::from(config % 2)]),
            _ => {
                // CELT : les états SILK repartent de zéro au retour en SILK.
                (primary, redundant) = (SilkDecoder::new(), SilkDecoder::new());
                previous.clear();
                continue;
            }
        };
        if packet[0] & 3 != 0 || packet.len() < 2 {
            previous.clear();
            continue;
        }
        let ctl = control(channels, channels, rate, frame_ms);
        let frames = (frame_ms as usize / 20).max(1);
        let frame = &packet[1..];
        let mut range = OpusRangeDecoder::new(frame);
        for index in 0..frames {
            if redundant.decode(&ctl, FLAG_DECODE_LBRR, index == 0, &mut range, &mut output).is_err() {
                break;
            }
            for channel in 0..channels {
                let state = &redundant.channels[channel];
                if !state.lbrr_flags[index] || previous.len() != frames {
                    continue;
                }
                let (lbrr, main) = (lbrr_fields(&state.indices), lbrr_fields(&previous[index][channel]));
                assert!(lbrr == main, "{name} : paquet {number}, trame {index}, canal {channel} : {lbrr:?} / {main:?}");
                compared += 1;
            }
        }
        previous.clear();
        for (number, decoder) in [&mut primary, &mut redundant].into_iter().enumerate() {
            let mut range = OpusRangeDecoder::new(frame);
            for index in 0..frames {
                decoder.decode(&ctl, FLAG_DECODE_NORMAL, index == 0, &mut range, &mut output).unwrap();
                if number == 0 {
                    previous.push([decoder.channels[0].indices, decoder.channels[1].indices]);
                }
            }
        }
    }
    compared
}

/// L'encodeur de référence copie dans la trame LBRR les paramètres de la trame principale ;
/// seuls changent les gains, les impulsions et la graine (choisie par la quantification à
/// décision différée) : les autres indices LBRR lus dans le paquet i + 1, lus avant son
/// décodage normal comme en usage réel, sont ceux de la trame principale du paquet i.
#[test]
fn lbrr_side_information_matches_the_previous_frame() {
    let fixtures: [&[u8]; 2] = [
        include_bytes!("../ogg/ogg_fixture_opus_fec_mono.opus"),
        include_bytes!("../ogg/ogg_fixture_opus_fec_stereo.opus"),
    ];
    for bytes in fixtures {
        let compared = check_lbrr_indices(&ogg_audio_packets(bytes), "fixture");
        assert!(compared > 50, "{compared} trames LBRR comparées");
    }
}

/// Même contrôle sur les fichiers .opus de `OPUS_FEC_DIR` (SILK 10 à 60 ms, NB à WB, hybride ;
/// flux élémentaire seul : les fichiers multiflux sont ignorés).
#[test]
#[ignore = "fichiers externes : variable OPUS_FEC_DIR"]
fn lbrr_side_information_matches_on_real_files() {
    let directory = std::env::var("OPUS_FEC_DIR").expect("OPUS_FEC_DIR");
    let mut paths: Vec<_> = std::fs::read_dir(directory).unwrap().map(|entry| entry.unwrap().path()).collect();
    paths.sort();
    for path in paths.into_iter().filter(|path| path.extension().is_some_and(|extension| extension == "opus")) {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let bytes = std::fs::read(&path).unwrap();
        let head = bytes.windows(8).position(|window| window == b"OpusHead").unwrap();
        if bytes[head + 18] != 0 {
            continue;
        }
        let compared = check_lbrr_indices(&ogg_audio_packets(&bytes), &name);
        eprintln!("{name} : {compared} trames LBRR conformes");
    }
}
