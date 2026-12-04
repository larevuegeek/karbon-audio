use super::*;
use crate::decoder::{AudioPlanes, SampleFormat};
use std::io::Cursor;
use std::path::PathBuf;

/// Flux simulé : lectures d'au plus 1000 octets, retour possible sur ce qui a déjà été lu,
/// ni saut au-delà ni fin connue (comme une radio).
struct Radio {
    data: Vec<u8>,
    position: u64,
    received: u64,
}

impl Radio {
    fn new(data: Vec<u8>) -> Self {
        Self { data, position: 0, received: 0 }
    }
}

impl Read for Radio {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let from = self.position as usize;
        let count = buf.len().min(self.data.len().saturating_sub(from)).min(1000);
        buf[..count].copy_from_slice(&self.data[from..from + count]);
        self.position += count as u64;
        self.received = self.received.max(self.position);
        Ok(count)
    }
}

impl Seek for Radio {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(target) => Some(target),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(_) => None,
        }
        .filter(|&target| target <= self.received)
        .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "flux en direct"))?;
        self.position = target;
        Ok(target)
    }
}

/// Échantillons entrelacés, normalisés.
fn samples(decoder: &mut dyn AudioDecoder) -> Vec<f64> {
    let mut out = Vec::new();
    while let Some(block) = decoder.next_block().unwrap() {
        let channels = usize::from(block.spec.channels);
        for frame in 0..block.frames {
            for channel in 0..channels {
                out.push(match block.planes {
                    AudioPlanes::Int(planes) => {
                        let bits = if let SampleFormat::Int { bits } = block.spec.format { bits } else { 32 };
                        f64::from(planes[channel][frame]) / (1u64 << (bits - 1)) as f64
                    }
                    AudioPlanes::Float(planes) => f64::from(planes[channel][frame]),
                    AudioPlanes::Dsd(_) => unreachable!(),
                });
            }
        }
    }
    out
}

fn live(data: Vec<u8>, format: Option<InputFormat>) -> io::Result<Box<dyn AudioDecoder>> {
    open_stream_decoder(StreamInput { reader: Box::new(Radio::new(data)), kind: StreamKind::Live, format }, DecoderOptions::default())
}

fn from_file(data: &[u8]) -> Box<dyn AudioDecoder> {
    open_audio_decoder_from(Box::new(Cursor::new(data.to_vec())), DecoderOptions::default()).unwrap()
}

/// Le flux donne exactement les échantillons du fichier, avec ou sans format annoncé.
fn check_same_as_file(data: &[u8], format: InputFormat) {
    let reference = samples(from_file(data).as_mut());
    assert!(!reference.is_empty());
    for hint in [Some(format), None] {
        let mut decoder = live(data.to_vec(), hint).unwrap();
        assert_eq!(decoder.total_frames(), None, "{format:?} : pas de durée en direct");
        assert_eq!(samples(decoder.as_mut()), reference, "{format:?}, indication {hint:?}");
    }
}

fn corpus(name: &str) -> Option<Vec<u8>> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/audio-corpus/files");
    std::fs::read(root.join(name)).ok()
}

/// WAV stéréo 16 bits, 3 s à 44,1 kHz.
fn wav() -> Vec<u8> {
    let frames = 3 * 44_100;
    let mut planes = [Vec::with_capacity(frames), Vec::with_capacity(frames)];
    for index in 0..frames {
        let t = index as f64 / 44_100.0;
        planes[0].push(((t * 440.0 * std::f64::consts::TAU).sin() * 12_000.0) as i32);
        planes[1].push(((t * 660.0 * std::f64::consts::TAU).sin() * 9_000.0) as i32);
    }
    let mut data = Vec::new();
    crate::encoder::write_wav_int(&[&planes[0], &planes[1]], 16, &mut data);
    let mut file = crate::encoder::wav_header(44_100, 2, crate::encoder::WavSampleFormat::Int { bits: 16 }, Some(data.len() as u64));
    file.extend(data);
    file
}

#[cfg(feature = "transcode")]
fn transcoded(container: crate::transcoder::TranscodeContainer) -> Vec<u8> {
    use crate::transcoder::{TranscodeOptions, Transcoder};
    let mut output = Vec::new();
    Transcoder::new(from_file(&wav()), TranscodeOptions::new(container)).unwrap().read_to_end(&mut output).unwrap();
    output
}

#[cfg(feature = "transcode")]
#[test]
fn flac_and_adts_streams_decode_like_their_files() {
    use crate::transcoder::TranscodeContainer;
    check_same_as_file(&transcoded(TranscodeContainer::Flac), InputFormat::Flac);
    check_same_as_file(&transcoded(TranscodeContainer::Aac), InputFormat::Aac);
}

#[test]
fn mp3_and_ogg_streams_decode_like_their_files() {
    for (name, format) in [
        ("taglib/tests/data/bladeenc.mp3", InputFormat::Mp3),
        ("mutagen/tests/data/multipagecomment.ogg", InputFormat::Ogg),
        ("mutagen/tests/data/example.opus", InputFormat::Ogg),
        ("flac/subset/50 - Extremely large PICTURE.flac", InputFormat::Flac),
    ] {
        let Some(data) = corpus(name) else { continue };
        check_same_as_file(&data, format);
    }
}

#[cfg(feature = "transcode")]
#[test]
fn a_stream_joined_midway_finds_the_next_frame() {
    use crate::transcoder::TranscodeContainer;
    let adts = transcoded(TranscodeContainer::Aac);
    let whole = samples(from_file(&adts).as_mut()).len();
    let mut decoder = live(adts[7001..].to_vec(), Some(InputFormat::Aac)).unwrap();
    assert_eq!(decoder.spec().sample_rate, 44_100);
    let rest = samples(decoder.as_mut()).len();
    assert!(rest > whole / 2 && rest < whole, "{rest} sur {whole}");
    if let Some(mp3) = corpus("taglib/tests/data/bladeenc.mp3") {
        let whole = samples(from_file(&mp3).as_mut()).len();
        let rest = samples(live(mp3[5003..].to_vec(), Some(InputFormat::Mp3)).unwrap().as_mut()).len();
        assert!(rest > whole / 2 && rest < whole, "{rest} sur {whole}");
    }
}

#[test]
fn a_live_stream_refuses_to_seek() {
    let wav = wav();
    let mut decoder = open_stream_decoder(
        StreamInput { reader: Box::new(Cursor::new(wav)), kind: StreamKind::Live, format: None },
        DecoderOptions::default(),
    )
    .unwrap();
    assert_eq!(decoder.total_frames(), None);
    assert_eq!(decoder.seek(1000).unwrap_err().kind(), io::ErrorKind::Unsupported);
}

#[test]
fn a_progressive_file_keeps_its_length_and_seeks() {
    let wav = wav();
    let len = wav.len() as u64;
    let reference = samples(from_file(&wav).as_mut());
    let mut decoder = open_stream_decoder(
        StreamInput { reader: Box::new(Cursor::new(wav)), kind: StreamKind::Progressive { len: Some(len) }, format: None },
        DecoderOptions::default(),
    )
    .unwrap();
    assert_eq!(decoder.total_frames(), Some(3 * 44_100));
    decoder.seek(44_100).unwrap();
    assert_eq!(samples(decoder.as_mut()), reference[2 * 44_100..]);
}

#[test]
fn mime_types_name_the_stream_format() {
    assert_eq!(InputFormat::from_mime("audio/mpeg"), Some(InputFormat::Mp3));
    assert_eq!(InputFormat::from_mime("audio/aacp; charset=x"), Some(InputFormat::Aac));
    assert_eq!(InputFormat::from_mime("application/ogg"), Some(InputFormat::Ogg));
    assert_eq!(InputFormat::from_mime("audio/x-flac"), Some(InputFormat::Flac));
    assert_eq!(InputFormat::from_mime("text/html"), None);
}
