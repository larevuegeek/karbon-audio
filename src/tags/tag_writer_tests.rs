use super::*;
use std::path::PathBuf;

/// Fichier temporaire supprimé à la fin du test.
struct TempFile(PathBuf);

impl TempFile {
    fn new(name: &str, bytes: &[u8]) -> Self {
        let path = std::env::temp_dir().join(format!("karbon-tags-{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        Self(path)
    }

    fn bytes(&self) -> Vec<u8> {
        std::fs::read(&self.0).unwrap()
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfausse image";

/// Trames MPEG-1 Layer III à 128 kbit/s, 44,1 kHz (417 octets), numérotées.
fn mpeg_frames(count: usize) -> Vec<u8> {
    let mut audio = Vec::new();
    for index in 0..count {
        let mut frame = vec![0u8; 417];
        frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
        frame[100] = index as u8;
        audio.extend(frame);
    }
    audio
}

fn id3v2_3_frame(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut frame = id.to_vec();
    frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
    frame.extend_from_slice(&[0, 0]);
    frame.extend_from_slice(body);
    frame
}

/// ID3v2.3 : titre, artiste, une note POPM et un PRIV (non représentés), remplissage.
/// `tail` : 0 rien en fin, 1 ID3v1, 2 APEv2 et ID3v1.
fn mp3_file(padding: usize, tail: u8) -> (Vec<u8>, std::ops::Range<usize>) {
    let frames = [
        id3v2_3_frame(b"TIT2", b"\0Ancien titre"),
        id3v2_3_frame(b"TPE1", b"\0Artiste"),
        id3v2_3_frame(b"POPM", b"moi@exemple\0\xC4\0\0\0\x05"),
        id3v2_3_frame(b"PRIV", b"WM/Prive\0\x01\x02\x03"),
    ]
    .concat();
    let size = frames.len() + padding;
    let mut file = b"ID3\x03\0\0".to_vec();
    file.extend([(size >> 21) as u8 & 0x7F, (size >> 14) as u8 & 0x7F, (size >> 7) as u8 & 0x7F, size as u8 & 0x7F]);
    file.extend(frames);
    file.resize(10 + size, 0);
    let audio_start = file.len();
    file.extend(mpeg_frames(6));
    let audio = audio_start..file.len();
    if tail == 2 {
        // APEv2 minimal (un item).
        let mut ape_items = 9u32.to_le_bytes().to_vec();
        ape_items.extend_from_slice(&0u32.to_le_bytes());
        ape_items.extend_from_slice(b"Title\0Ape vieux");
        let mut footer = b"APETAGEX".to_vec();
        footer.extend_from_slice(&2000u32.to_le_bytes());
        footer.extend_from_slice(&(ape_items.len() as u32 + 32).to_le_bytes());
        footer.extend_from_slice(&1u32.to_le_bytes());
        footer.extend_from_slice(&[0; 12]);
        file.extend(ape_items);
        file.extend(footer);
    }
    if tail >= 1 {
        let mut id3v1 = b"TAG".to_vec();
        id3v1.extend(b"Vieux titre v1".iter().copied().chain(std::iter::repeat(0)).take(30));
        id3v1.resize(128, 0);
        id3v1[127] = 255;
        file.extend(id3v1);
    }
    (file, audio)
}

fn edited(path: &std::path::Path) -> Tags {
    let mut tags = read_tags(path).unwrap();
    tags.set(TagKey::Title, "Nouveau titre é");
    tags.set(TagKey::TrackNumber, "4");
    tags.set(TagKey::TrackTotal, "9");
    tags.set_all(TagKey::Genre, vec!["Jazz".into(), "Blues".into()]);
    tags.set(TagKey::MusicBrainzAlbumId, "0a1b");
    tags.set(TagKey::Comment, "Un commentaire");
    tags.pictures.push(Picture { kind: PictureKind::FrontCover, mime: "image/png".into(), description: String::new(), data: PictureData::Loaded(PNG.to_vec()) });
    tags
}

fn check_edited(file: &TempFile, audio: &[u8]) {
    let tags = read_tags(&file.0).unwrap();
    assert_eq!(tags.title(), Some("Nouveau titre é"));
    assert_eq!(tags.artist(), Some("Artiste"));
    assert_eq!((tags.track_number(), tags.track_total()), (Some(4), Some(9)));
    assert_eq!(tags.get_all(&TagKey::Genre), ["Jazz", "Blues"]);
    assert_eq!(tags.get(&TagKey::MusicBrainzAlbumId), Some("0a1b"));
    assert_eq!(tags.get(&TagKey::Comment), Some("Un commentaire"));
    let cover = tags.front_cover().expect("pochette");
    assert_eq!(load_picture(&mut std::fs::File::open(&file.0).unwrap(), cover).unwrap(), PNG);
    let bytes = file.bytes();
    assert!(contains(&bytes, b"moi@exemple\0\xC4"), "POPM conservé");
    assert!(contains(&bytes, b"WM/Prive\0\x01\x02\x03"), "PRIV conservé");
    assert!(contains(&bytes, audio), "audio intact");
}

#[test]
fn mp3_tags_written_in_place_keep_unknown_frames() {
    let (bytes, audio) = mp3_file(4096, 1);
    let file = TempFile::new("in-place.mp3", &bytes);
    let tags = edited(&file.0);
    assert_eq!(write_tags(&file.0, &tags, &WriteOptions::default()).unwrap(), WriteOutcome::InPlace);
    assert_eq!(file.bytes().len(), bytes.len());
    check_edited(&file, &bytes[audio.clone()]);
    let written = file.bytes();
    assert_eq!(&written[..4], b"ID3\x04");
    assert!(contains(&written[written.len() - 128..], b"TAGNouveau titre \xE9"), "ID3v1 mis à jour sur place");
}

#[test]
fn mp3_tags_rewritten_when_too_large() {
    let (bytes, audio) = mp3_file(0, 2);
    let file = TempFile::new("rewrite.mp3", &bytes);
    let tags = edited(&file.0);
    assert_eq!(write_tags(&file.0, &tags, &WriteOptions::default()).unwrap(), WriteOutcome::Rewritten);
    check_edited(&file, &bytes[audio.clone()]);
    // ID3v1 et APEv2 existants mis à jour ; le remplissage permet ensuite l'écriture sur place.
    let written = file.bytes();
    assert!(contains(&written[written.len() - 128..], b"TAGNouveau titre \xE9"));
    assert!(contains(&written, b"Title\0Nouveau titre \xC3\xA9"));
    // Champ absent de l'APEv2 : écrit dans l'ID3v2 seulement, la fin ne bouge pas.
    let mut again = read_tags(&file.0).unwrap();
    again.set(TagKey::Album, "Album");
    let before = file.bytes().len();
    assert_eq!(write_tags(&file.0, &again, &WriteOptions::default()).unwrap(), WriteOutcome::InPlace);
    assert_eq!(file.bytes().len(), before);
    assert_eq!(read_tags(&file.0).unwrap().album(), Some("Album"));
    // L'APEv2 grandit : seule la fin du fichier est réécrite, l'audio ne bouge pas.
    let mut longer = read_tags(&file.0).unwrap();
    longer.set(TagKey::Title, "Nouveau titre é, plus long");
    assert_eq!(write_tags(&file.0, &longer, &WriteOptions::default()).unwrap(), WriteOutcome::InPlace);
    assert!(file.bytes().len() > before);
    assert!(contains(&file.bytes(), b"Title\0Nouveau titre \xC3\xA9, plus long"));
    let mut back = read_tags(&file.0).unwrap();
    back.set(TagKey::Title, "Nouveau titre é");
    write_tags(&file.0, &back, &WriteOptions::default()).unwrap();
    assert_eq!(file.bytes().len(), before);
    check_edited(&file, &bytes[audio.clone()]);
    // Puis raccourcit.
    let mut shorter = read_tags(&file.0).unwrap();
    shorter.remove(&TagKey::Album);
    shorter.remove(&TagKey::MusicBrainzAlbumId);
    assert_eq!(write_tags(&file.0, &shorter, &WriteOptions::default()).unwrap(), WriteOutcome::InPlace);
    assert_eq!(read_tags(&file.0).unwrap().album(), None);
    assert!(contains(&file.bytes(), &bytes[audio]));
    assert!(file.bytes()[file.bytes().len() - 128..].starts_with(b"TAG"), "ID3v1 toujours en dernier");
}

#[test]
fn mp3_id3v2_3_round_trip_with_unicode_and_removal() {
    let (bytes, audio) = mp3_file(64, 0);
    let file = TempFile::new("v23.mp3", &bytes);
    let options = WriteOptions { id3v2_version: Id3v2Version::V23, ..WriteOptions::default() };
    let mut tags = edited(&file.0);
    tags.set(TagKey::Artist, "Артист");
    tags.set(TagKey::Date, "2001-02-03");
    write_tags(&file.0, &tags, &options).unwrap();
    assert_eq!(&file.bytes()[..4], b"ID3\x03");
    let read = read_tags(&file.0).unwrap();
    assert_eq!(read.artist(), Some("Артист"));
    assert_eq!(read.get(&TagKey::Date), Some("2001-02-03"));
    check_edited_without_artist(&file, &bytes[audio.clone()]);
    // Un champ retiré disparaît.
    let mut tags = read_tags(&file.0).unwrap();
    tags.remove(&TagKey::Comment);
    write_tags(&file.0, &tags, &options).unwrap();
    assert_eq!(read_tags(&file.0).unwrap().get(&TagKey::Comment), None);
    assert!(contains(&file.bytes(), &bytes[audio]));
}

fn check_edited_without_artist(file: &TempFile, audio: &[u8]) {
    let tags = read_tags(&file.0).unwrap();
    assert_eq!(tags.title(), Some("Nouveau titre é"));
    assert_eq!(tags.get_all(&TagKey::Genre), ["Jazz", "Blues"]);
    assert!(contains(&file.bytes(), audio));
}

#[test]
fn reading_then_writing_unchanged_tags_is_stable() {
    let (bytes, _) = mp3_file(4096, 2);
    let file = TempFile::new("stable.mp3", &bytes);
    let tags = read_tags(&file.0).unwrap();
    write_tags(&file.0, &tags, &WriteOptions::default()).unwrap();
    let first = file.bytes();
    let again = read_tags(&file.0).unwrap();
    assert_eq!(again.items(), tags.items());
    write_tags(&file.0, &again, &WriteOptions::default()).unwrap();
    assert_eq!(file.bytes(), first, "deux écritures identiques");
}

fn flac_block(kind: u8, last: bool, content: &[u8]) -> Vec<u8> {
    let mut block = vec![kind | if last { 0x80 } else { 0 }];
    block.extend_from_slice(&(content.len() as u32).to_be_bytes()[1..]);
    block.extend_from_slice(content);
    block
}

fn vorbis_comment(fields: &[&str]) -> Vec<u8> {
    let mut bytes = 6u32.to_le_bytes().to_vec();
    bytes.extend_from_slice(b"vendeur");
    bytes.truncate(10);
    bytes.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    for field in fields {
        bytes.extend_from_slice(&(field.len() as u32).to_le_bytes());
        bytes.extend_from_slice(field.as_bytes());
    }
    bytes
}

/// FLAC : STREAMINFO, SEEKTABLE, commentaires, remplissage, puis des « trames ».
fn flac_file(padding: usize) -> (Vec<u8>, Vec<u8>) {
    let mut streaminfo = vec![0x10, 0x00, 0x10, 0x00, 0, 0, 0, 0, 0, 0];
    let packed: u64 = (44_100u64 << 44) | (1 << 41) | (15 << 36) | 44_100;
    streaminfo.extend_from_slice(&packed.to_be_bytes());
    streaminfo.extend_from_slice(&[0; 16]);
    let seektable = [0u8; 18];
    let mut file = b"fLaC".to_vec();
    file.extend(flac_block(0, false, &streaminfo));
    file.extend(flac_block(3, false, &seektable));
    file.extend(flac_block(4, padding == 0, &vorbis_comment(&["TITLE=Ancien", "ARTIST=Artiste", "CUSTOM=garde"])));
    if padding > 0 {
        file.extend(flac_block(1, true, &vec![0; padding]));
    }
    let frames: Vec<u8> = [0xFF, 0xF8, 0x69, 0x08].iter().copied().chain((0..3000).map(|index| (index % 251) as u8)).collect();
    file.extend_from_slice(&frames);
    (file, frames)
}

fn check_flac(file: &TempFile, frames: &[u8]) {
    let tags = read_tags(&file.0).unwrap();
    assert_eq!(tags.title(), Some("Nouveau titre é"));
    assert_eq!(tags.artist(), Some("Artiste"));
    assert_eq!(tags.get(&TagKey::Native("CUSTOM".into())), Some("garde"));
    assert_eq!(tags.get_all(&TagKey::Genre), ["Jazz", "Blues"]);
    assert_eq!((tags.track_number(), tags.track_total()), (Some(4), Some(9)));
    let cover = tags.front_cover().expect("pochette");
    assert_eq!(load_picture(&mut std::fs::File::open(&file.0).unwrap(), cover).unwrap(), PNG);
    let bytes = file.bytes();
    assert!(bytes.starts_with(b"fLaC"));
    assert!(bytes.ends_with(frames), "trames intactes");
    // SEEKTABLE gardé, vendeur gardé.
    assert!(contains(&bytes, &[0x03, 0, 0, 18]));
    assert!(contains(&bytes, b"\x06\0\0\0vendeu"));
}

#[test]
fn flac_tags_written_in_place_then_rewritten() {
    let (bytes, frames) = flac_file(4096);
    let file = TempFile::new("in-place.flac", &bytes);
    let tags = edited(&file.0);
    assert_eq!(write_tags(&file.0, &tags, &WriteOptions::default()).unwrap(), WriteOutcome::InPlace);
    assert_eq!(file.bytes().len(), bytes.len());
    check_flac(&file, &frames);

    // Sans remplissage, une image plus grande oblige à réécrire ; ensuite, sur place.
    let (bytes, frames) = flac_file(0);
    let file = TempFile::new("rewrite.flac", &bytes);
    let tags = edited(&file.0);
    assert_eq!(write_tags(&file.0, &tags, &WriteOptions::default()).unwrap(), WriteOutcome::Rewritten);
    check_flac(&file, &frames);
    let mut again = read_tags(&file.0).unwrap();
    again.set(TagKey::Album, "Album");
    assert_eq!(write_tags(&file.0, &again, &WriteOptions::default()).unwrap(), WriteOutcome::InPlace);
    assert_eq!(read_tags(&file.0).unwrap().album(), Some("Album"));
    check_flac(&file, &frames);
}

#[test]
fn flac_leading_id3_is_folded_and_removed() {
    let (flac, frames) = flac_file(4096);
    let mut bytes = b"ID3\x03\0\0\0\0\0\x1a".to_vec();
    bytes.extend(id3v2_3_frame(b"TCOM", b"\0Compositeur"));
    bytes.resize(10 + 26, 0);
    bytes.extend(flac);
    let file = TempFile::new("id3.flac", &bytes);
    let tags = edited(&file.0);
    assert_eq!(tags.get(&TagKey::Composer), Some("Compositeur"));
    assert_eq!(write_tags(&file.0, &tags, &WriteOptions::default()).unwrap(), WriteOutcome::Rewritten);
    check_flac(&file, &frames);
    assert_eq!(read_tags(&file.0).unwrap().get(&TagKey::Composer), Some("Compositeur"));
}

/// MP4 ALAC décodable (avec iTunSMPB dans udta/meta/ilst) et ses échantillons.
fn alac_mp4(layout: &crate::source::format::mpeg4::mpeg4_test_file::TestLayout) -> (Vec<u8>, Vec<Vec<i32>>) {
    use crate::decoder::alac::alac_test_encoder::{TestPacket, TestStream, encode_packet, test_signal};
    use crate::source::format::mpeg4::mpeg4_test_file::{TestTrack, alac_entry, build_file};
    let stream = TestStream::new(16, 2, 4096);
    let frames = 4096 * 5 + 1000;
    let planes: Vec<Vec<i32>> = (0..2).map(|channel| test_signal(frames, 16, 7 + channel)).collect();
    let (mut packets, mut durations) = (Vec::new(), Vec::new());
    for start in (0..frames).step_by(4096) {
        let end = (start + 4096).min(frames);
        let slices: Vec<&[i32]> = planes.iter().map(|plane| &plane[start..end]).collect();
        packets.push(encode_packet(&stream, &TestPacket::default(), &slices));
        durations.push((end - start) as u32);
    }
    let track = TestTrack { entry: alac_entry(&stream.cookie(), 2, 44_100), timescale: 44_100, packets, durations, edit: None };
    (build_file(&track, layout), planes)
}

fn decoded(path: &std::path::Path) -> Vec<Vec<i32>> {
    use crate::decoder::{DecoderOptions, open_audio_decoder};
    let mut decoder = open_audio_decoder(path, DecoderOptions::default()).unwrap();
    let mut planes = vec![Vec::new(); usize::from(decoder.spec().channels)];
    while let Some(block) = decoder.next_block().unwrap() {
        for (channel, plane) in planes.iter_mut().enumerate() {
            match block.int_plane(channel) {
                Some(samples) => plane.extend_from_slice(&samples[..block.frames]),
                // Flottants comparés au bit près.
                None => plane.extend(block.float_plane(channel).unwrap()[..block.frames].iter().map(|sample| sample.to_bits() as i32)),
            }
        }
    }
    planes
}

fn check_mp4(file: &TempFile, planes: &[Vec<i32>]) {
    let tags = read_tags(&file.0).unwrap();
    assert_eq!(tags.title(), Some("Nouveau titre é"));
    assert_eq!((tags.track_number(), tags.track_total()), (Some(4), Some(9)));
    assert_eq!(tags.get_all(&TagKey::Genre), ["Jazz", "Blues"]);
    assert_eq!(tags.get(&TagKey::MusicBrainzAlbumId), Some("0a1b"));
    assert!(tags.get(&TagKey::Native("iTunSMPB".into())).is_some(), "iTunSMPB conservé");
    let cover = tags.front_cover().expect("pochette");
    assert_eq!(load_picture(&mut std::fs::File::open(&file.0).unwrap(), cover).unwrap(), PNG);
    let after = decoded(&file.0);
    if after != planes {
        let first = after[0].iter().zip(&planes[0]).position(|(a, b)| a != b);
        panic!("audio différent : {} {} échantillons, premier écart {first:?} ({:?})", after[0].len(), planes[0].len(), file.0.file_name());
    }
}

#[test]
fn mp4_tags_shift_chunk_offsets_then_fit_in_place() {
    use crate::source::format::mpeg4::mpeg4_test_file::TestLayout;
    for (name, layout) in [
        ("moov-first.m4a", TestLayout { smpb: Some(" 00000000 00000840 000001A8 0000000000005000".into()), ..TestLayout::default() }),
        ("co64.m4a", TestLayout { co64: true, smpb: Some(" 00000000 00000840 000001A8 0000000000005000".into()), ..TestLayout::default() }),
        ("moov-last.m4a", TestLayout { moov_last: true, ..TestLayout::default() }),
    ] {
        let (bytes, _) = alac_mp4(&layout);
        let file = TempFile::new(name, &bytes);
        // Référence : l'audio décodé avant écriture (iTunSMPB retire le délai annoncé).
        let planes = decoded(&file.0);
        assert!(planes[0].len() > 4096);
        let mut tags = edited(&file.0);
        if layout.smpb.is_none() {
            tags.set(TagKey::Native("iTunSMPB".into()), " 00000000 00000000 00000000 00000000000053E8");
        }
        assert_eq!(write_tags(&file.0, &tags, &WriteOptions::default()).unwrap(), WriteOutcome::Rewritten, "{name}");
        check_mp4(&file, &planes);
        // Le remplissage laissé permet la modification suivante sur place.
        let mut again = read_tags(&file.0).unwrap();
        again.set(TagKey::Album, "Album");
        let len = file.bytes().len();
        assert_eq!(write_tags(&file.0, &again, &WriteOptions::default()).unwrap(), WriteOutcome::InPlace, "{name}");
        assert_eq!(file.bytes().len(), len);
        assert_eq!(read_tags(&file.0).unwrap().album(), Some("Album"));
        check_mp4(&file, &planes);
    }
}

#[test]
fn native_fields_keep_their_name_through_id3v2() {
    let (bytes, _) = mp3_file(4096, 0);
    let file = TempFile::new("native.mp3", &bytes);
    let mut tags = read_tags(&file.0).unwrap();
    tags.set(TagKey::Native("MON_CHAMP".into()), "un");
    tags.set(TagKey::Native("TXXX:TEST".into()), "deux");
    tags.set(TagKey::Native("TOPE".into()), "trois");
    tags.set(TagKey::Native("COMM:iTunNORM".into()), "quatre");
    tags.add(TagKey::Artist, "Artiste");
    write_tags(&file.0, &tags, &WriteOptions::default()).unwrap();
    let read = read_tags(&file.0).unwrap();
    for (name, value) in [("MON_CHAMP", "un"), ("TXXX:TEST", "deux"), ("TOPE", "trois"), ("COMM:iTunNORM", "quatre")] {
        assert_eq!(read.get(&TagKey::Native(name.into())), Some(value), "{name}");
    }
    // Valeur répétée non dupliquée.
    assert_eq!(read.get_all(&TagKey::Artist), ["Artiste"]);
}

/// Toutes les pages Ogg du fichier ont un CRC juste et des séquences continues par flux.
fn check_ogg_pages(bytes: &[u8]) {
    let mut position = 0;
    let mut sequences: std::collections::BTreeMap<u32, u32> = std::collections::BTreeMap::new();
    while position + 27 <= bytes.len() {
        assert_eq!(&bytes[position..position + 4], b"OggS", "page à {position}");
        let segments = usize::from(bytes[position + 26]);
        let body: usize = bytes[position + 27..position + 27 + segments].iter().map(|&size| usize::from(size)).sum();
        let end = position + 27 + segments + body;
        let mut page = bytes[position..end].to_vec();
        let crc = u32::from_le_bytes(page[22..26].try_into().unwrap());
        page[22..26].fill(0);
        assert_eq!(crate::source::format::ogg::ogg_crc32(&page), crc, "CRC de la page à {position}");
        let serial = u32::from_le_bytes(page[14..18].try_into().unwrap());
        let sequence = u32::from_le_bytes(page[18..22].try_into().unwrap());
        if let Some(previous) = sequences.insert(serial, sequence) {
            assert_eq!(sequence, previous + 1, "séquence du flux {serial:08x}");
        }
        position = end;
    }
    assert_eq!(position, bytes.len());
}

#[test]
fn ogg_comments_rewritten_then_padded_in_place() {
    for (name, bytes, padded) in [
        ("opus.opus", &include_bytes!("../decoder/ogg/ogg_fixture_opus_stereo.opus")[..], true),
        ("vorbis.ogg", &include_bytes!("../decoder/ogg/ogg_fixture_vorbis_stereo.ogg")[..], false),
        ("speex.spx", &include_bytes!("../decoder/speex/speex_fixture_wb_stereo.spx")[..], false),
    ] {
        let file = TempFile::new(name, bytes);
        let planes = decoded(&file.0);
        let tags = edited(&file.0);
        assert_eq!(write_tags(&file.0, &tags, &WriteOptions::default()).unwrap(), WriteOutcome::Rewritten, "{name}");
        check_ogg_pages(&file.bytes());
        let read = read_tags(&file.0).unwrap();
        assert_eq!(read.title(), Some("Nouveau titre é"), "{name}");
        assert_eq!(read.get_all(&TagKey::Genre), ["Jazz", "Blues"]);
        assert_eq!((read.track_number(), read.track_total()), (Some(4), Some(9)));
        assert_eq!(read.front_cover().map(|cover| cover.data.clone()), Some(PictureData::Loaded(PNG.to_vec())), "{name}");
        assert_eq!(decoded(&file.0), planes, "{name} : audio identique");

        let mut again = read.clone();
        again.set(TagKey::Album, "Album");
        let expected = if padded { WriteOutcome::InPlace } else { WriteOutcome::Rewritten };
        let len = file.bytes().len();
        assert_eq!(write_tags(&file.0, &again, &WriteOptions::default()).unwrap(), expected, "{name}");
        if padded {
            assert_eq!(file.bytes().len(), len);
        }
        check_ogg_pages(&file.bytes());
        assert_eq!(read_tags(&file.0).unwrap().album(), Some("Album"), "{name}");
        assert_eq!(decoded(&file.0), planes, "{name} : audio identique");
    }
}

fn pcm_samples() -> Vec<u8> {
    (0..8000u32).flat_map(|index| ((index * 37 % 65536) as u16).to_le_bytes()).collect()
}

fn wav_file() -> Vec<u8> {
    let data = pcm_samples();
    let mut file = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0\x44\xac\0\0\x10\xb1\x02\0\x04\0\x10\0".to_vec();
    file.extend_from_slice(b"data");
    file.extend_from_slice(&(data.len() as u32).to_le_bytes());
    file.extend(data);
    let mut info = b"INFO".to_vec();
    info.extend_from_slice(b"INAM\x07\0\0\0Ancien\0\0IART\x08\0\0\0Artiste\0");
    file.extend_from_slice(b"LIST");
    file.extend_from_slice(&(info.len() as u32).to_le_bytes());
    file.extend(info);
    let size = (file.len() - 8) as u32;
    file[4..8].copy_from_slice(&size.to_le_bytes());
    file
}

fn aiff_file() -> Vec<u8> {
    let data: Vec<u8> = pcm_samples().chunks(2).flat_map(|pair| [pair[1], pair[0]]).collect();
    let mut file = b"FORM\0\0\0\0AIFFCOMM\0\0\0\x12\0\x02".to_vec();
    file.extend_from_slice(&((data.len() / 4) as u32).to_be_bytes());
    file.extend_from_slice(&16u16.to_be_bytes());
    file.extend_from_slice(&(16383u16 + 15).to_be_bytes());
    file.extend_from_slice(&(44_100u64 << 48).to_be_bytes());
    file.extend_from_slice(b"NAME\0\0\0\x06Ancien");
    file.extend_from_slice(b"SSND");
    file.extend_from_slice(&(data.len() as u32 + 8).to_be_bytes());
    file.extend_from_slice(&[0; 8]);
    file.extend(data);
    let size = (file.len() - 8) as u32;
    file[4..8].copy_from_slice(&size.to_be_bytes());
    file
}

fn dsf_file() -> Vec<u8> {
    let data_len = 2 * 2 * 4096;
    let mut file = b"DSD ".to_vec();
    file.extend_from_slice(&28u64.to_le_bytes());
    file.extend_from_slice(&((28 + 52 + 12 + data_len) as u64).to_le_bytes());
    file.extend_from_slice(&0u64.to_le_bytes());
    file.extend_from_slice(b"fmt ");
    file.extend_from_slice(&52u64.to_le_bytes());
    for value in [1u32, 0, 2, 2, 2_822_400, 1] {
        file.extend_from_slice(&value.to_le_bytes());
    }
    file.extend_from_slice(&(2 * 4096 * 8u64).to_le_bytes());
    file.extend_from_slice(&4096u32.to_le_bytes());
    file.extend_from_slice(&0u32.to_le_bytes());
    file.extend_from_slice(b"data");
    file.extend_from_slice(&((12 + data_len) as u64).to_le_bytes());
    file.extend((0..data_len).map(|index| (index % 251) as u8));
    file
}

fn dff_file() -> Vec<u8> {
    let samples: Vec<u8> = (0..20_000u32).map(|index| (index % 253) as u8).collect();
    let chunk = |id: &[u8; 4], content: &[u8]| {
        let mut out = id.to_vec();
        out.extend_from_slice(&(content.len() as u64).to_be_bytes());
        out.extend_from_slice(content);
        if content.len() % 2 == 1 {
            out.push(0);
        }
        out
    };
    let mut prop = b"SND ".to_vec();
    prop.extend(chunk(b"FS  ", &2_822_400u32.to_be_bytes()));
    prop.extend(chunk(b"CHNL", &[&2u16.to_be_bytes()[..], b"SLFTSRGT"].concat()));
    prop.extend(chunk(b"CMPR", b"DSD \x0enot compressed\0"));
    let mut body = b"DSD ".to_vec();
    body.extend(chunk(b"FVER", &0x0105_0000u32.to_be_bytes()));
    body.extend(chunk(b"PROP", &prop));
    body.extend(chunk(b"DSD ", &samples));
    body.extend(chunk(b"DIIN", &chunk(b"DITI", &[&6u32.to_be_bytes()[..], b"Ancien"].concat())));
    let mut file = b"FRM8".to_vec();
    file.extend_from_slice(&(body.len() as u64).to_be_bytes());
    file.extend(body);
    file
}

fn caf_file() -> Vec<u8> {
    let data = pcm_samples();
    let mut file = b"caff\0\x01\0\0".to_vec();
    let mut desc = 44_100f64.to_be_bytes().to_vec();
    desc.extend_from_slice(b"lpcm");
    for value in [2u32, 4, 1, 2, 16] {
        desc.extend_from_slice(&value.to_be_bytes());
    }
    file.extend_from_slice(b"desc");
    file.extend_from_slice(&(desc.len() as i64).to_be_bytes());
    file.extend(desc);
    file.extend_from_slice(b"data");
    file.extend_from_slice(&(-1i64).to_be_bytes());
    file.extend_from_slice(&0u32.to_be_bytes());
    file.extend(data);
    file
}

fn decoded_bytes(path: &std::path::Path) -> Vec<u8> {
    use crate::decoder::{DecoderOptions, open_audio_decoder};
    let mut decoder = open_audio_decoder(path, DecoderOptions::default()).unwrap();
    let mut out = Vec::new();
    while let Some(block) = decoder.next_block().unwrap() {
        for channel in 0..usize::from(block.spec.channels) {
            if let Some(samples) = block.int_plane(channel) {
                out.extend(samples[..block.frames].iter().flat_map(|sample| sample.to_le_bytes()));
            } else if let Some(bytes) = block.dsd_plane(channel) {
                out.extend_from_slice(&bytes[..block.frames / 8]);
            }
        }
    }
    out
}

#[test]
fn chunk_formats_rewritten_then_in_place() {
    for (name, bytes, with_pictures) in [
        ("chunks.wav", wav_file(), true),
        ("chunks.aiff", aiff_file(), true),
        ("chunks.dsf", dsf_file(), true),
        ("chunks.dff", dff_file(), true),
        ("chunks.caf", caf_file(), false),
    ] {
        let file = TempFile::new(name, &bytes);
        let audio = decoded_bytes(&file.0);
        assert!(!audio.is_empty(), "{name}");
        let tags = edited(&file.0);
        assert_eq!(write_tags(&file.0, &tags, &WriteOptions::default()).unwrap(), WriteOutcome::Rewritten, "{name}");
        let read = read_tags(&file.0).unwrap();
        assert_eq!(read.title(), Some("Nouveau titre é"), "{name}");
        assert_eq!((read.track_number(), read.track_total()), (Some(4), Some(9)), "{name}");
        if with_pictures {
            let cover = read.front_cover().expect(name);
            assert_eq!(load_picture(&mut std::fs::File::open(&file.0).unwrap(), cover).unwrap(), PNG, "{name}");
        }
        assert_eq!(decoded_bytes(&file.0), audio, "{name} : audio identique");

        let mut again = read.clone();
        again.set(TagKey::Album, "Album");
        let len = file.bytes().len();
        assert_eq!(write_tags(&file.0, &again, &WriteOptions::default()).unwrap(), WriteOutcome::InPlace, "{name}");
        assert_eq!(file.bytes().len(), len, "{name}");
        assert_eq!(read_tags(&file.0).unwrap().album(), Some("Album"), "{name}");
        assert_eq!(decoded_bytes(&file.0), audio, "{name} : audio identique");
        // Taille du conteneur cohérente avec le fichier.
        let written = file.bytes();
        let declared = match &written[..4] {
            b"RIFF" => u64::from(u32::from_le_bytes(written[4..8].try_into().unwrap())) + 8,
            b"FORM" => u64::from(u32::from_be_bytes(written[4..8].try_into().unwrap())) + 8,
            b"FRM8" => u64::from_be_bytes(written[4..12].try_into().unwrap()) + 12,
            b"DSD " => u64::from_le_bytes(written[12..20].try_into().unwrap()),
            _ => written.len() as u64,
        };
        assert_eq!(declared, written.len() as u64, "{name} : taille déclarée");
    }
}

fn utf16le(text: &str) -> Vec<u8> {
    text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

fn asf_object(guid: &[u8; 16], content: &[u8]) -> Vec<u8> {
    let mut object = guid.to_vec();
    object.extend_from_slice(&((content.len() + 24) as u64).to_le_bytes());
    object.extend_from_slice(content);
    object
}

/// En-tête ASF : File Properties, description, attributs (booléen, entier, binaire),
/// enregistrement propre au flux 1 ; puis des « données ».
fn asf_file() -> (Vec<u8>, Vec<u8>) {
    use crate::source::format::asf::{CONTENT_DESCRIPTION, EXTENDED_CONTENT_DESCRIPTION, FILE_PROPERTIES, HEADER_EXTENSION, HEADER_EXTENSION_RESERVED, HEADER_OBJECT, METADATA_LIBRARY};
    let file_properties = asf_object(&FILE_PROPERTIES, &[0u8; 80]);
    let fields = [utf16le("Ancien"), utf16le("Artiste"), Vec::new(), Vec::new(), utf16le("5 étoiles")];
    let mut description = Vec::new();
    for field in &fields {
        description.extend_from_slice(&(field.len() as u16).to_le_bytes());
    }
    description.extend(fields.concat());
    let attributes: [(&str, u16, Vec<u8>); 3] = [("IsVBR", 2, 1u32.to_le_bytes().to_vec()), ("WM/TrackNumber", 3, 7u32.to_le_bytes().to_vec()), ("WM/MCDI", 1, vec![1, 2, 3, 4])];
    let mut extended = (attributes.len() as u16).to_le_bytes().to_vec();
    for (name, kind, value) in &attributes {
        let name = utf16le(name);
        extended.extend_from_slice(&(name.len() as u16).to_le_bytes());
        extended.extend(name);
        extended.extend_from_slice(&kind.to_le_bytes());
        extended.extend_from_slice(&(value.len() as u16).to_le_bytes());
        extended.extend_from_slice(value);
    }
    let name = utf16le("WM/StreamSpecific");
    let mut library = 1u16.to_le_bytes().to_vec();
    library.extend_from_slice(&[0, 0, 1, 0]);
    library.extend_from_slice(&(name.len() as u16).to_le_bytes());
    library.extend_from_slice(&0u16.to_le_bytes());
    library.extend_from_slice(&(utf16le("flux").len() as u32).to_le_bytes());
    library.extend(name);
    library.extend(utf16le("flux"));
    let library = asf_object(&METADATA_LIBRARY, &library);
    let mut extension = HEADER_EXTENSION_RESERVED.to_vec();
    extension.extend_from_slice(&6u16.to_le_bytes());
    extension.extend_from_slice(&(library.len() as u32).to_le_bytes());
    extension.extend(library);
    let children = [file_properties, asf_object(&CONTENT_DESCRIPTION, &description), asf_object(&EXTENDED_CONTENT_DESCRIPTION, &extended), asf_object(&HEADER_EXTENSION, &extension)];
    let mut header = (children.len() as u32).to_le_bytes().to_vec();
    header.extend_from_slice(&[1, 2]);
    header.extend(children.concat());
    let mut file = asf_object(&HEADER_OBJECT, &header);
    let data: Vec<u8> = b"DATA".iter().copied().chain((0..5000).map(|index| (index % 249) as u8)).collect();
    file.extend_from_slice(&data);
    (file, data)
}

#[test]
fn asf_attributes_rewritten_with_types_and_preserved_records() {
    let (bytes, data) = asf_file();
    let file = TempFile::new("tags.wma", &bytes);
    let mut tags = edited(&file.0);
    assert_eq!(tags.track_number(), Some(4));
    tags.add(TagKey::Artist, "Second");
    // Image de plus de 64 Kio : dans la Metadata Library.
    tags.pictures.push(Picture { kind: PictureKind::BackCover, mime: "image/jpeg".into(), description: "dos".into(), data: PictureData::Loaded(vec![0xAB; 70_000]) });
    assert_eq!(write_tags(&file.0, &tags, &WriteOptions::default()).unwrap(), WriteOutcome::Rewritten);
    let written = file.bytes();
    assert!(written.ends_with(&data), "données intactes");
    let header_len = u64::from_le_bytes(written[16..24].try_into().unwrap()) as usize;
    let file_size = u64::from_le_bytes(written[30 + 40..30 + 48].try_into().unwrap());
    assert_eq!(file_size, written.len() as u64, "taille du fichier dans File Properties");
    assert!(contains(&written[..header_len], &utf16le("5 étoiles")), "classement conservé");
    assert!(contains(&written[..header_len], &[1, 2, 3, 4]), "attribut binaire conservé");
    assert!(contains(&written[..header_len], &utf16le("flux")), "enregistrement du flux conservé");
    let read = read_tags(&file.0).unwrap();
    assert_eq!(read.title(), Some("Nouveau titre é"));
    assert_eq!(read.get_all(&TagKey::Artist), ["Artiste", "Second"]);
    assert_eq!((read.track_number(), read.get(&TagKey::Native("IsVBR".into()))), (Some(4), Some("1")));
    assert_eq!(read.get_all(&TagKey::Genre), ["Jazz", "Blues"]);
    assert_eq!(read.get(&TagKey::Native("WM/StreamSpecific".into())), None, "propre au flux : non lu");
    assert_eq!(read.pictures.len(), 2);
    for picture in &read.pictures {
        let bytes = load_picture(&mut std::fs::File::open(&file.0).unwrap(), picture).unwrap();
        assert!(bytes == PNG || bytes == vec![0xAB; 70_000]);
    }
    // WM/TrackNumber garde son type entier (DWORD).
    assert!(contains(&written[..header_len], &[&utf16le("WM/TrackNumber")[..], &3u16.to_le_bytes(), &4u16.to_le_bytes(), &4u32.to_le_bytes()].concat()));

    let mut again = read.clone();
    again.set(TagKey::Album, "Album");
    assert_eq!(write_tags(&file.0, &again, &WriteOptions::default()).unwrap(), WriteOutcome::InPlace);
    assert_eq!(file.bytes().len(), written.len());
    assert_eq!(read_tags(&file.0).unwrap().album(), Some("Album"));
    assert!(file.bytes().ends_with(&data));
}

/// MKA PCM : SeekHead (Info, Tracks, Tags) suivi d'un Void, Info avec titre, clusters, puis
/// Tags en fin de segment.
fn mka_file() -> Vec<u8> {
    use crate::source::format::matroska::matroska_test_file::{audio_track, cluster, element, simple_block, uint};
    let pcm: Vec<u8> = (0..4000u32).flat_map(|index| ((index * 97 % 65536) as u16).to_le_bytes()).collect();
    let info = element(0x1549_A966, &[uint(0x2A_D7B1, 1_000_000), element(0x7BA9, b"Titre du segment")].concat());
    let tracks = element(0x1654_AE6B, &audio_track("A_PCM/INT/LIT", &[], 1000.0, 1, 16, &[]));
    let clusters = [cluster(0, &[simple_block(0, &pcm[..4000])]), cluster(2000, &[simple_block(0, &pcm[4000..])])].concat();
    let simple = |name: &str, value: &str| element(0x67C8, &[element(0x45A3, name.as_bytes()), element(0x4487, value.as_bytes())].concat());
    let tags = element(0x1254_C367, &element(0x7373, &[simple("TITLE", "Ancien"), simple("ARTIST", "Artiste")].concat()));
    let seek = |id: u32, position: u64| element(0x4DBB, &[element(0x53AB, &id.to_be_bytes()), element(0x53AC, &position.to_be_bytes())].concat());
    let head_len = element(0x114D_9B74, &[seek(0, 0), seek(0, 0), seek(0, 0)].concat()).len();
    let void_len = 200;
    let info_at = (head_len + void_len) as u64;
    let tracks_at = info_at + info.len() as u64;
    let tags_at = tracks_at + (tracks.len() + clusters.len()) as u64;
    let head = element(0x114D_9B74, &[seek(0x1549_A966, info_at), seek(0x1654_AE6B, tracks_at), seek(0x1254_C367, tags_at)].concat());
    let mut void = vec![0xEC, 0x40 | ((void_len - 3) >> 8) as u8, (void_len - 3) as u8];
    void.resize(void_len, 0);
    let segment = [head, void, info, tracks, clusters, tags].concat();
    [element(0x1A45_DFA3, &element(0x4282, b"matroska")), element(0x1853_8067, &segment)].concat()
}

#[test]
fn matroska_tags_moved_to_the_end_then_in_place() {
    let file = TempFile::new("tags.mka", &mka_file());
    let audio = decoded_bytes(&file.0);
    assert_eq!(read_tags(&file.0).unwrap().title(), Some("Ancien"));
    let mut tags = edited(&file.0);
    tags.set(TagKey::Album, "Album");
    tags.set(TagKey::AlbumArtist, "Groupe");
    tags.set(TagKey::ArtistSort, "Artiste, L'");
    tags.set(TagKey::DiscNumber, "1");
    tags.set(TagKey::DiscTotal, "2");
    assert_eq!(write_tags(&file.0, &tags, &WriteOptions::default()).unwrap(), WriteOutcome::Rewritten);
    let check = |file: &TempFile| {
        let read = read_tags(&file.0).unwrap();
        assert_eq!(read.title(), Some("Nouveau titre é"));
        assert_eq!(read.artist(), Some("Artiste"));
        assert_eq!(read.get(&TagKey::ArtistSort), Some("Artiste, L'"));
        assert_eq!((read.album(), read.album_artist()), (Some("Album"), Some("Groupe")));
        assert_eq!((read.track_number(), read.track_total()), (Some(4), Some(9)));
        assert_eq!((read.disc_number(), read.disc_total()), (Some(1), Some(2)));
        assert_eq!(read.get_all(&TagKey::Genre), ["Jazz", "Blues"]);
        let cover = read.front_cover().expect("pochette");
        assert_eq!(load_picture(&mut std::fs::File::open(&file.0).unwrap(), cover).unwrap(), PNG);
        assert_eq!(decoded_bytes(&file.0), audio, "audio identique");
        let bytes = file.bytes();
        assert!(!contains(&bytes, b"Ancien"), "ancien tag effacé");
        assert!(contains(&bytes, "Nouveau titre é".as_bytes()));
        // Taille du segment : jusqu'à la fin du fichier.
        let segment_at = bytes.windows(4).position(|window| window == [0x18, 0x53, 0x80, 0x67]).unwrap();
        let size = u64::from_be_bytes([0, bytes[segment_at + 5], bytes[segment_at + 6], bytes[segment_at + 7], bytes[segment_at + 8], bytes[segment_at + 9], bytes[segment_at + 10], bytes[segment_at + 11]]);
        assert_eq!(segment_at as u64 + 12 + size, bytes.len() as u64);
    };
    check(&file);
    let mut again = read_tags(&file.0).unwrap();
    again.set(TagKey::Comment, "Commentaire ajouté");
    let len = file.bytes().len();
    assert_eq!(write_tags(&file.0, &again, &WriteOptions::default()).unwrap(), WriteOutcome::InPlace);
    assert_eq!(file.bytes().len(), len);
    assert_eq!(read_tags(&file.0).unwrap().get(&TagKey::Comment), Some("Commentaire ajouté"));
    check(&file);
}

#[test]
fn popm_is_never_written_twice() {
    let (bytes, _) = mp3_file(4096, 0);
    let file = TempFile::new("popm.mp3", &bytes);
    let mut tags = read_tags(&file.0).unwrap();
    assert_eq!(tags.rating(), Some(0.8), "POPM 196 : 4 étoiles");
    tags.set(TagKey::Title, "Autre titre");
    write_tags(&file.0, &tags, &WriteOptions::default()).unwrap();
    let written = file.bytes();
    assert_eq!(written.windows(4).filter(|window| window == b"POPM").count(), 1);
    assert!(!contains(&written, b"POPM:"), "pas de TXXX « POPM: »");
    assert_eq!(read_tags(&file.0).unwrap().rating(), Some(0.8));
}

#[test]
fn original_id3v2_version_is_kept() {
    let original = WriteOptions { id3v2_version: Id3v2Version::Original, ..WriteOptions::default() };
    // Tag 2.3 : reste en 2.3.
    let (bytes, _) = mp3_file(4096, 0);
    let file = TempFile::new("keep-v23.mp3", &bytes);
    write_tags(&file.0, &edited(&file.0), &original).unwrap();
    assert_eq!(&file.bytes()[..4], b"ID3\x03");
    // Tag 2.4 : reste en 2.4.
    write_tags(&file.0, &read_tags(&file.0).unwrap(), &WriteOptions::default()).unwrap();
    assert_eq!(&file.bytes()[..4], b"ID3\x04");
    let mut tags = read_tags(&file.0).unwrap();
    tags.set(TagKey::Title, "Encore");
    write_tags(&file.0, &tags, &original).unwrap();
    assert_eq!(&file.bytes()[..4], b"ID3\x04");
    assert_eq!(read_tags(&file.0).unwrap().title(), Some("Encore"));
    // Sans tag : 2.3.
    let file = TempFile::new("keep-none.mp3", &mpeg_frames(6));
    let mut tags = Tags::default();
    tags.set(TagKey::Title, "Nouveau");
    write_tags(&file.0, &tags, &original).unwrap();
    assert_eq!(&file.bytes()[..4], b"ID3\x03");
    assert_eq!(read_tags(&file.0).unwrap().title(), Some("Nouveau"));
}

fn set_read_only(path: &std::path::Path, read_only: bool) {
    let mut permissions = std::fs::metadata(path).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(read_only);
    std::fs::set_permissions(path, permissions).unwrap();
}

#[test]
fn a_read_only_file_is_refused_unless_allowed_and_stays_read_only() {
    let allowed = WriteOptions { write_read_only: true, ..WriteOptions::default() };
    for (padding, outcome) in [(4096, WriteOutcome::InPlace), (0, WriteOutcome::Rewritten)] {
        let (bytes, frames) = flac_file(padding);
        let file = TempFile::new(&format!("read-only-{padding}.flac"), &bytes);
        set_read_only(&file.0, true);
        let tags = edited(&file.0);
        let refused = write_tags(&file.0, &tags, &WriteOptions::default()).unwrap_err();
        assert_eq!(refused.kind(), std::io::ErrorKind::PermissionDenied);
        assert_eq!(file.bytes(), bytes, "fichier intact");
        assert_eq!(write_tags(&file.0, &tags, &allowed).unwrap(), outcome);
        check_flac(&file, &frames);
        assert!(std::fs::metadata(&file.0).unwrap().permissions().readonly(), "attribut remis");
        set_read_only(&file.0, false);
    }
}

#[cfg(unix)]
#[test]
fn a_rewritten_file_keeps_its_permissions() {
    use std::os::unix::fs::PermissionsExt;
    let (bytes, frames) = flac_file(0);
    let file = TempFile::new("mode.flac", &bytes);
    std::fs::set_permissions(&file.0, std::fs::Permissions::from_mode(0o640)).unwrap();
    assert_eq!(write_tags(&file.0, &edited(&file.0), &WriteOptions::default()).unwrap(), WriteOutcome::Rewritten);
    check_flac(&file, &frames);
    assert_eq!(std::fs::metadata(&file.0).unwrap().permissions().mode() & 0o777, 0o640);
}

#[cfg(windows)]
#[test]
fn a_briefly_held_file_is_replaced_once_released() {
    use std::os::windows::fs::OpenOptionsExt;
    let (bytes, frames) = flac_file(0);
    let file = TempFile::new("held.flac", &bytes);
    // Ouvert sans partage de suppression, comme un indexeur : le renommage échoue tant qu'il le tient
    let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&file.0).unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        drop(held);
    });
    assert_eq!(write_tags(&file.0, &edited(&file.0), &WriteOptions::default()).unwrap(), WriteOutcome::Rewritten);
    release.join().unwrap();
    check_flac(&file, &frames);
}

#[path = "tag_parity_tests.rs"]
mod parity;
