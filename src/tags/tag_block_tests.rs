//! Blocs APE d'un MP3 gardés bloc par bloc, APE abîmé laissé tel quel, images des M4A,
//! date complète dans `TDAT`, types MIME des images rangés.

use super::*;

const JPEG: &[u8] = b"\xFF\xD8\xFF\xE0fausse image jpeg";
const WEBP: &[u8] = b"RIFF\x10\0\0\0WEBPVP8 fausse";

/// Position du bloc APE (son en-tête) dans le fichier.
fn ape_start(bytes: &[u8]) -> usize {
    bytes.windows(8).position(|window| window == b"APETAGEX").expect("bloc APE")
}

fn mp3gain_ape() -> Vec<u8> {
    apev2(&[("Title", "Titre"), ("MP3GAIN_MINMAX", "100,200"), ("MP3GAIN_UNDO", "+004,+004,N"), ("REPLAYGAIN_TRACK_GAIN", "-3.200000 dB")])
}

// ─── 1. Chaque bloc garde ses champs ──────────────────────────────────────

#[test]
fn an_unrelated_edit_leaves_the_ape_block_byte_for_byte() {
    let ape = mp3gain_ape();
    let file = mp3("ape-same", &[id3v2(&[("TIT2", "Titre"), ("TPE1", "Artiste")]), audio_frames(), ape.clone()]);
    let tags = edit(&file, |tags| tags.set(TagKey::Artist, "Autre"));
    assert_eq!(tags.artist(), Some("Autre"));
    assert_eq!(tags.replay_gain().track_gain, Some(-3.2), "gain toujours lu");
    let bytes = file.bytes();
    let start = ape_start(&bytes);
    assert_eq!(&bytes[start..], &ape[..], "bloc APE identique");
    assert!(!contains(&bytes[..start], b"MP3GAIN"), "champs d'mp3gain absents de l'ID3v2");
    assert!(!contains(&bytes[..start], b"REPLAYGAIN"), "gain absent de l'ID3v2");

    // Une pochette ajoutée va dans l'ID3v2 seulement.
    let tags = edit(&file, |tags| {
        tags.pictures.push(Picture { kind: PictureKind::FrontCover, mime: "image/png".into(), description: String::new(), data: PictureData::Loaded(PNG.to_vec()) });
    });
    assert_eq!(load_picture(&mut std::fs::File::open(&file.0).unwrap(), tags.front_cover().unwrap()).unwrap(), PNG);
    let bytes = file.bytes();
    assert_eq!(&bytes[ape_start(&bytes)..], &ape[..], "aucune pochette ajoutée à l'APE");
}

#[test]
fn a_common_field_is_updated_where_it_exists_and_cleared_everywhere() {
    let file = mp3("ape-update", &[id3v2(&[("TIT2", "Titre")]), audio_frames(), mp3gain_ape()]);
    let tags = edit(&file, |tags| tags.set(TagKey::Title, "Nouveau"));
    assert_eq!(tags.title(), Some("Nouveau"));
    let bytes = file.bytes();
    let start = ape_start(&bytes);
    assert!(contains(&bytes[start..], b"Title\0Nouveau"), "titre de l'APE mis à jour");
    assert!(contains(&bytes[start..], b"MP3GAIN_MINMAX\x00100,200") && contains(&bytes[start..], b"MP3GAIN_UNDO\0+004,+004,N"));
    assert!(!contains(&bytes[..start], b"MP3GAIN"));

    // Champ propre à l'APE vidé : retiré de l'APE.
    let tags = edit(&file, |tags| tags.remove(&TagKey::ReplayGainTrackGain));
    assert_eq!(tags.replay_gain().track_gain, None);
    assert!(!contains(&file.bytes(), b"REPLAYGAIN_TRACK_GAIN"));
    assert!(contains(&file.bytes(), b"MP3GAIN_MINMAX\x00100,200"));
}

#[test]
fn an_ape_cover_is_kept_then_replaced_in_place() {
    let mut cover = b"cover.png\0".to_vec();
    cover.extend_from_slice(PNG);
    let mut ape = apev2_raw(&[("Cover Art (Front)", &cover), ("MP3GAIN_MINMAX", b"100,200")]);
    // Item binaire : ses drapeaux (après l'en-tête et la taille) à 2.
    ape[32 + 4] = 2;
    let file = mp3("ape-cover", &[id3v2(&[("TIT2", "Titre")]), audio_frames(), ape.clone()]);
    let tags = edit(&file, |tags| tags.set(TagKey::Title, "Nouveau"));
    assert_eq!(tags.pictures.len(), 1, "pochette de l'APE lue");
    let bytes = file.bytes();
    let start = ape_start(&bytes);
    assert_eq!(&bytes[start..], &ape[..], "APE sans titre : intact");
    assert!(!contains(&bytes[..start], b"APIC"), "pochette pas recopiée dans l'ID3v2");

    // Pochette remplacée : l'item de l'APE suit, l'ID3v2 la reçoit aussi.
    let tags = edit(&file, |tags| {
        tags.pictures = vec![Picture { kind: PictureKind::FrontCover, mime: "image/jpeg".into(), description: String::new(), data: PictureData::Loaded(JPEG.to_vec()) }];
    });
    assert_eq!(load_picture(&mut std::fs::File::open(&file.0).unwrap(), tags.front_cover().unwrap()).unwrap(), JPEG);
    let bytes = file.bytes();
    let start = ape_start(&bytes);
    assert!(contains(&bytes[start..], &[b"Cover Art (Front)\0cover.png\0", JPEG].concat()));
    assert!(!contains(&bytes, PNG), "ancienne pochette partie");
}

// ─── 2. APE abîmé laissé tel quel ─────────────────────────────────────────

fn damaged_apes() -> Vec<(&'static str, Vec<u8>)> {
    let good = apev2(&[("Title", "Titre APE"), ("MP3GAIN_MINMAX", "100,200")]);
    // Nombre d'items trop grand dans l'en-tête et le pied.
    let mut count = good.clone();
    let footer = count.len() - 32;
    count[16] = 9;
    count[footer + 16] = 9;
    // En-tête et pied en désaccord.
    let mut header = good.clone();
    header[12] = header[12].wrapping_add(4);
    // Clé illisible.
    let mut key = good.clone();
    key[32 + 8] = 0x01;
    vec![("items", count), ("header", header), ("key", key)]
}

#[test]
fn a_damaged_ape_block_is_left_as_is() {
    for (what, ape) in damaged_apes() {
        let file = mp3(&format!("ape-damaged-{what}"), &[id3v2(&[("TIT2", "Titre"), ("TPE1", "Artiste")]), audio_frames(), ape.clone(), id3v1("Titre", "Artiste", "", "", 0, 255)]);
        let tags = edit(&file, |tags| {
            tags.set(TagKey::Title, "Nouveau");
            tags.set(TagKey::Artist, "Autre");
        });
        assert_eq!((tags.title(), tags.artist()), (Some("Nouveau"), Some("Autre")), "{what}");
        let bytes = file.bytes();
        let end = bytes.len() - 128;
        assert_eq!(&bytes[end - ape.len()..end], &ape[..], "{what} : APE intact");
        assert!(bytes[end..].starts_with(b"TAGNouveau"), "{what} : ID3v1 écrit");
    }
}

/// TTA minimal suivi d'un APE : l'APE y est le tag principal.
fn tta_file(ape: &[u8]) -> Vec<u8> {
    let mut bytes = b"TTA1".to_vec();
    for value in [1u16, 2, 16] {
        bytes.extend(value.to_le_bytes());
    }
    bytes.extend(44_100u32.to_le_bytes());
    bytes.extend(1000u32.to_le_bytes());
    let crc = crate::util::crc32::crc32(&bytes);
    bytes.extend(crc.to_le_bytes());
    bytes.extend([0u8; 64]);
    bytes.extend_from_slice(ape);
    bytes
}

#[test]
fn a_damaged_main_ape_block_refuses_the_write_without_touching_the_file() {
    let (_, ape) = damaged_apes().remove(0);
    let original = tta_file(&ape);
    let file = TempFile::new("ape-damaged.tta", &original);
    let mut tags = read_tags(&file.0).unwrap();
    tags.set(TagKey::Title, "Nouveau");
    let error = write_tags(&file.0, &tags, &WriteOptions::default()).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(file.bytes(), original);
    // Un APE sain reste écrit comme avant.
    let file = TempFile::new("ape-sound.tta", &tta_file(&apev2(&[("Title", "Titre")])));
    let mut tags = read_tags(&file.0).unwrap();
    tags.set(TagKey::Title, "Nouveau");
    write_tags(&file.0, &tags, &WriteOptions::default()).unwrap();
    assert_eq!(read_tags(&file.0).unwrap().title(), Some("Nouveau"));
}

// ─── 3. Images des M4A ────────────────────────────────────────────────────

fn picture(kind: PictureKind, data: &[u8]) -> Picture {
    Picture { kind, mime: String::new(), description: String::new(), data: PictureData::Loaded(data.to_vec()) }
}

fn loaded(file: &TempFile, tags: &Tags) -> Vec<(PictureKind, Vec<u8>)> {
    let mut source = std::fs::File::open(&file.0).unwrap();
    tags.pictures.iter().map(|picture| (picture.kind, load_picture(&mut source, picture).unwrap())).collect()
}

#[test]
fn m4a_images_after_the_first_are_not_front_covers_and_survive_a_cover_change() {
    let (bytes, _) = alac_mp4(&crate::source::format::mpeg4::mpeg4_test_file::TestLayout::default());
    let file = TempFile::new("covers.m4a", &bytes);
    let mut tags = read_tags(&file.0).unwrap();
    tags.pictures = vec![picture(PictureKind::FrontCover, PNG), picture(PictureKind::BackCover, JPEG), picture(PictureKind::Other, WEBP)];
    write_tags(&file.0, &tags, &WriteOptions::default()).unwrap();
    let tags = read_tags(&file.0).unwrap();
    assert_eq!(loaded(&file, &tags), [(PictureKind::FrontCover, PNG.to_vec()), (PictureKind::Other, JPEG.to_vec()), (PictureKind::Other, WEBP.to_vec())]);

    // Pochette remplacée comme le font les applications : les autres restent, dans l'ordre.
    let mut tags = tags;
    tags.pictures.retain(|picture| picture.kind != PictureKind::FrontCover);
    tags.pictures.push(picture(PictureKind::FrontCover, b"\xFF\xD8\xFFnouvelle"));
    write_tags(&file.0, &tags, &WriteOptions::default()).unwrap();
    let tags = read_tags(&file.0).unwrap();
    assert_eq!(loaded(&file, &tags), [(PictureKind::FrontCover, b"\xFF\xD8\xFFnouvelle".to_vec()), (PictureKind::Other, JPEG.to_vec()), (PictureKind::Other, WEBP.to_vec())]);
}

// ─── 4. Date d'ID3v2.3 ────────────────────────────────────────────────────

fn v23(frames: &[(&[u8; 4], &str)]) -> Tags {
    let frames: Vec<Vec<u8>> = frames.iter().map(|(id, text)| raw_frame(*id, &[&[0u8][..], text.as_bytes()].concat(), 3)).collect();
    read(&[raw_tag(3, &frames), audio_frames()])
}

#[test]
fn a_full_date_in_tdat_gives_the_year() {
    for (tdat, date) in [("2019-08-23", "2019-08-23"), ("23/08/2019", "2019-08-23"), ("23.08.2019", "2019-08-23"), ("2019-08", "2019-08")] {
        let tags = v23(&[(b"TIT2", "Titre"), (b"TDAT", tdat)]);
        assert_eq!((tags.year(), tags.get(&TagKey::Date)), (Some(2019), Some(date)), "{tdat}");
    }
    // TDAT normal (JJMM) : avec TYER il donne le jour, seul il ne donne rien (#99).
    let tags = v23(&[(b"TDAT", "2802"), (b"TYER", "1983")]);
    assert_eq!(tags.get(&TagKey::Date), Some("1983-02-28"));
    assert_eq!(v23(&[(b"TDAT", "2802")]).get(&TagKey::Date), None);
    // TYER l'emporte sur une date complète d'une autre année.
    assert_eq!(v23(&[(b"TYER", "1983"), (b"TDAT", "2019-08-23")]).get(&TagKey::Date), Some("1983"));
    assert_eq!(v23(&[(b"TYER", "2019"), (b"TDAT", "2019-08-23")]).get(&TagKey::Date), Some("2019-08-23"));
    // Sans TYER : TDRC donne la date, TORY la date d'origine.
    assert_eq!(v23(&[(b"TDRC", "2005-04-01")]).year(), Some(2005));
    let tags = v23(&[(b"TORY", "1975")]);
    assert_eq!((tags.get(&TagKey::OriginalDate), tags.get(&TagKey::Date)), (Some("1975"), None));
}

// ─── 5. Types MIME des images ─────────────────────────────────────────────

fn apic(mime: &str, data: &[u8]) -> Vec<u8> {
    raw_frame(b"APIC", &[&[0u8][..], mime.as_bytes(), b"\0\x03\0", data].concat(), 3)
}

#[test]
fn picture_mime_types_are_cleaned_and_guessed() {
    for (mime, data, expected) in [
        ("image/jpg", JPEG, "image/jpeg"),
        ("IMAGE/JPEG", JPEG, "image/jpeg"),
        ("jpg", JPEG, "image/jpeg"),
        ("png", PNG, "image/png"),
        ("image/x-png", PNG, "image/png"),
        ("", PNG, "image/png"),
        ("image/", JPEG, "image/jpeg"),
        ("image", b"GIF89a fausse".as_slice(), "image/gif"),
        ("", b"BM fausse".as_slice(), "image/bmp"),
        ("", WEBP, "image/webp"),
        ("", b"inconnu".as_slice(), ""),
        ("image/svg+xml", b"<svg".as_slice(), "image/svg+xml"),
    ] {
        let tags = read(&[raw_tag(3, &[apic(mime, data)]), audio_frames()]);
        assert_eq!(tags.pictures[0].mime, expected, "« {mime} »");
    }
}

#[test]
fn an_incomplete_mime_is_guessed_on_a_dsf_and_never_written() {
    let tag = raw_tag(3, &[raw_frame(b"TIT2", b"\0Titre", 3), apic("image/", JPEG)]);
    let file = TempFile::new("mime.dsf", &dsf_with_id3(&tag));
    let mut tags = read_tags(&file.0).unwrap();
    assert_eq!(tags.pictures[0].mime, "image/jpeg");
    // Type incomplet fourni par l'appelant : jamais écrit tel quel.
    tags.pictures.push(Picture { kind: PictureKind::BackCover, mime: "image/".into(), description: String::new(), data: PictureData::Loaded(PNG.to_vec()) });
    tags.pictures.push(Picture { kind: PictureKind::Media, mime: "image/jpg".into(), description: String::new(), data: PictureData::Loaded(JPEG.to_vec()) });
    write_tags(&file.0, &tags, &WriteOptions::default()).unwrap();
    let bytes = file.bytes();
    assert!(!contains(&bytes, b"image/\0") && !contains(&bytes, b"image/jpg\0"));
    let mimes: Vec<String> = read_tags(&file.0).unwrap().pictures.into_iter().map(|picture| picture.mime).collect();
    assert_eq!(mimes, ["image/jpeg", "image/png", "image/jpeg"]);
}
