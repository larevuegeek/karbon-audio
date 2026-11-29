//! Transcodage vers un fichier : flux complet puis réécriture de l'en-tête définitif.

use super::transcoder::{TranscodeOptions, Transcoder};
use crate::decoder::{DecoderOptions, open_audio_decoder};
use std::fs::File;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::Path;

/// Transcode `input` vers `output` ; renvoie un résumé (format retenu, taille).
pub fn transcode_file(
    input: impl AsRef<Path>,
    output: impl AsRef<Path>,
    options: TranscodeOptions,
) -> io::Result<String> {
    let decoder = open_audio_decoder(input, DecoderOptions::default())?;
    let source = decoder.spec();
    let mut transcoder = Transcoder::new(decoder, options)?;
    let mut file = BufWriter::with_capacity(1 << 20, File::create(output)?);
    let written = io::copy(&mut transcoder, &mut file)?;
    if let Some((offset, header)) = transcoder.final_header() {
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(&header)?;
    }
    file.flush()?;
    Ok(format!(
        "{:?} {} Hz {} canaux → {:?} {} Hz {} bits, {written} octets",
        source.format,
        source.sample_rate,
        source.channels,
        options.container,
        transcoder.sample_rate(),
        transcoder.bits(),
    ))
}
