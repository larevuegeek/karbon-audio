use super::*;
use std::io::Cursor;

/// Frame ID3v2 ; tailles synchsafe en 2.4.
fn frame(id: &[u8; 4], body: &[u8], version: u8) -> Vec<u8> {
    let size = body.len() as u32;
    let mut out = id.to_vec();
    if version == 4 {
        out.extend([(size >> 21) as u8 & 0x7F, (size >> 14) as u8 & 0x7F, (size >> 7) as u8 & 0x7F, size as u8 & 0x7F]);
    } else {
        out.extend_from_slice(&size.to_be_bytes());
    }
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(body);
    out
}

fn chap(id: &str, start_ms: u32, end_ms: u32, title: &str, url: Option<&str>, version: u8) -> Vec<u8> {
    let mut body = id.as_bytes().to_vec();
    body.push(0);
    for value in [start_ms, end_ms, u32::MAX, u32::MAX] {
        body.extend_from_slice(&value.to_be_bytes());
    }
    let mut tit2 = vec![3u8];
    tit2.extend_from_slice(title.as_bytes());
    body.extend(frame(b"TIT2", &tit2, version));
    if let Some(url) = url {
        let mut wxxx = vec![0u8, 0];
        wxxx.extend_from_slice(url.as_bytes());
        body.extend(frame(b"WXXX", &wxxx, version));
    }
    frame(b"CHAP", &body, version)
}

fn ctoc(id: &str, top_level: bool, children: &[&str], version: u8) -> Vec<u8> {
    let mut body = id.as_bytes().to_vec();
    body.push(0);
    body.push(if top_level { 0x03 } else { 0x01 });
    body.push(children.len() as u8);
    for child in children {
        body.extend_from_slice(child.as_bytes());
        body.push(0);
    }
    frame(b"CTOC", &body, version)
}

/// Tag ID3v2 suivi de quelques trames MP3.
fn mp3(frames: &[Vec<u8>], version: u8) -> Vec<u8> {
    let body = frames.concat();
    let size = body.len();
    let mut file = vec![b'I', b'D', b'3', version, 0, 0];
    file.extend([(size >> 21) as u8 & 0x7F, (size >> 14) as u8 & 0x7F, (size >> 7) as u8 & 0x7F, size as u8 & 0x7F]);
    file.extend(body);
    for _ in 0..4 {
        let mut audio = vec![0u8; 417];
        audio[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
        file.extend(audio);
    }
    file
}

fn titles(chapters: &[Chapter]) -> Vec<&str> {
    chapters.iter().map(|chapter| chapter.title.as_deref().unwrap_or("")).collect()
}

#[test]
fn id3v2_3_chapters_follow_the_table_of_contents() {
    let file = mp3(
        &[
            chap("ch2", 60_000, 120_000, "Deuxième", None, 3),
            chap("ch1", 0, 60_000, "Premier", Some("https://exemple.org/1"), 3),
            chap("bonus", 90_000, 0, "Hors table", None, 3),
            ctoc("toc", true, &["ch1", "ch2"], 3),
        ],
        3,
    );
    let chapters = read_chapters_from(Cursor::new(file)).unwrap();
    assert_eq!(titles(&chapters), ["Premier", "Deuxième", "Hors table"]);
    assert_eq!(chapters[0], Chapter { start_seconds: 0.0, end_seconds: Some(60.0), title: Some("Premier".into()), url: Some("https://exemple.org/1".into()) });
    assert_eq!(chapters[1].start_seconds, 60.0);
    assert_eq!(chapters[2].end_seconds, None, "fin nulle : absente");
}

#[test]
fn id3v2_4_chapters_without_table_are_sorted_by_start() {
    let file = mp3(&[chap("b", 1_500, 3_000, "B", None, 4), chap("a", 0, 1_500, "A", None, 4), chap("c", 3_000, 4_000, "C", None, 4)], 4);
    let chapters = read_chapters_from(Cursor::new(file)).unwrap();
    assert_eq!(titles(&chapters), ["A", "B", "C"]);
    assert_eq!(chapters[1].start_seconds, 1.5);
}

#[test]
fn nested_tables_are_unfolded_and_loops_ignored() {
    let file = mp3(
        &[
            chap("c1", 0, 10_000, "Un", None, 3),
            chap("c2", 10_000, 20_000, "Deux", None, 3),
            chap("c3", 20_000, 30_000, "Trois", None, 3),
            ctoc("top", true, &["c3", "part"], 3),
            ctoc("part", false, &["c1", "c2", "top"], 3),
        ],
        3,
    );
    let chapters = read_chapters_from(Cursor::new(file)).unwrap();
    assert_eq!(titles(&chapters), ["Trois", "Un", "Deux"]);
}

#[test]
fn a_file_without_chapters_gives_an_empty_list() {
    let file = mp3(&[frame(b"TIT2", b"\0Titre", 3)], 3);
    assert!(read_chapters_from(Cursor::new(file)).unwrap().is_empty());
}

fn mp4_atom(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut atom = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
    atom.extend_from_slice(kind);
    atom.extend_from_slice(payload);
    atom
}

#[test]
fn mp4_nero_chapters() {
    for version in [0u8, 1] {
        let mut chpl = vec![version, 0, 0, 0];
        if version == 1 {
            chpl.extend_from_slice(&[0; 4]);
        }
        chpl.push(2);
        for (start, title) in [(0u64, "Intro"), (25_000_000, "Suite")] {
            chpl.extend_from_slice(&start.to_be_bytes());
            chpl.push(title.len() as u8);
            chpl.extend_from_slice(title.as_bytes());
        }
        let mut file = mp4_atom(b"ftyp", b"M4A \0\0\0\0M4A mp42isom");
        file.extend(mp4_atom(b"mdat", &[0; 64]));
        file.extend(mp4_atom(b"moov", &mp4_atom(b"udta", &mp4_atom(b"chpl", &chpl))));
        let chapters = read_chapters_from(Cursor::new(file)).unwrap();
        assert_eq!(titles(&chapters), ["Intro", "Suite"], "version {version}");
        assert_eq!(chapters[0].end_seconds, Some(2.5));
        assert_eq!((chapters[1].start_seconds, chapters[1].end_seconds), (2.5, None));
    }
}

#[test]
fn vorbis_chapter_fields() {
    let mut tags = Tags::default();
    tags.set(TagKey::Native("CHAPTER002".into()), "00:01:30.250");
    tags.set(TagKey::Native("CHAPTER002NAME".into()), "Second");
    tags.set(TagKey::Native("CHAPTER001".into()), "00:00:00.000");
    tags.set(TagKey::Native("CHAPTER001NAME".into()), "Premier");
    tags.set(TagKey::Native("CHAPTER001URL".into()), "https://exemple.org");
    tags.set(TagKey::Native("CHAPTER003NAME".into()), "Sans heure");
    let chapters = vorbis_chapters(&tags);
    assert_eq!(titles(&chapters), ["Premier", "Second"]);
    assert_eq!(chapters[0].end_seconds, Some(90.25));
    assert_eq!(chapters[0].url.as_deref(), Some("https://exemple.org"));
    assert_eq!(chapters[1].start_seconds, 90.25);
}

#[test]
fn flac_chapters_come_from_its_comments() {
    let fields = ["TITLE=Épisode", "CHAPTER001=00:00:00.000", "CHAPTER001NAME=Début", "CHAPTER002=00:00:00.5", "CHAPTER002NAME=Fin"];
    let mut comment = 6u32.to_le_bytes().to_vec();
    comment.extend_from_slice(b"karbon");
    comment.extend_from_slice(&(fields.len() as u32).to_le_bytes());
    for field in fields {
        comment.extend_from_slice(&(field.len() as u32).to_le_bytes());
        comment.extend_from_slice(field.as_bytes());
    }
    let mut streaminfo = vec![0x10, 0x00, 0x10, 0x00, 0, 0, 0, 0, 0, 0];
    let packed: u64 = (44_100u64 << 44) | (1 << 41) | (15 << 36) | 44_100;
    streaminfo.extend_from_slice(&packed.to_be_bytes());
    streaminfo.extend_from_slice(&[0; 16]);
    let mut file = b"fLaC".to_vec();
    for (kind, block) in [(0u8, streaminfo), (0x84, comment)] {
        file.push(kind);
        file.extend_from_slice(&(block.len() as u32).to_be_bytes()[1..]);
        file.extend(block);
    }
    file.extend_from_slice(&[0xFF, 0xF8, 0x69, 0x08, 0, 0]);
    let chapters = read_chapters_from(Cursor::new(file)).unwrap();
    assert_eq!(titles(&chapters), ["Début", "Fin"]);
    assert_eq!(chapters[1].start_seconds, 0.5);
}
