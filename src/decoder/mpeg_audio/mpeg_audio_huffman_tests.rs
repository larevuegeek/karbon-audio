use super::*;

/// Feuilles de l'arbre : (code, longueur, valeur), en parcourant les sous-tables.
fn leaves(table: &HuffmanTable) -> Vec<(u32, u32, u8)> {
    fn walk(
        table: &HuffmanTable,
        base: usize,
        bits: u32,
        prefix: u32,
        depth: u32,
        out: &mut Vec<(u32, u32, u8)>,
    ) {
        for index in 0..1u32 << bits {
            let entry = table.lookup[base + index as usize];
            if entry & 0x8000 == 0 {
                let length = u32::from(entry >> 8);
                assert!(
                    length > 0 && length <= bits,
                    "entrée invalide dans un arbre complet"
                );
                // Une feuille de longueur l occupe 2^(bits − l) entrées consécutives.
                if index % (1 << (bits - length)) == 0 {
                    out.push((
                        (prefix << length) | (index >> (bits - length)),
                        depth + length,
                        entry as u8,
                    ));
                }
            } else {
                let sub_bits = u32::from((entry >> 11) & 0x0F);
                walk(
                    table,
                    usize::from(entry & 0x07FF),
                    sub_bits,
                    (prefix << bits) | index,
                    depth + bits,
                    out,
                );
            }
        }
    }
    let mut out = Vec::new();
    walk(table, 0, table.root_bits, 0, 0, &mut out);
    out
}

fn all_tables() -> Vec<(usize, &'static HuffmanTable, usize)> {
    let mut tables: Vec<_> = BIG_VALUE_TABLES
        .iter()
        .enumerate()
        .filter_map(|(select, table)| table.as_ref().map(|table| (select, table, 0)))
        .collect();
    tables.push((32, &QUAD_TABLES[0], 16));
    tables.push((33, &QUAD_TABLES[1], 16));
    tables
}

#[test]
fn every_tree_is_complete_and_holds_each_value_once() {
    // Côté du tableau de valeurs (xlen = ylen) de chaque table, 16 au-delà de la table 15.
    let sizes: [usize; 16] = [0, 2, 3, 3, 0, 4, 4, 6, 6, 6, 8, 8, 8, 16, 0, 16];
    for (select, table, quads) in all_tables() {
        let leaves = leaves(table);
        let side = if select >= 16 { 16 } else { sizes[select] };
        let expected = if quads > 0 { quads } else { side * side };
        assert_eq!(leaves.len(), expected, "table {select}");
        // Inégalité de Kraft avec égalité : arbre complet, aucun code invalide.
        let kraft: f64 = leaves
            .iter()
            .map(|&(_, length, _)| 0.5f64.powi(length as i32))
            .sum();
        assert!(
            (kraft - 1.0).abs() < 1e-12,
            "table {select} : somme de Kraft {kraft}"
        );
        let mut values: Vec<u8> = leaves.iter().map(|&(_, _, value)| value).collect();
        values.sort_unstable();
        values.dedup();
        assert_eq!(
            values.len(),
            leaves.len(),
            "table {select} : valeurs en double"
        );
    }
}

#[test]
fn reads_concatenated_codes_across_refills() {
    // Tous les codes de la table 13 (jusqu'à 19 bits) mis bout à bout puis relus.
    let table = BIG_VALUE_TABLES[13].as_ref().unwrap();
    let leaves = leaves(table);
    let mut bits: Vec<bool> = Vec::new();
    for &(code, length, _) in &leaves {
        bits.extend((0..length).rev().map(|shift| (code >> shift) & 1 == 1));
    }
    let bytes: Vec<u8> = bits
        .chunks(8)
        .map(|chunk| {
            chunk
                .iter()
                .enumerate()
                .fold(0u8, |byte, (i, &bit)| byte | (u8::from(bit) << (7 - i)))
        })
        .collect();
    let mut reader = HuffmanReader::new(&bytes, 0);
    for &(_, length, value) in &leaves {
        reader.refill();
        let before = reader.position();
        assert_eq!(reader.code(table).unwrap(), value);
        assert_eq!(reader.position() - before, length as usize);
    }
    assert_eq!(reader.position(), bits.len());
    // Au-delà des données, le lecteur lit des zéros et compte les bits consommés.
    reader.refill();
    reader.skip(40);
    assert!(reader.position() > reader.len());
}

#[test]
fn fused_entries_match_step_by_step_decoding() {
    for (select, table, quads) in all_tables() {
        let fused: &[u16] = if quads > 0 {
            &FUSED_QUADS[select - 32][..]
        } else {
            &FUSED_PAIRS.get(select).unwrap()[..]
        };
        let linbits = if quads > 0 { 0 } else { LINBITS[select] };
        for pattern in 0..1u32 << FUSED_BITS {
            let entry = fused[pattern as usize];
            if entry & FUSED_SLOW != 0 {
                continue;
            }
            let bytes = (pattern << (32 - FUSED_BITS)).to_be_bytes();
            let mut reader = HuffmanReader::new(&bytes, 0);
            let value = reader.code(table).unwrap();
            if entry & FUSED_ESCAPE != 0 {
                // Échappement : seul le code est combiné.
                assert!(linbits > 0 && (value >> 4 == 15 || value & 0x0F == 15));
                assert_eq!(
                    ((entry & 0x0F) << 4 | (entry >> 4) & 0x0F) as u8,
                    value,
                    "table {select}, motif {pattern:#x}"
                );
                assert_eq!(u32::from((entry >> 10) & 0x0F), reader.position() as u32);
                continue;
            }
            let (nonzero, signs) = if quads > 0 {
                let mut signs = 0u16;
                for k in (0..4).rev() {
                    if value & (1 << k) != 0 {
                        signs |= (reader.bits(1) as u16) << k;
                    }
                }
                (u16::from(value), signs << 4)
            } else {
                let (x, y) = (value >> 4, value & 0x0F);
                assert!(linbits == 0 || (x < 15 && y < 15));
                let mut signs = 0u16;
                if x != 0 {
                    signs |= (reader.bits(1) as u16) << 8;
                }
                if y != 0 {
                    signs |= (reader.bits(1) as u16) << 9;
                }
                (u16::from(value & 0x0F) << 4 | u16::from(value >> 4), signs)
            };
            assert_eq!(
                entry & 0x03FF,
                nonzero | signs,
                "table {select}, motif {pattern:#x}"
            );
            assert_eq!(
                u32::from(entry >> 10),
                reader.position() as u32,
                "table {select}, motif {pattern:#x}"
            );
        }
    }
}
