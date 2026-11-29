use super::super::dts_lbr_test_streams::LeWriter;
use super::*;

#[test]
fn reads_bits_least_significant_first() {
    let data = [0b1010_0110u8, 0xFF, 0x01];
    let mut bits = LbrBits::new(&data, 2);
    assert_eq!(bits.bits(3), 0b110);
    assert_eq!(bits.bits(5), 0b10100);
    assert_eq!(bits.bits(4), 0xF);
    assert_eq!(bits.left(), 4);
    assert_eq!(bits.bits(0), 0);
    assert!(!bits.exhausted(4));
    assert!(bits.exhausted(5));
    assert_eq!(bits.left(), 0);
}

#[test]
fn reads_past_the_chunk_into_the_following_bytes_then_stops_8_bits_beyond() {
    let data = [0x00, 0xA5, 0x3C];
    let mut bits = LbrBits::new(&data, 1);
    assert_eq!(bits.bits(4), 0);
    // Au-delà du chunk : octets suivants du paquet.
    assert_eq!(bits.bits(12), 0xA50);
    assert_eq!(bits.left(), -8);
    // Position bloquée 8 bits après la fin : les mêmes bits sont relus.
    assert_eq!(bits.bits(8), 0x3C);
    assert_eq!(bits.left(), -8);
    assert!(bits.exhausted(0));
    // Au-delà des données : zéros.
    let mut bits = LbrBits::new(&data[2..], 1);
    assert_eq!(bits.bits(16), 0x003C);
}

/// Table de décodage, codes (symbole, longueur) et décalage des symboles.
type Book<'a> = (&'a LbrCodebook, &'a [(u8, u8)], i16);

#[test]
fn decodes_every_code_of_every_table() {
    let books = &*CODEBOOKS;
    let tables: [Book; 16] = [
        (&books.tnl_grp[0], &TNL_GRP_0, -1),
        (&books.tnl_grp[1], &TNL_GRP_1, -1),
        (&books.tnl_grp[2], &TNL_GRP_2, -1),
        (&books.tnl_grp[3], &TNL_GRP_3, -1),
        (&books.tnl_grp[4], &TNL_GRP_4, -1),
        (&books.tnl_scf, &TNL_SCF, -1),
        (&books.damp, &DAMP, -1),
        (&books.dph, &DPH, -1),
        (&books.fst_rsd_amp, &FST_RSD_AMP, -1),
        (&books.rsd_apprx, &RSD_APPRX, -1),
        (&books.rsd_amp, &RSD_AMP, -1),
        (&books.avg_g3, &AVG_G3, -1),
        (&books.st_grid, &ST_GRID, -1),
        (&books.grid_2, &GRID_2, -1),
        (&books.grid_3, &GRID_3, -1),
        (&books.rsd, &RSD, 0),
    ];
    for (book, codes, offset) in tables {
        let mut writer = LeWriter::default();
        // Chaque code suivi d'un marqueur de 3 bits, pour vérifier sa longueur.
        for (index, &(symbol, _)) in codes.iter().enumerate() {
            writer.code(codes, symbol);
            writer.put(index as u32 % 8, 3);
        }
        let bytes = writer.into_bytes();
        let mut bits = LbrBits::new(&bytes, bytes.len());
        for (index, &(symbol, _)) in codes.iter().enumerate() {
            let expected = i16::from(symbol) + offset;
            // Deux codes du même symbole (table des résidus) : seule la valeur compte.
            assert_eq!(bits.symbol(book).map_or(-1, |value| value as i16), expected);
            assert_eq!(bits.bits(3), index as u32 % 8);
        }
    }
}

#[test]
fn reads_the_rare_value_after_an_escape_code() {
    let mut writer = LeWriter::default();
    writer.code(&TNL_SCF, 0);
    writer.put(6, 3);
    writer.put(0x5A, 7);
    writer.value(&TNL_SCF, 4);
    let bytes = writer.into_bytes();
    let mut bits = LbrBits::new(&bytes, bytes.len());
    assert_eq!(bits.vlc(&CODEBOOKS.tnl_scf), 0x5A);
    assert_eq!(bits.vlc(&CODEBOOKS.tnl_scf), 4);
}
