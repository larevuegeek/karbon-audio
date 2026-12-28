//! Durée d'un MP3 dont l'index de tête (Xing, Info, VBRI) manque, est resté à zéro ou décrit un
//! autre fichier collé devant : elle vient d'une soixantaine de points lus dans le fichier.

use super::mpeg_audio_reader::MpegStreamInfo;
use crate::decoder::ReadSeek;
use crate::decoder::mpeg_audio::{FrameHeader, HEADER_LEN, is_sync_word};
use std::io::{self, SeekFrom};

/// Points lus, et leur taille.
const POINTS: usize = 64;
const POINT: u64 = 16 << 10;
/// Points comparés pour reconnaître un débit constant.
const CHECKS: u64 = 8;
/// Fichier assez petit pour être lu en entier.
const SMALL: u64 = 4 << 20;

/// Échantillons écoulés à des points régulièrement espacés des données (`POINTS` + 1 valeurs).
#[derive(Debug, Clone)]
pub(crate) struct MpegMeasure {
    curve: Vec<f64>,
}

impl MpegMeasure {
    pub(crate) fn samples(&self) -> u64 {
        self.curve.last().map_or(0, |total| *total as u64)
    }

    /// Part des octets où se trouve l'échantillon `sample`.
    pub(crate) fn place(&self, sample: u64) -> f64 {
        let (sample, last) = (sample as f64, self.curve.len() - 1);
        let above = self.curve.partition_point(|&value| value <= sample).clamp(1, last);
        let (low, high) = (self.curve[above - 1], self.curve[above]);
        let within = if high > low { ((sample - low) / (high - low)).clamp(0.0, 1.0) } else { 0.0 };
        (above as f64 - 1.0 + within) / last as f64
    }

    /// Échantillon à la part `place` des octets (inverse de `place`).
    pub(crate) fn sample(&self, place: f64) -> u64 {
        let last = self.curve.len() - 1;
        let at = place.clamp(0.0, 1.0) * last as f64;
        let index = (at as usize).min(last - 1);
        (self.curve[index] + (self.curve[index + 1] - self.curve[index]) * (at - index as f64)) as u64
    }
}

/// Données audio à mesurer : `tag`, position de la trame d'information, ou `start` sans elle.
pub(crate) struct MpegSpan {
    pub(crate) tag: u64,
    pub(crate) start: u64,
    pub(crate) end: u64,
}

/// `None` : l'index est juste, ou le débit constant suffit à connaître la durée.
pub(crate) fn measure_if_needed(
    source: &mut Box<dyn ReadSeek>,
    span: &MpegSpan,
    header: &FrameHeader,
    info: &MpegStreamInfo,
) -> io::Result<Option<MpegMeasure>> {
    let size = span.end.saturating_sub(span.start);
    if header.layer != 3 || size == 0 {
        return Ok(None);
    }
    let announced = info.xing_frames.or(info.vbri_frames).filter(|&frames| frames > 0);
    if let (Some(_), Some(bytes)) = (announced, info.xing_bytes) {
        let whole = span.end - span.tag;
        if u64::from(bytes).abs_diff(whole) <= whole / 20 + POINT {
            return Ok(None);
        }
    }
    let indexed = span.tag != span.start;
    if !indexed && is_constant(source, span, header)? {
        return Ok(None);
    }
    let Some(measure) = measure(source, span, header)? else {
        return Ok(None);
    };
    // Index juste malgré tout : taille absente, tags de fin inconnus.
    let right = announced.is_some_and(|frames| {
        let samples = f64::from(frames) * header.samples() as f64;
        (samples / measure.samples().max(1) as f64 - 1.0).abs() < 0.05
    });
    Ok((!right).then_some(measure))
}

fn read_at(source: &mut Box<dyn ReadSeek>, offset: u64, buffer: &mut [u8]) -> io::Result<usize> {
    source.seek(SeekFrom::Start(offset))?;
    let mut total = 0;
    while total < buffer.len() {
        match source.read(&mut buffer[total..]) {
            Ok(0) => break,
            Ok(count) => total += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(total)
}

/// Trame du même flux au début de `bytes`.
fn frame(bytes: &[u8], like: &FrameHeader) -> Option<FrameHeader> {
    let word = u32::from_be_bytes(bytes.get(..HEADER_LEN)?.try_into().ok()?);
    if !is_sync_word(word) {
        return None;
    }
    FrameHeader::parse_with(word, None).filter(|header| header.is_similar(like))
}

/// Trames entières qui se suivent depuis `at` : octets, échantillons, nombre.
fn chain(bytes: &[u8], mut at: usize, like: &FrameHeader) -> (usize, u64, usize) {
    let (start, mut samples, mut count) = (at, 0, 0);
    while let Some(header) = bytes.get(at..).and_then(|rest| frame(rest, like)) {
        if at + header.frame_len > bytes.len() {
            break;
        }
        at += header.frame_len;
        samples += header.samples() as u64;
        count += 1;
    }
    (at - start, samples, count)
}

/// Début de la première suite de trois trames.
fn first_chain(bytes: &[u8], like: &FrameHeader) -> Option<usize> {
    (0..bytes.len().saturating_sub(HEADER_LEN)).find(|&at| {
        bytes[at] == 0xFF && frame(&bytes[at..], like).is_some() && chain(&bytes[at..bytes.len().min(at + 8192)], 0, like).2 >= 3
    })
}

/// Échantillons par octet autour de `offset` ; `None` sans trame lisible.
fn density(source: &mut Box<dyn ReadSeek>, offset: u64, buffer: &mut [u8], like: &FrameHeader) -> io::Result<Option<f64>> {
    let read = read_at(source, offset, buffer)?;
    let bytes = &buffer[..read];
    Ok(first_chain(bytes, like).map(|from| {
        let (length, samples, _) = chain(bytes, from, like);
        samples as f64 / length as f64
    }))
}

fn is_constant(source: &mut Box<dyn ReadSeek>, span: &MpegSpan, header: &FrameHeader) -> io::Result<bool> {
    let mut buffer = vec![0; POINT as usize];
    let room = (span.end - span.start).saturating_sub(POINT);
    let mut first = None;
    for index in 0..CHECKS {
        let Some(density) = density(source, span.start + room * index / (CHECKS - 1), &mut buffer, header)? else {
            return Ok(false);
        };
        if (density / *first.get_or_insert(density) - 1.0).abs() > 0.02 {
            return Ok(false);
        }
    }
    Ok(true)
}

fn measure(source: &mut Box<dyn ReadSeek>, span: &MpegSpan, header: &FrameHeader) -> io::Result<Option<MpegMeasure>> {
    let size = span.end - span.start;
    let mut curve = vec![0.0];
    let mut total = 0.0;
    if size <= SMALL {
        let mut bytes = vec![0; size as usize];
        let read = read_at(source, span.start, &mut bytes)?;
        bytes.truncate(read);
        let mut at = 0;
        while at < bytes.len() {
            if let Some(next) = frame(&bytes[at..], header) {
                total += next.samples() as f64;
                at += next.frame_len;
            } else if let Some(skip) = first_chain(&bytes[at..], header) {
                at += skip;
            } else {
                break;
            }
            while curve.len() <= POINTS && at * POINTS >= bytes.len() * curve.len() {
                curve.push(total);
            }
        }
        curve.resize(POINTS + 1, total);
    } else {
        let step = size as f64 / POINTS as f64;
        let mut buffer = vec![0; POINT as usize];
        for index in 0..POINTS {
            let middle = span.start + (step * (index as f64 + 0.5)) as u64;
            // Point sans trame (image, octets effacés) : il ne compte pas dans la durée.
            if let Some(density) = density(source, middle - POINT / 2, &mut buffer, header)? {
                total += density * step;
            }
            curve.push(total);
        }
    }
    Ok((total > 0.0).then_some(MpegMeasure { curve }))
}

#[cfg(test)]
#[path = "mpeg_audio_measure_tests.rs"]
mod tests;
