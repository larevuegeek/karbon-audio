use super::*;
use crate::analyser::read_audio_analysis_from;
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use std::io::Cursor;

fn chunk(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut bytes = kind.to_vec();
    bytes.extend((payload.len() as u32).to_le_bytes());
    bytes.extend_from_slice(payload);
    if payload.len() % 2 != 0 {
        bytes.push(0);
    }
    bytes
}

fn format(tag: u16, bits: u16, channels: u16) -> Vec<u8> {
    let align = channels * (bits / 8);
    let mut bytes = tag.to_le_bytes().to_vec();
    bytes.extend(channels.to_le_bytes());
    bytes.extend(48_000u32.to_le_bytes());
    bytes.extend((48_000u32 * u32::from(align)).to_le_bytes());
    bytes.extend(align.to_le_bytes());
    bytes.extend(bits.to_le_bytes());
    bytes
}

fn extensible(tag: u32, bits: u16, valid_bits: u16) -> Vec<u8> {
    let mut bytes = format(0xFFFE, bits, 2);
    bytes.extend(22u16.to_le_bytes());
    bytes.extend(valid_bits.to_le_bytes());
    bytes.extend(3u32.to_le_bytes()); // Avant gauche et droite.
    bytes.extend(tag.to_le_bytes());
    bytes.extend([0, 0, 0x10, 0, 0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71]);
    bytes
}

fn file(chunks: &[Vec<u8>]) -> Vec<u8> {
    let mut contents = b"WAVE".to_vec();
    contents.extend(chunks.concat());
    chunk(b"RIFF", &contents)
}

#[test]
fn identifies_integer_float_and_extensible_pcm_through_the_production_reader() {
    for fmt in [
        format(1, 8, 1),
        format(1, 16, 2),
        format(1, 24, 6),
        format(3, 32, 2),
        format(3, 64, 2),
        extensible(1, 24, 20),
        extensible(3, 32, 32),
    ] {
        let bytes = file(&[chunk(b"fmt ", &fmt), chunk(b"data", &[0; 24])]);
        let analysis = read_audio_analysis_from(Cursor::new(bytes)).unwrap();
        assert_eq!(
            analysis.format,
            AudioFormatResult::Detected(AudioFileFormat::Wave)
        );
        assert_eq!(analysis.codec, AudioCodec::Pcm);
    }
}

#[cfg(feature = "compare-symphonia")]
#[test]
fn agrees_with_native_symphonia_on_integer_float_and_extensible_pcm() {
    use symphonia::core::codecs::audio::well_known::{
        CODEC_ID_PCM_F64BE_PLANAR, CODEC_ID_PCM_S32LE,
    };
    use symphonia::core::formats::{TrackType, probe::Hint};
    use symphonia::core::io::MediaSourceStream;
    for fmt in [
        format(1, 8, 1),
        format(1, 16, 2),
        format(1, 24, 6),
        format(3, 32, 2),
        format(3, 64, 2),
        extensible(1, 24, 20),
        extensible(3, 32, 32),
    ] {
        let bytes = file(&[chunk(b"fmt ", &fmt), chunk(b"data", &[0; 24])]);
        assert_eq!(
            read_audio_analysis_from(Cursor::new(&bytes)).unwrap().codec,
            AudioCodec::Pcm
        );
        let stream = MediaSourceStream::new(Box::new(Cursor::new(bytes)), Default::default());
        let reader = symphonia::default::get_probe()
            .probe(&Hint::new(), stream, Default::default(), Default::default())
            .unwrap();
        let codec = reader
            .default_track(TrackType::Audio)
            .unwrap()
            .codec_params
            .as_ref()
            .unwrap()
            .audio()
            .unwrap()
            .codec;
        assert!((CODEC_ID_PCM_S32LE..=CODEC_ID_PCM_F64BE_PLANAR).contains(&codec));
    }
}

#[test]
fn does_not_infer_pcm_from_wave_or_from_only_the_first_bytes_of_a_guid() {
    let mut wrong_guid = extensible(1, 24, 24);
    wrong_guid[39] ^= 1;
    for fmt in [format(0x55, 16, 2), extensible(0x10001, 24, 24), wrong_guid] {
        assert_eq!(
            read_audio_analysis_from(Cursor::new(file(&[chunk(b"fmt ", &fmt)])))
                .unwrap()
                .codec,
            AudioCodec::Unknown
        );
    }
    assert_eq!(
        read_audio_analysis_from(Cursor::new(file(&[chunk(b"data", &[0; 4])])))
            .unwrap()
            .codec,
        AudioCodec::Unknown
    );
}

#[test]
fn skips_odd_chunks_and_finds_fmt_even_after_data() {
    let bytes = file(&[
        chunk(b"JUNK", &[1; 3]),
        chunk(b"data", &[0; 24]),
        chunk(b"fmt ", &format(1, 16, 2)),
    ]);
    assert_eq!(
        read_audio_analysis_from(Cursor::new(bytes)).unwrap().codec,
        AudioCodec::Pcm
    );
}

#[test]
fn respects_riff_end_instead_of_reading_a_fmt_appended_outside_the_container() {
    let mut bytes = file(&[chunk(b"data", &[])]);
    bytes.extend(chunk(b"fmt ", &format(1, 16, 2)));
    assert_eq!(
        read_audio_analysis_from(Cursor::new(bytes)).unwrap().codec,
        AudioCodec::Unknown
    );
}

#[test]
fn rejects_truncated_chunks_extensions_and_inconsistent_pcm_parameters() {
    let mut bad_align = format(1, 16, 2);
    bad_align[12..14].copy_from_slice(&1u16.to_le_bytes());
    let mut bad_extension = extensible(1, 24, 24);
    bad_extension[16..18].copy_from_slice(&23u16.to_le_bytes());
    for fmt in [
        vec![0; 15],
        format(0xFFFE, 16, 2),
        bad_extension,
        extensible(1, 24, 25),
        bad_align,
        format(1, 0, 2),
        format(1, 16, 0),
    ] {
        assert_eq!(
            read_audio_analysis_from(Cursor::new(file(&[chunk(b"fmt ", &fmt)])))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
    let bytes = file(&[b"JUNK\x20\0\0\0".to_vec()]);
    assert_eq!(
        read_audio_analysis_from(Cursor::new(bytes))
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    let mut bytes = file(&[chunk(b"fmt ", &format(1, 16, 2))]);
    bytes.pop();
    assert_eq!(
        read_audio_analysis_from(Cursor::new(bytes))
            .unwrap_err()
            .kind(),
        io::ErrorKind::UnexpectedEof
    );
}

#[test]
fn handles_a_nonzero_source_position_and_an_initial_id3_tag() {
    let mut bytes = b"prefixID3\x03\0\0\0\0\0\x04tags".to_vec();
    bytes.extend(file(&[chunk(b"fmt ", &format(1, 24, 2))]));
    let mut source = Cursor::new(bytes);
    source.set_position(6);
    assert_eq!(
        read_audio_analysis_from(source).unwrap().codec,
        AudioCodec::Pcm
    );
}

struct ObservedSource {
    inner: Cursor<Vec<u8>>,
    forbidden: std::ops::Range<u64>,
    read: usize,
}

impl Read for ObservedSource {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let start = self.inner.position();
        let end = start + bytes.len() as u64;
        assert!(
            end <= self.forbidden.start || start >= self.forbidden.end,
            "Lecture du contenu data"
        );
        let count = self.inner.read(bytes)?;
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
fn skips_large_audio_data_without_loading_it_and_stops_at_the_chunk_budget() {
    let bytes = file(&[
        chunk(b"data", &vec![0; 2_000_000]),
        chunk(b"fmt ", &format(1, 16, 2)),
    ]);
    let mut source = ObservedSource {
        inner: Cursor::new(bytes),
        forbidden: 20..2_000_020,
        read: 0,
    };
    assert_eq!(
        read_audio_analysis_from(&mut source).unwrap().codec,
        AudioCodec::Pcm
    );
    assert_eq!(source.read, 48); // En-tête initial 16 + deux en-têtes de chunk + fmt 16.
    let mut chunks = vec![chunk(b"JUNK", &[]); MAX_CHUNKS];
    chunks.push(chunk(b"fmt ", &format(1, 16, 2)));
    let mut source = ObservedSource {
        inner: Cursor::new(file(&chunks)),
        forbidden: u64::MAX..u64::MAX,
        read: 0,
    };
    assert_eq!(
        read_audio_analysis_from(&mut source).unwrap().codec,
        AudioCodec::Unknown
    );
    assert_eq!(source.read, 16 + MAX_CHUNKS * 8);
}

#[test]
fn reads_only_the_start_of_16_bit_stereo_pcm_data_when_looking_for_dts() {
    // PCM 16 bits stéréo : 4 Kio du chunk data suffisent à écarter un DTS-CD.
    let mut fmt = format(1, 16, 2);
    fmt[4..8].copy_from_slice(&44_100u32.to_le_bytes());
    fmt[8..12].copy_from_slice(&176_400u32.to_le_bytes());
    let bytes = file(&[chunk(b"fmt ", &fmt), chunk(b"data", &vec![0; 2_000_000])]);
    let mut source = ObservedSource {
        inner: Cursor::new(bytes),
        forbidden: 4_200..u64::MAX,
        read: 0,
    };
    assert_eq!(
        read_audio_analysis_from(&mut source).unwrap().codec,
        AudioCodec::Pcm
    );
    assert!(source.read <= 16 + 8 + 16 + 8 + 4096 + 24);
    // 24 bits ou mono : données jamais lues.
    for fmt in [format(1, 24, 2), format(1, 16, 1)] {
        let bytes = file(&[chunk(b"fmt ", &fmt), chunk(b"data", &vec![0; 100_000])]);
        let mut source = ObservedSource {
            inner: Cursor::new(bytes),
            forbidden: 44..u64::MAX,
            read: 0,
        };
        assert_eq!(
            read_audio_analysis_from(&mut source).unwrap().codec,
            AudioCodec::Pcm
        );
    }
}

#[test]
fn tolerates_a_wrong_byte_rate_a_20_bit_container_and_a_truncated_file() {
    let mut bad_rate = format(1, 16, 2);
    bad_rate[8..12].copy_from_slice(&0u32.to_le_bytes());
    let mut twenty_bits = format(1, 24, 2);
    twenty_bits[14..16].copy_from_slice(&20u16.to_le_bytes());
    for fmt in [bad_rate, twenty_bits] {
        let bytes = file(&[chunk(b"fmt ", &fmt), chunk(b"data", &[0; 12])]);
        assert_eq!(read_audio_analysis_from(Cursor::new(bytes)).unwrap().codec, AudioCodec::Pcm);
    }
    // Copie interrompue : RIFF et data annoncent plus que le fichier ne contient.
    let mut bytes = file(&[chunk(b"fmt ", &format(1, 16, 2)), chunk(b"data", &[0; 400])]);
    bytes.truncate(bytes.len() - 150);
    assert_eq!(read_audio_analysis_from(Cursor::new(bytes)).unwrap().codec, AudioCodec::Pcm);
}

#[test]
fn recognises_microsoft_and_ima_adpcm() {
    for tag in [2u16, 0x11] {
        let mut fmt = format(tag, 4, 2);
        fmt[12..14].copy_from_slice(&2048u16.to_le_bytes());
        let bytes = file(&[chunk(b"fmt ", &fmt), chunk(b"data", &[0; 2048])]);
        assert_eq!(read_audio_analysis_from(Cursor::new(bytes)).unwrap().codec, AudioCodec::Adpcm);
    }
}

/// Tailles jamais écrites (enregistrement au fil de l'eau) : 0 partout, tout le son est lu.
#[test]
fn a_streamed_wave_with_empty_sizes_is_recognized_and_whole() {
    use crate::source::format::wave::read_wave_layout;
    let mut bytes = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0\x44\xac\0\0\x10\xb1\x02\0\x04\0\x10\0data\0\0\0\0".to_vec();
    let detected = crate::source::format::wave::detect_wave_format(&bytes);
    assert!(matches!(detected, crate::source::format::AudioFormatResult::Detected(_)));
    bytes.resize(44 + 400, 1);
    assert_eq!(read_wave_layout(&mut std::io::Cursor::new(bytes)).unwrap().data_len, 400);
}
