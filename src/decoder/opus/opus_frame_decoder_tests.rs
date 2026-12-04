use super::*;
use std::path::{Path, PathBuf};

/// Décode un fichier `.bit` d'opus_demo (taille u32 BE, intervalle final u32 BE, paquet) en
/// 16 bits entrelacés ; rend aussi le nombre d'intervalles finaux différents.
fn decode_bitstream(data: &[u8], channels: usize) -> (Vec<i16>, usize, usize) {
    let mut decoder = OpusFrameDecoder::new(channels);
    let mut pcm = vec![0f32; MAX_PACKET_SAMPLES * channels];
    let mut output = Vec::new();
    let mut position = 0;
    let mut mismatches = 0;
    let mut packets = 0;
    while position + 8 <= data.len() {
        let len = u32::from_be_bytes(data[position..position + 4].try_into().unwrap()) as usize;
        let range = u32::from_be_bytes(data[position + 4..position + 8].try_into().unwrap());
        position += 8;
        let Some(packet) = data.get(position..position + len) else { break };
        position += len;
        packets += 1;
        let samples =
            decoder.decode_packet(packet, &mut pcm, MAX_PACKET_SAMPLES, false).map_or(0, |(samples, _)| samples);
        if range != 0 && decoder.final_range() != range {
            mismatches += 1;
        }
        for &value in &pcm[..samples * channels] {
            output.push((value * 32768.0).round_ties_even().clamp(-32768.0, 32767.0) as i16);
        }
    }
    (output, mismatches, packets)
}

/// Densité spectrale par trame et bandes (`band_energy` d'opus_compare).
fn band_energy(
    out: Option<&mut [f32]>,
    ps: &mut [f32],
    bands: &[usize],
    nbands: usize,
    input: &[f32],
    channels: usize,
    frames: usize,
) {
    const WINDOW_SIZE: usize = 480;
    const STEP: usize = 120;
    // Valeur de π du décodeur de référence, pour reproduire sa fenêtre à l'identique.
    #[allow(clippy::approx_constant)]
    let pi = 3.141_592_65f32;
    let window: Vec<f32> = (0..WINDOW_SIZE)
        .map(|j| 0.5 - 0.5 * (f64::from((2.0 * pi / (WINDOW_SIZE - 1) as f32) * j as f32)).cos() as f32)
        .collect();
    let c: Vec<f32> =
        (0..WINDOW_SIZE).map(|j| (f64::from((2.0 * pi / WINDOW_SIZE as f32) * j as f32)).cos() as f32).collect();
    let s: Vec<f32> =
        (0..WINDOW_SIZE).map(|j| (f64::from((2.0 * pi / WINDOW_SIZE as f32) * j as f32)).sin() as f32).collect();
    let ps_size = WINDOW_SIZE / 2;
    let mut x = vec![0f32; channels * WINDOW_SIZE];
    let mut out = out;
    for xi in 0..frames {
        for ci in 0..channels {
            for xk in 0..WINDOW_SIZE {
                x[ci * WINDOW_SIZE + xk] = window[xk] * input[(xi * STEP + xk) * channels + ci];
            }
        }
        let mut xj = 0;
        for bi in 0..nbands {
            let mut p = [0f32; 2];
            while xj < bands[bi + 1] {
                for ci in 0..channels {
                    let (mut re, mut im) = (0f32, 0f32);
                    let mut ti = 0;
                    for xk in 0..WINDOW_SIZE {
                        re += c[ti] * x[ci * WINDOW_SIZE + xk];
                        im -= s[ti] * x[ci * WINDOW_SIZE + xk];
                        ti += xj;
                        if ti >= WINDOW_SIZE {
                            ti -= WINDOW_SIZE;
                        }
                    }
                    let value = re * re + im * im + 100_000.0;
                    ps[(xi * ps_size + xj) * channels + ci] = value;
                    p[ci] += value;
                }
                xj += 1;
            }
            if let Some(out) = out.as_deref_mut() {
                let width = (bands[bi + 1] - bands[bi]) as f32;
                for ci in 0..channels {
                    out[(xi * nbands + bi) * channels + ci] = p[ci] / width;
                }
            }
        }
    }
}

/// Métrique de qualité d'opus_compare à 48 kHz (`Q ≥ 0` : conforme). `reference` est
/// stéréo ; `decoded` a `channels` canaux (en mono, la référence est repliée).
fn opus_compare(reference: &[i16], decoded: &[i16], channels: usize) -> Option<f32> {
    const NBANDS: usize = 21;
    const NFREQS: usize = 240;
    const BANDS: [usize; NBANDS + 1] =
        [0, 2, 4, 6, 8, 10, 12, 14, 16, 20, 24, 28, 32, 40, 48, 56, 68, 80, 96, 120, 156, 200];
    let mut x: Vec<f32> = reference.iter().map(|&v| f32::from(v)).collect();
    let length = x.len() / 2;
    if channels == 1 {
        for i in 0..length {
            x[i] = 0.5 * (x[2 * i] + x[2 * i + 1]);
        }
        x.truncate(length);
    }
    let y: Vec<f32> = decoded.iter().map(|&v| f32::from(v)).collect();
    if y.len() / channels != length || length < 480 {
        return None;
    }
    let frames = (length - 480 + 120) / 120;
    let mut xb = vec![0f32; frames * NBANDS * channels];
    let mut big_x = vec![0f32; frames * NFREQS * channels];
    let mut big_y = vec![0f32; frames * NFREQS * channels];
    band_energy(Some(&mut xb), &mut big_x, &BANDS, NBANDS, &x, channels, frames);
    band_energy(None, &mut big_y, &BANDS, NBANDS, &y, channels, frames);
    for xi in 0..frames {
        for bi in 1..NBANDS {
            for ci in 0..channels {
                xb[(xi * NBANDS + bi) * channels + ci] += 0.1 * xb[(xi * NBANDS + bi - 1) * channels + ci];
            }
        }
        for bi in (0..NBANDS - 1).rev() {
            for ci in 0..channels {
                xb[(xi * NBANDS + bi) * channels + ci] += 0.03 * xb[(xi * NBANDS + bi + 1) * channels + ci];
            }
        }
        if xi > 0 {
            for bi in 0..NBANDS {
                for ci in 0..channels {
                    xb[(xi * NBANDS + bi) * channels + ci] += 0.5 * xb[((xi - 1) * NBANDS + bi) * channels + ci];
                }
            }
        }
        if channels == 2 {
            for bi in 0..NBANDS {
                let l = xb[(xi * NBANDS + bi) * 2];
                let r = xb[(xi * NBANDS + bi) * 2 + 1];
                xb[(xi * NBANDS + bi) * 2] += 0.01 * r;
                xb[(xi * NBANDS + bi) * 2 + 1] += 0.01 * l;
            }
        }
        for bi in 0..NBANDS {
            for xj in BANDS[bi]..BANDS[bi + 1] {
                for ci in 0..channels {
                    let value = 0.1 * xb[(xi * NBANDS + bi) * channels + ci];
                    big_x[(xi * NFREQS + xj) * channels + ci] += value;
                    big_y[(xi * NFREQS + xj) * channels + ci] += value;
                }
            }
        }
    }
    for bi in 0..NBANDS {
        for xj in BANDS[bi]..BANDS[bi + 1] {
            for ci in 0..channels {
                let mut xtmp = big_x[xj * channels + ci];
                let mut ytmp = big_y[xj * channels + ci];
                for xi in 1..frames {
                    let index = (xi * NFREQS + xj) * channels + ci;
                    let (xtmp2, ytmp2) = (big_x[index], big_y[index]);
                    big_x[index] += xtmp;
                    big_y[index] += ytmp;
                    xtmp = xtmp2;
                    ytmp = ytmp2;
                }
            }
        }
    }
    let mut err = 0f64;
    for xi in 0..frames {
        let mut ef = 0f64;
        for bi in 0..NBANDS {
            let mut eb = 0f64;
            for xj in BANDS[bi]..BANDS[bi + 1] {
                for ci in 0..channels {
                    let index = (xi * NFREQS + xj) * channels + ci;
                    let re = big_y[index] / big_x[index];
                    let mut im = (f64::from(re) - f64::from(re).ln() - 1.0) as f32;
                    if (79..=81).contains(&xj) {
                        im *= 0.1;
                    }
                    if xj == 80 {
                        im *= 0.1;
                    }
                    eb += f64::from(im);
                }
            }
            eb /= ((BANDS[bi + 1] - BANDS[bi]) * channels) as f64;
            ef += eb * eb;
        }
        ef /= NBANDS as f64;
        ef *= ef;
        err += ef * ef;
    }
    let err = (err / frames as f64).powf(1.0 / 16.0);
    Some((100.0 * (1.0 - 0.5 * (1.0 + err).ln() / 1.13f64.ln())) as f32)
}

fn read_pcm16(path: &Path) -> Vec<i16> {
    std::fs::read(path).unwrap().chunks_exact(2).map(|pair| i16::from_le_bytes([pair[0], pair[1]])).collect()
}

/// Vecteurs de conformité RFC 8251 (opus_testvectors-rfc8251.tar.gz) : dossier dans
/// `OPUS_TESTVECTORS`. Chaque vecteur doit passer en stéréo et en mono, avec l'une ou
/// l'autre sortie de référence (avec ou sans inversion de phase), et l'intervalle final de
/// chaque paquet doit être celui de l'encodeur.
#[test]
#[ignore = "vecteurs officiels externes : variable OPUS_TESTVECTORS"]
fn conforms_to_rfc8251_test_vectors() {
    let directory = PathBuf::from(std::env::var("OPUS_TESTVECTORS").expect("OPUS_TESTVECTORS"));
    let mut failures = Vec::new();
    for vector in 1..=12 {
        let name = format!("testvector{vector:02}");
        let bitstream = std::fs::read(directory.join(format!("{name}.bit"))).unwrap();
        let references =
            [read_pcm16(&directory.join(format!("{name}.dec"))), read_pcm16(&directory.join(format!("{name}m.dec")))];
        for channels in [2, 1] {
            let (decoded, mismatches, packets) = decode_bitstream(&bitstream, channels);
            let quality = references
                .iter()
                .filter_map(|reference| opus_compare(reference, &decoded, channels))
                .fold(f32::NEG_INFINITY, f32::max);
            eprintln!(
                "{name} {channels} canal(aux) : {packets} paquets, {mismatches} intervalles faux, qualité {quality:.1} %"
            );
            if mismatches != 0 || quality.is_nan() || quality < 0.0 {
                failures.push(format!("{name}/{channels}"));
            }
        }
    }
    assert!(failures.is_empty(), "vecteurs non conformes : {failures:?}");
}

#[test]
fn decodes_silence_and_conceals_losses_without_panicking() {
    let mut decoder = OpusFrameDecoder::new(2);
    let mut pcm = vec![0f32; MAX_PACKET_SAMPLES * 2];
    // Paquet CELT 20 ms plein bande, trame de silence (un seul octet de données).
    let (samples, consumed) = decoder.decode_packet(&[0xFC, 0xFF], &mut pcm, MAX_PACKET_SAMPLES, false).unwrap();
    assert_eq!((samples, consumed), (960, 2));
    assert!(pcm[..samples * 2].iter().all(|value| value.abs() < 1e-6));
    // Perte : masquage de la durée du dernier paquet.
    let (samples, _) = decoder.decode_packet(&[], &mut pcm, MAX_PACKET_SAMPLES, false).unwrap();
    assert_eq!(samples, 960);
    assert!(pcm[..samples * 2].iter().all(|value| value.is_finite()));
}

#[test]
fn rejects_packets_longer_than_the_output() {
    let mut decoder = OpusFrameDecoder::new(1);
    let mut pcm = vec![0f32; MAX_PACKET_SAMPLES];
    // Code 3 : 3 trames SILK de 60 ms = 180 ms > 120 ms.
    assert_eq!(decoder.decode_packet(&[0x1B, 0x03, 0, 0, 0], &mut pcm, MAX_PACKET_SAMPLES, false), Err(InvalidPacket));
    // Tampon trop petit pour une trame de 20 ms.
    assert_eq!(decoder.decode_packet(&[0xFC, 0xFF], &mut pcm, 480, false), Err(InvalidPacket));
}

#[test]
fn survives_random_and_truncated_packets() {
    let mut seed = 0x1234_5678u32;
    let mut next = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        seed
    };
    for channels in [1, 2] {
        let mut decoder = OpusFrameDecoder::new(channels);
        let mut pcm = vec![0f32; MAX_PACKET_SAMPLES * channels];
        for round in 0..3000 {
            let len = (next() >> 22) as usize % 400;
            let packet: Vec<u8> = (0..len).map(|_| (next() >> 24) as u8).collect();
            let self_delimited = round % 5 == 0;
            if let Ok((samples, consumed)) =
                decoder.decode_packet(&packet, &mut pcm, MAX_PACKET_SAMPLES, self_delimited)
            {
                assert!(samples <= MAX_PACKET_SAMPLES && consumed <= packet.len());
                assert!(pcm[..samples * channels].iter().all(|value| value.is_finite()));
            }
            if round % 3 == 0 {
                // Perte avant un paquet aléatoire : FEC (ou masquage) de durée quelconque.
                let size = (next() >> 20) as usize % (MAX_PACKET_SAMPLES + 200);
                let (consumed, _) = decoder.decode_fec(&packet, &mut pcm, size, self_delimited);
                assert!(consumed.is_none_or(|consumed| consumed <= packet.len()));
                assert!(pcm[..size.min(MAX_PACKET_SAMPLES) * channels].iter().all(|value| value.is_finite()));
            }
            if round % 97 == 0 {
                decoder.reset();
            }
        }
    }
}
