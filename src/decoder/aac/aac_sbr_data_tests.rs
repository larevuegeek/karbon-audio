use super::*;
use crate::decoder::aac::aac_ps_tables::{HUFF_ICC_DF, HUFF_ICC_DT, HUFF_IID_DF0, HUFF_IID_DF1, HUFF_IID_DT0, HUFF_IID_DT1};
#[cfg(feature = "aac-ps34")]
use crate::decoder::aac::aac_ps_tables::{HUFF_IPD_DF, HUFF_IPD_DT, HUFF_OPD_DF, HUFF_OPD_DT};

#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    bits: usize,
}

impl BitWriter {
    fn push(&mut self, value: u32, count: usize) -> &mut Self {
        for bit in (0..count).rev() {
            if self.bits % 8 == 0 {
                self.bytes.push(0);
            }
            if value >> bit & 1 != 0 {
                *self.bytes.last_mut().unwrap() |= 0x80 >> (self.bits % 8);
            }
            self.bits += 1;
        }
        self
    }
}

/// Mots de code d'un arbre (bits, longueur, valeur) par parcours complet.
fn codewords(tree: &[[i8; 2]]) -> Vec<(u32, usize, i32)> {
    let mut words = Vec::new();
    let mut pending = vec![(0usize, 0u32, 0usize)];
    while let Some((node, code, length)) = pending.pop() {
        for bit in 0..2 {
            let entry = tree[node][bit];
            let (code, length) = ((code << 1) | bit as u32, length + 1);
            if entry < 0 {
                words.push((code, length, i32::from(entry) + 64));
            } else {
                assert!(usize::from(entry as u8) > node, "arbre non descendant");
                pending.push((entry as usize, code, length));
            }
        }
    }
    words
}

/// Chaque arbre est un code préfixe complet sur exactement les écarts -LAV..=LAV, et le
/// décodeur relit chaque mot.
#[test]
fn huffman_trees_cover_their_alphabets() {
    #[allow(unused_mut)]
    let mut trees: Vec<(&[[i8; 2]], i32)> = vec![
        (&HUFF_ENV_1_5DB_T, 60), (&HUFF_ENV_1_5DB_F, 60), (&HUFF_ENV_BAL_1_5DB_T, 24), (&HUFF_ENV_BAL_1_5DB_F, 24),
        (&HUFF_ENV_3_0DB_T, 31), (&HUFF_ENV_3_0DB_F, 31), (&HUFF_ENV_BAL_3_0DB_T, 12), (&HUFF_ENV_BAL_3_0DB_F, 12),
        (&HUFF_NOISE_3_0DB_T, 31), (&HUFF_NOISE_BAL_3_0DB_T, 12),
        (&HUFF_IID_DF0, 14), (&HUFF_IID_DT0, 14), (&HUFF_IID_DF1, 30), (&HUFF_IID_DT1, 30),
        (&HUFF_ICC_DF, 7), (&HUFF_ICC_DT, 7),
    ];
    #[cfg(feature = "aac-ps34")]
    trees.extend([(&HUFF_IPD_DF[..], -1), (&HUFF_IPD_DT[..], -1), (&HUFF_OPD_DF[..], -1), (&HUFF_OPD_DT[..], -1)]);
    for (tree, lav) in trees {
        let words = codewords(tree);
        let mut values: Vec<i32> = words.iter().map(|word| word.2).collect();
        values.sort_unstable();
        let expected: Vec<i32> = if lav < 0 { (0..8).collect() } else { (-lav..=lav).collect() };
        assert_eq!(values, expected);
        let kraft: f64 = words.iter().map(|word| 0.5f64.powi(word.1 as i32)).sum();
        assert!((kraft - 1.0).abs() < 1e-12);
        for (code, length, value) in words {
            let mut writer = BitWriter::default();
            writer.push(code, length);
            let mut reader = BitReader::new(&writer.bytes);
            assert_eq!(huffman(&mut reader, tree).unwrap(), value);
            assert_eq!(reader.position(), length);
        }
    }
}

/// Grilles temporelles des quatre classes (4.6.18.3.3), sur 16 intervalles.
#[test]
fn reads_time_grids() {
    // FIXFIX, 4 enveloppes, résolution haute.
    let mut writer = BitWriter::default();
    writer.push(FIXFIX as u32, 2).push(2, 2).push(1, 1);
    let mut data = SbrChannelData::default();
    data.read_grid(&mut BitReader::new(&writer.bytes), true, 16).unwrap();
    assert_eq!((data.num_env, data.num_noise), (4, 2));
    assert_eq!(&data.t_env[..5], &[0, 4, 8, 12, 16]);
    assert_eq!(&data.t_q, &[0, 8, 16]);
    assert_eq!(&data.freq_res[1..5], &[1, 1, 1, 1]);
    assert!(data.amp_res);
    // FIXFIX à une enveloppe : résolution d'amplitude forcée à 1,5 dB ; 15 intervalles (960).
    let mut writer = BitWriter::default();
    writer.push(FIXFIX as u32, 2).push(0, 2).push(0, 1);
    data.read_grid(&mut BitReader::new(&writer.bytes), true, 15).unwrap();
    assert_eq!((data.num_env, &data.t_env[..2], data.amp_res), (1, &[0u8, 15][..], false));
    // FIXVAR : bord final 16 + 2, deux enveloppes (relatif 2 × 1 + 2 = 4), pointeur 1.
    let mut writer = BitWriter::default();
    writer.push(FIXVAR as u32, 2).push(2, 2).push(1, 2).push(1, 2).push(1, 2).push(0b10, 2);
    data.read_grid(&mut BitReader::new(&writer.bytes), false, 16).unwrap();
    assert_eq!((data.num_env, &data.t_env[..3]), (2, &[0u8, 14, 18][..]));
    assert_eq!(&data.freq_res[1..3], &[0, 1]);
    assert_eq!(data.e_a[1], 2);
    // VARVAR : début 1, fin 16 + 1, une borne avant et une après.
    let mut writer = BitWriter::default();
    writer.push(VARFIX as u32 + 1, 2).push(1, 2).push(1, 2).push(1, 2).push(1, 2);
    writer.push(0, 2).push(1, 2).push(0, 2).push(0b101, 3);
    data.read_grid(&mut BitReader::new(&writer.bytes), false, 16).unwrap();
    assert_eq!((data.num_env, &data.t_env[..4]), (3, &[1u8, 3, 13, 17][..]));
    // Bornes non croissantes : refus.
    let mut writer = BitWriter::default();
    writer.push(FIXVAR as u32, 2).push(0, 2).push(3, 2).push(3, 2).push(3, 2).push(3, 2).push(0, 2).push(0, 4);
    assert!(data.read_grid(&mut BitReader::new(&writer.bytes), false, 16).is_err());
}
