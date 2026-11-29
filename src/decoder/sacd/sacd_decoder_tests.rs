use super::*;
use crate::analyser::read_audio_analysis_from;
use crate::decoder::dst::dst_test_encoder::{DstTestOptions, dst_test_signal, encode_dst_frame_or_plain};
use crate::decoder::{AudioDecoder, DecoderOptions, SampleFormat, TrackArea, TrackId, list_audio_tracks_from, open_audio_decoder_from, open_audio_track_from};
use crate::source::codec::AudioCodec;
use crate::source::format::sacd::read_sacd_disc;
use crate::source::format::{AudioFileFormat, AudioFormatResult};
use std::io::Cursor;

const SECTOR: usize = 2048;
/// DSD64 : octets par canal et par trame.
pub(crate) const FRAME_BYTES: usize = 4704;
const AREA_TOC: usize = 544;
const FIRST_AUDIO: usize = 600;

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
}

/// Instant en minutes, secondes, trames.
fn time(frame: usize) -> [u8; 3] {
    [(frame / 75 / 60) as u8, (frame / 75 % 60) as u8, (frame % 75) as u8]
}

/// Secteurs audio : chaque trame découpée en paquets, au plus 7 paquets et 7 débuts de
/// trame par secteur, comme sur un disque.
fn pack_frames(frames: &[Vec<u8>], dst: bool) -> Vec<[u8; SECTOR]> {
    let info = if dst { 4 } else { 3 };
    let mut sectors = Vec::new();
    let (mut frame, mut offset) = (0, 0);
    while frame < frames.len() {
        let mut packets: Vec<(bool, usize, usize, usize)> = Vec::new();
        let mut starts = Vec::new();
        let mut used = 1;
        while frame < frames.len() && packets.len() < 7 {
            let start = offset == 0;
            let overhead = 2 + if start { info } else { 0 };
            if used + overhead >= SECTOR || (start && starts.len() == 7) {
                break;
            }
            let len = (frames[frame].len() - offset).min(SECTOR - used - overhead).min(2047);
            packets.push((start, frame, offset, len));
            if start {
                starts.push(frame);
            }
            used += overhead + len;
            offset += len;
            if offset == frames[frame].len() {
                frame += 1;
                offset = 0;
            }
        }
        let mut sector = [0u8; SECTOR];
        sector[0] = (packets.len() as u8) << 5 | (starts.len() as u8) << 2 | u8::from(dst);
        let mut position = 1;
        for &(start, _, _, len) in &packets {
            sector[position] = u8::from(start) << 7 | 2 << 3 | (len >> 8) as u8;
            sector[position + 1] = len as u8;
            position += 2;
        }
        for &start in &starts {
            sector[position..position + 3].copy_from_slice(&time(start));
            position += info;
        }
        for &(_, index, offset, len) in &packets {
            sector[position..position + len].copy_from_slice(&frames[index][offset..offset + len]);
            position += len;
        }
        sectors.push(sector);
    }
    sectors
}

/// Image SACD d'une zone stéréo : TOC maître (et sa copie), TOC de zone avec deux pistes.
fn sacd_image(planes: &[Vec<u8>], dst: bool) -> Vec<u8> {
    disc_image(&[(planes, dst)])
}

/// Image d'une zone stéréo et, si fournie, d'une zone multicanal ; chaque zone a deux
/// pistes : les trames 0 à 2, puis le reste. Sert aussi aux tests de la bibliothèque et
/// du lecteur.
pub(crate) fn disc_image(areas: &[(&[Vec<u8>], bool)]) -> Vec<u8> {
    let mut image = vec![0u8; FIRST_AUDIO * SECTOR];
    let mut first_audio = FIRST_AUDIO;
    for (area, &(planes, dst)) in areas.iter().enumerate() {
        let channels = planes.len();
        let count = planes[0].len() / FRAME_BYTES;
        let frames: Vec<Vec<u8>> = (0..count)
            .map(|index| {
                let range = index * FRAME_BYTES..(index + 1) * FRAME_BYTES;
                if dst {
                    let frame: Vec<Vec<u8>> = planes.iter().map(|plane| plane[range.clone()].to_vec()).collect();
                    encode_dst_frame_or_plain(&frame, FRAME_BYTES, &DstTestOptions { order: 16, ..DstTestOptions::default() })
                } else {
                    (0..FRAME_BYTES).flat_map(|byte| planes.iter().map(move |plane| plane[range.start + byte])).collect()
                }
            })
            .collect();
        let audio = pack_frames(&frames, dst);
        let last = first_audio + audio.len() - 1;
        image.resize((last + 1) * SECTOR, 0);
        let toc_sector = AREA_TOC + 20 * area;
        for sector in [510, 520] {
            let master = &mut image[sector * SECTOR..(sector + 1) * SECTOR];
            master[..8].copy_from_slice(b"SACDMTOC");
            put_u32(master, 0x40 + 8 * area, toc_sector as u32);
            put_u32(master, 0x44 + 8 * area, (toc_sector + 10) as u32);
            master[0x54 + 2 * area..0x56 + 2 * area].copy_from_slice(&3u16.to_be_bytes());
        }
        for copy in [toc_sector, toc_sector + 10] {
            let toc = &mut image[copy * SECTOR..(copy + 3) * SECTOR];
            toc[..8].copy_from_slice(if area == 0 { b"TWOCHTOC" } else { b"MULCHTOC" });
            toc[0x14] = 4;
            toc[0x15] = if dst { 0 } else { 2 };
            toc[0x20] = channels as u8;
            toc[0x40..0x43].copy_from_slice(&time(count));
            toc[0x45] = 2;
            put_u32(toc, 0x48, first_audio as u32);
            put_u32(toc, 0x4C, last as u32);
            let (lists, rest) = toc[SECTOR..].split_at_mut(SECTOR);
            lists[..8].copy_from_slice(b"SACDTRL1");
            put_u32(lists, 8, first_audio as u32);
            put_u32(lists, 12, (first_audio + 4) as u32);
            put_u32(lists, 8 + 4 * 255, 4);
            put_u32(lists, 12 + 4 * 255, (audio.len() - 4) as u32);
            rest[..8].copy_from_slice(b"SACDTRL2");
            rest[8..11].copy_from_slice(&time(0));
            rest[12..15].copy_from_slice(&time(3));
            rest[8 + 4 * 255..11 + 4 * 255].copy_from_slice(&time(3));
            rest[12 + 4 * 255..15 + 4 * 255].copy_from_slice(&time(count - 3));
        }
        for (index, sector) in audio.iter().enumerate() {
            image[(first_audio + index) * SECTOR..][..SECTOR].copy_from_slice(sector);
        }
        first_audio = last + 1;
    }
    image
}

fn decode_all(decoder: &mut dyn AudioDecoder) -> Vec<Vec<u8>> {
    let mut planes = vec![Vec::new(); usize::from(decoder.spec().channels)];
    while let Some(block) = decoder.next_block().unwrap() {
        for (channel, plane) in planes.iter_mut().enumerate() {
            plane.extend_from_slice(block.dsd_plane(channel).unwrap());
        }
    }
    planes
}

fn open(image: &[u8]) -> Box<dyn AudioDecoder> {
    open_audio_decoder_from(Box::new(Cursor::new(image.to_vec())), DecoderOptions::default()).unwrap()
}

#[test]
fn reads_the_disc_tables() {
    let planes = dst_test_signal(2, 6 * FRAME_BYTES, 3);
    let image = sacd_image(&planes, false);
    let disc = read_sacd_disc(&mut Cursor::new(&image)).unwrap();
    let area = disc.stereo.unwrap();
    assert!(disc.multichannel.is_none());
    assert_eq!((area.channels, area.sample_rate, area.dst, area.frames), (2, 2_822_400, false, 6));
    assert_eq!(area.tracks.len(), 2);
    assert_eq!((area.tracks[1].start_frame, area.tracks[1].frames, area.tracks[1].first_sector), (3, 3, 604));

    let analysis = read_audio_analysis_from(Cursor::new(&image)).unwrap();
    assert_eq!((analysis.format, analysis.codec), (AudioFormatResult::Detected(AudioFileFormat::SacdIso), AudioCodec::Dsd));
    // Sans TOC maître : rien de reconnu.
    let mut blank = image.clone();
    blank[510 * SECTOR..521 * SECTOR].fill(0);
    assert_eq!(read_audio_analysis_from(Cursor::new(&blank)).unwrap().format, AudioFormatResult::Unknown);
}

#[test]
fn decodes_plain_dsd_and_dst_areas() {
    for dst in [false, true] {
        let planes = dst_test_signal(2, 5 * FRAME_BYTES, 11);
        let mut decoder = open(&sacd_image(&planes, dst));
        assert_eq!(decoder.spec().format, SampleFormat::Dsd);
        assert_eq!(decoder.total_frames(), Some(5 * FRAME_BYTES as u64 * 8));
        assert_eq!(decode_all(decoder.as_mut()), planes, "DST : {dst}");
    }
}

#[test]
fn seeks_to_the_byte() {
    let planes = dst_test_signal(2, 8 * FRAME_BYTES, 5);
    let mut decoder = open(&sacd_image(&planes, true));
    for byte in [5 * FRAME_BYTES + 100, 0, 3 * FRAME_BYTES, 8 * FRAME_BYTES - 1] {
        let target = byte as u64 * 8;
        assert_eq!(decoder.seek(target + 5).unwrap(), target);
        assert_eq!(decode_all(decoder.as_mut())[1], planes[1][byte..], "octet {byte}");
    }
}

#[test]
fn falls_back_to_the_table_copies() {
    let planes = dst_test_signal(2, 3 * FRAME_BYTES, 9);
    let mut image = sacd_image(&planes, false);
    // TOC maître et première copie du TOC de zone illisibles.
    image[510 * SECTOR..511 * SECTOR].fill(0xEE);
    image[AREA_TOC * SECTOR..(AREA_TOC + 1) * SECTOR].fill(0xEE);
    let decoder = SacdDecoder::from_source(Box::new(Cursor::new(image.clone()))).unwrap();
    let mut decoder: Box<dyn AudioDecoder> = Box::new(decoder);
    assert_eq!(decode_all(decoder.as_mut()), planes);
}

#[test]
fn lists_and_opens_the_tracks_of_both_areas() {
    let stereo = dst_test_signal(2, 7 * FRAME_BYTES, 4);
    let multichannel = dst_test_signal(6, 5 * FRAME_BYTES, 8);
    let image = disc_image(&[(&stereo, true), (&multichannel, false)]);
    let source = || Box::new(Cursor::new(image.clone()));
    let tracks = list_audio_tracks_from(source()).unwrap();
    let ids: Vec<String> = tracks.iter().map(|track| track.id.to_string()).collect();
    assert_eq!(ids, ["stereo/1", "stereo/2", "multichannel/1", "multichannel/2"]);
    let bits = FRAME_BYTES as u64 * 8;
    let summary: Vec<_> = tracks.iter().map(|track| (track.channels, track.format, track.frames)).collect();
    assert_eq!(summary, [(2, SampleFormat::Dsd, Some(3 * bits)), (2, SampleFormat::Dsd, Some(4 * bits)), (6, SampleFormat::Dsd, Some(3 * bits)), (6, SampleFormat::Dsd, Some(2 * bits))]);

    // Chaque piste rend sa plage, et deux pistes voisines recomposent la zone.
    for (planes, area, split) in [(&stereo, TrackArea::Stereo, 3), (&multichannel, TrackArea::Multichannel, 3)] {
        let mut joined = vec![Vec::new(); planes.len()];
        for number in [1, 2] {
            let id = TrackId { area, number };
            let mut decoder = open_audio_track_from(source(), id, DecoderOptions::default()).unwrap();
            let start = if number == 1 { 0 } else { split * FRAME_BYTES };
            let end = if number == 1 { split * FRAME_BYTES } else { planes[0].len() };
            assert_eq!(decoder.total_frames(), Some((end - start) as u64 * 8));
            let decoded = decode_all(decoder.as_mut());
            for (channel, plane) in decoded.iter().enumerate() {
                assert_eq!(plane[..], planes[channel][start..end], "{id}");
                joined[channel].extend_from_slice(plane);
            }
        }
        assert_eq!(&joined, planes);
    }

    // Déplacement relatif à la piste, borné à sa fin.
    let id: TrackId = "stereo/2".parse().unwrap();
    let mut decoder = open_audio_track_from(source(), id, DecoderOptions::default()).unwrap();
    let byte = FRAME_BYTES + 77;
    assert_eq!(decoder.seek(byte as u64 * 8 + 3).unwrap(), byte as u64 * 8);
    assert_eq!(decode_all(decoder.as_mut())[0], stereo[0][3 * FRAME_BYTES + byte..]);
    assert_eq!(decoder.seek(u64::MAX).unwrap(), 4 * bits);
    assert!(decoder.next_block().unwrap().is_none());

    // Fichier entier : zone stéréo ; pistes absentes refusées.
    let mut whole = open_audio_track_from(source(), TrackId::WHOLE, DecoderOptions::default()).unwrap();
    assert_eq!(decode_all(whole.as_mut()), stereo);
    for missing in ["stereo/3", "multichannel/0", "2"] {
        let id = missing.parse::<TrackId>();
        assert!(id.is_err() || open_audio_track_from(source(), id.unwrap(), DecoderOptions::default()).is_err(), "{missing}");
    }
}

#[test]
fn track_ids_round_trip() {
    for text in ["1", "stereo/3", "multichannel/12"] {
        assert_eq!(text.parse::<TrackId>().unwrap().to_string(), text);
    }
    for text in ["", "0", "stereo/", "surround/2", "stereo/x"] {
        assert!(text.parse::<TrackId>().is_err(), "{text}");
    }
}
