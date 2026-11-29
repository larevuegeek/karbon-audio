//! Lecteur de conteneur ASF : paquets de taille fixe lus un à un, objets média du flux audio
//! réassemblés à partir de leurs fragments puis désentrelacés si l'étalement d'erreurs est
//! actif. Tampons alloués une fois et réutilisés : aucune allocation par paquet.

use super::asf_header::{AsfHeader, read_asf_header};
use super::asf_packet::{AsfPayload, parse_packet};
use crate::decoder::ReadSeek;
use std::io::{self, Read, Seek, SeekFrom};

/// Plus grand objet média accepté (comme FFmpeg).
const MAX_OBJECT_SIZE: u32 = 1 << 24;

/// Objet média complet du flux audio.
#[derive(Debug)]
pub(crate) struct AsfObject<'a> {
    pub data: &'a [u8],
    /// Paquet où l'objet commence.
    pub packet: u64,
}

pub(crate) struct AsfReader {
    source: Box<dyn ReadSeek>,
    header: AsfHeader,
    /// Position courante de la source, pour éviter les seeks inutiles.
    position: Option<u64>,
    packet: Vec<u8>,
    payloads: Vec<AsfPayload>,
    next_payload: usize,
    next_packet: u64,
    current_packet: u64,
    /// Objet en cours de réassemblage : taille, octets reçus, paquet de départ.
    object: Vec<u8>,
    filled: usize,
    object_packet: u64,
    /// Objet désentrelacé, et indicateur : le dernier objet rendu est celui-ci.
    unscrambled: Vec<u8>,
    last_unscrambled: bool,
}

impl AsfReader {
    pub(crate) fn open(mut source: Box<dyn ReadSeek>) -> io::Result<Self> {
        let header = read_asf_header(&mut source)?;
        let packet_size = header.packet_size as usize;
        Ok(Self {
            source,
            position: None,
            packet: Vec::with_capacity(packet_size),
            payloads: Vec::with_capacity(64),
            next_payload: 0,
            next_packet: 0,
            current_packet: 0,
            object: Vec::new(),
            filled: 0,
            object_packet: 0,
            unscrambled: Vec::new(),
            last_unscrambled: false,
            header,
        })
    }

    pub(crate) fn header(&self) -> &AsfHeader {
        &self.header
    }

    /// Lit le paquet `index` dans `buffer` ; `false` après le dernier paquet.
    fn read_packet(
        source: &mut Box<dyn ReadSeek>,
        position: &mut Option<u64>,
        header: &AsfHeader,
        index: u64,
        buffer: &mut Vec<u8>,
    ) -> io::Result<bool> {
        let size = u64::from(header.packet_size);
        let Some(start) = index
            .checked_mul(size)
            .and_then(|offset| offset.checked_add(header.data_start))
            .filter(|&start| start < header.data_end)
        else {
            return Ok(false);
        };
        let length = (header.data_end - start).min(size) as usize;
        if *position != Some(start) {
            source.seek(SeekFrom::Start(start))?;
        }
        buffer.clear();
        buffer.resize(length, 0);
        let mut filled = 0;
        while filled < length {
            match source.read(&mut buffer[filled..]) {
                Ok(0) => break,
                Ok(count) => filled += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => {
                    *position = None;
                    return Err(error);
                }
            }
        }
        buffer.truncate(filled);
        *position = Some(start + filled as u64);
        Ok(filled > 0)
    }

    /// Objet média suivant du flux audio, ou `None` à la fin des données.
    pub(crate) fn next_object(&mut self) -> io::Result<Option<AsfObject<'_>>> {
        let stream = self.header.audio.number;
        loop {
            if self.next_payload >= self.payloads.len() {
                let index = self.next_packet;
                if !Self::read_packet(
                    &mut self.source,
                    &mut self.position,
                    &self.header,
                    index,
                    &mut self.packet,
                )? {
                    return Ok(None);
                }
                self.next_packet += 1;
                self.current_packet = index;
                self.next_payload = 0;
                // Paquet abîmé : ses fragments valides sont gardés, le reste ignoré.
                let _ = parse_packet(&self.packet, self.header.packet_size as usize, &mut self.payloads);
                continue;
            }
            let payload = self.payloads[self.next_payload];
            self.next_payload += 1;
            if payload.stream != stream {
                continue;
            }
            if self.add_fragment(&payload) {
                return Ok(Some(self.finish_object()));
            }
        }
    }

    /// Ajoute un fragment à l'objet en cours ; `true` quand l'objet est complet.
    /// Même logique que FFmpeg : un fragment ne commençant pas un objet est ignoré tant
    /// qu'aucun objet n'est entamé, un objet de taille différente remplace l'objet en cours.
    fn add_fragment(&mut self, payload: &AsfPayload) -> bool {
        if self.filled == 0 && payload.offset != 0 {
            return false;
        }
        if payload.object_size == 0 || payload.object_size > MAX_OBJECT_SIZE {
            self.filled = 0;
            return false;
        }
        let size = payload.object_size as usize;
        if self.object.len() != size || self.filled == 0 || self.filled + payload.len > size {
            self.object.clear();
            self.object.resize(size, 0);
            self.filled = 0;
            self.object_packet = self.current_packet;
        }
        let offset = payload.offset as usize;
        if offset >= size || payload.len > size - offset {
            return false;
        }
        let fragment = &self.packet[payload.start..payload.start + payload.len];
        self.object[offset..offset + payload.len].copy_from_slice(fragment);
        self.filled += payload.len;
        if payload.truncated && self.header.audio.spread.is_none() {
            // Fin de fichier : l'objet est rendu jusqu'au dernier octet lu.
            self.object.truncate(offset + payload.len);
        }
        self.filled >= self.object.len()
    }

    fn finish_object(&mut self) -> AsfObject<'_> {
        self.filled = 0;
        let packet = self.object_packet;
        let data = match self.header.audio.spread {
            Some(spread)
                if self.object.len()
                    == usize::from(spread.packet_size) * usize::from(spread.span) =>
            {
                // Désentrelacement : le bloc n° `off` vient de la ligne `off / span`, colonne
                // `off % span` d'une matrice de `span` colonnes.
                let chunk = usize::from(spread.chunk_size);
                let span = usize::from(spread.span);
                let rows = usize::from(spread.packet_size) / chunk;
                self.unscrambled.clear();
                for block in 0..self.object.len() / chunk {
                    let index = block / span + (block % span) * rows;
                    self.unscrambled
                        .extend_from_slice(&self.object[index * chunk..(index + 1) * chunk]);
                }
                self.last_unscrambled = true;
                &self.unscrambled[..]
            }
            _ => {
                self.last_unscrambled = false;
                &self.object[..]
            }
        };
        AsfObject { data, packet }
    }

    /// Données du dernier objet rendu par `next_object`.
    pub(crate) fn last_object(&self) -> &[u8] {
        if self.last_unscrambled { &self.unscrambled } else { &self.object }
    }

    /// Reprend la lecture au paquet `index` ; l'objet en cours est oublié.
    pub(crate) fn seek_to_packet(&mut self, index: u64) {
        self.next_packet = index;
        self.payloads.clear();
        self.next_payload = 0;
        self.filled = 0;
    }
}
