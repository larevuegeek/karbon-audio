use super::musepack_huffman::tables;
use super::musepack_tables::*;
use crate::decoder::bit_reader::BitReader;
use crate::decoder::{AudioDecoder, DecoderOptions, SampleFormat, open_audio_decoder_from};
use crate::util::bit_writer::BitWriter;
use crate::source::codec::AudioCodec;
use crate::source::format::{AudioFileFormat, AudioFormatResult, detect_audio_format};
use crate::util::crc32::crc32;
use std::io::{self, Cursor};

fn open(bytes: &[u8], gapless: bool) -> io::Result<Box<dyn AudioDecoder>> {
    open_audio_decoder_from(Box::new(Cursor::new(bytes.to_vec())), DecoderOptions { gapless })
}

fn decode_all(decoder: &mut dyn AudioDecoder) -> Vec<Vec<f32>> {
    let mut planes = vec![Vec::new(); usize::from(decoder.spec().channels)];
    while let Some(block) = decoder.next_block().unwrap() {
        for (channel, plane) in planes.iter_mut().enumerate() {
            plane.extend_from_slice(block.float_plane(channel).unwrap());
        }
    }
    planes
}

/// Code de la table `codes` (triée par mot décroissant) dont la valeur est `value`.
fn code_for(codes: &[Code], value: i8) -> (u32, u32) {
    let &(word, length, _) = codes.iter().find(|&&(_, _, entry)| entry == value).unwrap();
    (u32::from(word) >> (16 - u32::from(length)), u32::from(length))
}

/// Trame SV7 de deux sous-bandes : la première en résolution 8 (échantillons bruts sur 7
/// bits, facteur d'échelle absolu), la seconde vide.
fn sv7_frame(writer: &mut BitWriter, samples: &[[i32; 36]; 2], scf: u32) {
    let mut frame = BitWriter::with_capacity(128);
    frame.write(8, 4);
    frame.write(8, 4);
    for _ in 0..2 {
        // Écart « 4 » : résolution absolue (0) pour la seconde sous-bande.
        let (code, length) = code_for(&HUFFHDR, 4);
        frame.write(code, length);
        frame.write(0, 4);
    }
    for _ in 0..2 {
        let (code, length) = code_for(&HUFFSCFI, 3);
        frame.write(code, length);
    }
    for _ in 0..2 {
        let (code, length) = code_for(&HUFFDSCF, 8);
        frame.write(code, length);
        frame.write(scf, 6);
    }
    for channel in samples {
        for &value in channel {
            frame.write((value + 63) as u32, 7);
        }
    }
    let bits = 8 + 2 * (9 + 4) + 2 * 2 + 2 * (4 + 6) + 2 * 36 * 7;
    frame.align_and_flush();
    let bytes = frame.bytes().to_vec();
    writer.write(bits, 20);
    let mut reader = BitReader::new(&bytes);
    let mut left = bits;
    while left > 0 {
        let count = left.min(16);
        writer.write(reader.read_bits(count).unwrap(), count);
        left -= count;
    }
}

/// Fichier SV7 de `frames` trames (sans blanc si `last` est donné).
fn sv7_file(frames: u32, last: Option<u32>) -> Vec<u8> {
    let mut writer = BitWriter::with_capacity(1 << 16);
    writer.write(frames, 32);
    writer.write(0, 2); // stéréo d'intensité, milieu/côté
    writer.write(1, 6); // plus haute sous-bande
    // Profil, lien, 44,1 kHz, niveau, ReplayGain.
    for count in [8, 16, 32, 32] {
        writer.write(0, count);
    }
    writer.write(u32::from(last.is_some()), 1);
    writer.write(last.unwrap_or(0), 11);
    writer.write(0, 1 + 19 + 8);
    for index in 0..frames {
        let samples: [[i32; 36]; 2] = std::array::from_fn(|channel| {
            std::array::from_fn(|k| ((k as f64 * 0.7 + index as f64 * 1.3 + channel as f64).sin() * 60.0) as i32)
        });
        sv7_frame(&mut writer, &samples, 10 + index % 4);
    }
    writer.write(0, 32);
    writer.align_and_flush();
    let mut words = writer.bytes().to_vec();
    words.truncate(words.len() / 4 * 4);
    for word in words.as_chunks_mut::<4>().0 {
        word.reverse();
    }
    [b"MP+\x07".as_slice(), &words].concat()
}

#[test]
fn decodes_sv7_with_and_without_the_synthesis_delay() {
    let bytes = sv7_file(20, None);
    let mut raw = open(&bytes, false).unwrap();
    assert_eq!(raw.spec().format, SampleFormat::Float);
    assert_eq!(raw.total_frames(), Some(20 * 1152));
    let raw = decode_all(raw.as_mut());
    assert_eq!(raw[0].len(), 20 * 1152);
    assert!(raw[0].iter().any(|&sample| sample.abs() > 1e-4));

    // Sans blanc : retard de 481 retiré, fin à la durée annoncée.
    let mut gapless = open(&bytes, true).unwrap();
    assert_eq!(gapless.total_frames(), Some(20 * 1152 - 481));
    let gapless = decode_all(gapless.as_mut());
    assert_eq!(gapless[1], raw[1][481..]);

    // Dernière trame partielle : la fin exige de vider le banc de synthèse.
    let mut short = open(&sv7_file(20, Some(1000)), true).unwrap();
    assert_eq!(short.total_frames(), Some(19 * 1152 + 1000));
    let short = decode_all(short.as_mut());
    assert_eq!(short[0].len(), 19 * 1152 + 1000);
    assert_eq!(short[0][..1000], gapless[0][..1000]);
}

#[test]
fn seeks_sv7_to_the_exact_sample() {
    let bytes = sv7_file(60, None);
    let linear = decode_all(open(&bytes, true).unwrap().as_mut());
    let mut decoder = open(&bytes, true).unwrap();
    // Au-delà de 32 trames, les facteurs d'échelle (absolus ici) se retrouvent à l'identique.
    for target in [50_000u64, 0, 1152 * 40 + 17, 3000] {
        assert_eq!(decoder.seek(target).unwrap(), target);
        let rest = decode_all(decoder.as_mut());
        assert_eq!(rest[0], linear[0][target as usize..], "position {target}");
    }
}

/// Paquet SV8 : clé, taille variable (en-tête compris), contenu.
fn packet(key: &[u8; 2], payload: &[u8]) -> Vec<u8> {
    let total = payload.len() + 2 + 1;
    let mut bytes = key.to_vec();
    if total + 1 < 128 {
        bytes.push(total as u8);
    } else {
        let total = total + 1;
        bytes.extend([0x80 | (total >> 7) as u8, (total & 0x7F) as u8]);
    }
    bytes.extend_from_slice(payload);
    bytes
}

/// Fichier SV8 muet : `blocks` paquets de 4 trames, durée et silence initial annoncés.
fn sv8_file(samples: u8, silence: u8, blocks: usize) -> Vec<u8> {
    let mut header = BitWriter::with_capacity(32);
    header.write(8, 8);
    header.write(u32::from(samples), 8);
    header.write(u32::from(silence), 8);
    header.write(0, 3); // 44,1 kHz
    header.write(0, 5); // une sous-bande
    header.write(1, 4); // deux canaux
    header.write(0, 1);
    header.write(1, 3); // 2^2 trames par paquet
    header.align_and_flush();
    let body = header.bytes().to_vec();
    let sh = [crc32(&body).to_be_bytes().as_slice(), &body].concat();
    let mut file = b"MPCK".to_vec();
    file.extend(packet(b"SH", &sh));
    file.extend(packet(b"RG", &[1, 0, 0, 0, 0, 0, 0, 0, 0]));
    for _ in 0..blocks {
        // Trame clé : 0 sous-bande (code tronqué « 0 ») ; suivantes : écart nul (« 1 »).
        let mut frames = BitWriter::with_capacity(8);
        frames.write(0b0111, 4);
        frames.align_and_flush();
        file.extend(packet(b"AP", frames.bytes()));
    }
    file.extend(packet(b"SE", &[]));
    file
}

#[test]
fn decodes_sv8_packets_and_trims_the_initial_silence() {
    // 100 échantillons annoncés dont 30 de silence initial : 70 rendus.
    let bytes = sv8_file(100, 30, 2);
    let mut decoder = open(&bytes, true).unwrap();
    assert_eq!(decoder.total_frames(), Some(70));
    let output = decode_all(decoder.as_mut());
    assert_eq!(output[0].len(), 70);
    assert!(output[0].iter().all(|&sample| sample == 0.0));

    // Mode brut : toutes les trames nécessaires (481 + 100 échantillons → une trame).
    let mut raw = open(&bytes, false).unwrap();
    assert_eq!(decode_all(raw.as_mut())[1].len(), 1152);

    let mut decoder = open(&bytes, true).unwrap();
    assert_eq!(decoder.seek(50).unwrap(), 50);
    assert_eq!(decode_all(decoder.as_mut())[0].len(), 20);
}

#[test]
fn rejects_a_damaged_sv8_stream_header() {
    let mut bytes = sv8_file(100, 0, 1);
    bytes[9] ^= 0x40;
    assert!(open(&bytes, true).is_err());
}

#[test]
fn huffman_tables_decode_every_code() {
    let tables = tables();
    // Tables simples : chaque mot redonne sa valeur.
    for (codes, table) in [(&HUFFHDR[..], &tables.sv7_header), (&HUFFSCFI[..], &tables.sv7_scfi), (&HUFFDSCF[..], &tables.sv7_dscf)]
        .into_iter()
        .chain((0..7).flat_map(|res| {
            let codes: [&[Code]; 2] = match res {
                0 => [&HUFFQ1[0], &HUFFQ1[1]],
                1 => [&HUFFQ2[0], &HUFFQ2[1]],
                2 => [&HUFFQ3[0], &HUFFQ3[1]],
                3 => [&HUFFQ4[0], &HUFFQ4[1]],
                4 => [&HUFFQ5[0], &HUFFQ5[1]],
                5 => [&HUFFQ6[0], &HUFFQ6[1]],
                _ => [&HUFFQ7[0], &HUFFQ7[1]],
            };
            [(codes[0], &tables.sv7_quant[res][0]), (codes[1], &tables.sv7_quant[res][1])]
        }))
    {
        for &(word, length, value) in codes {
            let bytes = [(word >> 8) as u8, word as u8, 0, 0];
            let mut reader = BitReader::new(&bytes);
            assert_eq!(table.decode(&mut reader).unwrap(), i32::from(value));
            assert_eq!(reader.position(), usize::from(length));
        }
    }
    // Tables canoniques : tous les symboles, chacun une fois, sur toutes les longueurs.
    let canonical: [(&[i8], &super::musepack_huffman::Huffman, &[Code]); 4] = [
        (&SYM_BANDS, &tables.sv8_bands, &BANDS),
        (&SYM_RES_1, &tables.sv8_res[0], &RES_1),
        (&SYM_DSCF_2, &tables.sv8_dscf[1], &DSCF_2),
        (&SYM_Q9UP, &tables.sv8_q9up, &Q9UP),
    ];
    for (symbols, table, codes) in canonical {
        let mut decoded = Vec::new();
        let longest = codes.iter().map(|code| code.1).max().unwrap();
        let mut code = 0u32;
        while code < 1 << longest {
            let word = (code << (16 - u32::from(longest))) as u16;
            let bytes = [(word >> 8) as u8, word as u8, 0, 0];
            let mut reader = BitReader::new(&bytes);
            decoded.push(table.decode(&mut reader).unwrap() as i8);
            // Code suivant de même préfixe : saute les mots plus longs que la longueur lue.
            code += 1 << (u32::from(longest) - reader.position() as u32);
        }
        let mut expected = symbols.to_vec();
        expected.sort_unstable();
        decoded.sort_unstable();
        assert_eq!(decoded, expected);
    }
}

#[test]
fn detects_sv7_and_sv8_files() {
    assert_eq!(detect_audio_format(&sv7_file(1, None)[..16]), AudioFormatResult::Detected(AudioFileFormat::Musepack));
    assert_eq!(detect_audio_format(&sv8_file(10, 0, 1)[..16]), AudioFormatResult::Detected(AudioFileFormat::Musepack));
    // Versions antérieures à SV7 : reconnues, mais refusées au décodage.
    let mut old = sv7_file(1, None);
    old[3] = 0x06;
    assert_eq!(detect_audio_format(&old[..16]), AudioFormatResult::Candidate(AudioFileFormat::Musepack));
    assert_eq!(open(&old, true).err().unwrap().kind(), io::ErrorKind::Unsupported);
    let analysis = crate::analyser::read_audio_analysis_from(Cursor::new(sv8_file(10, 0, 1))).unwrap();
    assert_eq!(analysis.codec, AudioCodec::Musepack);
}
