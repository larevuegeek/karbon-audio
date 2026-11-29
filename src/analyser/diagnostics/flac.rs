//! Diagnostic temporaire des limites des métadonnées FLAC, hors lecteur de production.
//! Les contenus sont sautés : ni tags, ni images, ni échantillons ne sont chargés.

use std::io::{self, Read, Seek, SeekFrom};

const MAX_BLOCKS: usize = 4096;

#[derive(Debug)]
struct Block {
    position: u64,
    kind: u8,
    length: u32,
    last: bool,
}

#[derive(Debug)]
struct Report {
    file_end: u64,
    blocks: Vec<Block>,
    audio_offset: Option<u64>,
    issue: Option<String>,
}

fn inspect_limits(source: &mut (impl Read + Seek), start: u64) -> io::Result<Report> {
    let file_end = source.seek(SeekFrom::End(0))?;
    source.seek(SeekFrom::Start(start))?;
    let mut signature = [0; 4];
    source.read_exact(&mut signature)?;
    if &signature != b"fLaC" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Signature FLAC absente",
        ));
    }
    let mut report = Report {
        file_end,
        blocks: Vec::new(),
        audio_offset: None,
        issue: None,
    };
    let mut position = start + 4; // Les 4 octets viennent d'être lus dans le fichier.
    for index in 0..MAX_BLOCKS {
        if position > file_end || file_end - position < 4 {
            report.issue = Some(format!(
                "En-tête de bloc incomplet à {position}, avant tout indicateur de dernier bloc."
            ));
            return Ok(report);
        }
        source.seek(SeekFrom::Start(position))?;
        let mut header = [0; 4];
        source.read_exact(&mut header)?;
        let kind = header[0] & 0x7F;
        let last = header[0] & 0x80 != 0;
        let length = u32::from_be_bytes([0, header[1], header[2], header[3]]);
        report.blocks.push(Block {
            position,
            kind,
            length,
            last,
        });
        if (index == 0 && (kind != 0 || length != 34)) || (index != 0 && kind == 0) || kind == 127 {
            report.issue = Some(format!(
                "Type ou taille de bloc invalide à {position} : type {kind}, taille {length}."
            ));
            return Ok(report);
        }
        let end = position
            .checked_add(4)
            .and_then(|value| value.checked_add(u64::from(length)));
        let Some(end) = end else {
            report.issue = Some(format!(
                "Dépassement numérique dans la taille du bloc à {position}."
            ));
            return Ok(report);
        };
        if end > file_end {
            report.issue = Some(format!(
                "Le bloc à {position} annonce une fin à {end}, soit {} octets au-delà du fichier.",
                end - file_end
            ));
            return Ok(report);
        }
        if last {
            report.audio_offset = Some(end);
            if end == file_end {
                report.issue = Some(
                    "Les métadonnées occupent tout le fichier : aucun octet audio ne suit.".into(),
                );
            }
            return Ok(report);
        }
        position = end;
    }
    report.issue = Some(format!(
        "Limite de {MAX_BLOCKS} blocs atteinte : diagnostic arrêté."
    ));
    Ok(report)
}

pub(super) fn inspect_flac_metadata(source: &mut (impl Read + Seek), start: u64) -> io::Result<()> {
    println!("Diagnostic FLAC : en-têtes de métadonnées uniquement, contenus sautés par seek.");
    let report = inspect_limits(source, start)?;
    for (index, block) in report.blocks.iter().enumerate() {
        println!(
            "  Bloc {index} : position {}, type {}, contenu {} octets, dernier = {}",
            block.position, block.kind, block.length, block.last
        );
    }
    if let Some(issue) = &report.issue {
        println!("Diagnostic : {issue}");
    }
    if let Some(offset) = report.audio_offset {
        println!(
            "Début annoncé des trames : {offset} ; octets restants : {}",
            report.file_end - offset
        );
        source.seek(SeekFrom::Start(offset))?;
        let mut prefix = Vec::with_capacity(16);
        source.take(16).read_to_end(&mut prefix)?;
        println!("Octets à cette position : {prefix:02X?}");
        if report.issue.is_none() {
            println!(
                "Les tailles des blocs tiennent dans le fichier. Leurs contenus et les trames audio restent à valider."
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn streaminfo(last: bool) -> Vec<u8> {
        let mut bytes = b"fLaC".to_vec();
        bytes.extend([if last { 0x80 } else { 0 }, 0, 0, 34]);
        bytes.extend([0; 34]);
        bytes
    }

    #[test]
    fn locates_audio_after_multiple_metadata_blocks_from_nonzero_start() {
        let mut bytes = vec![0; 7];
        bytes.extend(streaminfo(false));
        bytes.extend([0x84, 0, 0, 8]);
        bytes.extend([0; 8]);
        bytes.extend([0xFF, 0xF8, 0, 0]);
        let report = inspect_limits(&mut Cursor::new(bytes), 7).unwrap();
        assert_eq!(report.blocks.len(), 2);
        assert_eq!(report.audio_offset, Some(61));
        assert!(report.issue.is_none());
    }

    #[test]
    fn reports_overrun_missing_last_flag_and_absent_audio() {
        let mut overrun = streaminfo(false);
        overrun.extend([0x86, 0, 1, 0]);
        let report = inspect_limits(&mut Cursor::new(overrun), 0).unwrap();
        assert!(report.issue.unwrap().contains("au-delà"));
        let report = inspect_limits(&mut Cursor::new(streaminfo(false)), 0).unwrap();
        assert!(report.issue.unwrap().contains("incomplet"));
        let report = inspect_limits(&mut Cursor::new(streaminfo(true)), 0).unwrap();
        assert_eq!(report.audio_offset, Some(42));
        assert!(report.issue.unwrap().contains("aucun octet audio"));
    }

    #[test]
    fn rejects_duplicate_streaminfo_and_reserved_type_and_limits_block_count() {
        for header in [[0x80, 0, 0, 34], [0xFF, 0, 0, 0]] {
            let mut bytes = streaminfo(false);
            bytes.extend(header);
            assert!(
                inspect_limits(&mut Cursor::new(bytes), 0)
                    .unwrap()
                    .issue
                    .unwrap()
                    .contains("invalide")
            );
        }
        let mut bytes = streaminfo(false);
        for _ in 0..MAX_BLOCKS {
            bytes.extend([1, 0, 0, 0]);
        }
        let report = inspect_limits(&mut Cursor::new(bytes), 0).unwrap();
        assert_eq!(report.blocks.len(), MAX_BLOCKS);
        assert!(report.issue.unwrap().contains("Limite"));
    }

    #[test]
    fn skips_metadata_payloads_instead_of_loading_them() {
        struct HeadersOnly(Cursor<Vec<u8>>);
        impl Read for HeadersOnly {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                assert!(buffer.len() <= 4);
                assert!(matches!(self.0.position(), 0 | 4 | 42));
                self.0.read(buffer)
            }
        }
        impl Seek for HeadersOnly {
            fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
                self.0.seek(position)
            }
        }
        let mut bytes = streaminfo(false);
        bytes.extend([0x86, 0x10, 0, 0]); // PICTURE d'un Mio.
        bytes.resize(46 + 1_048_576, 0);
        bytes.extend([0xFF, 0xF8]);
        let report = inspect_limits(&mut HeadersOnly(Cursor::new(bytes)), 0).unwrap();
        assert_eq!(report.audio_offset, Some(46 + 1_048_576));
        assert!(report.issue.is_none());
    }
}
