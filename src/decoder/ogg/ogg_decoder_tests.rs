use super::*;
use crate::decoder::{AudioPlanes, SampleFormat};
use crate::source::format::ogg::ogg_crc32;
use crate::decoder::opus::{OpusDecoder, opus_packet_duration};
use std::io::Cursor;

/// Encodés par libvorbis (signal synthétique) : 57 330 et 13 230 échantillons par canal.
const STEREO: &[u8] = include_bytes!("ogg_fixture_vorbis_stereo.ogg");
const SURROUND: &[u8] = include_bytes!("ogg_fixture_vorbis_51.ogg");
/// Encodés par libopus (extraits musicaux) : stéréo CELT en trames de 2,5 ms (pré-saut de
/// 120, un paquet) et mono SILK, 72 000 et 96 000 échantillons par canal.
const OPUS_STEREO: &[u8] = include_bytes!("ogg_fixture_opus_stereo.opus");
const OPUS_MONO: &[u8] = include_bytes!("ogg_fixture_opus_mono.opus");

fn open(bytes: &[u8], gapless: bool) -> io::Result<Box<dyn AudioDecoder>> {
    open_ogg_decoder(Box::new(Cursor::new(bytes.to_vec())), DecoderOptions { gapless })
}

/// Échantillons entrelacés sous forme de motifs binaires : comparaison exacte.
fn collect(decoder: &mut dyn AudioDecoder) -> io::Result<Vec<u32>> {
    let mut samples = Vec::new();
    while let Some(block) = decoder.next_block()? {
        let channels = usize::from(block.spec.channels);
        for frame in 0..block.frames {
            for channel in 0..channels {
                samples.push(match block.planes {
                    AudioPlanes::Float(planes) => planes[channel][frame].to_bits(),
                    AudioPlanes::Int(planes) => planes[channel][frame] as u32,
                    AudioPlanes::Dsd(_) => unreachable!(),
                });
            }
        }
    }
    Ok(samples)
}

/// Après `seek(target)`, la suite doit être identique au décodage linéaire.
fn check_seeks(bytes: &[u8], gapless: bool, targets: &[u64]) {
    let mut decoder = open(bytes, gapless).unwrap();
    let channels = usize::from(decoder.spec().channels);
    let linear = collect(decoder.as_mut()).unwrap();
    let frames = (linear.len() / channels) as u64;
    if gapless {
        assert_eq!(decoder.total_frames(), Some(frames));
    }
    for &target in targets {
        let position = decoder.seek(target).unwrap();
        assert_eq!(position, target.min(decoder.total_frames().unwrap_or(u64::MAX)));
        let rest = collect(decoder.as_mut()).unwrap();
        let start = (position as usize * channels).min(linear.len());
        assert!(
            rest == linear[start..],
            "déplacement à {target} : suite différente du décodage linéaire"
        );
    }
}

fn spread_targets(frames: u64) -> Vec<u64> {
    let mut targets = vec![
        0,
        1,
        127,
        128,
        1000,
        1023,
        1024,
        1025,
        4097,
        frames / 3,
        frames / 2,
        frames - 1,
        frames,
        frames + 10,
    ];
    targets.extend((1..23).map(|step| step * frames / 23 + step));
    // Retours en arrière après des déplacements en avant.
    targets.extend([frames / 2, 3, frames - 2000, 700]);
    targets
}

#[test]
fn vorbis_fixtures_decode_with_libvorbis_lengths() {
    for (bytes, channels, rate, frames) in [(STEREO, 2, 44_100, 57_330), (SURROUND, 6, 22_050, 13_230)] {
        let mut decoder = open(bytes, true).unwrap();
        let spec = decoder.spec();
        assert_eq!(
            (spec.channels, spec.sample_rate, spec.format),
            (channels, rate, SampleFormat::Float)
        );
        assert_eq!(decoder.total_frames(), Some(frames));
        let samples = collect(decoder.as_mut()).unwrap();
        assert_eq!(samples.len() as u64, frames * u64::from(channels));
        let peak = samples
            .iter()
            .map(|&bits| f32::from_bits(bits).abs())
            .fold(0.0, f32::max);
        assert!(peak > 0.3 && peak < 2.0, "amplitude inattendue : {peak}");
    }
}

#[test]
fn vorbis_seek_is_sample_exact() {
    check_seeks(STEREO, true, &spread_targets(57_330));
    check_seeks(SURROUND, true, &spread_targets(13_230));
}

#[test]
fn vorbis_seek_is_sample_exact_without_gapless_trimming() {
    check_seeks(STEREO, false, &[0, 10, 1023, 1024, 30_000, 57_000, 12]);
}

#[test]
fn vorbis_without_gapless_keeps_priming_and_padding() {
    let gapless = collect(open(STEREO, true).unwrap().as_mut()).unwrap().len();
    let raw = collect(open(STEREO, false).unwrap().as_mut()).unwrap().len();
    assert!(raw > gapless);
}

#[cfg(feature = "compare-symphonia")]
mod symphonia_reference {
    use super::*;
    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::formats::TrackType;

    /// Décodage Symphonia, canaux dans son ordre.
    fn symphonia(bytes: &[u8], gapless: bool) -> Vec<f32> {
        let source = symphonia::core::io::MediaSourceStream::new(
            Box::new(Cursor::new(bytes.to_vec())),
            Default::default(),
        );
        let mut format = symphonia::default::get_probe()
            .probe(
                &Default::default(),
                source,
                Default::default(),
                Default::default(),
            )
            .unwrap();
        let track = format.default_track(TrackType::Audio).unwrap();
        let parameters = track.codec_params.as_ref().unwrap().audio().unwrap().clone();
        let mut decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&parameters, &AudioDecoderOptions::default().gapless(gapless))
            .unwrap();
        let mut samples = Vec::new();
        while let Ok(Some(packet)) = format.next_packet() {
            if let Ok(buffer) = decoder.decode(&packet) {
                let mut values: Vec<f32> = Vec::new();
                buffer.copy_to_vec_interleaved(&mut values);
                samples.extend(values);
            }
        }
        samples
    }

    #[test]
    fn vorbis_matches_symphonia_sample_for_sample() {
        // Les deux décodeurs rendent le 5.1 Vorbis (G, C, D, ArG, ArD, LFE) dans l'ordre WAVE
        // G, D, C, LFE, ArG, ArD : comparaison canal à canal directe.
        for (bytes, order) in [(STEREO, &[0usize, 1][..]), (SURROUND, &[0, 1, 2, 3, 4, 5][..])] {
            for gapless in [true, false] {
                let ours: Vec<f32> = collect(open(bytes, gapless).unwrap().as_mut())
                    .unwrap()
                    .into_iter()
                    .map(f32::from_bits)
                    .collect();
                let theirs = symphonia(bytes, gapless);
                assert_eq!(ours.len(), theirs.len());
                let channels = order.len();
                let (mut signal, mut error) = (0.0f64, 0.0f64);
                for (ours, theirs) in ours.chunks_exact(channels).zip(theirs.chunks_exact(channels)) {
                    for (position, &channel) in order.iter().enumerate() {
                        signal += f64::from(theirs[position]).powi(2);
                        error += (f64::from(ours[channel]) - f64::from(theirs[position])).powi(2);
                    }
                }
                assert!(error == 0.0 || 10.0 * (signal / error).log10() >= 90.0);
            }
        }
    }

    #[test]
    fn shifted_granules_give_the_same_sample_counts_as_symphonia() {
        for delta in [-500i64, -3000, 44_100] {
            let bytes = shift_granules(STEREO, delta);
            for gapless in [true, false] {
                let ours = collect(open(&bytes, gapless).unwrap().as_mut()).unwrap();
                let theirs = symphonia(&bytes, gapless);
                assert_eq!(ours.len(), theirs.len(), "décalage {delta}, sans blanc {gapless}");
                assert!(
                    ours.iter()
                        .zip(&theirs)
                        .all(|(&ours, &theirs)| f32::from_bits(ours) == theirs)
                );
            }
        }
    }
}

/// Pages Ogg d'un flux logique.
struct OggWriter {
    serial: u32,
    sequence: u32,
    bytes: Vec<u8>,
}

impl OggWriter {
    fn new(serial: u32) -> Self {
        Self {
            serial,
            sequence: 0,
            bytes: Vec::new(),
        }
    }

    fn page(&mut self, flags: u8, granule: u64, lacing: &[u8], body: &[u8]) {
        let start = self.bytes.len();
        self.bytes.extend(b"OggS");
        self.bytes.extend([0, flags]);
        self.bytes.extend(granule.to_le_bytes());
        self.bytes.extend(self.serial.to_le_bytes());
        self.bytes.extend(self.sequence.to_le_bytes());
        self.bytes.extend([0; 4]);
        self.bytes.push(lacing.len() as u8);
        self.bytes.extend_from_slice(lacing);
        self.bytes.extend_from_slice(body);
        let crc = ogg_crc32(&self.bytes[start..]);
        self.bytes[start + 22..start + 26].copy_from_slice(&crc.to_le_bytes());
        self.sequence += 1;
    }

    /// Paquets (avec la position granulaire atteinte à leur fin) en pages d'au plus
    /// `segments` segments : un paquet peut s'étendre sur plusieurs pages.
    fn packets(&mut self, packets: &[(Vec<u8>, u64)], segments: usize, first: bool, last: bool) {
        let (mut lacing, mut body) = (Vec::new(), Vec::new());
        let (mut granule, mut continued, mut flags) = (OGG_NO_GRANULE, false, if first { 2 } else { 0 });
        for (index, (packet, end)) in packets.iter().enumerate() {
            let mut sizes = vec![255u8; packet.len() / 255];
            sizes.push((packet.len() % 255) as u8);
            let mut offset = 0;
            for (number, &size) in sizes.iter().enumerate() {
                if lacing.len() == segments {
                    self.page(flags | u8::from(continued), granule, &lacing, &body);
                    (flags, granule, continued) = (0, OGG_NO_GRANULE, number > 0);
                    lacing.clear();
                    body.clear();
                }
                lacing.push(size);
                body.extend_from_slice(&packet[offset..offset + usize::from(size)]);
                offset += usize::from(size);
            }
            granule = *end;
            if index == packets.len() - 1 {
                self.page(
                    flags | u8::from(continued) | if last { 4 } else { 0 },
                    granule,
                    &lacing,
                    &body,
                );
            }
        }
    }
}

fn crc8(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |crc, &byte| {
        (0..8).fold(crc ^ byte, |crc, _| {
            if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            }
        })
    })
}

fn crc16(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0u16, |crc, &byte| {
        (0..8).fold(crc ^ (u16::from(byte) << 8), |crc, _| {
            if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            }
        })
    })
}

const FLAC_BLOCK: u64 = 1024;

fn flac_sample(index: u64, channel: u64) -> i16 {
    ((index * 37 + channel * 1000) % 65_536) as u16 as i16
}

/// Trame FLAC stéréo 16 bits à blocs fixes, sous-trames brutes (verbatim).
fn flac_frame(number: u64, size: u64) -> Vec<u8> {
    let mut frame = vec![0xFF, 0xF8, 0x70, 0x18];
    if number < 128 {
        frame.push(number as u8);
    } else {
        frame.extend([0xC0 | (number >> 6) as u8, 0x80 | (number & 0x3F) as u8]);
    }
    frame.extend(((size - 1) as u16).to_be_bytes());
    frame.push(crc8(&frame));
    for channel in 0..2 {
        frame.push(0x02);
        for index in 0..size {
            frame.extend(flac_sample(number * FLAC_BLOCK + index, channel).to_be_bytes());
        }
    }
    let crc = crc16(&frame);
    frame.extend(crc.to_be_bytes());
    frame
}

/// Flux Ogg FLAC de `total` échantillons ; `segments` borne la taille des pages.
fn ogg_flac(serial: u32, total: u64, segments: usize) -> Vec<u8> {
    let mut info = Vec::new();
    info.extend((FLAC_BLOCK as u16).to_be_bytes());
    info.extend((FLAC_BLOCK as u16).to_be_bytes());
    info.extend([0; 6]);
    let packed = (44_100u64 << 44) | (1 << 41) | (15 << 36) | total;
    info.extend(packed.to_be_bytes());
    info.extend([0; 16]);
    let mut identification = b"\x7FFLAC\x01\x00\x00\x01fLaC\x00\x00\x00\x22".to_vec();
    identification.extend(&info);
    let mut writer = OggWriter::new(serial);
    writer.packets(&[(identification, 0)], 255, true, false);
    writer.packets(
        &[([0x84, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0].to_vec(), 0)],
        255,
        false,
        false,
    );
    let frames: Vec<(Vec<u8>, u64)> = (0..total.div_ceil(FLAC_BLOCK))
        .map(|number| {
            let size = FLAC_BLOCK.min(total - number * FLAC_BLOCK);
            (flac_frame(number, size), number * FLAC_BLOCK + size)
        })
        .collect();
    writer.packets(&frames, segments, false, true);
    writer.bytes
}

#[test]
fn ogg_flac_is_bit_perfect_with_packets_spanning_pages() {
    let total = 20 * FLAC_BLOCK + 300;
    // 40 segments par page : chaque trame de 4 Kio s'étend sur plusieurs pages.
    for segments in [40, 255] {
        let mut decoder = open(&ogg_flac(9, total, segments), true).unwrap();
        assert_eq!(decoder.spec().format, SampleFormat::Int { bits: 16 });
        assert_eq!(decoder.total_frames(), Some(total));
        let samples = collect(decoder.as_mut()).unwrap();
        assert_eq!(samples.len() as u64, 2 * total);
        for (index, pair) in samples.chunks_exact(2).enumerate() {
            assert_eq!(pair[0] as i32, i32::from(flac_sample(index as u64, 0)));
            assert_eq!(pair[1] as i32, i32::from(flac_sample(index as u64, 1)));
        }
    }
}

#[test]
fn ogg_flac_seek_is_sample_exact() {
    let total = 40 * FLAC_BLOCK + 77;
    for segments in [40, 255] {
        check_seeks(&ogg_flac(3, total, segments), true, &spread_targets(total));
    }
}

#[test]
fn corrupted_page_loses_its_packets_without_stopping() {
    let mut bytes = ogg_flac(5, 30 * FLAC_BLOCK, 40);
    let middle = bytes.len() / 2;
    bytes[middle] ^= 0x55;
    let samples = collect(open(&bytes, true).unwrap().as_mut()).unwrap();
    assert!(samples.len() < 60 * FLAC_BLOCK as usize);
    assert!(samples.len() > 40 * FLAC_BLOCK as usize);
}

#[test]
fn chained_link_ends_the_stream_cleanly() {
    let mut bytes = STEREO.to_vec();
    bytes.extend(ogg_flac(77, 5 * FLAC_BLOCK, 255));
    let mut decoder = open(&bytes, true).unwrap();
    assert_eq!(decoder.total_frames(), Some(57_330));
    assert_eq!(collect(decoder.as_mut()).unwrap().len(), 2 * 57_330);
}

/// Même fichier, sous un autre numéro de série : un second maillon.
fn with_serial(bytes: &[u8], serial: u32) -> Vec<u8> {
    let mut bytes = bytes.to_vec();
    for (start, _) in page_spans(&bytes) {
        bytes[start + 14..start + 18].copy_from_slice(&serial.to_le_bytes());
    }
    fix_crcs(&mut bytes);
    bytes
}

/// Fichiers mis bout à bout (radio enregistrée) : tous s'entendent, la durée les compte tous et
/// un déplacement retombe sur le même son.
#[test]
fn chained_files_play_as_one_track() {
    for (one, frames) in [(STEREO, 57_330), (OPUS_STEREO, 72_000), (OPUS_MONO, 96_000)] {
        let bytes = [one.to_vec(), with_serial(one, 4321), with_serial(one, 99)].concat();
        assert_eq!(open(&bytes, true).unwrap().total_frames(), Some(3 * frames));
        let single = collect(open(one, true).unwrap().as_mut()).unwrap();
        assert!(collect(open(&bytes, true).unwrap().as_mut()).unwrap() == [&single[..], &single, &single].concat());
        let targets = [0, 1000, frames - 1, frames, frames + 5000, 2 * frames + 7, 3 * frames, 500];
        if one == STEREO {
            check_seeks(&bytes, true, &targets);
        }
        // Opus ne converge qu'à une trace près : la place et la longueur de la suite suffisent ici.
        let mut decoder = open(&bytes, true).unwrap();
        let channels = u64::from(decoder.spec().channels);
        for target in targets {
            assert_eq!(decoder.seek(target).unwrap(), target);
            assert_eq!(collect(decoder.as_mut()).unwrap().len() as u64, (3 * frames - target) * channels, "suite de {target}");
        }
    }
}

/// Enregistrement arrêté dans les en-têtes du morceau suivant : ce qui précède se lit.
#[test]
fn a_chain_cut_in_its_last_headers_keeps_the_rest() {
    let mut bytes = [STEREO.to_vec(), with_serial(STEREO, 4321)].concat();
    bytes.truncate(STEREO.len() + 60);
    let mut decoder = open(&bytes, true).unwrap();
    assert_eq!(collect(decoder.as_mut()).unwrap().len(), 2 * 57_330);
}

/// Pages (position, longueur) d'un fichier Ogg bien formé.
fn page_spans(bytes: &[u8]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut position = 0;
    while position + 27 <= bytes.len() {
        let segments = usize::from(bytes[position + 26]);
        let body: usize = bytes[position + 27..position + 27 + segments]
            .iter()
            .map(|&size| usize::from(size))
            .sum();
        spans.push((position, 27 + segments + body));
        position += 27 + segments + body;
    }
    spans
}

#[test]
fn multiplexed_streams_use_the_lowest_known_serial() {
    // Flux Ogg FLAC de numéro 1 et flux inconnu de numéro 0, pages entrelacées.
    let flac = ogg_flac(1, 6 * FLAC_BLOCK, 60);
    let mut unknown = OggWriter::new(0);
    unknown.packets(&[(b"inconnu".to_vec(), 0)], 255, true, false);
    let other: Vec<(Vec<u8>, u64)> = (0..30).map(|index| (vec![index as u8; 300], index)).collect();
    unknown.packets(&other, 3, false, true);
    let (flac_pages, other_pages) = (page_spans(&flac), page_spans(&unknown.bytes));
    let mut bytes = Vec::new();
    // Les deux pages BOS d'abord, puis une page de chaque flux à tour de rôle.
    let (start, length) = other_pages[0];
    bytes.extend(&unknown.bytes[start..start + length]);
    let (start, length) = flac_pages[0];
    bytes.extend(&flac[start..start + length]);
    for index in 1..flac_pages.len().max(other_pages.len()) {
        if let Some(&(start, length)) = other_pages.get(index) {
            bytes.extend(&unknown.bytes[start..start + length]);
        }
        if let Some(&(start, length)) = flac_pages.get(index) {
            bytes.extend(&flac[start..start + length]);
        }
    }
    let alone = collect(open(&flac, true).unwrap().as_mut()).unwrap();
    let mut decoder = open(&bytes, true).unwrap();
    assert_eq!(decoder.total_frames(), Some(6 * FLAC_BLOCK));
    assert!(collect(decoder.as_mut()).unwrap() == alone);
    check_seeks(&bytes, true, &[0, 5, 2000, 6000, 3100]);
}

/// Recalcule le CRC de chaque page (après une altération volontaire de leur contenu).
fn fix_crcs(bytes: &mut [u8]) {
    for (start, length) in page_spans(bytes) {
        if start + length > bytes.len() {
            break;
        }
        bytes[start + 22..start + 26].fill(0);
        let crc = ogg_crc32(&bytes[start..start + length]);
        bytes[start + 22..start + 26].copy_from_slice(&crc.to_le_bytes());
    }
}

/// Décale les positions granulaires des pages audio (fin de paquet, position non nulle).
fn shift_granules(bytes: &[u8], delta: i64) -> Vec<u8> {
    let mut shifted = bytes.to_vec();
    for (start, _) in page_spans(bytes) {
        let granule = u64::from_le_bytes(shifted[start + 6..start + 14].try_into().unwrap());
        if granule != 0 && granule != OGG_NO_GRANULE {
            let value = (granule as i64 + delta) as u64;
            shifted[start + 6..start + 14].copy_from_slice(&value.to_le_bytes());
        }
    }
    fix_crcs(&mut shifted);
    shifted
}

#[test]
fn shifted_granules_keep_counts_consistent_and_seeks_exact() {
    // -500 : début implicitement négatif (libvorbis retirerait 500 échantillons en tête ;
    // Symphonia les rend et rogne la fin d'autant). +44 100 : flux commençant à t > 0.
    for delta in [-500i64, 44_100] {
        let bytes = shift_granules(STEREO, delta);
        let mut decoder = open(&bytes, true).unwrap();
        let samples = collect(decoder.as_mut()).unwrap();
        assert_eq!(decoder.total_frames(), Some(samples.len() as u64 / 2));
        check_seeks(&bytes, true, &[0, 100, 499, 500, 2048, 30_000, 56_000]);
    }
}

/// Ouvre et décode jusqu'au bout ou jusqu'à une erreur : seule une panique échoue.
fn survive(bytes: &[u8]) {
    for gapless in [true, false] {
        if let Ok(mut decoder) = open(bytes, gapless) {
            let _ = collect(decoder.as_mut());
            if let Some(total) = decoder.total_frames() {
                let _ = decoder.seek(total / 2);
                let _ = collect(decoder.as_mut());
            }
        }
    }
}

#[test]
fn truncated_files_never_panic() {
    for bytes in [STEREO, SURROUND] {
        for length in (0..bytes.len()).step_by(211) {
            survive(&bytes[..length]);
        }
    }
    let flac = ogg_flac(4, 8 * FLAC_BLOCK + 5, 40);
    for length in (0..flac.len()).step_by(97) {
        survive(&flac[..length]);
    }
}

#[test]
fn corrupted_packets_with_valid_crcs_never_panic() {
    // Altérations dans les en-têtes (configuration Vorbis) comme dans les paquets audio.
    let mut seed = 0x2545_F491u32;
    for bytes in [STEREO, SURROUND] {
        for round in 0..120 {
            let mut corrupted = bytes.to_vec();
            for _ in 0..1 + round % 4 {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let position = 58 + seed as usize % (corrupted.len() - 58);
                corrupted[position] ^= 1 << (seed >> 29);
            }
            fix_crcs(&mut corrupted);
            survive(&corrupted);
        }
    }
}

#[test]
fn rejects_non_ogg_or_unsupported_streams() {
    assert!(open(b"pas du tout un fichier Ogg", true).is_err());
    let mut speex = OggWriter::new(1);
    let mut head = b"Speex   1.2".to_vec();
    head.resize(80, 0);
    speex.packets(&[(head, 0)], 255, true, true);
    assert_eq!(
        open(&speex.bytes, true).err().map(|error| error.kind()),
        Some(io::ErrorKind::Unsupported)
    );
    // En-tête Opus sans aucune page de données.
    let mut opus = OggWriter::new(1);
    let mut head = b"OpusHead".to_vec();
    head.extend([1, 2, 0, 0, 0x80, 0xBB, 0, 0, 0, 0, 0]);
    opus.packets(&[(head, 0)], 255, true, true);
    assert!(open(&opus.bytes, true).is_err());
}

/// Vérification manuelle sur de vrais fichiers :
/// `OGG_SEEK_DIR=<dossier> cargo test --release ogg_seek_real_files -- --ignored --nocapture`.
#[test]
#[ignore = "vérification manuelle sur une bibliothèque"]
fn ogg_seek_real_files() {
    let Ok(directory) = std::env::var("OGG_SEEK_DIR") else {
        return;
    };
    let mut files = Vec::new();
    let mut pending = vec![std::path::PathBuf::from(directory)];
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            pending.extend(
                std::fs::read_dir(&path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
        } else if path.extension().is_some_and(|extension| {
            extension.eq_ignore_ascii_case("ogg") || extension.eq_ignore_ascii_case("oga")
        }) {
            files.push(path);
        }
    }
    files.sort();
    for path in files {
        let bytes = std::fs::read(&path).unwrap();
        let Ok(decoder) = open(&bytes, true) else {
            println!("ignoré : {}", path.display());
            continue;
        };
        let Some(total) = decoder.total_frames() else {
            continue;
        };
        let targets: Vec<u64> = [
            0,
            1,
            1024,
            total / 7,
            total / 3,
            total / 2,
            total * 7 / 8,
            total - 1,
            12_345,
        ]
        .into_iter()
        .chain((1..10).map(|step| step * total / 10 + step * 131))
        .collect();
        check_seeks(&bytes, true, &targets);
        println!(
            "déplacements exacts : {} ({} échantillons)",
            path.display(),
            total
        );
    }
}

/// Outil manuel : remultiplexe des FLAC natifs en Ogg FLAC, sans réencodage.
/// `OGG_REMUX=<entrée.flac>;<sortie.oga>|… cargo test --release ogg_remux_flac -- --ignored`.
#[test]
#[ignore = "outil manuel"]
fn ogg_remux_flac() {
    use crate::decoder::flac::FlacFrameDecoder;
    use crate::source::format::flac::read_flac_metadata;
    let Ok(spec) = std::env::var("OGG_REMUX") else {
        return;
    };
    for pair in spec.split('|') {
        let (input, output) = pair.split_once(';').unwrap();
        let bytes = std::fs::read(input).unwrap();
        let metadata = read_flac_metadata(&mut Cursor::new(&bytes)).unwrap();
        let info = metadata.stream_info.clone();
        let mut identification = b"\x7FFLAC\x01\x00\x00\x00fLaC\x00\x00\x00\x22".to_vec();
        identification.extend(&bytes[8..8 + 34]);
        let mut writer = OggWriter::new(0x5EED);
        writer.packets(&[(identification, 0)], 255, true, false);
        let mut frame = FlacFrameDecoder::new(&info);
        let mut position = metadata.audio_offset as usize;
        let mut granule = 0;
        let mut packets = Vec::new();
        while position < bytes.len() {
            let Ok(decoded) = frame.decode(&bytes[position..]) else {
                break;
            };
            granule += u64::from(decoded.header.block_size);
            packets.push((bytes[position..position + decoded.length].to_vec(), granule));
            position += decoded.length;
        }
        // Environ 4 Kio de trames par page, comme libFLAC, quand les trames sont petites.
        writer.packets(&packets, 255, false, true);
        std::fs::write(output, &writer.bytes).unwrap();
        println!("{output} : {} trames, {granule} échantillons", packets.len());
    }
}

fn float_samples(decoder: &mut dyn AudioDecoder) -> Vec<f32> {
    collect(decoder).unwrap().into_iter().map(f32::from_bits).collect()
}

#[test]
fn opus_fixtures_decode_with_libopus_lengths() {
    for (bytes, channels, frames) in [(OPUS_STEREO, 2, 72_000), (OPUS_MONO, 1, 96_000)] {
        let mut decoder = open(bytes, true).unwrap();
        let spec = decoder.spec();
        assert_eq!((spec.sample_rate, spec.channels, spec.format), (48_000, channels, SampleFormat::Float));
        assert_eq!(decoder.total_frames(), Some(frames));
        let samples = float_samples(decoder.as_mut());
        assert_eq!(samples.len() as u64, frames * u64::from(channels));
        let energy: f64 = samples.iter().map(|&value| f64::from(value) * f64::from(value)).sum();
        assert!(energy > 1.0 && samples.iter().all(|value| value.is_finite()));
    }
}

#[test]
fn opus_without_gapless_keeps_pre_skip_and_padding() {
    let mut decoder = open(OPUS_STEREO, false).unwrap();
    let samples = float_samples(decoder.as_mut());
    // 601 paquets de 2,5 ms, sans pré-saut ni rognage de fin.
    assert_eq!(samples.len(), 2 * 601 * 120);
}

/// Pré-saut porté à 500 échantillons (plus de quatre paquets) : la sortie commence 380
/// échantillons plus loin et la durée diminue d'autant.
#[test]
fn opus_pre_skip_spans_several_packets() {
    let reference = float_samples(open(OPUS_STEREO, true).unwrap().as_mut());
    let mut bytes = OPUS_STEREO.to_vec();
    let head = page_spans(&bytes)[0].0 + 28;
    assert_eq!(&bytes[head..head + 8], b"OpusHead");
    bytes[head + 10..head + 12].copy_from_slice(&500u16.to_le_bytes());
    fix_crcs(&mut bytes);
    let mut decoder = open(&bytes, true).unwrap();
    assert_eq!(decoder.total_frames(), Some(72_120 - 500));
    let samples = float_samples(decoder.as_mut());
    assert!(samples == reference[2 * 380..], "pré-saut de 500 : sortie décalée incorrecte");
    // Déplacement au début : même sortie.
    decoder.seek(0).unwrap();
    assert!(float_samples(decoder.as_mut()) == reference[2 * 380..]);
}

/// Après un déplacement, la position est exacte et, passé le pré-roulage de 80 ms, le
/// signal rejoint celui du décodage linéaire : identique en CELT, à plus de 40 dB en SILK
/// (la prédiction à long terme garde une trace de l'état antérieur).
#[test]
fn opus_seek_is_sample_exact_with_pre_roll() {
    for bytes in [OPUS_STEREO, OPUS_MONO] {
        let mut decoder = open(bytes, true).unwrap();
        let channels = usize::from(decoder.spec().channels);
        let linear = float_samples(decoder.as_mut());
        let frames = (linear.len() / channels) as u64;
        for target in spread_targets(frames) {
            let position = decoder.seek(target).unwrap();
            assert_eq!(position, target.min(frames));
            let rest = float_samples(decoder.as_mut());
            let start = position as usize * channels;
            assert_eq!(rest.len(), linear.len() - start, "déplacement à {target}");
            let (mut signal, mut error) = (0f64, 0f64);
            for (&ours, &reference) in rest.iter().zip(&linear[start..]) {
                signal += f64::from(reference) * f64::from(reference);
                error += f64::from(ours - reference) * f64::from(ours - reference);
            }
            let snr = 10.0 * (signal / error.max(1e-30)).log10();
            assert!(rest.len() < 4800 * channels || snr > 40.0, "déplacement à {target} : RSB {snr:.1} dB");
        }
    }
}

#[test]
fn opus_corrupted_or_truncated_files_never_panic() {
    for bytes in [OPUS_STEREO, OPUS_MONO] {
        for length in (0..bytes.len()).step_by(173) {
            survive(&bytes[..length]);
        }
        // Altérations dans le corps des pages (en-têtes Opus et paquets audio).
        let bodies: Vec<(usize, usize)> = page_spans(bytes)
            .into_iter()
            .map(|(position, length)| {
                let header = 27 + usize::from(bytes[position + 26]);
                (position + header, length - header)
            })
            .filter(|&(_, length)| length > 0)
            .collect();
        let mut seed = 0x9E37_79B9u32;
        for round in 0..150 {
            let mut corrupted = bytes.to_vec();
            for _ in 0..1 + round % 5 {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let (start, length) = bodies[seed as usize % bodies.len()];
                let position = start + (seed >> 8) as usize % length;
                corrupted[position] ^= 1 << (seed >> 29);
            }
            fix_crcs(&mut corrupted);
            survive(&corrupted);
        }
    }
}

// Pertes de pages Ogg Opus : masquage et FEC (redondance LBRR du paquet suivant).

/// Encodés par libopus (`-fec 1 -packet_loss 20`, 2 s d'un signal voisé synthétique) :
/// SILK large bande mono à 22 kbit/s, hybride stéréo à 40 kbit/s.
const OPUS_FEC_MONO: &[u8] = include_bytes!("ogg_fixture_opus_fec_mono.opus");
const OPUS_FEC_STEREO: &[u8] = include_bytes!("ogg_fixture_opus_fec_stereo.opus");

/// Paquets d'en-tête et paquets audio (avec la position granulaire de leur fin) du premier
/// flux d'un fichier Ogg Opus bien formé.
fn opus_stream(bytes: &[u8]) -> (Vec<Vec<u8>>, Vec<(Vec<u8>, u64)>) {
    let (mut headers, mut audio): (Vec<Vec<u8>>, Vec<(Vec<u8>, u64)>) = (Vec::new(), Vec::new());
    let mut current = Vec::new();
    let mut serial = None;
    for (start, length) in page_spans(bytes) {
        let Some(page) = bytes.get(start..start + length) else { break };
        if *serial.get_or_insert(&page[14..18]) != &page[14..18] {
            continue;
        }
        let segments = usize::from(page[26]);
        let granule = u64::from_le_bytes(page[6..14].try_into().unwrap());
        let first_new = audio.len();
        let mut body = 27 + segments;
        for &size in &page[27..27 + segments] {
            current.extend_from_slice(&page[body..body + usize::from(size)]);
            body += usize::from(size);
            if size < 255 {
                let packet = std::mem::take(&mut current);
                if headers.len() < 2 {
                    headers.push(packet);
                } else {
                    audio.push((packet, 0));
                }
            }
        }
        if first_new == 0 {
            // Première page : datée à rebours depuis sa position.
            let mut end = granule;
            for (packet, packet_end) in audio.iter_mut().rev() {
                *packet_end = end;
                end = end.saturating_sub(opus_packet_duration(packet) as u64);
            }
        } else {
            // Pages suivantes : dans la continuité, la position de la dernière page (rognage de
            // fin) ne datant que son dernier paquet.
            let mut end = audio[first_new - 1].1;
            for (packet, packet_end) in audio[first_new..].iter_mut() {
                end += opus_packet_duration(packet) as u64;
                *packet_end = end;
            }
            if let Some(last) = audio.last_mut().filter(|_| page[5] & 4 != 0) {
                last.1 = granule;
            }
        }
    }
    (headers, audio)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpusLoss {
    /// Pages absentes : numéros de page sautés.
    Missing,
    /// Pages présentes au CRC faux.
    Crc,
    /// Pages absentes et suivantes renumérotées : seul le saut de position granulaire reste.
    Renumbered,
}

/// Flux réécrit à un paquet audio par page ; les pages des paquets `lost` sont perdues.
fn opus_remux(headers: &[Vec<u8>], audio: &[(Vec<u8>, u64)], lost: &[bool], loss: OpusLoss) -> Vec<u8> {
    let mut writer = OggWriter::new(0x0F3C);
    writer.packets(&[(headers[0].clone(), 0)], 255, true, false);
    writer.packets(&[(headers[1].clone(), 0)], 255, false, false);
    for (index, (packet, end)) in audio.iter().enumerate() {
        if lost[index] && loss != OpusLoss::Crc {
            writer.sequence += u32::from(loss == OpusLoss::Missing);
            continue;
        }
        writer.packets(&[(packet.clone(), *end)], 255, false, index + 1 == audio.len());
        if lost[index] {
            *writer.bytes.last_mut().unwrap() ^= 0x5A;
        }
    }
    writer.bytes
}

/// Pertes pseudo-aléatoires (`percent` %, rafales de 1 à 3 paquets), jamais dans les trois
/// premiers paquets ni les deux derniers.
fn opus_loss_pattern(count: usize, percent: u32, mut seed: u32) -> Vec<bool> {
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    let mut lost = vec![false; count];
    let mut index = 3;
    while index + 2 < count {
        if next() % 100 < percent {
            let burst = [1, 1, 1, 2, 3][next() as usize % 5];
            for slot in lost.iter_mut().take((index + burst).min(count - 2)).skip(index) {
                *slot = true;
            }
            index += burst + 1;
        } else {
            index += 1;
        }
    }
    lost
}

/// Décodage paquet par paquet avec les pertes `lost`, comblées comme le décodeur Ogg (par
/// tranches de 120 ms, la dernière avec la FEC du paquet reçu si `fec`). Rend la sortie
/// entrelacée non rognée et les trames reconstruites par la FEC.
fn opus_simulate(header: &OpusHeader, audio: &[(Vec<u8>, u64)], lost: &[bool], fec: bool) -> (Vec<f32>, u64) {
    let mut decoder = OpusDecoder::new(header);
    let mut output = Vec::new();
    let push = |decoder: &OpusDecoder, frames: usize, output: &mut Vec<f32>| {
        let block = decoder.block(frames);
        for frame in 0..frames {
            for channel in 0..header.channels {
                output.push(block.float_plane(channel).unwrap()[frame]);
            }
        }
    };
    let mut gap = 0;
    for (index, (packet, _)) in audio.iter().enumerate() {
        if lost[index] {
            gap += opus_packet_duration(packet);
            continue;
        }
        while gap > 5760 {
            let frames = decoder.conceal(5760);
            push(&decoder, frames, &mut output);
            gap -= 5760;
        }
        if gap > 0 {
            let frames = if fec { decoder.conceal_with_fec(gap, packet) } else { decoder.conceal(gap) };
            push(&decoder, frames.min(gap), &mut output);
            gap = 0;
        }
        let frames = decoder.decode(packet);
        push(&decoder, frames, &mut output);
    }
    (output, decoder.recovered_frames())
}

/// Chaîne LBRR seule : chaque paquet est reconstruit par la FEC du suivant, jamais décodé
/// (diagnostic de cohérence du décodage LBRR). Sortie entrelacée non rognée.
fn opus_lbrr_chain(header: &OpusHeader, audio: &[(Vec<u8>, u64)]) -> Vec<f32> {
    let mut decoder = OpusDecoder::new(header);
    let mut output = Vec::new();
    for (index, (packet, _)) in audio.iter().enumerate() {
        let duration = opus_packet_duration(packet);
        let frames = match audio.get(index + 1) {
            Some((next, _)) if index > 0 => decoder.conceal_with_fec(duration, next).min(duration),
            _ => decoder.decode(packet),
        };
        let block = decoder.block(frames);
        for frame in 0..frames {
            for channel in 0..header.channels {
                output.push(block.float_plane(channel).unwrap()[frame]);
            }
        }
    }
    output
}

/// Début du flux (position du premier échantillon du premier paquet audio).
fn opus_origin(audio: &[(Vec<u8>, u64)]) -> usize {
    audio[0].1 as usize - opus_packet_duration(&audio[0].0)
}

/// Sortie sans blanc attendue d'un décodage `untrimmed` (pré-saut et fin rognés).
fn opus_gapless<'a>(untrimmed: &'a [f32], header: &OpusHeader, audio: &[(Vec<u8>, u64)]) -> &'a [f32] {
    let channels = header.channels;
    let end = audio.last().unwrap().1 as usize - opus_origin(audio);
    &untrimmed[usize::from(header.pre_skip) * channels..end * channels]
}

/// Paquets mesurés : tous les perdus, le dernier de chaque perte (seul reconstructible par
/// la FEC) ou le premier reçu après chaque perte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpusSpan {
    Lost,
    LastLost,
    After,
}

fn opus_span(lost: &[bool], span: OpusSpan) -> Vec<bool> {
    (0..lost.len())
        .map(|index| match span {
            OpusSpan::Lost => lost[index],
            OpusSpan::LastLost => lost[index] && !lost.get(index + 1).copied().unwrap_or(true),
            OpusSpan::After => index > 0 && lost[index - 1] && !lost[index],
        })
        .collect()
}

/// RSB des paquets `selected` face au décodage sans perte : (moyenne des RSB par trame non
/// silencieuse, RSB global, trames mesurées).
fn opus_lost_snr(
    reference: &[f32],
    decoded: &[f32],
    audio: &[(Vec<u8>, u64)],
    selected: &[bool],
    channels: usize,
) -> (f64, f64, usize) {
    let origin = opus_origin(audio);
    let (mut sum, mut frames, mut signal, mut error) = (0f64, 0usize, 0f64, 0f64);
    for index in 0..audio.len() {
        if !selected[index] {
            continue;
        }
        let duration = opus_packet_duration(&audio[index].0);
        let start = (audio[index].1 as usize - duration - origin) * channels;
        let end = (start + duration * channels).min(reference.len()).min(decoded.len());
        let (mut s, mut e) = (0f64, 0f64);
        for (&r, &d) in reference[start..end].iter().zip(&decoded[start..end]) {
            s += f64::from(r) * f64::from(r);
            e += f64::from(d - r) * f64::from(d - r);
        }
        signal += s;
        error += e;
        if s > 1e-6 * (duration * channels) as f64 {
            sum += 10.0 * (s / e.max(1e-20)).log10();
            frames += 1;
        }
    }
    (sum / frames.max(1) as f64, 10.0 * (signal / error.max(1e-20)).log10(), frames)
}

/// Une page perdue (absente, au CRC faux, ou trou de positions renumérotées) est comblée :
/// durée et positions intactes, sortie identique au décodage paquet par paquet avec FEC, et
/// plus proche du signal sans perte que le masquage pur.
#[test]
fn opus_lost_pages_are_rebuilt_with_fec() {
    for (bytes, seed) in [(OPUS_FEC_MONO, 7), (OPUS_FEC_STEREO, 11)] {
        let (headers, audio) = opus_stream(bytes);
        let header = OpusHeader::parse_ogg(&headers[0]).unwrap();
        let channels = header.channels;
        let none = vec![false; audio.len()];
        let reference = float_samples(open(bytes, true).unwrap().as_mut());
        let (lossless, _) = opus_simulate(&header, &audio, &none, true);
        assert!(opus_gapless(&lossless, &header, &audio) == reference.as_slice());
        let remuxed = opus_remux(&headers, &audio, &none, OpusLoss::Missing);
        assert!(float_samples(open(&remuxed, true).unwrap().as_mut()) == reference);

        let lost = opus_loss_pattern(audio.len(), 20, seed);
        let (fec, recovered) = opus_simulate(&header, &audio, &lost, true);
        let (plc, plc_recovered) = opus_simulate(&header, &audio, &lost, false);
        assert!(recovered > 0 && plc_recovered == 0);
        let expected = opus_gapless(&fec, &header, &audio);
        for loss in [OpusLoss::Missing, OpusLoss::Crc, OpusLoss::Renumbered] {
            let mut decoder = open(&opus_remux(&headers, &audio, &lost, loss), true).unwrap();
            assert_eq!(decoder.total_frames(), Some((reference.len() / channels) as u64));
            assert!(float_samples(decoder.as_mut()) == expected, "{loss:?}");
            // Déplacement dans un flux lacunaire : position exacte, durée restante intacte.
            let frames = reference.len() / channels;
            for target in [frames / 3, frames / 2, frames - 100] {
                assert_eq!(decoder.seek(target as u64).unwrap(), target as u64);
                assert_eq!(float_samples(decoder.as_mut()).len(), (frames - target) * channels);
            }
        }
        let rebuilt = opus_span(&lost, OpusSpan::LastLost);
        let (fec_snr, _, frames) = opus_lost_snr(&lossless, &fec, &audio, &rebuilt, channels);
        let (plc_snr, _, _) = opus_lost_snr(&lossless, &plc, &audio, &rebuilt, channels);
        assert!(frames > 5 && fec_snr > plc_snr + 3.0, "{frames} trames : FEC {fec_snr:.1} dB, PLC {plc_snr:.1} dB");
    }
}

/// Page entière (≈ 1 s, paquets à cheval) retirée du fichier d'origine : le trou, de plus
/// de 120 ms, est comblé par tranches ; durée intacte, sortie identique avant la perte.
#[test]
fn opus_whole_lost_page_keeps_the_duration() {
    for bytes in [OPUS_FEC_MONO, OPUS_FEC_STEREO] {
        let reference = float_samples(open(bytes, true).unwrap().as_mut());
        let pages = page_spans(bytes);
        for &(start, length) in &pages[3..pages.len() - 1] {
            let damaged = [&bytes[..start], &bytes[start + length..]].concat();
            let decoded = float_samples(open(&damaged, true).unwrap().as_mut());
            assert_eq!(decoded.len(), reference.len());
            assert!(decoded.iter().all(|value| value.is_finite()));
            let differs = decoded.iter().zip(&reference).position(|(a, b)| a != b).unwrap();
            assert!(differs > reference.len() / 10, "écart dès l'échantillon {differs}");
        }
    }
}

/// Pertes aléatoires répétées, rafales de plus de 120 ms, positions aberrantes : aucune
/// panique, durée conservée.
#[test]
fn opus_random_page_losses_never_panic() {
    for (bytes, seed) in [(OPUS_FEC_MONO, 3u32), (OPUS_FEC_STEREO, 5), (OPUS_MONO, 9), (OPUS_STEREO, 13)] {
        let (headers, audio) = opus_stream(bytes);
        let mut decoder = open(bytes, true).unwrap();
        let samples = float_samples(decoder.as_mut()).len();
        for round in 0..12u32 {
            let mut lost = opus_loss_pattern(audio.len(), 5 + 6 * round, seed.wrapping_add(round));
            if round % 4 == 3 {
                let start = audio.len() / 3;
                lost[start..start + 40.min(audio.len() / 3)].fill(true);
            }
            let loss = [OpusLoss::Missing, OpusLoss::Crc, OpusLoss::Renumbered][round as usize % 3];
            let bytes = opus_remux(&headers, &audio, &lost, loss);
            let decoded = float_samples(open(&bytes, true).unwrap().as_mut());
            assert!(decoded.iter().all(|value| value.is_finite()));
            assert_eq!(decoded.len(), samples, "{loss:?}, tour {round}");
            survive(&bytes);
        }
        // Position aberrante après une perte : pas de comblement démesuré.
        let mut lost = vec![false; audio.len()];
        lost[audio.len() / 2] = true;
        let mut shifted = audio.clone();
        for (_, end) in shifted.iter_mut().skip(audio.len() / 2) {
            *end += 1 << 40;
        }
        let bytes = opus_remux(&headers, &shifted, &lost, OpusLoss::Missing);
        assert!(float_samples(open(&bytes, true).unwrap().as_mut()).len() < 2 * samples);
        survive(&bytes);
    }
}

/// Mesure de la FEC sur des fichiers réels (`OPUS_FEC_DIR` : dossier de .opus encodés avec
/// FEC ; `OPUS_FEC_RATE` : pertes en %, 10 par défaut ; `OPUS_FEC_OUT` : dossier où écrire
/// les copies lacunaires, les positions perdues et les sorties de référence, FEC et PLC).
#[test]
#[ignore = "mesure sur des fichiers externes : variable OPUS_FEC_DIR"]
fn opus_fec_gain_on_real_files() {
    let directory = std::env::var("OPUS_FEC_DIR").expect("OPUS_FEC_DIR");
    let rate: u32 = std::env::var("OPUS_FEC_RATE").ok().and_then(|value| value.parse().ok()).unwrap_or(10);
    let output = std::env::var_os("OPUS_FEC_OUT").map(std::path::PathBuf::from);
    let mut paths: Vec<_> = std::fs::read_dir(directory).unwrap().map(|entry| entry.unwrap().path()).collect();
    paths.sort();
    let write_f32 = |path: std::path::PathBuf, samples: &[f32]| {
        let bytes: Vec<u8> = samples.iter().flat_map(|value| value.to_le_bytes()).collect();
        std::fs::write(path, bytes).unwrap();
    };
    for path in paths.into_iter().filter(|path| path.extension().is_some_and(|extension| extension == "opus")) {
        let bytes = std::fs::read(&path).unwrap();
        let (headers, audio) = opus_stream(&bytes);
        let header = OpusHeader::parse_ogg(&headers[0]).unwrap();
        let channels = header.channels;
        let lost = opus_loss_pattern(audio.len(), rate, 0x5EED_1234);
        let none = vec![false; audio.len()];
        let (lossless, _) = opus_simulate(&header, &audio, &none, true);
        let (fec, recovered) = opus_simulate(&header, &audio, &lost, true);
        let (plc, _) = opus_simulate(&header, &audio, &lost, false);
        // Le décodeur Ogg rend exactement la simulation avec FEC, pour chaque forme de perte.
        let expected = opus_gapless(&fec, &header, &audio);
        let reference = float_samples(open(&bytes, true).unwrap().as_mut());
        assert!(opus_gapless(&lossless, &header, &audio) == reference.as_slice());
        for loss in [OpusLoss::Missing, OpusLoss::Crc, OpusLoss::Renumbered] {
            let decoded = float_samples(open(&opus_remux(&headers, &audio, &lost, loss), true).unwrap().as_mut());
            assert!(decoded == expected, "{} : sortie Ogg différente ({loss:?})", path.display());
        }
        // Mode du paquet reçu après chaque perte (porteur de la redondance) : SILK, hybride, CELT.
        let mut modes = [0usize; 3];
        for index in 1..audio.len() {
            if lost[index - 1] && !lost[index] {
                let toc = audio[index].0[0] >> 3;
                modes[usize::from(toc >= 12) + usize::from(toc >= 16)] += 1;
            }
        }
        // RSB moyen par trame / global, FEC puis PLC, pour chaque choix de trames.
        let measures: Vec<String> = [OpusSpan::LastLost, OpusSpan::Lost, OpusSpan::After]
            .into_iter()
            .map(|span| {
                let selected = opus_span(&lost, span);
                let (fec_mean, fec_global, frames) = opus_lost_snr(&lossless, &fec, &audio, &selected, channels);
                let (plc_mean, plc_global, _) = opus_lost_snr(&lossless, &plc, &audio, &selected, channels);
                format!("{span:?} ({frames}) FEC {fec_mean:.1}/{fec_global:.1} dB PLC {plc_mean:.1}/{plc_global:.1} dB")
            })
            .collect();
        let all = vec![true; audio.len()];
        let chain = opus_lbrr_chain(&header, &audio);
        let (chain_mean, chain_global, _) = opus_lost_snr(&lossless, &chain, &audio, &all, channels);
        eprintln!(
            "{} | {channels} can. | {}/{} perdus | après perte SILK/hybride/CELT {modes:?} | {recovered} trames FEC | \
             {} | LBRR seule {chain_mean:.1}/{chain_global:.1} dB",
            path.file_name().unwrap().to_string_lossy(),
            lost.iter().filter(|&&lost| lost).count(),
            audio.len(),
            measures.join(" | "),
        );
        if let Some(output) = &output {
            std::fs::create_dir_all(output).unwrap();
            let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
            let lacunar = opus_remux(&headers, &audio, &lost, OpusLoss::Missing);
            std::fs::write(output.join(format!("{stem}_lost.opus")), lacunar).unwrap();
            write_f32(output.join(format!("{stem}_ref.f32")), &reference);
            write_f32(output.join(format!("{stem}_fec.f32")), expected);
            write_f32(output.join(format!("{stem}_plc.f32")), opus_gapless(&plc, &header, &audio));
            let origin = opus_origin(&audio) + usize::from(header.pre_skip);
            let positions: String = (0..audio.len())
                .filter(|&index| lost[index])
                .map(|index| {
                    let duration = opus_packet_duration(&audio[index].0);
                    format!("{} {duration}\n", audio[index].1 as usize - duration - origin)
                })
                .collect();
            std::fs::write(output.join(format!("{stem}_lost.txt")), positions).unwrap();
        }
    }
}
