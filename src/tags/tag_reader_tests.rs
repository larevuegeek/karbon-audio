use super::*;
use std::io::Cursor;

fn id3v2_text_frame(id: &[u8; 4], text: &str) -> Vec<u8> {
    let mut body = vec![0u8]; // ISO-8859-1.
    body.extend_from_slice(text.as_bytes());
    let mut frame = id.to_vec();
    frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
    frame.extend_from_slice(&[0, 0]);
    frame.extend(body);
    frame
}

fn id3v2_tag(frames: &[Vec<u8>]) -> Vec<u8> {
    let body: Vec<u8> = frames.concat();
    let size = body.len() as u32;
    let mut tag = b"ID3\x03\x00\x00".to_vec();
    tag.extend([(size >> 21) as u8 & 0x7F, (size >> 14) as u8 & 0x7F, (size >> 7) as u8 & 0x7F, size as u8 & 0x7F]);
    tag.extend(body);
    tag
}

fn id3v1_tag(title: &str, album: &str, track: u8) -> Vec<u8> {
    let field = |text: &str, len: usize| {
        let mut bytes = text.as_bytes().to_vec();
        bytes.resize(len, 0);
        bytes
    };
    let mut tag = b"TAG".to_vec();
    tag.extend(field(title, 30));
    tag.extend(field("", 30));
    tag.extend(field(album, 30));
    tag.extend(field("1999", 4));
    tag.extend(field("", 28));
    tag.extend([0, track, 255]);
    tag
}

fn apev2_tag(items: &[(&str, &str)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (key, value) in items {
        body.extend_from_slice(&(value.len() as u32).to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes());
        body.extend_from_slice(key.as_bytes());
        body.push(0);
        body.extend_from_slice(value.as_bytes());
    }
    let mut footer = b"APETAGEX".to_vec();
    footer.extend_from_slice(&2000u32.to_le_bytes());
    footer.extend_from_slice(&(body.len() as u32 + 32).to_le_bytes());
    footer.extend_from_slice(&(items.len() as u32).to_le_bytes());
    footer.extend_from_slice(&0u32.to_le_bytes());
    footer.extend_from_slice(&[0; 8]);
    body.extend(footer);
    body
}

fn vorbis_comment(fields: &[&str]) -> Vec<u8> {
    let mut bytes = Vec::new();
    let vendor = b"karbon";
    bytes.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    bytes.extend_from_slice(vendor);
    bytes.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    for field in fields {
        bytes.extend_from_slice(&(field.len() as u32).to_le_bytes());
        bytes.extend_from_slice(field.as_bytes());
    }
    bytes
}

fn flac_picture(data: &[u8]) -> Vec<u8> {
    let mut block = 3u32.to_be_bytes().to_vec();
    for text in ["image/png", "Pochette"] {
        block.extend_from_slice(&(text.len() as u32).to_be_bytes());
        block.extend_from_slice(text.as_bytes());
    }
    for value in [1u32, 1, 24, 0, data.len() as u32] {
        block.extend_from_slice(&value.to_be_bytes());
    }
    block.extend_from_slice(data);
    block
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let value = chunk.iter().enumerate().fold(0u32, |acc, (index, &byte)| acc | u32::from(byte) << (16 - 8 * index));
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(ALPHABET[(value >> (18 - 6 * index)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfausse image";

#[test]
fn id3v2_is_completed_by_id3v1() {
    let mut file = id3v2_tag(&[id3v2_text_frame(b"TIT2", "Titre long"), id3v2_text_frame(b"TPE1", "Artiste"), id3v2_text_frame(b"TRCK", "3/12")]);
    file.extend_from_slice(&[0x55; 2000]);
    file.extend(id3v1_tag("Titre court", "Album", 3));
    let tags = read_tags_from(Cursor::new(file)).unwrap();
    assert_eq!(tags.title(), Some("Titre long"));
    assert_eq!(tags.artist(), Some("Artiste"));
    assert_eq!(tags.album(), Some("Album"));
    assert_eq!(tags.track_number(), Some(3));
    assert_eq!(tags.track_total(), Some(12));
}

#[test]
fn apev2_before_id3v1_at_the_end() {
    let mut file = vec![0x55; 3000];
    file.extend(apev2_tag(&[("Title", "Titre APE"), ("Artist", "Artiste"), ("Track", "4/10")]));
    file.extend(id3v1_tag("Titre v1", "Album v1", 4));
    let tags = read_tags_from(Cursor::new(file)).unwrap();
    assert_eq!(tags.title(), Some("Titre APE"));
    assert_eq!(tags.artist(), Some("Artiste"));
    assert_eq!(tags.album(), Some("Album v1"));
    assert_eq!(tags.track_number(), Some(4));
    assert_eq!(tags.track_total(), Some(10));
}

#[test]
fn a_day_first_date_gives_its_year() {
    for (date, year) in [("2019-08-23", 2019), ("23/08/2019", 2019), ("2019", 2019), ("2019-08", 2019)] {
        let mut tags = Tags::default();
        tags.set(TagKey::Date, date);
        assert_eq!(tags.year(), Some(year), "{date}");
    }
}

#[test]
fn empty_id3v1_gives_no_genre() {
    let mut file = id3v2_tag(&[id3v2_text_frame(b"TIT2", "Titre"), id3v2_text_frame(b"TALB", "")]);
    file.extend_from_slice(&[0x55; 2000]);
    let without_tail = file.len();
    file.extend(b"TAG".iter().copied().chain(std::iter::repeat_n(0, 125)));
    let tags = read_tags_from(Cursor::new(&file)).unwrap();
    assert_eq!(tags.title(), Some("Titre"));
    assert_eq!(tags.get(&TagKey::Genre), None);

    // Un genre 0 accompagné d'un autre champ est un vrai choix ; un album vide est complété.
    file.truncate(without_tail);
    let mut tail = id3v1_tag("", "Album", 0);
    tail[127] = 0;
    file.extend(tail);
    let tags = read_tags_from(Cursor::new(file)).unwrap();
    assert_eq!(tags.album(), Some("Album"));
    assert_eq!(tags.get(&TagKey::Genre), Some("Blues"));
}

#[test]
fn apev2_header_is_not_an_id3v1() {
    let items = apev2_tag(&[("MP3GAIN_MINMAX", "100,200"), ("REPLAYGAIN_TRACK_GAIN", "-3.2 dB")]);
    let mut header = items[items.len() - 32..].to_vec();
    header[20..24].copy_from_slice(&0xA000_0000u32.to_le_bytes());
    let mut ape = [header, items].concat();
    let flags = ape.len() - 12;
    ape[flags..flags + 4].copy_from_slice(&0x8000_0000u32.to_le_bytes());
    assert_eq!(ape.len(), 131, "« TAG » tombe à 128 octets de la fin");
    let mut file = id3v2_tag(&[id3v2_text_frame(b"TIT2", "Titre")]);
    file.extend_from_slice(&[0x55; 2000]);
    file.extend(ape);
    let tags = read_tags_from(Cursor::new(file)).unwrap();
    assert_eq!(tags.title(), Some("Titre"));
    assert_eq!(tags.get(&TagKey::Comment), None);
    assert_eq!(tags.get(&TagKey::Genre), None);
    assert_eq!(tags.get(&TagKey::ReplayGainTrackGain), Some("-3.2 dB"));
}

fn flac_file() -> (Vec<u8>, u64) {
    let mut file = b"fLaC".to_vec();
    let mut streaminfo = vec![0x10, 0x00, 0x10, 0x00, 0, 0, 0, 0, 0, 0];
    // 44 100 Hz, 2 canaux, 16 bits, 44 100 échantillons.
    let packed: u64 = (44_100u64 << 44) | (1 << 41) | (15 << 36) | 44_100;
    streaminfo.extend_from_slice(&packed.to_be_bytes());
    streaminfo.extend_from_slice(&[0; 16]);
    let blocks = [
        (0u8, streaminfo),
        (4, vorbis_comment(&["TITLE=Titre", "artist=Artiste", "TRACKNUMBER=2/9", "ALBUM ARTIST=Groupe"])),
        (6, flac_picture(PNG)),
    ];
    let mut picture_offset = 0;
    for (index, (kind, block)) in blocks.iter().enumerate() {
        let last = if index == blocks.len() - 1 { 0x80 } else { 0 };
        file.push(last | kind);
        file.extend_from_slice(&(block.len() as u32).to_be_bytes()[1..]);
        if *kind == 6 {
            picture_offset = (file.len() + block.len() - PNG.len()) as u64;
        }
        file.extend_from_slice(block);
    }
    file.extend_from_slice(&[0xFF, 0xF8, 0x69, 0x08, 0, 0]);
    (file, picture_offset)
}

#[test]
fn flac_comments_and_deferred_picture() {
    let (file, picture_offset) = flac_file();
    let tags = read_tags_from(Cursor::new(file.clone())).unwrap();
    assert_eq!(tags.title(), Some("Titre"));
    assert_eq!(tags.artist(), Some("Artiste"));
    assert_eq!(tags.album_artist(), Some("Groupe"));
    assert_eq!(tags.track_number(), Some(2));
    assert_eq!(tags.track_total(), Some(9));
    let cover = tags.front_cover().expect("pochette");
    assert_eq!(cover.mime, "image/png");
    assert_eq!(cover.description, "Pochette");
    assert_eq!(cover.data, PictureData::Deferred { offset: picture_offset, len: PNG.len() as u64 });
    assert_eq!(load_picture(&mut Cursor::new(file), cover).unwrap(), PNG);
}

#[test]
fn flac_behind_id3v2_keeps_both() {
    let (flac, _) = flac_file();
    let mut file = id3v2_tag(&[id3v2_text_frame(b"TIT2", "Titre ID3"), id3v2_text_frame(b"TCOM", "Compositeur")]);
    file.extend(flac);
    let tags = read_tags_from(Cursor::new(file)).unwrap();
    assert_eq!(tags.title(), Some("Titre"));
    assert_eq!(tags.get(&TagKey::Composer), Some("Compositeur"));
    assert!(tags.front_cover().is_some());
}

/// Page Ogg (somme de contrôle laissée nulle : la lecture des tags ne la vérifie pas).
fn ogg_page(serial: u32, sequence: u32, flags: u8, packets: &[&[u8]]) -> Vec<u8> {
    let mut lacing = Vec::new();
    let mut body = Vec::new();
    for packet in packets {
        let mut left = packet.len();
        loop {
            let size = left.min(255);
            lacing.push(size as u8);
            left -= size;
            if size < 255 {
                break;
            }
        }
        body.extend_from_slice(packet);
    }
    let mut page = b"OggS\x00".to_vec();
    page.push(flags);
    page.extend_from_slice(&0u64.to_le_bytes());
    page.extend_from_slice(&serial.to_le_bytes());
    page.extend_from_slice(&sequence.to_le_bytes());
    page.extend_from_slice(&0u32.to_le_bytes());
    page.push(lacing.len() as u8);
    page.extend(lacing);
    page.extend(body);
    page
}

#[test]
fn ogg_opus_comments_with_picture() {
    let mut head = b"OpusHead\x01\x02".to_vec();
    head.extend_from_slice(&312u16.to_le_bytes());
    head.extend_from_slice(&48_000u32.to_le_bytes());
    head.extend_from_slice(&[0, 0, 0]);
    let picture = format!("METADATA_BLOCK_PICTURE={}", base64(&flac_picture(PNG)));
    let mut tags_packet = b"OpusTags".to_vec();
    let padding = format!("COMMENT={}", "x".repeat(300));
    tags_packet.extend(vorbis_comment(&["TITLE=Titre Opus", "ARTIST=Un", "ARTIST=Deux", &padding, &picture]));
    let mut file = ogg_page(7, 0, 0x02, &[&head]);
    // Paquet de commentaires réparti sur deux pages : la première finit sur un segment plein.
    let (first, second) = tags_packet.split_at(255);
    let mut page = ogg_page(7, 1, 0, &[first]);
    page.truncate(page.len() - first.len() - 1); // Retire le segment nul final.
    page[26] = 1;
    page.extend_from_slice(first);
    file.extend(page);
    file.extend(ogg_page(7, 2, 0x01, &[second]));
    file.extend(ogg_page(7, 3, 0x04, &[&[0xFC, 0xFF, 0xFE]]));
    let tags = read_tags_from(Cursor::new(file)).unwrap();
    assert_eq!(tags.title(), Some("Titre Opus"));
    assert_eq!(tags.get_all(&TagKey::Artist), ["Un", "Deux"]);
    let cover = tags.front_cover().expect("pochette");
    assert_eq!(cover.data, PictureData::Loaded(PNG.to_vec()));
}

fn mp4_atom(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut atom = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
    atom.extend_from_slice(kind);
    atom.extend_from_slice(payload);
    atom
}

fn mp4_data(data_type: u32, value: &[u8]) -> Vec<u8> {
    let mut payload = data_type.to_be_bytes().to_vec();
    payload.extend_from_slice(&[0; 4]);
    payload.extend_from_slice(value);
    mp4_atom(b"data", &payload)
}

#[test]
fn mp4_ilst_items_and_deferred_cover() {
    let freeform = [
        mp4_atom(b"mean", b"\0\0\0\0com.apple.iTunes"),
        mp4_atom(b"name", b"\0\0\0\0MusicBrainz Album Id"),
        mp4_data(1, b"0a1b2c3d"),
    ]
    .concat();
    let ilst = [
        mp4_atom(b"\xA9nam", &mp4_data(1, "Titre MP4".as_bytes())),
        mp4_atom(b"\xA9ART", &[mp4_data(1, b"Un"), mp4_data(1, b"Deux")].concat()),
        mp4_atom(b"trkn", &mp4_data(0, &[0, 0, 0, 5, 0, 11, 0, 0])),
        mp4_atom(b"disk", &mp4_data(0, &[0, 0, 0, 0, 0, 0])),
        mp4_atom(b"gnre", &mp4_data(0, &[0, 18])),
        mp4_atom(b"tmpo", &mp4_data(21, &[0, 0])),
        mp4_atom(b"----", &freeform),
        mp4_atom(b"covr", &mp4_data(14, PNG)),
    ]
    .concat();
    let mut meta = vec![0u8; 4];
    meta.extend(mp4_atom(b"hdlr", &[[0u8; 8].as_slice(), b"mdirappl", &[0; 9]].concat()));
    meta.extend(mp4_atom(b"ilst", &ilst));
    let moov = mp4_atom(b"moov", &mp4_atom(b"udta", &mp4_atom(b"meta", &meta)));
    let mut file = mp4_atom(b"ftyp", b"M4A \0\0\0\0M4A mp42isom");
    file.extend(mp4_atom(b"mdat", &[0; 64]));
    let cover_offset = (file.len() + moov.len() - PNG.len()) as u64;
    file.extend(moov);
    let tags = read_tags_from(Cursor::new(file.clone())).unwrap();
    assert_eq!(tags.title(), Some("Titre MP4"));
    assert_eq!(tags.get_all(&TagKey::Artist), ["Un", "Deux"]);
    assert_eq!(tags.track_number(), Some(5));
    assert_eq!(tags.track_total(), Some(11));
    assert_eq!(tags.disc_number(), None);
    assert_eq!(tags.get(&TagKey::Genre), Some("Rock"));
    assert_eq!(tags.get(&TagKey::Bpm), None);
    assert_eq!(tags.get(&TagKey::MusicBrainzAlbumId), Some("0a1b2c3d"));
    let cover = tags.front_cover().expect("pochette");
    assert_eq!(cover.mime, "image/png");
    assert_eq!(cover.data, PictureData::Deferred { offset: cover_offset, len: PNG.len() as u64 });
    assert_eq!(load_picture(&mut Cursor::new(file), cover).unwrap(), PNG);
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

#[test]
fn asf_attributes_and_deferred_picture() {
    use crate::source::format::asf::{CONTENT_DESCRIPTION, EXTENDED_CONTENT_DESCRIPTION, HEADER_EXTENSION, HEADER_OBJECT, METADATA_LIBRARY};
    let mut description = Vec::new();
    let fields = [utf16le("Titre WMA"), utf16le("Artiste"), Vec::new(), Vec::new(), Vec::new()];
    for field in &fields {
        description.extend_from_slice(&(field.len() as u16).to_le_bytes());
    }
    description.extend(fields.concat());

    let mut picture = vec![3u8];
    picture.extend_from_slice(&(PNG.len() as u32).to_le_bytes());
    picture.extend(utf16le("image/png"));
    picture.extend(utf16le(""));
    let picture_header = picture.len();
    picture.extend_from_slice(PNG);
    let attributes: [(&str, u16, Vec<u8>); 4] = [
        ("WM/AlbumTitle", 0, utf16le("Album")),
        ("WM/TrackNumber", 3, 7u32.to_le_bytes().to_vec()),
        ("WM/Track", 3, 3u32.to_le_bytes().to_vec()),
        ("WM/Picture", 1, picture),
    ];
    let mut extended = (attributes.len() as u16).to_le_bytes().to_vec();
    let mut picture_offset = 0;
    for (name, kind, value) in &attributes {
        let name = utf16le(name);
        extended.extend_from_slice(&(name.len() as u16).to_le_bytes());
        extended.extend(name);
        extended.extend_from_slice(&kind.to_le_bytes());
        extended.extend_from_slice(&(value.len() as u16).to_le_bytes());
        if *kind == 1 {
            picture_offset = extended.len() + picture_header;
        }
        extended.extend_from_slice(value);
    }

    let name = utf16le("WM/Genre");
    let value = utf16le("Jazz");
    let mut library = 1u16.to_le_bytes().to_vec();
    library.extend_from_slice(&[0, 0, 0, 0]);
    library.extend_from_slice(&(name.len() as u16).to_le_bytes());
    library.extend_from_slice(&0u16.to_le_bytes());
    library.extend_from_slice(&(value.len() as u32).to_le_bytes());
    library.extend(name);
    library.extend(value);
    let library = asf_object(&METADATA_LIBRARY, &library);
    let mut extension = vec![0u8; 18];
    extension.extend_from_slice(&(library.len() as u32).to_le_bytes());
    extension.extend(library);

    let objects = [asf_object(&CONTENT_DESCRIPTION, &description), asf_object(&EXTENDED_CONTENT_DESCRIPTION, &extended), asf_object(&HEADER_EXTENSION, &extension)];
    let mut header = (objects.len() as u32).to_le_bytes().to_vec();
    header.extend_from_slice(&[1, 2]);
    // Position de la pochette : en-tête (30), description, en-tête de l'objet étendu (24).
    let picture_offset = (30 + objects[0].len() + 24 + picture_offset) as u64;
    header.extend(objects.concat());
    let file = asf_object(&HEADER_OBJECT, &header);
    let tags = read_tags_from(Cursor::new(file.clone())).unwrap();
    assert_eq!(tags.title(), Some("Titre WMA"));
    assert_eq!(tags.artist(), Some("Artiste"));
    assert_eq!(tags.album(), Some("Album"));
    assert_eq!(tags.track_number(), Some(7));
    assert_eq!(tags.get(&TagKey::Genre), Some("Jazz"));
    let cover = tags.front_cover().expect("pochette");
    assert_eq!(cover.mime, "image/png");
    assert_eq!(cover.data, PictureData::Deferred { offset: picture_offset, len: PNG.len() as u64 });
    assert_eq!(load_picture(&mut Cursor::new(file), cover).unwrap(), PNG);
}

fn ebml_string(id: u32, text: &str) -> Vec<u8> {
    crate::source::format::matroska::matroska_test_file::element(id, text.as_bytes())
}

fn simple_tag(name: &str, value: &str, nested: &[Vec<u8>]) -> Vec<u8> {
    let mut content = [ebml_string(0x45A3, name), ebml_string(0x4487, value)].concat();
    content.extend(nested.concat());
    crate::source::format::matroska::matroska_test_file::element(0x67C8, &content)
}

#[test]
fn matroska_levels_seek_head_and_attachment() {
    use crate::source::format::matroska::matroska_test_file::{element, uint};
    let tag = |level: u64, simple: Vec<Vec<u8>>| {
        let mut content = element(0x63C0, &uint(0x68CA, level));
        content.extend(simple.concat());
        element(0x7373, &content)
    };
    let tags = element(
        0x1254_C367,
        &[
            tag(50, vec![simple_tag("TITLE", "Album MKA", &[]), simple_tag("ARTIST", "Groupe", &[]), simple_tag("TOTAL_PARTS", "10", &[])]),
            tag(30, vec![simple_tag("TITLE", "Titre MKA", &[]), simple_tag("ARTIST", "Artiste", &[simple_tag("SORT_WITH", "Artiste, L'", &[])]), simple_tag("PART_NUMBER", "4", &[]), simple_tag("DURATION", "00:01:00", &[])]),
        ]
        .concat(),
    );
    let cover = element(
        0x1941_A469,
        &element(0x61A7, &[ebml_string(0x466E, "cover.png"), ebml_string(0x4660, "image/png"), element(0x465C, PNG)].concat()),
    );
    // SeekHead (positions relatives aux données du segment) de taille fixe, puis Info,
    // cluster, Tags et Attachments.
    let info = element(0x1549_A966, &ebml_string(0x7BA9, "Titre du segment"));
    let cluster = element(0x1F43_B675, &uint(0xE7, 0));
    let seek = |id: u32, position: u64| element(0x4DBB, &[element(0x53AB, &id.to_be_bytes()), element(0x53AC, &position.to_be_bytes())].concat());
    let seek_head_len = element(0x114D_9B74, &[seek(0x1254_C367, 0), seek(0x1941_A469, 0)].concat()).len() as u64;
    let tags_at = seek_head_len + (info.len() + cluster.len()) as u64;
    let cover_at = tags_at + tags.len() as u64;
    let seek_head = element(0x114D_9B74, &[seek(0x1254_C367, tags_at), seek(0x1941_A469, cover_at)].concat());
    let segment_content = [seek_head, info, cluster, tags, cover].concat();
    let mut file = element(0x1A45_DFA3, &ebml_string(0x4282, "matroska"));
    let segment = element(0x1853_8067, &segment_content);
    let segment_data = file.len() + (segment.len() - segment_content.len());
    let picture_offset = (segment_data + segment_content.len() - PNG.len()) as u64;
    file.extend(segment);
    let tags = read_tags_from(Cursor::new(file.clone())).unwrap();
    assert_eq!(tags.title(), Some("Titre MKA"));
    assert_eq!(tags.artist(), Some("Artiste"));
    assert_eq!(tags.get(&TagKey::ArtistSort), Some("Artiste, L'"));
    assert_eq!(tags.album(), Some("Album MKA"));
    assert_eq!(tags.album_artist(), Some("Groupe"));
    assert_eq!(tags.track_number(), Some(4));
    assert_eq!(tags.track_total(), Some(10));
    assert!(tags.items().iter().all(|item| item.key.name() != "DURATION"));
    let cover = tags.front_cover().expect("pochette");
    assert_eq!(cover.data, PictureData::Deferred { offset: picture_offset, len: PNG.len() as u64 });
    assert_eq!(load_picture(&mut Cursor::new(file), cover).unwrap(), PNG);
}

#[test]
fn sacd_album_and_track_text() {
    use crate::decoder::{TrackArea, TrackId};
    const SECTOR: usize = 2048;
    let mut image = vec![0u8; 543 * SECTOR];
    let put = |image: &mut Vec<u8>, at: usize, bytes: &[u8]| image[at..at + bytes.len()].copy_from_slice(bytes);
    // TOC maître : coffret de 2, disque 1, catalogue, genre Jazz, date, deux canaux
    // (japonais en Shift-JIS, anglais en Latin-1), zone stéréo en 540 sur 3 secteurs.
    let master = 510 * SECTOR;
    put(&mut image, master, b"SACDMTOC");
    put(&mut image, master + 0x10, &[0, 2, 0, 1]);
    put(&mut image, master + 0x18, b"CAT-01          ");
    put(&mut image, master + 0x28, &[1, 0, 0, 14]);
    put(&mut image, master + 0x40, &540u32.to_be_bytes());
    put(&mut image, master + 0x54, &3u16.to_be_bytes());
    put(&mut image, master + 0x78, &[0x07, 0xD1, 2, 3]);
    put(&mut image, master + 0x80, &[2]);
    put(&mut image, master + 0x88, b"ja\x03\0en\x02\0");
    put(&mut image, 511 * SECTOR, b"SACDText");
    put(&mut image, 511 * SECTOR + 0x10, &64u16.to_be_bytes());
    put(&mut image, 511 * SECTOR + 64, b"\x82\xa0\0");
    let text = 512 * SECTOR;
    put(&mut image, text, b"SACDText");
    put(&mut image, text + 0x10, &[0, 64, 0, 80]);
    put(&mut image, text + 64, b"\xC9lan\0");
    put(&mut image, text + 80, b"Artiste SACD\0");
    // TOC de zone : 2 pistes, un canal ; texte des pistes deux secteurs après `SACDTTxt`.
    let area = 540 * SECTOR;
    put(&mut image, area, b"TWOCHTOC");
    put(&mut image, area + 0x45, &[2]);
    put(&mut image, area + 0x50, &[1]);
    put(&mut image, area + 0x58, b"en\x01\0");
    put(&mut image, 541 * SECTOR, b"SACDTTxt");
    put(&mut image, 541 * SECTOR + 8, &[0x08, 0x00, 0x08, 0x28]);
    put(&mut image, 543 * SECTOR - 2048, b"\x02\0\0\0\x01 Titre un\0\0\0\x04 Compositeur\0");
    put(&mut image, 543 * SECTOR - 2048 + 40, b"\x01\0\0\0\x01 Titre deux\0");

    let track = |number| read_track_tags_from(Cursor::new(image.clone()), TrackId { area: TrackArea::Stereo, number });
    let tags = track(1).unwrap();
    assert_eq!(tags.title(), Some("Titre un"));
    assert_eq!(tags.get(&TagKey::Composer), Some("Compositeur"));
    assert_eq!((tags.track_number(), tags.track_total()), (Some(1), Some(2)));
    assert_eq!(tags.album(), Some("Élan"));
    assert_eq!(tags.album_artist(), Some("Artiste SACD"));
    assert_eq!(tags.artist(), Some("Artiste SACD"));
    assert_eq!((tags.disc_number(), tags.disc_total()), (Some(1), Some(2)));
    assert_eq!(tags.get(&TagKey::CatalogNumber), Some("CAT-01"));
    assert_eq!(tags.get(&TagKey::Genre), Some("Jazz"));
    assert_eq!(tags.get(&TagKey::Date), Some("2001-02-03"));
    assert_eq!(track(2).unwrap().title(), Some("Titre deux"));
    assert_eq!(track(3).unwrap_err().kind(), std::io::ErrorKind::NotFound);
    let multichannel = read_track_tags_from(Cursor::new(image.clone()), TrackId { area: TrackArea::Multichannel, number: 1 });
    assert_eq!(multichannel.unwrap_err().kind(), std::io::ErrorKind::NotFound);
}

fn popm(email: &str, rating: u8) -> Vec<u8> {
    let mut body = email.as_bytes().to_vec();
    body.extend_from_slice(&[0, rating, 0, 0, 0, 3]);
    let mut frame = b"POPM".to_vec();
    frame.extend_from_slice(&(body.len() as u32).to_be_bytes());
    frame.extend_from_slice(&[0, 0]);
    frame.extend(body);
    frame
}

#[test]
fn popm_is_read_with_the_windows_media_player_scale() {
    let tag = id3v2_tag(&[popm("Windows Media Player 9 Series", 128)]);
    let tags = read_tags_from(Cursor::new(tag)).unwrap();
    assert_eq!(tags.get(&TagKey::Native("POPM:Windows Media Player 9 Series".into())), Some("128"));
    assert_eq!(tags.rating(), Some(0.6), "128 : 3 étoiles");
    for (value, stars) in [(1u8, 1.0f32), (13, 0.5), (64, 2.0), (196, 4.0), (242, 4.5), (255, 5.0), (100, 2.5)] {
        let tags = read_tags_from(Cursor::new(id3v2_tag(&[popm("x", value)]))).unwrap();
        assert_eq!(tags.rating(), Some(stars / 5.0), "POPM {value}");
    }
    // Note 0 : aucune note.
    let tags = read_tags_from(Cursor::new(id3v2_tag(&[popm("x", 0)]))).unwrap();
    assert_eq!(tags.rating(), None);
    assert!(tags.items().is_empty());
}

#[test]
fn ratings_of_the_other_formats() {
    let rating = |name: &str, value: &str| {
        let mut tags = Tags::default();
        tags.set(TagKey::Native(name.into()), value);
        tags.rating()
    };
    assert_eq!(rating("FMPS_RATING", "0.8"), Some(0.8));
    assert_eq!(rating("FMPS_Rating", "0,5"), Some(0.5));
    assert_eq!(rating("RATING", "4"), Some(0.8));
    assert_eq!(rating("RATING", "4.5"), Some(0.9));
    assert_eq!(rating("RATING", "60"), Some(0.6));
    assert_eq!(rating("RATING", "0"), None);
    assert_eq!(rating("RATING", "500"), None);
    assert_eq!(rating("rate", "80"), Some(0.8));
    assert_eq!(rating("WM/SharedUserRating", "25"), Some(0.4));
    assert_eq!(rating("WM/SharedUserRating", "99"), Some(1.0));
    assert_eq!(Tags::default().rating(), None);
}
