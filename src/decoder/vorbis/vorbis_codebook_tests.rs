use super::*;

/// Écriture de bits poids faible d'abord, pour fabriquer des en-têtes de test.
#[derive(Default)]
pub(super) struct BitWriter {
    pub bytes: Vec<u8>,
    bits: u64,
}

impl BitWriter {
    pub fn write(&mut self, value: u32, count: u32) {
        for bit in 0..count {
            if self.bits % 8 == 0 {
                self.bytes.push(0);
            }
            let last = self.bytes.len() - 1;
            self.bytes[last] |= (((value >> bit) & 1) as u8) << (self.bits % 8);
            self.bits += 1;
        }
    }

    /// Mot de code : son bit de poids fort est lu en premier.
    pub fn write_codeword(&mut self, word: u32, length: u32) {
        for bit in (0..length).rev() {
            self.write((word >> bit) & 1, 1);
        }
    }
}

#[test]
fn assigns_canonical_codewords_like_the_specification() {
    // Exemple de la section 3.2.1 de la spécification Vorbis I.
    assert_eq!(
        assign_codewords(&[2, 4, 4, 4, 4, 2, 3, 3]),
        Some(vec![0, 4, 5, 6, 7, 2, 6, 7])
    );
    assert_eq!(assign_codewords(&[1, 2, 2]), Some(vec![0, 2, 3]));
    // Entrées inutilisées (longueur nulle) : sans mot.
    assert_eq!(assign_codewords(&[1, 0, 2, 2]), Some(vec![0, 0, 2, 3]));
    assert_eq!(assign_codewords(&[1, 1, 1]), None, "arbre sur-spécifié");
    assert_eq!(assign_codewords(&[1, 2]), None, "arbre sous-spécifié");
}

#[test]
fn computes_lookup1_values_exactly() {
    for (entries, dimensions, expected) in [
        (361, 2, 19),
        (560, 3, 8),
        (1, 1, 1),
        (81, 4, 3),
        (80, 4, 2),
        (0xFFFF, 16, 1),
        (0, 3, 0),
        (1 << 24, 1, 1 << 24),
    ] {
        assert_eq!(
            lookup1_values(entries, dimensions),
            expected,
            "{entries} entrées, {dimensions} dimensions"
        );
    }
}

#[test]
fn unpacks_vorbis_floats() {
    assert_eq!(float32_unpack((788 << 21) | 1), 1.0);
    assert_eq!(float32_unpack(0x8000_0000 | (788 << 21) | 1), -1.0);
    assert_eq!(float32_unpack((787 << 21) | 3), 1.5);
    assert_eq!(float32_unpack(0), 0.0);
}

fn write_header(writer: &mut BitWriter, dimensions: u32, lengths: &[u32]) {
    writer.write(0x56_4342, 24);
    writer.write(dimensions, 16);
    writer.write(lengths.len() as u32, 24);
    writer.write(0, 1); // non ordonné
    writer.write(0, 1); // non creux
    for &length in lengths {
        writer.write(length - 1, 5);
    }
}

#[test]
fn reads_a_lookup1_codebook_and_decodes_vectors() {
    let mut writer = BitWriter::default();
    write_header(&mut writer, 2, &[2, 2, 2, 2]);
    writer.write(1, 4); // recherche de type 1
    writer.write((788 << 21) | 1, 32); // minimum 1,0
    writer.write((787 << 21) | 1, 32); // pas 0,5
    writer.write(1, 4); // multiplicandes de 2 bits
    writer.write(0, 1); // sans cumul
    writer.write(0, 2);
    writer.write(3, 2);
    for entry in [3, 0, 2, 1] {
        writer.write_codeword(entry, 2);
    }
    let mut reader = VorbisBitReader::new(&writer.bytes);
    let codebook = VorbisCodebook::read(&mut reader).unwrap();
    assert_eq!(codebook.dimensions(), 2);
    // Entrée e : (m[e % 2], m[e / 2]) avec m = [1,0 ; 2,5].
    assert_eq!(codebook.decode_vector(&mut reader).unwrap(), &[2.5, 2.5]);
    assert_eq!(codebook.decode_vector(&mut reader).unwrap(), &[1.0, 1.0]);
    assert_eq!(codebook.decode_vector(&mut reader).unwrap(), &[1.0, 2.5]);
    assert_eq!(codebook.decode_vector(&mut reader).unwrap(), &[2.5, 1.0]);
}

#[test]
fn reads_a_cumulative_lookup2_codebook() {
    let mut writer = BitWriter::default();
    write_header(&mut writer, 3, &[1, 1]);
    writer.write(2, 4); // recherche de type 2
    writer.write(0, 32); // minimum 0
    writer.write((788 << 21) | 1, 32); // pas 1
    writer.write(2, 4); // 3 bits
    writer.write(1, 1); // valeurs cumulées
    for value in [1, 2, 3, 7, 0, 1] {
        writer.write(value, 3);
    }
    writer.write_codeword(1, 1);
    let mut reader = VorbisBitReader::new(&writer.bytes);
    let codebook = VorbisCodebook::read(&mut reader).unwrap();
    assert_eq!(codebook.decode_vector(&mut reader).unwrap(), &[7.0, 7.0, 8.0]);
}

#[test]
fn decodes_codewords_longer_than_the_fast_table() {
    // Longueurs 1, 2, …, 15, 15 : arbre complet, codes jusqu'à 15 bits.
    let mut lengths: Vec<u8> = (1..=15).collect();
    lengths.push(15);
    let codebook = VorbisCodebook::build(&lengths, 1, Vec::new()).unwrap();
    let words = assign_codewords(&lengths).unwrap();
    let mut writer = BitWriter::default();
    let order = [15usize, 0, 14, 7, 11, 1, 12, 13, 2];
    for &entry in &order {
        writer.write_codeword(words[entry], u32::from(lengths[entry]));
    }
    let mut reader = VorbisBitReader::new(&writer.bytes);
    for &entry in &order {
        assert_eq!(codebook.decode(&mut reader).unwrap(), entry as u32);
    }
    // Code tronqué en fin de paquet.
    let mut writer = BitWriter::default();
    writer.write_codeword(words[14] >> 4, 11);
    let mut reader = VorbisBitReader::new(&writer.bytes[..1]);
    assert_eq!(
        codebook.decode(&mut reader).unwrap_err().kind(),
        io::ErrorKind::UnexpectedEof
    );
}

#[test]
fn single_entry_codebooks_follow_symphonia() {
    let codebook = VorbisCodebook::build(&[0, 1, 0], 1, Vec::new()).unwrap();
    let mut reader = VorbisBitReader::new(&[0b10]);
    assert_eq!(codebook.decode(&mut reader).unwrap(), 1);
    assert_eq!(codebook.decode(&mut reader).unwrap(), 1);
    assert!(VorbisCodebook::build(&[0, 2], 1, Vec::new()).is_err());
}

#[test]
fn rejects_invalid_codebooks() {
    let mut writer = BitWriter::default();
    writer.write(0x12_3456, 24);
    assert!(VorbisCodebook::read(&mut VorbisBitReader::new(&writer.bytes)).is_err());
    // Recherche de type 3, réservé.
    let mut writer = BitWriter::default();
    write_header(&mut writer, 1, &[1, 1]);
    writer.write(3, 4);
    assert!(VorbisCodebook::read(&mut VorbisBitReader::new(&writer.bytes)).is_err());
    // Table de valeurs annoncée plus grande que le paquet : refus sans allocation.
    let mut writer = BitWriter::default();
    write_header(&mut writer, 32, &[1, 1]);
    writer.write(2, 4);
    writer.write(0, 32);
    writer.write(0, 32);
    writer.write(15, 4);
    writer.write(0, 1);
    assert!(VorbisCodebook::read(&mut VorbisBitReader::new(&writer.bytes)).is_err());
}
