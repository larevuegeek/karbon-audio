//! Fichiers ASF synthétiques pour les tests : en-tête, flux audio et paquets de données
//! selon plusieurs dispositions (charges multiples, fragmentation, compression, ECC…).

use super::asf_object::*;

#[derive(Debug, Clone)]
pub(crate) struct TestStream {
    pub number: u8,
    pub format_tag: u16,
    pub channels: u16,
    pub sample_rate: u32,
    pub bytes_per_second: u32,
    pub block_align: u16,
    pub extra: Vec<u8>,
    /// Étalement d'erreurs : (span, taille de paquet virtuel, taille de bloc).
    pub spread: Option<(u8, u16, u16)>,
}

impl TestStream {
    /// WMA v2 stéréo 44,1 kHz, 128 kbit/s, sans réservoir ni blocs variables.
    pub(crate) fn wma_v2(block_align: u16) -> Self {
        Self {
            number: 1,
            format_tag: 0x0161,
            channels: 2,
            sample_rate: 44_100,
            bytes_per_second: 16_000,
            block_align,
            extra: vec![0, 0, 0, 0, 1, 0, 0, 0, 0, 0],
            spread: None,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct TestLayout {
    pub packet_size: usize,
    /// Plusieurs charges par paquet (sinon une seule, le reste en remplissage).
    pub multiple_payloads: bool,
    /// Octets de correction d'erreurs en tête de paquet.
    pub error_correction: bool,
    /// Longueur de paquet explicite (remplissage implicite) plutôt qu'un champ de remplissage.
    pub explicit_length: bool,
    /// Objets regroupés en charges compressées (objets de moins de 256 octets).
    pub compressed: bool,
    /// Flux décrit dans une extension d'en-tête plutôt qu'au premier niveau.
    pub extended_stream: bool,
    /// Une charge d'un autre flux (n° 2) après chaque objet.
    pub other_stream: bool,
}

impl Default for TestLayout {
    fn default() -> Self {
        Self {
            packet_size: 512,
            multiple_payloads: false,
            error_correction: false,
            explicit_length: false,
            compressed: false,
            extended_stream: false,
            other_stream: false,
        }
    }
}

fn object(guid: &Guid, content: &[u8]) -> Vec<u8> {
    let mut bytes = guid.to_vec();
    bytes.extend_from_slice(&(content.len() as u64 + 24).to_le_bytes());
    bytes.extend_from_slice(content);
    bytes
}

fn stream_properties(stream: &TestStream) -> Vec<u8> {
    let mut format = Vec::new();
    format.extend_from_slice(&stream.format_tag.to_le_bytes());
    format.extend_from_slice(&stream.channels.to_le_bytes());
    format.extend_from_slice(&stream.sample_rate.to_le_bytes());
    format.extend_from_slice(&stream.bytes_per_second.to_le_bytes());
    format.extend_from_slice(&stream.block_align.to_le_bytes());
    format.extend_from_slice(&16u16.to_le_bytes());
    format.extend_from_slice(&(stream.extra.len() as u16).to_le_bytes());
    format.extend_from_slice(&stream.extra);
    let (correction_guid, correction) = match stream.spread {
        Some((span, packet, chunk)) => {
            let mut data = vec![span];
            data.extend_from_slice(&packet.to_le_bytes());
            data.extend_from_slice(&chunk.to_le_bytes());
            data.extend_from_slice(&0u16.to_le_bytes());
            (AUDIO_SPREAD, data)
        }
        None => (NO_ERROR_CORRECTION, Vec::new()),
    };
    let mut content = AUDIO_MEDIA.to_vec();
    content.extend_from_slice(&correction_guid);
    content.extend_from_slice(&0u64.to_le_bytes());
    content.extend_from_slice(&(format.len() as u32).to_le_bytes());
    content.extend_from_slice(&(correction.len() as u32).to_le_bytes());
    content.extend_from_slice(&u16::from(stream.number).to_le_bytes());
    content.extend_from_slice(&0u32.to_le_bytes());
    content.extend_from_slice(&format);
    content.extend_from_slice(&correction);
    object(&STREAM_PROPERTIES, &content)
}

/// Extension d'en-tête contenant un Extended Stream Properties qui embarque le flux.
fn header_extension(stream: &TestStream) -> Vec<u8> {
    let mut extended = vec![0u8; 60];
    extended[48..50].copy_from_slice(&u16::from(stream.number).to_le_bytes());
    extended.extend_from_slice(&1u16.to_le_bytes()); // Un nom de flux.
    extended.extend_from_slice(&1u16.to_le_bytes()); // Un système d'extension.
    extended.extend_from_slice(&0u16.to_le_bytes());
    extended.extend_from_slice(&4u16.to_le_bytes());
    extended.extend_from_slice(b"a\0b\0");
    extended.extend_from_slice(&[0x55; 16]);
    extended.extend_from_slice(&0xFFFFu16.to_le_bytes());
    extended.extend_from_slice(&3u32.to_le_bytes());
    extended.extend_from_slice(&[1, 2, 3]);
    extended.extend_from_slice(&stream_properties(stream));
    let inner = object(&EXTENDED_STREAM_PROPERTIES, &extended);
    let mut content = vec![0u8; 18];
    content.extend_from_slice(&(inner.len() as u32).to_le_bytes());
    content.extend_from_slice(&inner);
    object(&HEADER_EXTENSION, &content)
}

/// Charge en attente d'écriture : flux, numéro et taille d'objet, position, octets.
struct Fragment<'a> {
    stream: u8,
    number: u8,
    size: u32,
    offset: u32,
    data: &'a [u8],
    /// Sous-objets d'une charge compressée.
    compressed: Option<Vec<&'a [u8]>>,
}

impl Fragment<'_> {
    /// Octets d'en-tête de la charge (longueur comprise en mode multiple).
    fn header_len(&self, multiple: bool) -> usize {
        let replicated = if self.compressed.is_some() { 1 } else { 8 };
        1 + 1 + 4 + 1 + replicated + if multiple { 2 } else { 0 }
    }

    fn body_len(&self) -> usize {
        match &self.compressed {
            Some(parts) => parts.iter().map(|part| part.len() + 1).sum(),
            None => self.data.len(),
        }
    }
}

fn packet_prefix(layout: &TestLayout) -> usize {
    let ecc = if layout.error_correction { 3 } else { 0 };
    ecc + 2 + 2 + 2 + 4 + 2 + usize::from(layout.multiple_payloads)
}

fn write_packet(layout: &TestLayout, fragments: &[Fragment<'_>], output: &mut Vec<u8>) {
    let mut packet = Vec::with_capacity(layout.packet_size);
    if layout.error_correction {
        packet.extend_from_slice(&[0x82, 0, 0]);
    }
    let multiple = layout.multiple_payloads;
    // Longueur de paquet et remplissage sur deux octets ; séquence absente.
    packet.push(u8::from(multiple) | (2 << 5) | (2 << 3));
    // Données répliquées : octet ; position : double mot ; numéro d'objet et flux : octet.
    packet.push(0x01 | (3 << 2) | (1 << 4) | (1 << 6));
    let used = packet_prefix(layout)
        + fragments
            .iter()
            .map(|fragment| fragment.header_len(multiple) + fragment.body_len())
            .sum::<usize>();
    assert!(used <= layout.packet_size);
    let (length, padding) = if layout.explicit_length {
        (used, 0)
    } else {
        (layout.packet_size, layout.packet_size - used)
    };
    packet.extend_from_slice(&(length as u16).to_le_bytes());
    packet.extend_from_slice(&(padding as u16).to_le_bytes());
    packet.extend_from_slice(&0u32.to_le_bytes());
    packet.extend_from_slice(&0u16.to_le_bytes());
    if multiple {
        packet.push(fragments.len() as u8 | (2 << 6));
    }
    for fragment in fragments {
        packet.push(fragment.stream | 0x80);
        packet.push(fragment.number);
        packet.extend_from_slice(&fragment.offset.to_le_bytes());
        match &fragment.compressed {
            Some(_) => packet.extend_from_slice(&[1, 10]),
            None => {
                packet.push(8);
                packet.extend_from_slice(&fragment.size.to_le_bytes());
                packet.extend_from_slice(&0u32.to_le_bytes());
            }
        }
        if multiple {
            packet.extend_from_slice(&(fragment.body_len() as u16).to_le_bytes());
        }
        match &fragment.compressed {
            Some(parts) => {
                for part in parts {
                    packet.push(part.len() as u8);
                    packet.extend_from_slice(part);
                }
            }
            None => packet.extend_from_slice(fragment.data),
        }
    }
    packet.resize(layout.packet_size, 0);
    output.extend_from_slice(&packet);
}

/// Paquets en cours d'écriture.
struct Writer<'a> {
    layout: &'a TestLayout,
    pending: Vec<Fragment<'a>>,
    used: usize,
    data: Vec<u8>,
    packets: u64,
}

impl<'a> Writer<'a> {
    fn flush(&mut self) {
        if !self.pending.is_empty() {
            write_packet(self.layout, &self.pending, &mut self.data);
            self.packets += 1;
            self.pending.clear();
        }
        self.used = packet_prefix(self.layout);
    }

    fn fits(&self, fragment: &Fragment<'_>) -> bool {
        self.used + fragment.header_len(self.layout.multiple_payloads) + fragment.body_len()
            <= self.layout.packet_size
    }

    fn add(&mut self, fragment: Fragment<'a>) {
        if !self.fits(&fragment) {
            self.flush();
        }
        self.used += fragment.header_len(self.layout.multiple_payloads) + fragment.body_len();
        self.pending.push(fragment);
        if !self.layout.multiple_payloads {
            self.flush();
        }
    }
}

/// Fichier ASF portant `objects` (objets média du flux audio) selon `layout`.
pub(crate) fn build_asf(stream: &TestStream, objects: &[Vec<u8>], layout: &TestLayout) -> Vec<u8> {
    let multiple = layout.multiple_payloads;
    let mut writer = Writer {
        layout,
        pending: Vec::new(),
        used: packet_prefix(layout),
        data: Vec::new(),
        packets: 0,
    };
    const OTHER: [u8; 7] = [0xEE; 7];
    if layout.compressed {
        for (index, group) in objects.chunks(3).enumerate() {
            writer.add(Fragment {
                stream: stream.number,
                number: index as u8,
                size: 0,
                offset: 0,
                data: &[],
                compressed: Some(group.iter().map(Vec::as_slice).collect()),
            });
        }
    } else {
        for (index, object) in objects.iter().enumerate() {
            let mut offset = 0;
            while offset < object.len() {
                let header = 1 + 1 + 4 + 1 + 8 + if multiple { 2 } else { 0 };
                let room = layout.packet_size.saturating_sub(writer.used + header);
                if room == 0 {
                    writer.flush();
                    continue;
                }
                let length = room.min(object.len() - offset);
                writer.add(Fragment {
                    stream: stream.number,
                    number: index as u8,
                    size: object.len() as u32,
                    offset: offset as u32,
                    data: &object[offset..offset + length],
                    compressed: None,
                });
                offset += length;
            }
            if layout.other_stream {
                writer.add(Fragment {
                    stream: 2,
                    number: index as u8,
                    size: OTHER.len() as u32,
                    offset: 0,
                    data: &OTHER,
                    compressed: None,
                });
            }
        }
    }
    writer.flush();
    let (data, packets) = (writer.data, writer.packets);

    let mut file_properties = vec![0u8; 80];
    file_properties[32..40].copy_from_slice(&packets.to_le_bytes());
    file_properties[40..48].copy_from_slice(&10_000_000u64.to_le_bytes());
    file_properties[56..64].copy_from_slice(&0u64.to_le_bytes());
    file_properties[68..72].copy_from_slice(&(layout.packet_size as u32).to_le_bytes());
    file_properties[72..76].copy_from_slice(&(layout.packet_size as u32).to_le_bytes());
    let mut children = object(&FILE_PROPERTIES, &file_properties);
    let count = if layout.extended_stream {
        children.extend_from_slice(&header_extension(stream));
        2u32
    } else {
        children.extend_from_slice(&stream_properties(stream));
        2u32
    };
    let mut file = HEADER_OBJECT.to_vec();
    file.extend_from_slice(&(30 + children.len() as u64).to_le_bytes());
    file.extend_from_slice(&count.to_le_bytes());
    file.extend_from_slice(&[1, 2]);
    file.extend_from_slice(&children);
    file.extend_from_slice(&DATA_OBJECT);
    file.extend_from_slice(&(50 + data.len() as u64).to_le_bytes());
    file.extend_from_slice(&[0; 16]);
    file.extend_from_slice(&packets.to_le_bytes());
    file.extend_from_slice(&[1, 1]);
    file.extend_from_slice(&data);
    file
}

/// Entrelace un objet comme l'étalement d'erreurs ASF : inverse du désentrelacement.
pub(crate) fn scramble(object: &[u8], span: usize, packet: usize, chunk: usize) -> Vec<u8> {
    let rows = packet / chunk;
    let mut scrambled = vec![0; object.len()];
    for block in 0..object.len() / chunk {
        let index = block / span + (block % span) * rows;
        scrambled[index * chunk..(index + 1) * chunk].copy_from_slice(&object[block * chunk..(block + 1) * chunk]);
    }
    scrambled
}
