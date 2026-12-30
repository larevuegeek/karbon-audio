use super::*;
use crate::source::format::matroska::matroska_test_file::{audio_track, element, uint};

fn track(codec: &str, private: &[u8], rate: f64, channels: u64, bits: u64, extra: &[Vec<u8>]) -> io::Result<MatroskaTrack> {
    read_audio_track(&audio_track(codec, private, rate, channels, bits, extra))
}

#[test]
fn maps_codec_identifiers_to_probe_codecs() {
    for (id, codec) in [
        ("A_OPUS", AudioCodec::Opus),
        ("A_AAC/MPEG4/LC/SBR", AudioCodec::Aac),
        ("A_AC3/BSID9", AudioCodec::Ac3),
        ("A_EAC3", AudioCodec::Eac3),
        ("A_DTS/LOSSLESS", AudioCodec::Dts),
        ("A_MPEG/L3", AudioCodec::Mp3),
        ("A_PCM/INT/BIG", AudioCodec::Pcm),
        ("A_WAVPACK4", AudioCodec::WavPack),
        ("A_TTA1", AudioCodec::Tta),
        ("A_TRUEHD", AudioCodec::TrueHd),
        ("A_MLP", AudioCodec::Mlp),
        ("A_MS/ACM", AudioCodec::Unknown),
    ] {
        let mut probe = MatroskaTrack {
            number: 1,
            codec_id: id.to_string(),
            codec: MatroskaCodec::Other,
            sample_rate: 48_000,
            channels: 2,
            codec_delay: 0,
            seek_pre_roll: 0,
            header_strip: None,
        };
        assert_eq!(probe.audio_codec(), codec, "{id}");
        probe.codec_id.clear();
    }
}

#[test]
fn rebuilds_the_audio_specific_config_of_legacy_aac_identifiers() {
    let lc = track("A_AAC/MPEG4/LC", &[], 44_100.0, 2, 0, &[]).unwrap();
    assert_eq!(lc.codec, MatroskaCodec::Aac { audio_specific_config: vec![0x12, 0x10] });
    // SBR : type 5, cœur à 24 kHz (indice 6), stéréo, sortie à 48 kHz (indice 3), cœur LC.
    let audio = [
        element(0xB5, &24_000f64.to_be_bytes()),
        element(0x78B5, &48_000f64.to_be_bytes()),
        uint(0x9F, 2),
    ]
    .concat();
    let entry = [uint(0xD7, 1), uint(0x83, 2), element(0x86, b"A_AAC/MPEG4/LC/SBR"), element(0xE1, &audio)].concat();
    let sbr = read_audio_track(&element(0xAE, &entry)).unwrap();
    assert_eq!(sbr.sample_rate, 48_000);
    assert_eq!(sbr.codec, MatroskaCodec::Aac { audio_specific_config: vec![0x2B, 0x11, 0x88, 0x00] });
}

#[test]
fn splits_the_xiph_laced_vorbis_headers() {
    let mut private = vec![2, 3, 2];
    private.extend([1, 1, 1, 2, 2, 3, 3, 3, 3]);
    let vorbis = track("A_VORBIS", &private, 44_100.0, 2, 0, &[]).unwrap();
    assert_eq!(vorbis.codec, MatroskaCodec::Vorbis { identification: vec![1, 1, 1], setup: vec![3, 3, 3, 3] });
    assert!(track("A_VORBIS", &[2, 50], 44_100.0, 2, 0, &[]).is_err());
}

#[test]
fn reads_pcm_encodings_like_ffmpeg() {
    let big = track("A_PCM/INT/BIG", &[], 44_100.0, 2, 24, &[]).unwrap();
    assert_eq!(big.codec, MatroskaCodec::Pcm { encoding: PcmEncoding::Int { bytes: 3, little_endian: false, unsigned: false } });
    let byte = track("A_PCM/INT/LIT", &[], 8_000.0, 1, 8, &[]).unwrap();
    assert_eq!(byte.codec, MatroskaCodec::Pcm { encoding: PcmEncoding::Int { bytes: 1, little_endian: true, unsigned: true } });
    let float = track("A_PCM/FLOAT/IEEE", &[], 96_000.0, 2, 64, &[]).unwrap();
    assert_eq!(float.codec, MatroskaCodec::Pcm { encoding: PcmEncoding::Float { bytes: 8, little_endian: true } });
}

#[test]
fn prefers_a_decodable_audio_track_and_refuses_encrypted_ones() {
    let video = element(0xAE, &[uint(0xD7, 1), uint(0x83, 1), element(0x86, b"V_VP9")].concat());
    let acm = audio_track("A_MS/ACM", &[], 48_000.0, 6, 0, &[]);
    let mut flac_private = b"fLaC".to_vec();
    flac_private.extend([0x80, 0, 0, 34]);
    flac_private.extend([0; 34]);
    let flac = audio_track("A_FLAC", &flac_private, 48_000.0, 2, 16, &[]);
    let chosen = read_audio_track(&[video, acm, flac].concat()).unwrap();
    assert_eq!(chosen.codec, MatroskaCodec::Flac { stream_info: vec![0; 34] });

    let encryption = element(0x6D80, &element(0x6240, &uint(0x5033, 1)));
    let error = track("A_OPUS", b"OpusHead", 48_000.0, 2, 0, &[encryption]).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
}
