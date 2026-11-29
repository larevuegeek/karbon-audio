use super::*;
use crate::analyser::read_audio_analysis_from;
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use std::io::Cursor;

fn atom(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut bytes = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
    bytes.extend_from_slice(kind);
    bytes.extend_from_slice(payload);
    bytes
}

fn descriptor_bytes(tag: u8, payload: &[u8]) -> Vec<u8> {
    // Encodage sur quatre octets, fréquent dans les fichiers exportés.
    let length = payload.len();
    let mut bytes = vec![
        tag,
        0x80 | ((length >> 21) as u8 & 0x7F),
        0x80 | ((length >> 14) as u8 & 0x7F),
        0x80 | ((length >> 7) as u8 & 0x7F),
        length as u8 & 0x7F,
    ];
    bytes.extend_from_slice(payload);
    bytes
}

fn esds(oti: u8, asc: &[u8], es_header: &[u8]) -> Vec<u8> {
    let mut config = vec![oti, 0x15];
    config.resize(13, 0);
    config.extend(descriptor_bytes(5, asc));
    let mut es = es_header.to_vec();
    es.extend(descriptor_bytes(4, &config));
    es.extend(descriptor_bytes(6, &[2]));
    let mut full_box = vec![0; 4];
    full_box.extend(descriptor_bytes(3, &es));
    atom(b"esds", &full_box)
}

fn sample(kind: &[u8; 4], config: &[u8]) -> Vec<u8> {
    let mut fields = vec![0; 28];
    fields[7] = 1; // data_reference_index
    fields[17] = 2; // channelcount
    fields[19] = 16; // samplesize
    fields[24..28].copy_from_slice(&(44_100u32 << 16).to_be_bytes());
    fields.extend_from_slice(config);
    atom(kind, &fields)
}

fn aac() -> Vec<u8> {
    sample(b"mp4a", &esds(0x40, &[0x12, 0x10], &[0, 1, 0])) // AAC-LC 44,1 kHz stéréo.
}

fn alac() -> Vec<u8> {
    let mut config = vec![0; 28];
    config[4..8].copy_from_slice(&4096u32.to_be_bytes());
    config[9] = 16;
    config[13] = 2;
    config[24..28].copy_from_slice(&44_100u32.to_be_bytes());
    sample(b"alac", &atom(b"alac", &config))
}

fn track(handler: &[u8; 4], entries: &[Vec<u8>]) -> Vec<u8> {
    let mut fields = vec![0; 8];
    fields[4..8].copy_from_slice(&(entries.len() as u32).to_be_bytes());
    for entry in entries {
        fields.extend_from_slice(entry);
    }
    let stbl = atom(b"stbl", &atom(b"stsd", &fields));
    let minf = atom(b"minf", &stbl);
    let mut handler_fields = vec![0; 24];
    handler_fields[8..12].copy_from_slice(handler);
    let mut mdia = atom(b"hdlr", &handler_fields);
    mdia.extend(minf);
    atom(b"trak", &atom(b"mdia", &mdia))
}

fn file(tracks: &[Vec<u8>]) -> Vec<u8> {
    let mut bytes = atom(b"ftyp", b"M4A \0\0\0\0");
    bytes.extend(atom(b"moov", &tracks.concat()));
    bytes
}

#[test]
fn identifies_aac_and_alac_from_audio_tracks_through_the_production_reader() {
    for (entry, codec) in [(aac(), AudioCodec::Aac), (alac(), AudioCodec::Alac)] {
        let bytes = file(&[track(b"soun", &[entry])]);
        let analysis = read_audio_analysis_from(Cursor::new(bytes)).unwrap();
        assert_eq!(
            analysis.format,
            AudioFormatResult::Detected(AudioFileFormat::Mpeg4)
        );
        assert_eq!(analysis.codec, codec);
    }
}

#[cfg(feature = "compare-symphonia")]
#[test]
fn agrees_with_native_symphonia_on_constructed_aac_and_alac_containers() {
    use symphonia::core::codecs::audio::well_known::{CODEC_ID_AAC, CODEC_ID_ALAC};
    use symphonia::core::formats::{TrackType, probe::Hint};
    use symphonia::core::io::MediaSourceStream;

    // Ajouter les tables et en-têtes requis par un lecteur de conteneur complet.
    // Un seul paquet témoin est référencé ; aucun des deux moteurs ne le décode.
    fn native_file(entry: &[u8]) -> Vec<u8> {
        fn table(kind: &[u8; 4], values: &[u32]) -> Vec<u8> {
            let mut data = vec![0; 4];
            for value in values {
                data.extend(value.to_be_bytes());
            }
            atom(kind, &data)
        }
        let mut mvhd = vec![0; 100];
        mvhd[12..16].copy_from_slice(&44_100u32.to_be_bytes());
        mvhd[16..20].copy_from_slice(&1024u32.to_be_bytes());
        mvhd[20..24].copy_from_slice(&0x10000u32.to_be_bytes());
        mvhd[24..26].copy_from_slice(&0x100u16.to_be_bytes());
        mvhd[96..100].copy_from_slice(&2u32.to_be_bytes());
        let mut tkhd = vec![0; 84];
        tkhd[3] = 3; // Piste activée, utilisée dans le film.
        tkhd[12..16].copy_from_slice(&1u32.to_be_bytes());
        tkhd[20..24].copy_from_slice(&1024u32.to_be_bytes());
        tkhd[36..38].copy_from_slice(&0x100u16.to_be_bytes());
        let mut mdhd = vec![0; 24];
        mdhd[12..16].copy_from_slice(&44_100u32.to_be_bytes());
        mdhd[16..20].copy_from_slice(&1024u32.to_be_bytes());
        let mut hdlr = vec![0; 25];
        hdlr[8..12].copy_from_slice(b"soun");
        let mut stsd = vec![0; 4];
        stsd.extend(1u32.to_be_bytes());
        stsd.extend_from_slice(entry);
        let mut stbl = atom(b"stsd", &stsd);
        stbl.extend(table(b"stts", &[1, 1, 1024]));
        stbl.extend(table(b"stsc", &[1, 1, 1, 1]));
        stbl.extend(table(b"stsz", &[1, 1]));
        stbl.extend(table(b"stco", &[1, 24])); // Après ftyp (16) et l'en-tête mdat (8).
        let mut dref = vec![0; 4];
        dref.extend(1u32.to_be_bytes());
        dref.extend(atom(b"url ", &[0, 0, 0, 1]));
        let mut minf = atom(b"smhd", &[0; 8]);
        minf.extend(atom(b"dinf", &atom(b"dref", &dref)));
        minf.extend(atom(b"stbl", &stbl));
        let mut mdia = atom(b"mdhd", &mdhd);
        mdia.extend(atom(b"hdlr", &hdlr));
        mdia.extend(atom(b"minf", &minf));
        let mut trak = atom(b"tkhd", &tkhd);
        trak.extend(atom(b"mdia", &mdia));
        let mut moov = atom(b"mvhd", &mvhd);
        moov.extend(atom(b"trak", &trak));
        let mut bytes = atom(b"ftyp", b"M4A \0\0\0\0");
        bytes.extend(atom(b"mdat", &[0]));
        bytes.extend(atom(b"moov", &moov));
        bytes
    }

    for (entry, expected, native_codec) in [
        (aac(), AudioCodec::Aac, CODEC_ID_AAC),
        (alac(), AudioCodec::Alac, CODEC_ID_ALAC),
    ] {
        let bytes = native_file(&entry);
        assert_eq!(
            read_audio_analysis_from(Cursor::new(&bytes)).unwrap().codec,
            expected
        );
        let stream = MediaSourceStream::new(Box::new(Cursor::new(bytes)), Default::default());
        let reader = symphonia::default::get_probe()
            .probe(&Hint::new(), stream, Default::default(), Default::default())
            .unwrap();
        let params = reader
            .default_track(TrackType::Audio)
            .unwrap()
            .codec_params
            .as_ref()
            .unwrap()
            .audio()
            .unwrap();
        assert_eq!(params.codec, native_codec);
    }
}

#[test]
fn ignores_video_tracks_even_if_they_contain_an_audio_signature() {
    let bytes = file(&[track(b"vide", &[aac()]), track(b"soun", &[alac()])]);
    assert_eq!(
        read_mpeg4_codec(&mut Cursor::new(bytes), 0).unwrap(),
        AudioCodec::Alac
    );
    let bytes = file(&[track(b"vide", &[aac()])]);
    assert_eq!(
        read_mpeg4_codec(&mut Cursor::new(bytes), 0).unwrap(),
        AudioCodec::Unknown
    );
}

#[test]
fn does_not_infer_aac_from_the_brand_or_from_an_unconfigured_mp4a_entry() {
    for bytes in [
        atom(b"ftyp", b"M4A \0\0\0\0"),
        file(&[track(b"soun", &[sample(b"mp4a", &[])])]),
    ] {
        assert_eq!(
            read_mpeg4_codec(&mut Cursor::new(bytes), 0).unwrap(),
            AudioCodec::Unknown
        );
    }
    let other_audio = sample(b"mp4a", &esds(0x6B, &[], &[0, 1, 0]));
    assert_eq!(
        read_mpeg4_codec(&mut Cursor::new(file(&[track(b"soun", &[other_audio])])), 0).unwrap(),
        AudioCodec::Unknown
    );
}

#[test]
fn rejects_non_aac_mpeg4_objects_and_recognizes_aac_profiles() {
    for (asc, codec) in [
        ([0x12, 0x10], AudioCodec::Aac),     // AAC LC.
        ([0x2B, 0x92], AudioCodec::Aac),     // SBR (HE-AAC), seul le type est identifié.
        ([0xEB, 0x92], AudioCodec::Aac),     // PS (HE-AAC v2).
        ([0xF8, 0xE0], AudioCodec::Aac),     // Type étendu 39 : AAC ELD.
        ([0x40, 0], AudioCodec::Unknown),    // Type 8 : CELP.
        ([0xF8, 0x80], AudioCodec::Unknown), // Type étendu 36 : ALS.
        ([0, 0], AudioCodec::Unknown),
    ] {
        let config = esds(0x40, &asc, &[0, 1, 0]);
        assert_eq!(codec_from_esds(&config[8..]).unwrap(), codec);
    }
    for oti in 0x66..=0x68 {
        let config = esds(oti, &[], &[0, 1, 0]);
        assert_eq!(codec_from_esds(&config[8..]).unwrap(), AudioCodec::Aac);
    }
}

#[test]
fn parses_optional_es_fields_and_quicktime_wave_configuration() {
    let config = esds(
        0x40,
        &[0x12, 0x10],
        &[0, 1, 0xE0, 0, 2, 3, b'u', b'r', b'l', 0, 3],
    );
    let entry = sample(b"mp4a", &atom(b"wave", &config));
    assert_eq!(
        read_mpeg4_codec(&mut Cursor::new(file(&[track(b"soun", &[entry])])), 0).unwrap(),
        AudioCodec::Aac
    );
}

#[test]
fn refuses_to_choose_between_conflicting_sample_descriptions() {
    let bytes = file(&[track(b"soun", &[aac(), alac()])]);
    assert_eq!(
        read_mpeg4_codec(&mut Cursor::new(bytes), 0).unwrap(),
        AudioCodec::Unknown
    );
}

#[test]
fn accepts_extended_sizes_and_boxes_extending_to_the_parent_end() {
    let tracks = track(b"soun", &[aac()]);
    let mut bytes = atom(b"ftyp", b"M4A \0\0\0\0");
    bytes.extend_from_slice(&1u32.to_be_bytes());
    bytes.extend_from_slice(b"moov");
    bytes.extend_from_slice(&(16 + tracks.len() as u64).to_be_bytes());
    bytes.extend_from_slice(&tracks);
    assert_eq!(
        read_mpeg4_codec(&mut Cursor::new(&bytes), 0).unwrap(),
        AudioCodec::Aac
    );
    let mut bytes = file(&[tracks]);
    bytes[16..20].copy_from_slice(&0u32.to_be_bytes());
    assert_eq!(
        read_mpeg4_codec(&mut Cursor::new(bytes), 0).unwrap(),
        AudioCodec::Aac
    );
}

#[test]
fn handles_an_id3_prefix_and_a_source_starting_at_a_nonzero_position() {
    let mut bytes = b"prefixID3\x03\0\0\0\0\0\x04tags".to_vec();
    bytes.extend(file(&[track(b"soun", &[aac()])]));
    let mut source = Cursor::new(bytes);
    source.set_position(6);
    assert_eq!(
        read_audio_analysis_from(source).unwrap().codec,
        AudioCodec::Aac
    );
}

#[test]
fn rejects_box_sizes_outside_the_file_or_their_parent() {
    for bytes in [
        b"\0\0\0\x07moov".to_vec(),
        b"\0\0\0\x20moov".to_vec(),
        b"\0\0\0\x01moov\xFF\xFF\xFF\xFF\xFF\xFF\xFF\xFF".to_vec(),
        atom(b"moov", b"\0\0\0\x20trak"),
        atom(b"moov", &[0; 7]),
    ] {
        assert_eq!(
            read_mpeg4_codec(&mut Cursor::new(bytes), 0)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
}

#[test]
fn rejects_descriptor_lengths_that_exceed_their_declared_payload() {
    for bytes in [
        &b"\0\0\0\0\x03\x80\x80\x80\x80"[..],
        &b"\0\0\0\0\x03\x20\0\x01\0"[..],
        &b"\0\0\0\0\x03\x03\0\x01\xE0"[..],
    ] {
        assert_eq!(
            codec_from_esds(bytes).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
    let config = esds(0x40, &[0x12], &[0, 1, 0]);
    assert_eq!(
        codec_from_esds(&config[8..]).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    // Une longueur courte est aussi autorisée par le format des descripteurs.
    assert_eq!(
        descriptor(&[5, 2, 0x12, 0x10]).unwrap(),
        (5, &[0x12, 0x10][..], &[][..])
    );
}

struct ObservedSource {
    inner: Cursor<Vec<u8>>,
    read: usize,
    forbidden: std::ops::Range<u64>,
}

impl Read for ObservedSource {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let start = self.inner.position();
        let end = start + buffer.len() as u64;
        assert!(
            end <= self.forbidden.start || start >= self.forbidden.end,
            "Lecture du contenu mdat"
        );
        let count = self.inner.read(buffer)?;
        self.read += count;
        Ok(count)
    }
}

impl Seek for ObservedSource {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.inner.seek(position)
    }
}

#[test]
fn finds_moov_after_large_media_data_without_reading_audio_or_cover_payloads() {
    let mut bytes = atom(b"ftyp", b"M4A \0\0\0\0");
    bytes.extend(atom(b"mdat", &vec![0; 2_000_000]));
    let mut metadata = atom(b"udta", &vec![0; 100_000]);
    metadata.extend(track(b"soun", &[aac()]));
    bytes.extend(atom(b"moov", &metadata));
    let mut source = ObservedSource {
        inner: Cursor::new(bytes),
        read: 0,
        forbidden: 24..2_000_024,
    };
    assert_eq!(
        read_audio_analysis_from(&mut source).unwrap().codec,
        AudioCodec::Aac
    );
    assert!(source.read < 1024);
}

#[test]
fn stops_at_the_metadata_read_budget_and_at_the_configuration_size_limit() {
    let mut bytes = Vec::new();
    for _ in 0..9000 {
        bytes.extend(atom(b"free", &[]));
    }
    bytes.extend(atom(b"moov", &track(b"soun", &[aac()])));
    let mut source = ObservedSource {
        inner: Cursor::new(bytes),
        read: 0,
        forbidden: u64::MAX..u64::MAX,
    };
    assert_eq!(
        read_mpeg4_codec(&mut source, 0).unwrap(),
        AudioCodec::Unknown
    );
    assert_eq!(source.read, MAX_READ);
    let entry = sample(b"mp4a", &atom(b"esds", &vec![0; MAX_CONFIG + 1]));
    assert_eq!(
        read_mpeg4_codec(&mut Cursor::new(file(&[track(b"soun", &[entry])])), 0).unwrap(),
        AudioCodec::Unknown
    );
}
