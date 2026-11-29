//! Outil de mesure des contrôles de redondance sur des fichiers valides : chaque contrôle est
//! calculé sans être appliqué, trame par trame, et les échecs sont comptés par fichier.
//!
//! `DTS_CRC_DIRS="dossier1;dossier2" cargo test --release measure_crc_directory -- --ignored
//! --nocapture`

use super::*;
use crate::decoder::dts::dts_crc::{CRC_KINDS, ENFORCED_OVERRIDE};
use crate::decoder::dts::dts_frame::FrameDecoder;
use crate::source::format::wave::read_wave_layout;
use std::fs::File;
use std::path::{Path, PathBuf};

const KIND_NAMES: [&str; CRC_KINDS] = [
    "EXSS", "XLL", "XLL-ens", "NAVI", "XBR", "X96", "X96-ens", "XXCh", "XXCh-ens", "LBR",
];

/// Candidats de portée du HCRC de l'en-tête Core (bits 89 à 105), que la norme ne définit
/// pas : (nom, début, fin) des bits couverts, CRC comparé au HCRC stocké.
const CORE_CANDIDATES: [(&str, usize, usize); 4] = [
    ("FTYPE..HFLAG", 32, 89),
    ("SYNC..HFLAG", 0, 89),
    ("FSIZE..HFLAG", 45, 89),
    ("AMODE..HFLAG", 59, 89),
];

/// CRC-16 CCITT d'une plage de bits quelconque, poids fort d'abord.
fn crc_bits(data: &[u8], start: usize, end: usize) -> u16 {
    let mut crc = 0xFFFFu16;
    for bit in start..end {
        let value = (data[bit / 8] >> (7 - bit % 8)) & 1;
        let top = ((crc >> 15) as u8) ^ value;
        crc <<= 1;
        if top != 0 {
            crc ^= 0x1021;
        }
    }
    crc
}

fn bits(data: &[u8], start: usize, count: usize) -> u32 {
    (start..start + count).fold(0, |value, bit| {
        (value << 1) | u32::from((data[bit / 8] >> (7 - bit % 8)) & 1)
    })
}

#[derive(Default)]
struct FileReport {
    packets: u64,
    errors: u64,
    /// Échecs dont le paquet suivant commence après la fin du paquet (masquables).
    concealable: u64,
    core_crc_frames: u64,
    core_matches: [u64; CORE_CANDIDATES.len()],
    counts: [[u64; 2]; CRC_KINDS],
}

fn collect(directory: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect(&path, files);
        } else if path.extension().is_some_and(|extension| {
            let extension = extension.to_string_lossy().to_ascii_lowercase();
            matches!(extension.as_str(), "dts" | "dtshd" | "wav" | "cpt")
        }) {
            files.push(path);
        }
    }
}

/// Plage du flux DTS d'un fichier : WAVE (DTS-CD), conteneur DTS-HD ou flux brut.
fn stream_range(path: &Path) -> io::Result<(Box<dyn ReadSeek>, u64, u64)> {
    let mut file = File::open(path)?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)?;
    file.seek(SeekFrom::Start(0))?;
    if &magic == b"RIFF" {
        let layout = read_wave_layout(&mut file)?;
        return Ok((
            Box::new(file),
            layout.data_offset,
            layout.data_offset + layout.data_len,
        ));
    }
    let end = file.seek(SeekFrom::End(0))?;
    file.seek(SeekFrom::Start(0))?;
    let mut source: Box<dyn ReadSeek> = Box::new(file);
    let mut header = Vec::with_capacity(16);
    (&mut source).take(16).read_to_end(&mut header)?;
    if header.starts_with(DTS_HD_MAGIC) {
        let (start, length, _) = read_dts_hd_chunks(&mut source, end)?;
        return Ok((source, start, start + length));
    }
    skip_id3_tag(&mut source, &mut header)?;
    let start = source.stream_position()? - header.len() as u64;
    Ok((source, start, end))
}

fn measure_file(path: &Path) -> io::Result<FileReport> {
    let (source, start, end) = stream_range(path)?;
    let (mut stream, _) = DtsStream::open(source, start, end)?;
    let mut frame = FrameDecoder::new();
    let mut report = FileReport::default();
    let mut failed: Option<u64> = None;
    while let Some(mark) = stream.next_frame(true)? {
        if let Some(failed_end) = failed.take()
            && mark.offset >= failed_end
        {
            report.concealable += 1;
        }
        report.packets += 1;
        let data = stream.frame_data();
        // En-tête Core avec CPF : portées candidates du HCRC.
        if data.len() >= 14
            && u32::from_be_bytes([data[0], data[1], data[2], data[3]]) == 0x7FFE_8001
            && bits(data, 38, 1) == 1
        {
            report.core_crc_frames += 1;
            let stored = bits(data, 89, 16) as u16;
            for (index, &(_, first, last)) in CORE_CANDIDATES.iter().enumerate() {
                if crc_bits(data, first, last) == stored {
                    report.core_matches[index] += 1;
                }
            }
        }
        let length = data.len() as u64;
        if frame.decode(data).is_err() {
            report.errors += 1;
            failed = Some(mark.offset + length);
            stream.resync_after(mark.offset)?;
        }
    }
    report.counts = frame.crc_counts();
    Ok(report)
}

/// Contrôles mesurés sur tous les fichiers DTS des dossiers de `DTS_CRC_DIRS` (séparés par
/// « ; ») : un contrôle qui échoue sur un fichier valide ne doit pas être appliqué.
#[test]
#[ignore]
fn measure_crc_directory() {
    let Some(directories) = std::env::var_os("DTS_CRC_DIRS") else {
        return;
    };
    ENFORCED_OVERRIDE.with(|enforced| enforced.set(Some(0)));
    let mut files = Vec::new();
    for directory in directories.to_string_lossy().split(';') {
        collect(Path::new(directory), &mut files);
    }
    let mut total = FileReport::default();
    let mut failing = [0usize; CRC_KINDS];
    let mut checked = [0usize; CRC_KINDS];
    let mut measured = 0;
    for path in &files {
        let report = match measure_file(path) {
            Ok(report) => report,
            Err(error) => {
                eprintln!("ignoré {} : {error}", path.display());
                continue;
            }
        };
        measured += 1;
        let mut line = format!(
            "{} | paquets {} | erreurs {} (masquables {})",
            path.display(),
            report.packets,
            report.errors,
            report.concealable
        );
        for (kind, count) in report.counts.iter().enumerate() {
            if count[0] > 0 {
                checked[kind] += 1;
                line += &format!(
                    " | {} {}/{}",
                    KIND_NAMES[kind],
                    count[0] - count[1],
                    count[0]
                );
            }
            if count[1] > 0 {
                failing[kind] += 1;
            }
            total.counts[kind][0] += count[0];
            total.counts[kind][1] += count[1];
        }
        if report.core_crc_frames > 0 {
            line += &format!(
                " | HCRC {} trames, accords {:?}",
                report.core_crc_frames, report.core_matches
            );
        }
        eprintln!("{line}");
        total.packets += report.packets;
        total.errors += report.errors;
        total.concealable += report.concealable;
        total.core_crc_frames += report.core_crc_frames;
        for (sum, value) in total.core_matches.iter_mut().zip(report.core_matches) {
            *sum += value;
        }
    }
    eprintln!(
        "\n{measured} fichiers, {} paquets, {} erreurs de décodage ({} masquables)",
        total.packets, total.errors, total.concealable
    );
    for kind in 0..CRC_KINDS {
        eprintln!(
            "{:8} : {} contrôles, {} échecs ; fichiers concernés {}, en échec {}",
            KIND_NAMES[kind],
            total.counts[kind][0],
            total.counts[kind][1],
            checked[kind],
            failing[kind]
        );
    }
    eprintln!("HCRC Core : {} trames avec CPF", total.core_crc_frames);
    for (index, &(name, _, _)) in CORE_CANDIDATES.iter().enumerate() {
        eprintln!("  portée {name} : {} accords", total.core_matches[index]);
    }
}

/// Empreinte du décodage d'un fichier : (échantillons, FNV-1a 64 bits des échantillons
/// entrelacés, paquets masqués).
fn decode_fingerprint(path: &Path) -> io::Result<(u64, u64, u64)> {
    let (source, start, end) = stream_range(path)?;
    let mut decoder = DtsDecoder::from_range(source, start, end - start)?;
    let channels = usize::from(decoder.spec().channels);
    let mut hash = 0xCBF2_9CE4_8422_2325u64;
    let mut frames = 0u64;
    while let Some(block) = decoder.next_block()? {
        for index in 0..block.frames {
            for channel in 0..channels {
                let bits = match (block.float_plane(channel), block.int_plane(channel)) {
                    (Some(plane), _) => plane[index].to_bits(),
                    (_, Some(plane)) => plane[index] as u32,
                    _ => 0,
                };
                for byte in bits.to_le_bytes() {
                    hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01B3);
                }
            }
        }
        frames += block.frames as u64;
    }
    Ok((frames, hash, decoder.concealed))
}

/// Empreintes des décodages des fichiers de `DTS_CRC_DIRS` (comparaison avant/après une
/// modification) et paquets masqués : aucun sur un fichier valide.
#[test]
#[ignore]
fn fingerprint_directory() {
    let Some(directories) = std::env::var_os("DTS_CRC_DIRS") else {
        return;
    };
    let mut files = Vec::new();
    for directory in directories.to_string_lossy().split(';') {
        collect(Path::new(directory), &mut files);
    }
    let mut concealed = 0;
    for path in &files {
        match decode_fingerprint(path) {
            Ok((frames, hash, count)) => {
                concealed += count;
                println!(
                    "{} | {frames} | {hash:016x} | masqués {count}",
                    path.display()
                );
            }
            Err(error) => println!("{} | erreur {error}", path.display()),
        }
    }
    println!("total masqués {concealed}");
}
