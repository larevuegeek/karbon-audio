//! Comparaison bit à bit d'un flux DSD décodé (DST, DSF, DFF) avec FFmpeg. FFmpeg ne rend
//! pas le DSD brut : ses décodeurs DSD et DST convertissent tous deux en PCM flottant à
//! Fs/8 par la même table (dsd2pcm). Nos octets DSD sont donc écrits dans un DSDIFF non
//! compressé, que FFmpeg convertit à son tour : les deux sorties flottantes sont égales au
//! bit près si et seulement si les flux DSD le sont (à la marge d'arrondi du filtre près,
//! qui ne peut masquer un écart qu'au-delà de quelques coefficients minimes).

use crate::decoder::{AudioDecoder, AudioPlanes};
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Default)]
pub(crate) struct DsdComparison {
    /// Échantillons PCM (Fs/8) par canal produits par FFmpeg depuis nos octets / l'original.
    pub ours_frames: u64,
    pub theirs_frames: u64,
    pub different: u64,
    pub first_difference: Option<u64>,
    pub max_difference: f64,
    pub signal: f64,
    pub error: f64,
    pub ours_error: Option<String>,
    pub theirs_error: Option<String>,
}

/// Identifiants de canaux DSDIFF usuels (stéréo, 5.0, 5.1…).
fn channel_ids(channels: usize) -> Vec<&'static [u8; 4]> {
    match channels {
        1 => vec![b"C   "],
        2 => vec![b"SLFT", b"SRGT"],
        3 => vec![b"MLFT", b"MRGT", b"C   "],
        4 => vec![b"MLFT", b"MRGT", b"LS  ", b"RS  "],
        5 => vec![b"MLFT", b"MRGT", b"C   ", b"LS  ", b"RS  "],
        _ => [b"MLFT", b"MRGT", b"C   ", b"LFE ", b"LS  ", b"RS  "].into_iter().cycle().take(channels).collect(),
    }
}

/// Écrit tout le flux DSD du décodeur dans un DSDIFF non compressé ; renvoie les bits par canal.
pub(crate) fn write_dsd_dff(decoder: &mut dyn AudioDecoder, path: &Path) -> io::Result<u64> {
    let spec = decoder.spec();
    let channels = usize::from(spec.channels);
    let mut file = BufWriter::new(File::create(path)?);
    let mut property = b"SND ".to_vec();
    let chunk = |property: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]| {
        property.extend_from_slice(id);
        property.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        property.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            property.push(0);
        }
    };
    chunk(&mut property, b"FS  ", &spec.sample_rate.to_be_bytes());
    let mut ids = spec.channels.to_be_bytes().to_vec();
    for id in channel_ids(channels) {
        ids.extend_from_slice(id);
    }
    chunk(&mut property, b"CHNL", &ids);
    chunk(&mut property, b"CMPR", b"DSD \x0enot compressed\0");
    let mut header = b"FRM8\0\0\0\0\0\0\0\0DSD ".to_vec();
    chunk(&mut header, b"FVER", &0x0105_0000u32.to_be_bytes());
    chunk(&mut header, b"PROP", &property);
    header.extend_from_slice(b"DSD \0\0\0\0\0\0\0\0");
    file.write_all(&header)?;
    let mut bytes = 0u64;
    let mut interleaved = Vec::new();
    while let Some(block) = decoder.next_block()? {
        let AudioPlanes::Dsd(planes) = block.planes else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Bloc DSD attendu"));
        };
        let count = block.frames / 8;
        interleaved.clear();
        for index in 0..count {
            interleaved.extend(planes[..channels].iter().map(|plane| plane[index]));
        }
        file.write_all(&interleaved)?;
        bytes += count as u64;
    }
    let data = bytes * channels as u64;
    if data % 2 == 1 {
        file.write_all(&[0])?;
    }
    let mut file = file.into_inner().map_err(|error| error.into_error())?;
    let total = header.len() as u64 + data + (data & 1);
    file.seek(SeekFrom::Start(4))?;
    file.write_all(&(total - 12).to_be_bytes())?;
    file.seek(SeekFrom::Start(header.len() as u64 - 8))?;
    file.write_all(&data.to_be_bytes())?;
    Ok(bytes * 8)
}

fn spawn_f32(ffmpeg: &Path, path: &Path) -> io::Result<Child> {
    Command::new(ffmpeg)
        .args(["-hide_banner", "-nostdin", "-v", "error", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-f", "f32le", "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
}

/// Lit au moins `wanted` octets de plus (sauf fin) dans `buffer`.
fn fill(source: &mut impl Read, buffer: &mut Vec<u8>, wanted: usize, done: &mut bool) {
    let mut chunk = [0u8; 1 << 16];
    let target = buffer.len() + wanted;
    while !*done && buffer.len() < target {
        match source.read(&mut chunk) {
            Ok(0) | Err(_) => *done = true,
            Ok(count) => buffer.extend_from_slice(&chunk[..count]),
        }
    }
}

fn count_rest(source: &mut impl Read) -> u64 {
    io::copy(source, &mut io::sink()).unwrap_or(0)
}

/// Compare nos octets DSD (décodeur déjà ouvert) avec le décodage FFmpeg de `path`.
pub(crate) fn compare_dsd_with_ffmpeg(ffmpeg: &Path, path: &Path, decoder: &mut dyn AudioDecoder) -> DsdComparison {
    let mut result = DsdComparison::default();
    let channels = usize::from(decoder.spec().channels).max(1);
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let temporary = std::env::temp_dir().join(format!(
        "rustmusic-dsd-{}-{}.dff",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    if let Err(error) = write_dsd_dff(decoder, &temporary) {
        result.ours_error = Some(format!("décodage : {error}"));
        let _ = fs::remove_file(&temporary);
        return result;
    }
    let (mut ours, mut theirs) = match (spawn_f32(ffmpeg, &temporary), spawn_f32(ffmpeg, path)) {
        (Ok(ours), Ok(theirs)) => (ours, theirs),
        (ours, theirs) => {
            result.theirs_error = Some("lancement de FFmpeg impossible".into());
            for mut child in [ours.ok(), theirs.ok()].into_iter().flatten() {
                let _ = child.kill();
            }
            let _ = fs::remove_file(&temporary);
            return result;
        }
    };
    let (Some(mut ours_out), Some(mut theirs_out)) = (ours.stdout.take(), theirs.stdout.take()) else {
        result.theirs_error = Some("sortie de FFmpeg indisponible".into());
        return result;
    };
    let (mut ours_bytes, mut theirs_bytes) = (Vec::new(), Vec::new());
    let (mut ours_done, mut theirs_done) = (false, false);
    let mut compared = 0u64;
    let (ours_extra, theirs_extra) = loop {
        fill(&mut ours_out, &mut ours_bytes, 1 << 20, &mut ours_done);
        fill(&mut theirs_out, &mut theirs_bytes, 1 << 20, &mut theirs_done);
        let common = ours_bytes.len().min(theirs_bytes.len()) / 4;
        for index in 0..common {
            let ours_value = f32::from_le_bytes(ours_bytes[index * 4..index * 4 + 4].try_into().unwrap_or_default());
            let reference = f32::from_le_bytes(theirs_bytes[index * 4..index * 4 + 4].try_into().unwrap_or_default());
            result.signal += f64::from(reference) * f64::from(reference);
            if ours_value.to_bits() != reference.to_bits() {
                let difference = f64::from(ours_value) - f64::from(reference);
                result.error += difference * difference;
                result.max_difference = result.max_difference.max(difference.abs());
                result.different += 1;
                result.first_difference.get_or_insert((compared + index as u64) / channels as u64);
            }
        }
        compared += common as u64;
        ours_bytes.drain(..common * 4);
        theirs_bytes.drain(..common * 4);
        if ours_done && theirs_done {
            break ((ours_bytes.len() / 4) as u64, (theirs_bytes.len() / 4) as u64);
        }
        if (ours_done && ours_bytes.len() < 4) || (theirs_done && theirs_bytes.len() < 4) {
            // Un côté est fini : compter le reste de l'autre sans le garder.
            let ours_rest = ours_bytes.len() as u64 + count_rest(&mut ours_out);
            let theirs_rest = theirs_bytes.len() as u64 + count_rest(&mut theirs_out);
            break (ours_rest / 4, theirs_rest / 4);
        }
    };
    result.ours_frames = (compared + ours_extra) / channels as u64;
    result.theirs_frames = (compared + theirs_extra) / channels as u64;
    if !ours.wait().is_ok_and(|status| status.success()) {
        result.ours_error = Some("FFmpeg n'a pas relu notre DSDIFF".into());
    }
    if !theirs.wait().is_ok_and(|status| status.success()) || result.theirs_frames == 0 {
        result.theirs_error = Some("FFmpeg n'a pas décodé l'original".into());
    }
    let _ = fs::remove_file(&temporary);
    result
}
