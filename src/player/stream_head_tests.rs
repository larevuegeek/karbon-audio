use super::*;
use crate::tags::{TagKey, WriteOptions, write_tags};

/// Source qui ne revient jamais en arrière, comme un téléchargement lu au fil de l'eau.
struct ForwardOnly {
    data: Cursor<Vec<u8>>,
}

impl Read for ForwardOnly {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.data.read(buffer)
    }
}

impl Seek for ForwardOnly {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let current = self.data.position();
        let target = match to {
            SeekFrom::Start(target) => target,
            SeekFrom::Current(delta) => current.checked_add_signed(delta).unwrap(),
            SeekFrom::End(delta) => (self.data.get_ref().len() as u64).checked_add_signed(delta).unwrap(),
        };
        if target < current {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "pas de retour en arrière"));
        }
        self.data.seek(SeekFrom::Start(target))
    }
}

fn tagged_flac(directory: &std::path::Path) -> Vec<u8> {
    let path = directory.join("tagged.flac");
    let mut flac = b"fLaC".to_vec();
    // STREAMINFO seul (dernier bloc) : 44,1 kHz, 2 canaux, 16 bits.
    flac.extend_from_slice(&[0x80, 0, 0, 34]);
    let mut info = vec![0x10, 0x00, 0x10, 0x00, 0, 0, 0, 0, 0, 0];
    info.extend_from_slice(&[0x0A, 0xC4, 0x42, 0xF0, 0, 0, 0, 0]);
    info.extend_from_slice(&[0; 16]);
    flac.extend(info);
    flac.extend(std::iter::repeat_n(0x55u8, 600_000));
    std::fs::write(&path, &flac).unwrap();
    let mut tags = Tags::default();
    tags.set(TagKey::Album, "Album");
    tags.set(TagKey::ReplayGainTrackGain, "-6,5 dB");
    write_tags(&path, &tags, &WriteOptions::default()).unwrap();
    std::fs::read(&path).unwrap()
}

#[test]
fn tags_are_read_from_the_head_and_the_stream_is_replayed_whole() {
    let directory = std::env::temp_dir().join(format!("karbon-stream-head-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let bytes = tagged_flac(&directory);
    let _ = std::fs::remove_dir_all(&directory);

    let (tags, mut reader) = read_head_tags(Box::new(ForwardOnly { data: Cursor::new(bytes.clone()) })).unwrap();
    assert_eq!(tags.get(&TagKey::Album), Some("Album"));
    assert_eq!(tags.replay_gain().track_gain, Some(-6.5));
    let mut replayed = Vec::new();
    reader.read_to_end(&mut replayed).unwrap();
    assert_eq!(replayed, bytes, "le flux repart du début, intact");

    // Retour dans la tête : servi depuis la mémoire, sans faire reculer la source.
    reader.seek(SeekFrom::Start(4)).unwrap();
    let mut four = [0u8; 4];
    reader.read_exact(&mut four).unwrap();
    assert_eq!(four, bytes[4..8]);
}

#[test]
fn a_stream_shorter_than_the_head_is_replayed_too() {
    let bytes = b"pas un fichier audio".to_vec();
    let (tags, mut reader) = read_head_tags(Box::new(Cursor::new(bytes.clone()))).unwrap();
    assert_eq!(tags, Tags::default());
    let mut replayed = Vec::new();
    reader.read_to_end(&mut replayed).unwrap();
    assert_eq!(replayed, bytes);
}
