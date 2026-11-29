//! Construction de fichiers MPEG-4 pour les tests : boxes, pistes et dispositions variées
//! (moov avant ou après mdat, tailles 64 bits, co64, stz2, fragments, éditions, iTunSMPB),
//! et accès au corpus public de fichiers réels.

use std::path::{Path, PathBuf};

pub(crate) fn atom(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut bytes = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
    bytes.extend_from_slice(kind);
    bytes.extend_from_slice(payload);
    bytes
}

/// Box à taille 64 bits (champ size = 1).
pub(crate) fn large_atom(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut bytes = 1u32.to_be_bytes().to_vec();
    bytes.extend_from_slice(kind);
    bytes.extend_from_slice(&((payload.len() + 16) as u64).to_be_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

fn full(version: u8, flags: u32, payload: &[u8]) -> Vec<u8> {
    let mut bytes = ((u32::from(version) << 24) | flags).to_be_bytes().to_vec();
    bytes.extend_from_slice(payload);
    bytes
}

/// AudioSampleEntry de type `kind` (version 0) suivie de ses boxes de configuration.
pub(crate) fn audio_entry(
    kind: &[u8; 4],
    channels: u16,
    rate: u32,
    children: &[u8],
) -> Vec<u8> {
    let mut fields = vec![0; 28];
    fields[7] = 1;
    fields[16..18].copy_from_slice(&channels.to_be_bytes());
    fields[19] = 16;
    fields[24..28].copy_from_slice(&(rate << 16).to_be_bytes());
    fields.extend_from_slice(children);
    atom(kind, &fields)
}

pub(crate) fn alac_entry(cookie: &[u8], channels: u16, rate: u32) -> Vec<u8> {
    audio_entry(b"alac", channels, rate, &atom(b"alac", &full(0, 0, cookie)))
}

fn descriptor(tag: u8, payload: &[u8]) -> Vec<u8> {
    let length = payload.len();
    let mut bytes = vec![
        tag,
        0x80 | (length >> 21) as u8 & 0x7F,
        0x80 | (length >> 14) as u8 & 0x7F,
        0x80 | (length >> 7) as u8 & 0x7F,
        length as u8 & 0x7F,
    ];
    bytes.extend_from_slice(payload);
    bytes
}

pub(crate) fn aac_entry(
    audio_specific_config: &[u8],
    channels: u16,
    rate: u32,
) -> Vec<u8> {
    let mut config = vec![0x40, 0x15];
    config.resize(13, 0);
    config.extend(descriptor(5, audio_specific_config));
    let mut es = vec![0, 1, 0];
    es.extend(descriptor(4, &config));
    es.extend(descriptor(6, &[2]));
    let esds = atom(b"esds", &full(0, 0, &descriptor(3, &es)));
    audio_entry(b"mp4a", channels, rate, &esds)
}

#[derive(Debug, Clone)]
pub(crate) struct TestTrack {
    pub entry: Vec<u8>,
    pub timescale: u32,
    pub packets: Vec<Vec<u8>>,
    pub durations: Vec<u32>,
    /// (durée en unités du film, media_time) de l'unique édition.
    pub edit: Option<(u64, i64)>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct TestLayout {
    pub moov_last: bool,
    pub large_boxes: bool,
    pub co64: bool,
    /// Largeur des champs stz2 (4, 8, 16) à la place de stsz.
    pub stz2: Option<u8>,
    /// Échantillons par morceau (alternés) ; vide : 3 puis 5.
    pub chunk_sizes: Vec<u32>,
    /// Octets parasites entre les morceaux.
    pub chunk_gap: usize,
    /// Piste vidéo factice placée avant la piste audio.
    pub video_first: bool,
    pub smpb: Option<String>,
    /// Fragments (moof + mdat) de N paquets ; 0 : film non fragmenté.
    pub fragment_packets: usize,
    pub movie_timescale: u32,
}

fn chunk_plan(layout: &TestLayout, count: usize) -> Vec<usize> {
    let sizes = if layout.chunk_sizes.is_empty() {
        vec![3, 5]
    } else {
        layout.chunk_sizes.clone()
    };
    let mut plan = Vec::new();
    let mut total = 0;
    let mut index = 0;
    while total < count {
        let size = (sizes[index % sizes.len()] as usize).min(count - total);
        plan.push(size);
        total += size;
        index += 1;
    }
    plan
}

fn sample_table(track: &TestTrack, layout: &TestLayout, offsets: &[u64]) -> Vec<u8> {
    let mut stbl = atom(
        b"stsd",
        &full(0, 0, &[&1u32.to_be_bytes()[..], &track.entry].concat()),
    );
    // stts : plages de durées identiques.
    let mut runs: Vec<(u32, u32)> = Vec::new();
    let timed: &[u32] = if layout.fragment_packets > 0 {
        &[]
    } else {
        &track.durations
    };
    for &duration in timed {
        match runs.last_mut() {
            Some((count, delta)) if *delta == duration => *count += 1,
            _ => runs.push((1, duration)),
        }
    }
    let mut stts = (runs.len() as u32).to_be_bytes().to_vec();
    for (count, delta) in runs {
        stts.extend_from_slice(&count.to_be_bytes());
        stts.extend_from_slice(&delta.to_be_bytes());
    }
    stbl.extend(atom(b"stts", &full(0, 0, &stts)));
    // stsc : une entrée par changement de taille de morceau.
    let plan = if layout.fragment_packets > 0 {
        Vec::new()
    } else {
        chunk_plan(layout, track.packets.len())
    };
    let mut entries: Vec<(u32, u32)> = Vec::new();
    for (index, &size) in plan.iter().enumerate() {
        if entries
            .last()
            .is_none_or(|&(_, previous)| previous != size as u32)
        {
            entries.push((index as u32 + 1, size as u32));
        }
    }
    let mut stsc = (entries.len() as u32).to_be_bytes().to_vec();
    for (first, size) in entries {
        stsc.extend_from_slice(&first.to_be_bytes());
        stsc.extend_from_slice(&size.to_be_bytes());
        stsc.extend_from_slice(&1u32.to_be_bytes());
    }
    stbl.extend(atom(b"stsc", &full(0, 0, &stsc)));
    let sizes: Vec<u32> = if layout.fragment_packets > 0 {
        Vec::new()
    } else {
        track
            .packets
            .iter()
            .map(|packet| packet.len() as u32)
            .collect()
    };
    match layout.stz2 {
        None => {
            let mut stsz = 0u32.to_be_bytes().to_vec();
            stsz.extend_from_slice(&(sizes.len() as u32).to_be_bytes());
            for size in &sizes {
                stsz.extend_from_slice(&size.to_be_bytes());
            }
            stbl.extend(atom(b"stsz", &full(0, 0, &stsz)));
        }
        Some(width) => {
            let mut stz2 = vec![0, 0, 0, width];
            stz2.extend_from_slice(&(sizes.len() as u32).to_be_bytes());
            match width {
                4 => {
                    for pair in sizes.chunks(2) {
                        stz2.push(
                            ((pair[0] as u8) << 4) | pair.get(1).map_or(0, |&size| size as u8),
                        );
                    }
                }
                8 => stz2.extend(sizes.iter().map(|&size| size as u8)),
                _ => {
                    for &size in &sizes {
                        stz2.extend_from_slice(&(size as u16).to_be_bytes());
                    }
                }
            }
            stbl.extend(atom(b"stz2", &full(0, 0, &stz2)));
        }
    }
    let mut chunk_offsets = (offsets.len() as u32).to_be_bytes().to_vec();
    for &offset in offsets {
        if layout.co64 {
            chunk_offsets.extend_from_slice(&offset.to_be_bytes());
        } else {
            chunk_offsets.extend_from_slice(&(offset as u32).to_be_bytes());
        }
    }
    stbl.extend(atom(
        if layout.co64 { b"co64" } else { b"stco" },
        &full(0, 0, &chunk_offsets),
    ));
    stbl
}

fn trak(
    id: u32,
    handler: &[u8; 4],
    timescale: u32,
    edit: Option<(u64, i64)>,
    stbl: &[u8],
) -> Vec<u8> {
    let mut tkhd = vec![0; 80];
    tkhd[8..12].copy_from_slice(&id.to_be_bytes());
    let mut content = atom(b"tkhd", &full(0, 7, &tkhd));
    if let Some((duration, media_time)) = edit {
        let mut elst = 1u32.to_be_bytes().to_vec();
        elst.extend_from_slice(&(duration as u32).to_be_bytes());
        elst.extend_from_slice(&(media_time as i32).to_be_bytes());
        elst.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        content.extend(atom(b"edts", &atom(b"elst", &full(0, 0, &elst))));
    }
    let mut mdhd = vec![0; 20];
    mdhd[8..12].copy_from_slice(&timescale.to_be_bytes());
    let mut hdlr = vec![0; 21];
    hdlr[4..8].copy_from_slice(handler);
    let mut mdia = atom(b"mdhd", &full(0, 0, &mdhd));
    mdia.extend(atom(b"hdlr", &full(0, 0, &hdlr)));
    mdia.extend(atom(b"minf", &atom(b"stbl", stbl)));
    content.extend(atom(b"mdia", &mdia));
    atom(b"trak", &content)
}

fn smpb_metadata(text: &str) -> Vec<u8> {
    let mut item = atom(b"mean", &full(0, 0, b"com.apple.iTunes"));
    item.extend(atom(b"name", &full(0, 0, b"iTunSMPB")));
    item.extend(atom(
        b"data",
        &[&[0, 0, 0, 1, 0, 0, 0, 0][..], text.as_bytes()].concat(),
    ));
    let ilst = atom(b"ilst", &atom(b"----", &item));
    let mut meta = full(0, 0, &atom(b"hdlr", &full(0, 0, &[0; 21])));
    meta.extend(ilst);
    atom(b"udta", &atom(b"meta", &meta))
}

fn moov(track: &TestTrack, layout: &TestLayout, offsets: &[u64]) -> Vec<u8> {
    let mut mvhd = vec![0; 96];
    mvhd[8..12].copy_from_slice(&layout.movie_timescale.max(1).to_be_bytes());
    let mut content = atom(b"mvhd", &full(0, 0, &mvhd));
    if layout.video_first {
        let mut video = TestTrack {
            entry: atom(b"avc1", &[0; 78]),
            ..track.clone()
        };
        video.edit = None;
        let stbl = sample_table(
            &video,
            &TestLayout {
                fragment_packets: 1,
                ..TestLayout::default()
            },
            &[],
        );
        content.extend(trak(2, b"vide", 600, None, &stbl));
    }
    content.extend(trak(
        1,
        b"soun",
        track.timescale,
        track.edit,
        &sample_table(track, layout, offsets),
    ));
    if layout.fragment_packets > 0 {
        let mut trex = 1u32.to_be_bytes().to_vec();
        trex.extend_from_slice(&1u32.to_be_bytes());
        trex.extend_from_slice(&track.durations.first().copied().unwrap_or(0).to_be_bytes());
        trex.extend_from_slice(&[0; 8]);
        content.extend(atom(b"mvex", &atom(b"trex", &full(0, 0, &trex))));
    }
    if let Some(text) = &layout.smpb {
        content.extend(smpb_metadata(text));
    }
    let wrap = if layout.large_boxes { large_atom } else { atom };
    wrap(b"moov", &content)
}

/// Fragments : moof (traf, trun avec position, tailles et durées) puis mdat.
fn fragments(track: &TestTrack, per_fragment: usize, mut position: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    for (sequence, packets) in track.packets.chunks(per_fragment).enumerate() {
        let first = sequence * per_fragment;
        let build = |data_offset: u32| {
            let tfhd = full(0, 0x02_0000, &1u32.to_be_bytes());
            let mut trun = (packets.len() as u32).to_be_bytes().to_vec();
            trun.extend_from_slice(&data_offset.to_be_bytes());
            for (index, packet) in packets.iter().enumerate() {
                trun.extend_from_slice(&track.durations[first + index].to_be_bytes());
                trun.extend_from_slice(&(packet.len() as u32).to_be_bytes());
            }
            let mut traf = atom(b"tfhd", &tfhd);
            traf.extend(atom(b"trun", &full(0, 0x301, &trun)));
            let mut moof = atom(b"mfhd", &full(0, 0, &(sequence as u32 + 1).to_be_bytes()));
            moof.extend(atom(b"traf", &traf));
            atom(b"moof", &moof)
        };
        let moof_len = build(0).len();
        let moof = build(moof_len as u32 + 8);
        let mdat = atom(b"mdat", &packets.concat());
        position += (moof.len() + mdat.len()) as u64;
        bytes.extend(moof);
        bytes.extend(mdat);
    }
    let _ = position;
    bytes
}

/// Fichier complet : ftyp, moov et mdat dans la disposition demandée.
pub(crate) fn build_file(track: &TestTrack, layout: &TestLayout) -> Vec<u8> {
    let ftyp = atom(b"ftyp", b"M4A \0\0\0\0M4A mp42isom");
    if layout.fragment_packets > 0 {
        let mut bytes = ftyp;
        bytes.extend(moov(track, layout, &[]));
        let position = bytes.len() as u64;
        bytes.extend(fragments(track, layout.fragment_packets, position));
        return bytes;
    }
    // Contenu de mdat : morceaux, séparés d'octets parasites.
    let plan = chunk_plan(layout, track.packets.len());
    let mut payload = Vec::new();
    let mut relative = Vec::new();
    let mut next = 0;
    for size in plan {
        payload.extend(std::iter::repeat_n(0xEE, layout.chunk_gap));
        relative.push(payload.len() as u64);
        for packet in &track.packets[next..next + size] {
            payload.extend_from_slice(packet);
        }
        next += size;
    }
    let mdat_header = if layout.large_boxes { 16 } else { 8 };
    let mdat = if layout.large_boxes {
        large_atom(b"mdat", &payload)
    } else {
        atom(b"mdat", &payload)
    };
    let placeholder = moov(track, layout, &vec![0; relative.len()]);
    let mdat_start = if layout.moov_last {
        ftyp.len()
    } else {
        ftyp.len() + placeholder.len()
    };
    let offsets: Vec<u64> = relative
        .iter()
        .map(|offset| offset + (mdat_start + mdat_header) as u64)
        .collect();
    let moov = moov(track, layout, &offsets);
    let mut bytes = ftyp;
    if layout.moov_last {
        bytes.extend(mdat);
        bytes.extend(moov);
    } else {
        bytes.extend(moov);
        bytes.extend(mdat);
    }
    bytes
}

/// Corpus public : `RUSTMUSIC_CORPUS`, ou tests/audio-corpus/files à côté de backend.
pub(crate) fn corpus_dir() -> Option<PathBuf> {
    let directory = std::env::var_os("RUSTMUSIC_CORPUS")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/audio-corpus/files")
        });
    directory.is_dir().then_some(directory)
}

/// Fichiers MPEG-4 (signature ftyp ou moov en tête) d'un dossier, récursivement.
pub(crate) fn mpeg4_files(directory: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![directory.to_path_buf()];
    while let Some(current) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            let mut header = [0u8; 8];
            let is_mpeg4 = std::fs::File::open(&path)
                .and_then(|mut file| std::io::Read::read_exact(&mut file, &mut header))
                .is_ok()
                && matches!(&header[4..8], b"ftyp" | b"moov");
            if is_mpeg4 {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}
