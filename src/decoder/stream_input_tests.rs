use super::*;
use crate::decoder::{AudioPlanes, SampleFormat, open_audio_decoder_from};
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

const VORBIS_STEREO: &[u8] = include_bytes!("ogg/ogg_fixture_vorbis_stereo.ogg");
const VORBIS_51: &[u8] = include_bytes!("ogg/ogg_fixture_vorbis_51.ogg");

#[test]
fn a_chained_ogg_radio_plays_every_link_while_the_format_holds() {
    let reference = samples(from_file(VORBIS_STEREO).as_mut());
    let mut chained = VORBIS_STEREO.to_vec();
    chained.extend_from_slice(VORBIS_STEREO);
    chained.extend_from_slice(VORBIS_STEREO);
    let mut decoder = live(chained.clone(), Some(InputFormat::Ogg)).unwrap();
    assert_eq!(samples(decoder.as_mut()), reference.repeat(3));

    // Fichier en téléchargement : un seul maillon, comme le fichier complet.
    let progressive = StreamInput { reader: Box::new(Radio::new(chained)), kind: StreamKind::Progressive { len: None }, format: None };
    let mut decoder = open_stream_decoder(progressive, DecoderOptions::default()).unwrap();
    assert_eq!(samples(decoder.as_mut()), reference);

    // Changement de format (stéréo puis 5.1) : le flux s'arrête au premier maillon.
    let mut mixed = VORBIS_STEREO.to_vec();
    mixed.extend_from_slice(VORBIS_51);
    assert_eq!(samples(live(mixed, None).unwrap().as_mut()), reference);
}

/// Téléchargement en cours : seuls les `available` premiers octets sont reçus ; lire ou
/// sauter plus loin échoue (en vrai, attendrait la suite du téléchargement).
struct Download {
    data: Vec<u8>,
    available: usize,
    position: usize,
}

impl Read for Download {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.position >= self.available {
            return Err(io::Error::other("pas encore reçu"));
        }
        let count = buf.len().min(self.available - self.position).min(1000);
        buf[..count].copy_from_slice(&self.data[self.position..self.position + count]);
        self.position += count;
        Ok(count)
    }
}

impl Seek for Download {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let SeekFrom::Start(target) = to else {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "longueur inconnue"));
        };
        if target as usize > self.available {
            return Err(io::Error::other("pas encore reçu"));
        }
        self.position = target as usize;
        Ok(target)
    }
}

/// Déplacement au milieu du fichier : mêmes échantillons que le fichier complet, sans
/// chercher la fin du téléchargement.
fn check_seek_in_download(data: &[u8], format: InputFormat) {
    let mut file = from_file(data);
    let target = file.total_frames().unwrap() / 2;
    file.seek(target).unwrap();
    let reference = samples(file.as_mut());
    let download = Download { data: data.to_vec(), available: data.len(), position: 0 };
    let input = StreamInput { reader: Box::new(download), kind: StreamKind::Progressive { len: None }, format: Some(format) };
    let mut decoder = open_stream_decoder(input, DecoderOptions::default()).unwrap();
    decoder.seek(target).unwrap_or_else(|error| panic!("{format:?} : {error}"));
    let channels = usize::from(decoder.spec().channels);
    let mut out = Vec::new();
    while out.len() < 4_000 {
        let block = decoder.next_block().unwrap().unwrap();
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
    assert_eq!(out, reference[..out.len()], "{format:?}");
}

#[test]
fn a_download_of_unknown_length_seeks_within_what_has_arrived() {
    check_seek_in_download(VORBIS_STEREO, InputFormat::Ogg);
    #[cfg(feature = "transcode")]
    check_seek_in_download(&transcoded(crate::transcoder::TranscodeContainer::Flac), InputFormat::Flac);
}

/// Fixture Vorbis stéréo titré `title`.
fn titled_vorbis(title: &str) -> Vec<u8> {
    use crate::tags::{TagKey, Tags, WriteOptions, write_tags};
    let path = std::env::temp_dir().join(format!("karbon-stream-tags-{}-{title}.ogg", std::process::id()));
    std::fs::write(&path, VORBIS_STEREO).unwrap();
    let mut tags = Tags::default();
    tags.set(TagKey::Title, title);
    write_tags(&path, &tags, &WriteOptions::default()).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    let _ = std::fs::remove_file(&path);
    bytes
}

/// Titres rendus par `take_stream_tags`, avec la position du bloc qu'ils accompagnent.
fn announced_titles(decoder: &mut dyn AudioDecoder) -> Vec<(u64, Option<String>)> {
    let mut seen = Vec::new();
    let mut position = 0u64;
    while let Some(block) = decoder.next_block().unwrap() {
        let frames = block.frames as u64;
        if let Some(tags) = decoder.take_stream_tags() {
            seen.push((position, tags.get(&crate::tags::TagKey::Title).map(str::to_string)));
        }
        position += frames;
    }
    seen
}

#[test]
fn a_chained_ogg_radio_gives_the_tags_of_each_link_with_its_first_block() {
    let (one, two) = (titled_vorbis("Un"), titled_vorbis("Deux"));
    let frames = from_file(&one).total_frames().unwrap();
    let mut chained = one.clone();
    chained.extend_from_slice(&two);
    let mut decoder = live(chained.clone(), Some(InputFormat::Ogg)).unwrap();
    assert_eq!(announced_titles(decoder.as_mut()), [(0, Some("Un".to_string())), (frames, Some("Deux".to_string()))]);

    // Fichier en téléchargement : ses tags sont lus à part, rien n'est annoncé.
    let progressive = StreamInput { reader: Box::new(Radio::new(chained)), kind: StreamKind::Progressive { len: None }, format: None };
    let mut decoder = open_stream_decoder(progressive, DecoderOptions::default()).unwrap();
    assert!(announced_titles(decoder.as_mut()).is_empty());
}
