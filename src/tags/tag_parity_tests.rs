//! Garanties des tags du bureau RustMusic 0.5, vérifiées avant qu'il passe à karbon-audio :
//! synonymes Vorbis purgés, champ vidé retiré de chaque bloc d'un MP3, priorité
//! ID3v2 > APEv2 > ID3v1, Latin-1 rendu octet pour octet, noms de `ARTISTS` et `CUESHEET`,
//! champs inconnus recopiés.

use super::*;
use crate::source::format::mpeg4::mpeg4_test_file::{TestLayout, atom};
use std::io::Cursor;

fn native(name: &str) -> TagKey {
    TagKey::Native(name.to_string())
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&byte| char::from(byte)).collect()
}

fn synchsafe(size: usize) -> [u8; 4] {
    [21, 14, 7, 0].map(|shift| (size >> shift) as u8 & 0x7F)
}

// ─── MP3 fabriqués (repris des tests du bureau) ──────────────────────────

fn audio_frames() -> Vec<u8> {
    let mut frame = vec![0u8; 417];
    frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
    frame.repeat(10)
}

/// ID3v2.4, textes en UTF-8.
fn id3v2(fields: &[(&str, &str)]) -> Vec<u8> {
    let frames: Vec<Vec<u8>> = fields.iter().map(|(id, text)| raw_frame(id.as_bytes(), &[&[3u8][..], text.as_bytes()].concat(), 4)).collect();
    raw_tag(4, &frames)
}

fn id3v1(title: &str, artist: &str, album: &str, year: &str, track: u8, genre: u8) -> Vec<u8> {
    let mut tag = vec![0u8; 128];
    tag[..3].copy_from_slice(b"TAG");
    for (start, text) in [(3, title), (33, artist), (63, album), (93, year)] {
        tag[start..start + text.len()].copy_from_slice(text.as_bytes());
    }
    tag[126] = track;
    tag[127] = genre;
    tag
}

/// APEv2 avec en-tête et pied ; valeurs en octets bruts.
fn apev2_raw(items: &[(&str, &[u8])]) -> Vec<u8> {
    let mut body = Vec::new();
    for (key, value) in items {
        body.extend((value.len() as u32).to_le_bytes());
        body.extend([0; 4]);
        body.extend_from_slice(key.as_bytes());
        body.push(0);
        body.extend_from_slice(value);
    }
    let edge = |flags: u32| {
        let mut edge = b"APETAGEX".to_vec();
        for value in [2000, body.len() as u32 + 32, items.len() as u32, flags] {
            edge.extend(value.to_le_bytes());
        }
        edge.extend([0; 8]);
        edge
    };
    [edge(0xA000_0000), body.clone(), edge(0x8000_0000)].concat()
}

fn apev2(items: &[(&str, &str)]) -> Vec<u8> {
    let raw: Vec<(&str, &[u8])> = items.iter().map(|(key, value)| (*key, value.as_bytes())).collect();
    apev2_raw(&raw)
}

/// Frame ID3v2 : en-tête de 6 octets en 2.2, tailles synchsafe en 2.4.
fn raw_frame(id: &[u8], body: &[u8], version: u8) -> Vec<u8> {
    let mut out = id.to_vec();
    match version {
        2 => out.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]),
        3 => out.extend_from_slice(&(body.len() as u32).to_be_bytes()),
        _ => out.extend(synchsafe(body.len())),
    }
    if version > 2 {
        out.extend([0, 0]);
    }
    out.extend_from_slice(body);
    out
}

fn raw_tag(version: u8, frames: &[Vec<u8>]) -> Vec<u8> {
    let body = frames.concat();
    let mut tag = vec![b'I', b'D', b'3', version, 0, 0];
    tag.extend(synchsafe(body.len()));
    tag.extend(body);
    tag
}

fn mp3(name: &str, blocks: &[Vec<u8>]) -> TempFile {
    TempFile::new(&format!("parity-{name}.mp3"), &blocks.concat())
}

/// Lit, modifie, écrit (ID3v2.4), vérifie l'audio et relit.
fn edit(file: &TempFile, change: impl FnOnce(&mut Tags)) -> Tags {
    let mut tags = read_tags(&file.0).unwrap();
    change(&mut tags);
    write_tags(&file.0, &tags, &WriteOptions::default()).unwrap();
    assert!(contains(&file.bytes(), &audio_frames()), "l'audio a changé");
    read_tags(&file.0).unwrap()
}

fn read(blocks: &[Vec<u8>]) -> Tags {
    read_tags_from(Cursor::new(blocks.concat())).unwrap()
}

// ─── 1. Synonymes Vorbis ──────────────────────────────────────────────────

fn streaminfo() -> Vec<u8> {
    let mut streaminfo = vec![0x10, 0x00, 0x10, 0x00, 0, 0, 0, 0, 0, 0];
    let packed: u64 = (44_100u64 << 44) | (1 << 41) | (15 << 36) | 44_100;
    streaminfo.extend_from_slice(&packed.to_be_bytes());
    streaminfo.extend_from_slice(&[0; 16]);
    streaminfo
}

fn comment(fields: &[&str]) -> Vec<u8> {
    let mut bytes = 6u32.to_le_bytes().to_vec();
    bytes.extend_from_slice(b"karbon");
    bytes.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    for field in fields {
        bytes.extend_from_slice(&(field.len() as u32).to_le_bytes());
        bytes.extend_from_slice(field.as_bytes());
    }
    bytes
}

/// FLAC : STREAMINFO, les blocs donnés, puis des « trames ».
fn flac(blocks: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let all: Vec<(u8, Vec<u8>)> = std::iter::once((0, streaminfo())).chain(blocks.iter().cloned()).collect();
    let mut file = b"fLaC".to_vec();
    for (index, (kind, content)) in all.iter().enumerate() {
        file.extend(flac_block(*kind, index + 1 == all.len(), content));
    }
    file.extend([0xFF, 0xF8, 0x69, 0x08].iter().copied().chain((0..3000).map(|index| (index % 251) as u8)));
    file
}

/// Blocs de métadonnées d'un FLAC : (type, contenu).
fn flac_blocks(bytes: &[u8]) -> Vec<(u8, Vec<u8>)> {
    let mut blocks = Vec::new();
    let mut position = 4;
    loop {
        let header = &bytes[position..position + 4];
        let len = u32::from_be_bytes([0, header[1], header[2], header[3]]) as usize;
        blocks.push((header[0] & 0x7F, bytes[position + 4..position + 4 + len].to_vec()));
        position += 4 + len;
        if header[0] & 0x80 != 0 {
            return blocks;
        }
    }
}

/// Champs `NOM=valeur` du bloc VORBIS_COMMENT.
fn flac_fields(bytes: &[u8]) -> Vec<String> {
    let blocks = flac_blocks(bytes);
    let (_, block) = blocks.iter().find(|(kind, _)| *kind == 4).expect("commentaires");
    let u32_at = |at: usize| u32::from_le_bytes(block[at..at + 4].try_into().unwrap()) as usize;
    let mut position = 4 + u32_at(0);
    let count = u32_at(position);
    position += 4;
    (0..count)
        .map(|_| {
            let len = u32_at(position);
            let field = String::from_utf8(block[position + 4..position + 4 + len].to_vec()).unwrap();
            position += 4 + len;
            field
        })
        .collect()
}

fn names(fields: &[String]) -> Vec<String> {
    fields.iter().map(|field| field.split_once('=').unwrap().0.to_string()).collect()
}

#[test]
fn vorbis_synonyms_are_read_as_common_fields() {
    let fields = ["TITLE=Titre", "ALBUM ARTIST=Groupe", "TRACK=3", "TOTALTRACKS=9", "DISK=1", "DISKTOTAL=2", "YEAR=1999"];
    let tags = read(&[flac(&[(4, comment(&fields))])]);
    assert_eq!(tags.album_artist(), Some("Groupe"));
    assert_eq!((tags.track_number(), tags.track_total()), (Some(3), Some(9)));
    assert_eq!((tags.disc_number(), tags.disc_total()), (Some(1), Some(2)));
    assert_eq!(tags.year(), Some(1999));
    for name in ["DISK", "DISKNUMBER", "DISKTOTAL"] {
        let tags = read(&[flac(&[(4, comment(&[&format!("{name}=4")]))])]);
        assert!(!tags.items().iter().any(|item| matches!(&item.key, TagKey::Native(_))), "{name} reste natif");
    }
    let tags = read(&[flac(&[(4, comment(&["DISKNUMBER=2/3"]))])]);
    assert_eq!((tags.disc_number(), tags.disc_total()), (Some(2), Some(3)));
}

#[test]
fn flac_synonyms_are_purged_when_a_field_is_set_or_cleared() {
    let fields = ["TITLE=Titre", "ALBUM ARTIST=Groupe", "TRACK=3", "TOTALTRACKS=9", "DISK=1", "DISKTOTAL=2", "YEAR=1999", "CUSTOM=garde"];
    let file = TempFile::new("parity-synonyms.flac", &flac(&[(4, comment(&fields)), (1, vec![0; 2048])]));
    let mut tags = read_tags(&file.0).unwrap();
    tags.set(TagKey::AlbumArtist, "Nouveau");
    tags.remove(&TagKey::DiscTotal);
    assert_eq!(write_tags(&file.0, &tags, &WriteOptions::default()).unwrap(), WriteOutcome::InPlace);
    let fields = flac_fields(&file.bytes());
    for expected in ["TITLE=Titre", "ALBUMARTIST=Nouveau", "TRACKNUMBER=3", "TRACKTOTAL=9", "DISCNUMBER=1", "DATE=1999", "CUSTOM=garde"] {
        assert!(fields.iter().any(|field| field == expected), "{expected} absent de {fields:?}");
    }
    let names = names(&fields);
    for stale in ["ALBUM ARTIST", "TRACK", "TOTALTRACKS", "DISK", "DISKTOTAL", "DISCTOTAL", "YEAR"] {
        assert!(!names.iter().any(|name| name == stale), "{stale} resté dans {fields:?}");
    }
    let mut unique = names.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), names.len(), "champ en double : {fields:?}");
}

#[test]
fn flac_duplicate_synonyms_collapse_and_are_replaced_together() {
    let fields = ["TRACKNUMBER=3/12", "TRACKTOTAL=12", "TOTALTRACKS=12", "ALBUMARTIST=A", "Album Artist=A"];
    let file = TempFile::new("parity-duplicates.flac", &flac(&[(4, comment(&fields))]));
    let mut tags = read_tags(&file.0).unwrap();
    assert_eq!(tags.get_all(&TagKey::TrackTotal), ["12"]);
    assert_eq!(tags.get_all(&TagKey::AlbumArtist), ["A"]);
    tags.set(TagKey::Title, "Titre");
    write_tags(&file.0, &tags, &WriteOptions::default()).unwrap();
    // « 3/12 » démêlé, une seule entrée par champ.
    let mut written = flac_fields(&file.bytes());
    written.sort();
    assert_eq!(written, ["ALBUMARTIST=A", "TITLE=Titre", "TRACKNUMBER=3", "TRACKTOTAL=12"]);

    // Deux totaux différents : les deux restent tant qu'on n'y touche pas, puis un seul.
    let file = TempFile::new("parity-conflict.flac", &flac(&[(4, comment(&["TRACKTOTAL=12", "TOTALTRACKS=13", "ALBUM ARTIST=X", "ALBUMARTIST=Y"]))]));
    let mut tags = read_tags(&file.0).unwrap();
    assert_eq!(tags.get_all(&TagKey::TrackTotal), ["12", "13"]);
    tags.set(TagKey::TrackTotal, "10");
    tags.remove(&TagKey::AlbumArtist);
    write_tags(&file.0, &tags, &WriteOptions::default()).unwrap();
    assert_eq!(flac_fields(&file.bytes()), ["TRACKTOTAL=10"]);
}

#[test]
fn ogg_synonyms_are_purged_on_write() {
    let file = TempFile::new("parity-synonyms.ogg", include_bytes!("../decoder/ogg/ogg_fixture_vorbis_stereo.ogg"));
    let mut tags = read_tags(&file.0).unwrap();
    // Synonymes posés tels quels, comme les écrirait un autre logiciel.
    tags.set(native("TOTALTRACKS"), "9");
    tags.set(native("ALBUM ARTIST"), "Groupe");
    tags.set(native("DISK"), "2");
    write_tags(&file.0, &tags, &WriteOptions::default()).unwrap();
    assert!(contains(&file.bytes(), b"TOTALTRACKS=9") && contains(&file.bytes(), b"ALBUM ARTIST=Groupe"));
    let mut tags = read_tags(&file.0).unwrap();
    assert_eq!((tags.track_total(), tags.album_artist(), tags.disc_number()), (Some(9), Some("Groupe"), Some(2)));
    tags.set(TagKey::AlbumArtist, "Autre");
    tags.remove(&TagKey::DiscNumber);
    write_tags(&file.0, &tags, &WriteOptions::default()).unwrap();
    check_ogg_pages(&file.bytes());
    let bytes = file.bytes();
    for stale in [&b"TOTALTRACKS="[..], b"ALBUM ARTIST=", b"DISK=", b"DISCNUMBER="] {
        assert!(!contains(&bytes, stale), "{} resté", String::from_utf8_lossy(stale));
    }
    assert!(contains(&bytes, b"TRACKTOTAL=9") && contains(&bytes, b"ALBUMARTIST=Autre"));
}

// ─── 2. Champ vidé retiré de chaque bloc d'un MP3 ─────────────────────────

#[test]
fn fields_held_only_by_the_id3v1_survive_an_edit() {
    let mut tail = id3v1("Vieux titre", "Artiste", "Album", "1999", 5, 24);
    tail[97..108].copy_from_slice(b"Commentaire");
    let file = mp3("survive", &[id3v2(&[("TIT2", "Titre")]), audio_frames(), tail]);
    for text in ["Nouveau", "Encore un autre, réécrit sur place"] {
        let tags = edit(&file, |tags| tags.set(TagKey::Title, text));
        assert_eq!(tags.title(), Some(text));
        assert_eq!((tags.artist(), tags.album()), (Some("Artiste"), Some("Album")));
        assert_eq!((tags.year(), tags.get(&TagKey::Genre)), (Some(1999), Some("Soundtrack")));
        assert_eq!((tags.track_number(), tags.get(&TagKey::Comment)), (Some(5), Some("Commentaire")));
    }
    let bytes = file.bytes();
    let block = &bytes[bytes.len() - 128..];
    assert_eq!((&block[..3], &block[33..40], &block[97..108], block[126]), (&b"TAG"[..], &b"Artiste"[..], &b"Commentaire"[..], 5));
}

#[test]
fn a_cleared_field_is_removed_from_every_block() {
    let ape = apev2(&[("Album", "Album APE"), ("Track", "5/9"), ("Genre", "Jazz"), ("REPLAYGAIN_TRACK_GAIN", "-3.2 dB")]);
    let tail = id3v1("Titre", "Artiste", "Album v1", "1999", 5, 24);
    let file = mp3("clear", &[id3v2(&[("TIT2", "Titre"), ("TALB", "Album"), ("TCON", "Rock"), ("TDRC", "2001")]), audio_frames(), ape, tail]);
    let tags = edit(&file, |tags| {
        for key in [TagKey::Album, TagKey::Genre, TagKey::Date, TagKey::TrackNumber, TagKey::TrackTotal] {
            tags.remove(&key);
        }
    });
    assert_eq!((tags.album(), tags.get(&TagKey::Genre), tags.get(&TagKey::Date)), (None, None, None));
    assert_eq!((tags.track_number(), tags.track_total()), (None, None));
    assert_eq!((tags.title(), tags.artist()), (Some("Titre"), Some("Artiste")));
    let bytes = file.bytes();
    assert!(contains(&bytes, b"REPLAYGAIN_TRACK_GAIN"), "le gain d'mp3gain reste");
    for gone in [&b"Album APE"[..], b"Album v1", b"TALB", b"TCON", b"TDRC", b"TRCK", b"Track\0", b"Genre\0", b"Album\0"] {
        assert!(!contains(&bytes, gone), "{} resté", String::from_utf8_lossy(gone));
    }
    let block = &bytes[bytes.len() - 128..];
    assert!(block[63..97].iter().all(|&byte| byte == 0), "album et année vidés dans l'ID3v1");
    assert_eq!((block[126], block[127]), (0, 255), "piste et genre vidés dans l'ID3v1");
}

#[test]
fn one_half_of_the_track_pair_keeps_the_other() {
    let file = mp3("pair", &[id3v2(&[("TIT2", "Titre")]), audio_frames(), apev2(&[("Track", "5/9")])]);
    let tags = edit(&file, |tags| tags.set(TagKey::TrackNumber, "6"));
    assert_eq!((tags.track_number(), tags.track_total()), (Some(6), Some(9)));
    assert!(contains(&file.bytes(), b"Track\x006/9"), "APEv2 accordé");
}

#[test]
fn an_empty_id3v1_does_not_become_blues() {
    let mut empty = vec![0u8; 128];
    empty[..3].copy_from_slice(b"TAG");
    let file = mp3("blues", &[id3v2(&[("TIT2", "Titre")]), audio_frames(), empty]);
    assert_eq!(edit(&file, |tags| tags.set(TagKey::Title, "Nouveau")).get(&TagKey::Genre), None);
    assert_eq!(file.bytes().last(), Some(&255));
}

#[test]
fn an_ape_header_is_not_rewritten_as_an_id3v1() {
    let ape = apev2(&[("MP3GAIN_MINMAX", "100,200"), ("REPLAYGAIN_TRACK_GAIN", "-3.2 dB")]);
    let file = mp3("trap", &[id3v2(&[("TIT2", "Titre")]), audio_frames(), ape]);
    let tags = edit(&file, |tags| tags.set(TagKey::Title, "Nouveau"));
    assert_eq!((tags.title(), tags.get(&TagKey::Comment), tags.get(&TagKey::Genre)), (Some("Nouveau"), None, None));
    let bytes = file.bytes();
    assert!(bytes[bytes.len() - 32..].starts_with(b"APETAGEX"), "aucun ID3v1 ajouté");
    assert!(contains(&bytes, b"MP3GAIN_MINMAX\0100,200"));
}

#[test]
fn a_damaged_ape_block_does_not_stop_an_edit() {
    let mut ape = apev2(&[("Title", "Titre APE")]);
    let count = ape.len() - 16;
    ape[count] = 9;
    let file = mp3("damaged", &[id3v2(&[("TIT2", "Titre")]), audio_frames(), ape]);
    assert_eq!(edit(&file, |tags| tags.set(TagKey::Title, "Nouveau")).title(), Some("Nouveau"));
}

// ─── 3. Priorité ID3v2 > APEv2 > ID3v1 (#112) ─────────────────────────────

#[test]
fn id3v2_wins_over_a_trailing_id3v1() {
    let tags = read(&[id3v2(&[("TIT2", "Bonjour Việt Nam")]), audio_frames(), id3v1("Bonjour Vi?t Nam", "", "", "", 0, 255)]);
    assert_eq!(tags.title(), Some("Bonjour Việt Nam"));
}

#[test]
fn missing_and_empty_fields_come_from_the_id3v1() {
    let head = id3v2(&[("TIT2", "Un titre de plus de trente caractères"), ("TALB", ""), ("TRCK", "17")]);
    let tags = read(&[head, audio_frames(), id3v1("Un titre de plus de trente car", "Artiste", "Album   ", "1999", 5, 24)]);
    assert_eq!(tags.title(), Some("Un titre de plus de trente caractères"));
    assert_eq!((tags.artist(), tags.album()), (Some("Artiste"), Some("Album")));
    assert_eq!((tags.year(), tags.get(&TagKey::Genre)), (Some(1999), Some("Soundtrack")));
    assert_eq!(tags.track_number(), Some(17));
}

#[test]
fn an_mp3gain_block_does_not_hide_the_tags() {
    let gain = apev2(&[("MP3GAIN_MINMAX", "100,200"), ("REPLAYGAIN_TRACK_GAIN", "-3.200000 dB")]);
    let head = id3v2(&[("TIT2", "Titre"), ("TPE1", "Artiste"), ("TDRC", "2001")]);
    let tags = read(&[head.clone(), audio_frames(), gain.clone()]);
    assert_eq!((tags.title(), tags.artist(), tags.year()), (Some("Titre"), Some("Artiste"), Some(2001)));
    let tags = read(&[head, audio_frames(), gain, id3v1("Titre v1", "", "Album v1", "1999", 5, 255)]);
    assert_eq!((tags.title(), tags.album(), tags.year()), (Some("Titre"), Some("Album v1"), Some(2001)));
    assert_eq!(tags.replay_gain().track_gain, Some(-3.2));
}

#[test]
fn an_ape_block_comes_after_the_id3v2_and_before_the_id3v1() {
    let ape = apev2(&[("Title", "Titre APE"), ("Artist", "Artiste APE"), ("Album", "Album APE")]);
    let tags = read(&[id3v2(&[("TIT2", "Titre")]), audio_frames(), ape, id3v1("Titre v1", "Artiste v1", "Album v1", "1999", 0, 255)]);
    assert_eq!((tags.title(), tags.artist(), tags.album()), (Some("Titre"), Some("Artiste APE"), Some("Album APE")));
    assert_eq!(tags.year(), Some(1999));
}

#[test]
fn an_empty_id3v1_adds_nothing() {
    let mut empty = vec![0u8; 128];
    empty[..3].copy_from_slice(b"TAG");
    let tags = read(&[id3v2(&[("TIT2", "Titre")]), audio_frames(), empty.clone()]);
    assert_eq!((tags.title(), tags.get(&TagKey::Genre), tags.track_number()), (Some("Titre"), None, None));
    let tags = read(&[audio_frames(), empty]);
    assert_eq!((tags.title(), tags.get(&TagKey::Genre), tags.track_number()), (None, None, None));
}

#[test]
fn an_ape_header_is_not_read_as_an_id3v1() {
    let ape = apev2(&[("MP3GAIN_MINMAX", "100,200"), ("REPLAYGAIN_TRACK_GAIN", "-3.2 dB")]);
    assert_eq!(ape.len(), 131, "« TAG » tombe à 128 octets de la fin");
    let tags = read(&[id3v2(&[("TIT2", "Titre")]), audio_frames(), ape]);
    assert_eq!((tags.title(), tags.get(&TagKey::Comment), tags.get(&TagKey::Genre)), (Some("Titre"), None, None));
}

// ─── 4. Latin-1 rendu octet pour octet ────────────────────────────────────

/// Octets 0x80 à 0xFF : C1 (0x80-0x9F) que Windows-1252 emploie, puis lettres.
fn high_bytes() -> Vec<u8> {
    (0x80..=0xFF).collect()
}

#[test]
fn id3v1_bytes_are_read_one_to_one() {
    let mut tail = vec![0u8; 128];
    tail[..3].copy_from_slice(b"TAG");
    let (title, artist, album): (Vec<u8>, Vec<u8>, Vec<u8>) = ((0x80..=0x9D).collect(), (0xC0..=0xDD).collect(), (0xDE..=0xFB).collect());
    tail[3..33].copy_from_slice(&title);
    tail[33..63].copy_from_slice(&artist);
    tail[63..93].copy_from_slice(&album);
    tail[97..101].copy_from_slice(&[0xFC, 0xFD, 0xFE, 0xFF]);
    tail[127] = 255;
    let tags = read(&[audio_frames(), tail]);
    assert_eq!(tags.title(), Some(latin1(&title).as_str()));
    assert_eq!(tags.artist(), Some(latin1(&artist).as_str()));
    assert_eq!(tags.album(), Some(latin1(&album).as_str()));
    assert_eq!(tags.get(&TagKey::Comment), Some(latin1(&[0xFC, 0xFD, 0xFE, 0xFF]).as_str()));
}

#[test]
fn id3v2_latin1_frames_are_read_one_to_one_in_every_version() {
    let high = high_bytes();
    for version in [2u8, 3, 4] {
        let ids: [&[u8]; 3] = if version == 2 { [b"TT2", b"TXX", b"COM"] } else { [b"TIT2", b"TXXX", b"COMM"] };
        let frames = [
            raw_frame(ids[0], &[&[0u8][..], &high].concat(), version),
            raw_frame(ids[1], &[&[0u8][..], b"Note\xE9\0", &[0x92, 0x9C, 0xC0]].concat(), version),
            raw_frame(ids[2], &[&[0u8][..], b"eng\0", &[0x92, 0xE9]].concat(), version),
        ];
        let tags = read(&[raw_tag(version, &frames), audio_frames()]);
        assert_eq!(tags.title(), Some(latin1(&high).as_str()), "v2.{version}");
        assert_eq!(tags.get(&native("Note\u{E9}")), Some("\u{92}\u{9C}\u{C0}"), "v2.{version}");
        assert_eq!(tags.get(&TagKey::Comment), Some("\u{92}\u{E9}"), "v2.{version}");
    }
}

#[test]
fn ape_text_that_is_not_utf8_is_read_as_latin1() {
    let ape = apev2_raw(&[("Title", &[0x92, 0xC0, 0xE9]), ("Artist", "Café".as_bytes()), ("Album", b"Un\0\x9CDeux")]);
    let tags = read(&[audio_frames(), ape]);
    assert_eq!(tags.title(), Some("\u{92}\u{C0}\u{E9}"));
    assert_eq!(tags.artist(), Some("Café"), "UTF-8 valide gardé");
    assert_eq!(tags.get_all(&TagKey::Album), ["Un", "\u{9C}Deux"]);
}

/// ID3v2.3 placé en fin de DSF, désigné par l'en-tête.
fn dsf_with_id3(tag: &[u8]) -> Vec<u8> {
    let mut file = dsf_file();
    let pointer = file.len() as u64;
    file.extend_from_slice(tag);
    let len = file.len() as u64;
    file[12..20].copy_from_slice(&len.to_le_bytes());
    file[20..28].copy_from_slice(&pointer.to_le_bytes());
    file
}

/// Chunk `ID3 ` ajouté en fin de DFF.
fn dff_with_id3(tag: &[u8]) -> Vec<u8> {
    let mut file = dff_file();
    file.extend_from_slice(b"ID3 ");
    file.extend_from_slice(&(tag.len() as u64).to_be_bytes());
    file.extend_from_slice(tag);
    if tag.len() % 2 == 1 {
        file.push(0);
    }
    let size = (file.len() - 12) as u64;
    file[4..12].copy_from_slice(&size.to_be_bytes());
    file
}

#[test]
fn dsf_and_dff_latin1_frames_are_read_one_to_one() {
    let high = high_bytes();
    let tag = raw_tag(3, &[raw_frame(b"TIT2", &[&[0u8][..], &high].concat(), 3)]);
    for (name, bytes) in [("dsf", dsf_with_id3(&tag)), ("dff", dff_with_id3(&tag))] {
        assert_eq!(read(&[bytes]).title(), Some(latin1(&high).as_str()), "{name}");
    }
}

#[test]
fn latin1_text_keeps_its_bytes_through_an_id3v2_3_write() {
    let high = high_bytes();
    let tag = raw_tag(3, &[raw_frame(b"TIT2", &[&[0u8][..], &high].concat(), 3), raw_frame(b"TPE1", b"\0Artiste", 3)]);
    let file = mp3("latin1", &[tag, audio_frames()]);
    let options = WriteOptions { id3v2_version: Id3v2Version::V23, ..WriteOptions::default() };
    let mut tags = read_tags(&file.0).unwrap();
    tags.set(TagKey::Artist, "Autre");
    write_tags(&file.0, &tags, &options).unwrap();
    assert!(contains(&file.bytes(), &raw_frame(b"TIT2", &[&[0u8][..], &high].concat(), 3)), "même frame, octet pour octet");
    // En 2.4 (UTF-8), les caractères restent les mêmes : la réparation du code page reste possible.
    let tags = read_tags(&file.0).unwrap();
    write_tags(&file.0, &tags, &WriteOptions::default()).unwrap();
    assert_eq!(read_tags(&file.0).unwrap().title(), Some(latin1(&high).as_str()));
}

// ─── 5. ARTISTS et CUESHEET ───────────────────────────────────────────────

const CUE: &str = "REM GENRE Rock\nFILE \"album.flac\" WAVE\n  TRACK 01 AUDIO\n    TITLE \"Un\"\n    INDEX 01 00:00:00\n";

fn check_natives(tags: &Tags, what: &str) {
    assert_eq!(tags.get_all(&native("ARTISTS")), ["Un", "Deux"], "{what}");
    assert_eq!(tags.get(&native("CUESHEET")), Some(CUE), "{what}");
}

#[test]
fn artists_and_cuesheet_keep_a_native_name_when_read() {
    // Vorbis et APEv2 : nom en majuscules, quelle que soit la casse du fichier.
    let tags = read(&[flac(&[(4, comment(&["ARTISTS=Un", "artists=Deux", &format!("CueSheet={CUE}")]))])]);
    check_natives(&tags, "Vorbis");
    let tags = read(&[audio_frames(), apev2(&[("Artists", "Un\0Deux"), ("Cuesheet", CUE)])]);
    check_natives(&tags, "APEv2");
    // TXXX : description telle quelle.
    let frames = [
        raw_frame(b"TXXX", &[&[3u8][..], b"ARTISTS\0Un\0Deux"].concat(), 4),
        raw_frame(b"TXXX", &[&[3u8][..], b"CUESHEET\0", CUE.as_bytes()].concat(), 4),
    ];
    check_natives(&read(&[raw_tag(4, &frames), audio_frames()]), "TXXX");
    let tags = read(&[raw_tag(3, &[raw_frame(b"TXXX", b"\0Artists\0Un", 3)]), audio_frames()]);
    assert_eq!((tags.get(&native("Artists")), tags.get(&native("ARTISTS"))), (Some("Un"), None));
}

/// Écrit ARTISTS et CUESHEET, relit, réécrit sans changement et relit.
fn round_trip(file: &TempFile, options: &WriteOptions, what: &str) {
    let mut tags = read_tags(&file.0).unwrap();
    tags.set_all(native("ARTISTS"), vec!["Un".into(), "Deux".into()]);
    tags.set(native("CUESHEET"), CUE);
    write_tags(&file.0, &tags, options).unwrap();
    let tags = read_tags(&file.0).unwrap();
    check_natives(&tags, what);
    write_tags(&file.0, &tags, options).unwrap();
    check_natives(&read_tags(&file.0).unwrap(), what);
}

#[test]
fn artists_and_cuesheet_survive_a_round_trip_in_every_format() {
    let v23 = WriteOptions { id3v2_version: Id3v2Version::V23, ..WriteOptions::default() };
    let v24 = WriteOptions::default();
    let (mp4, _) = alac_mp4(&TestLayout::default());
    let files = [
        ("flac", TempFile::new("parity-natives.flac", &flac(&[(4, comment(&["TITLE=Titre"]))])), &v24),
        ("ogg", TempFile::new("parity-natives.ogg", include_bytes!("../decoder/ogg/ogg_fixture_vorbis_stereo.ogg")), &v24),
        ("mp3 2.4", mp3("natives-24", &[id3v2(&[("TIT2", "Titre")]), audio_frames()]), &v24),
        ("mp3 2.3", mp3("natives-23", &[id3v2(&[("TIT2", "Titre")]), audio_frames()]), &v23),
        ("m4a", TempFile::new("parity-natives.m4a", &mp4), &v24),
        ("dsf", TempFile::new("parity-natives.dsf", &dsf_file()), &v24),
        ("dff", TempFile::new("parity-natives.dff", &dff_file()), &v24),
    ];
    for (what, file, options) in &files {
        round_trip(file, options, what);
    }
    // Champ libre MP4 : `----:com.apple.iTunes:ARTISTS`, une box `data` par valeur.
    let bytes = files[4].1.bytes();
    assert!(contains(&bytes, b"name\0\0\0\0ARTISTS"));

    // APEv2 de fin d'un MP3 : item `ARTISTS` à deux valeurs séparées par un octet nul.
    let file = mp3("natives-ape", &[id3v2(&[("TIT2", "Titre")]), audio_frames(), apev2(&[("Artists", "Un\0Deux"), ("Cuesheet", CUE)])]);
    check_natives(&read_tags(&file.0).unwrap(), "APEv2 lu");
    let tags = edit(&file, |tags| tags.set(TagKey::Title, "Nouveau"));
    check_natives(&tags, "APEv2 réécrit");
    // Items gardés tels quels (l'APE n'a pas de titre), sans copie dans l'ID3v2.
    let bytes = file.bytes();
    let ape = bytes.windows(8).position(|window| window == b"APETAGEX").unwrap();
    assert!(contains(&bytes[ape..], b"Artists\0Un\0Deux"));
    assert!(contains(&bytes[ape..], format!("Cuesheet\0{CUE}").as_bytes()));
    assert!(!contains(&bytes[..ape], b"ARTISTS"));
}

// ─── 6. Champs inconnus recopiés ──────────────────────────────────────────

const GEOB: &[u8] = b"\0application/x-test\0f.bin\0Objet\0\x01\x02\x03\x04";
const PRIV: &[u8] = b"WM/Prive\0\x01\x02\x03";
const POPM: &[u8] = b"moi@exemple\0\xC4\0\0\0\x05";
const UFID: &[u8] = b"http://exemple.org\0id-42";
const PCNT: &[u8] = b"\0\0\0\x2A";

fn chap(id: &str, start_ms: u32, end_ms: u32, title: &str, version: u8) -> Vec<u8> {
    let mut body = id.as_bytes().to_vec();
    body.push(0);
    for value in [start_ms, end_ms, u32::MAX, u32::MAX] {
        body.extend_from_slice(&value.to_be_bytes());
    }
    body.extend(raw_frame(b"TIT2", &[&[3u8][..], title.as_bytes()].concat(), version));
    raw_frame(b"CHAP", &body, version)
}

fn ctoc(children: &[&str], version: u8) -> Vec<u8> {
    let mut body = b"toc\0\x03".to_vec();
    body.push(children.len() as u8);
    for child in children {
        body.extend_from_slice(child.as_bytes());
        body.push(0);
    }
    body.extend(raw_frame(b"TIT2", b"\x03Table", version));
    raw_frame(b"CTOC", &body, version)
}

/// Tag aux frames que le modèle ne représente pas ; un titre de chapitre de plus de 127
/// octets donne une taille différente en synchsafe.
fn unknown_frames_tag(version: u8) -> (Vec<u8>, String) {
    let long_title = "Chapitre au titre très long ".repeat(12);
    let frames = [
        raw_frame(b"TIT2", b"\0Titre", version),
        raw_frame(b"POPM", POPM, version),
        raw_frame(b"PRIV", PRIV, version),
        raw_frame(b"GEOB", GEOB, version),
        raw_frame(b"UFID", UFID, version),
        raw_frame(b"PCNT", PCNT, version),
        raw_frame(b"TXXX", b"\0MON_CHAMP\0valeur", version),
        chap("ch1", 0, 60_000, &long_title, version),
        chap("ch2", 60_000, 120_000, "Second", version),
        ctoc(&["ch1", "ch2"], version),
    ];
    (raw_tag(version, &frames), long_title)
}

fn check_unknown_frames(path: &std::path::Path, long_title: &str, what: &str) {
    let bytes = std::fs::read(path).unwrap();
    for (name, body) in [("POPM", POPM), ("PRIV", PRIV), ("GEOB", GEOB), ("UFID", UFID), ("PCNT", PCNT)] {
        assert!(contains(&bytes, body), "{what} : {name} perdu");
    }
    let tags = read_tags(path).unwrap();
    assert_eq!(tags.title(), Some("Nouveau"), "{what}");
    assert_eq!(tags.get(&native("MON_CHAMP")), Some("valeur"), "{what}");
    assert_eq!(tags.rating(), Some(0.8), "{what}");
    let chapters = read_chapters(path).unwrap();
    let titles: Vec<&str> = chapters.iter().map(|chapter| chapter.title.as_deref().unwrap_or("")).collect();
    assert_eq!(titles, [long_title.trim(), "Second"], "{what}");
    assert_eq!(chapters[1].end_seconds, Some(120.0), "{what}");
}

#[test]
fn mp3_unknown_frames_and_chapters_survive_any_version_change() {
    for source in [3u8, 4] {
        for (target, version) in [("2.3", Id3v2Version::V23), ("2.4", Id3v2Version::V24)] {
            let (tag, long_title) = unknown_frames_tag(source);
            let file = mp3(&format!("unknown-{source}-{target}"), &[tag, audio_frames()]);
            let options = WriteOptions { id3v2_version: version, ..WriteOptions::default() };
            let mut tags = read_tags(&file.0).unwrap();
            tags.set(TagKey::Title, "Nouveau");
            write_tags(&file.0, &tags, &options).unwrap();
            let what = format!("2.{source} vers {target}");
            check_unknown_frames(&file.0, &long_title, &what);
            // Écriture suivante, sur place.
            let tags = read_tags(&file.0).unwrap();
            assert_eq!(write_tags(&file.0, &tags, &options).unwrap(), WriteOutcome::InPlace, "{what}");
            check_unknown_frames(&file.0, &long_title, &what);
        }
    }
}

#[test]
fn dsf_and_dff_unknown_frames_survive_a_write() {
    let (tag, long_title) = unknown_frames_tag(3);
    for (name, bytes) in [("dsf", dsf_with_id3(&tag)), ("dff", dff_with_id3(&tag))] {
        let file = TempFile::new(&format!("parity-unknown.{name}"), &bytes);
        for _ in 0..2 {
            let mut tags = read_tags(&file.0).unwrap();
            tags.set(TagKey::Title, "Nouveau");
            write_tags(&file.0, &tags, &WriteOptions::default()).unwrap();
            let bytes = file.bytes();
            for (frame, body) in [("POPM", POPM), ("PRIV", PRIV), ("GEOB", GEOB), ("UFID", UFID), ("PCNT", PCNT)] {
                assert!(contains(&bytes, body), "{name} : {frame} perdu");
            }
            let tags = read_tags(&file.0).unwrap();
            assert_eq!((tags.title(), tags.get(&native("MON_CHAMP"))), (Some("Nouveau"), Some("valeur")), "{name}");
            assert!(contains(&bytes, long_title.as_bytes()), "{name} : chapitre perdu");
        }
    }
}

#[test]
fn flac_unknown_blocks_and_fields_survive_a_write() {
    let application = b"TEST\x01\x02\x03".to_vec();
    let cuesheet: Vec<u8> = (0..432u32).map(|index| (index % 7) as u8).collect();
    let reserved = b"bloc reserve".to_vec();
    let blocks = [(2, application.clone()), (4, comment(&["TITLE=Titre", "INCONNU=garde", "inconnu2=aussi"])), (5, cuesheet.clone()), (9, reserved.clone())];
    for padding in [true, false] {
        let mut blocks = blocks.to_vec();
        if padding {
            blocks.push((1, vec![0; 4096]));
        }
        let file = TempFile::new(&format!("parity-unknown-{padding}.flac"), &flac(&blocks));
        let mut tags = read_tags(&file.0).unwrap();
        tags.set(TagKey::Title, "Nouveau");
        let outcome = write_tags(&file.0, &tags, &WriteOptions::default()).unwrap();
        assert_eq!(outcome, if padding { WriteOutcome::InPlace } else { WriteOutcome::Rewritten });
        let written = flac_blocks(&file.bytes());
        for (kind, content) in [(2u8, &application), (5, &cuesheet), (9, &reserved)] {
            assert!(written.iter().any(|(found, bytes)| *found == kind && bytes == content), "bloc {kind} perdu");
        }
        let tags = read_tags(&file.0).unwrap();
        assert_eq!((tags.get(&native("INCONNU")), tags.get(&native("INCONNU2"))), (Some("garde"), Some("aussi")));
    }
}

fn mp4_data(data_type: u32, value: &[u8]) -> Vec<u8> {
    atom(b"data", &[&data_type.to_be_bytes()[..], &[0; 4], value].concat())
}

/// Insère des items au début de `ilst` et agrandit ses parents (`moov` en fin de fichier).
fn insert_into_ilst(file: &mut Vec<u8>, items: &[u8]) {
    let last = |bytes: &[u8], kind: &[u8; 4]| bytes.windows(4).rposition(|window| window == kind).unwrap() - 4;
    let ilst = last(file, b"ilst");
    let mut boxes = vec![ilst];
    for kind in [b"meta", b"udta", b"moov"] {
        let below = *boxes.last().unwrap();
        boxes.push(last(&file[..below], kind));
    }
    for start in boxes {
        let size = u32::from_be_bytes(file[start..start + 4].try_into().unwrap()) + items.len() as u32;
        file[start..start + 4].copy_from_slice(&size.to_be_bytes());
    }
    file.splice(ilst + 8..ilst + 8, items.iter().copied());
}

#[test]
fn mp4_unknown_atoms_survive_a_write() {
    let layout = TestLayout { moov_last: true, smpb: Some(" 00000000 00000840 000001A8 0000000000005000".into()), ..TestLayout::default() };
    let (mut bytes, _) = alac_mp4(&layout);
    let freeform = [atom(b"mean", b"\0\0\0\0org.exemple"), atom(b"name", b"\0\0\0\0Maison"), mp4_data(1, b"valeur")].concat();
    let unknown = [
        atom(b"stik", &mp4_data(21, &[1])),
        atom(b"plID", &mp4_data(21, &[0, 0, 0, 0, 0, 0, 0x30, 0x39])),
        atom(b"xbin", &mp4_data(0, &[1, 2, 3, 4, 5])),
        atom(b"----", &freeform),
    ];
    insert_into_ilst(&mut bytes, &unknown.concat());
    let file = TempFile::new("parity-unknown.m4a", &bytes);
    let planes = decoded(&file.0);
    assert_eq!(read_tags(&file.0).unwrap().get(&native("Maison")), Some("valeur"));
    for _ in 0..2 {
        let mut tags = read_tags(&file.0).unwrap();
        tags.set(TagKey::Title, "Nouveau");
        write_tags(&file.0, &tags, &WriteOptions::default()).unwrap();
        let written = file.bytes();
        for item in &unknown {
            assert!(contains(&written, item), "atome {} perdu", String::from_utf8_lossy(&item[4..8]));
        }
        assert_eq!(read_tags(&file.0).unwrap().title(), Some("Nouveau"));
        assert_eq!(decoded(&file.0), planes, "audio identique");
    }
}

#[path = "tag_block_tests.rs"]
mod blocks;
