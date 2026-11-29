use super::*;

/// Champs de l'en-tête de flux dans l'ordre du tableau 5-1 (sans HCRC).
fn header_bits(fields: &[(u32, u32)]) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut cache = 0u64;
    let mut count = 0;
    for &(bits, value) in fields {
        cache = (cache << bits) | u64::from(value);
        count += bits;
        while count >= 8 {
            count -= 8;
            bytes.push((cache >> count) as u8);
        }
    }
    if count > 0 {
        bytes.push((cache << (8 - count)) as u8);
    }
    bytes.resize(bytes.len() + 8, 0);
    bytes
}

/// En-tête 5.1 à 48 kHz, 16 blocs, 2012 octets ; `edit` modifie un champ (index, valeur).
fn header(edit: Option<(usize, u32)>) -> Vec<u8> {
    let mut fields = vec![
        (32, CORE_SYNC),
        (1, 1),
        (5, 31),
        (1, 0),
        (7, 15),
        (14, 2011),
        (6, 9),
        (4, 13),
        (5, 24),
        (1, 0),
        (1, 1),
        (1, 0),
        (1, 0),
        (1, 0),
        (3, 2),
        (1, 1),
        (1, 0),
        (2, 2),
        (1, 1),
        (1, 1),
        (4, 7),
        (2, 0),
        (3, 5),
        (1, 1),
        (1, 0),
        (4, 3),
    ];
    if let Some((index, value)) = edit {
        fields[index].1 = value;
    }
    header_bits(&fields)
}

#[test]
fn reads_every_field_of_the_bit_stream_header() {
    let bytes = header(None);
    let mut reader = BitReader::new(&bytes);
    let parsed = CoreHeader::parse(&mut reader).unwrap();
    assert_eq!(reader.position(), 104);
    assert_eq!(parsed.blocks, 16);
    assert_eq!(parsed.samples(), 512);
    assert_eq!(parsed.frame_size, 2012);
    assert_eq!(parsed.amode, 9);
    assert_eq!(parsed.primary_channels(), 5);
    assert_eq!(parsed.sample_rate, 48_000);
    assert!(!parsed.lossless && parsed.dynamic_range && !parsed.timestamp);
    assert_eq!((parsed.ext_audio_id, parsed.ext_audio), (2, true));
    assert!(!parsed.dsync_per_subsubframe);
    assert_eq!(parsed.lfe, 2);
    assert!(parsed.predictor_history && parsed.perfect_filter);
    assert_eq!(parsed.pcm_resolution, 5);
    assert!(parsed.sum_difference_front && !parsed.sum_difference_surround);
    let lossless = header(Some((8, 31)));
    assert!(
        CoreHeader::parse(&mut BitReader::new(&lossless))
            .unwrap()
            .lossless
    );
}

#[test]
fn refuses_headers_the_core_decoder_cannot_handle() {
    for (field, value) in [
        (0, 0x7FFE_8000), // synchronisation
        (2, 20),          // trame de terminaison raccourcie
        (4, 11),          // 12 blocs : sous-sous-trame partielle
        (5, 80),          // trame trop courte
        (6, 10),          // disposition au-delà de 5 canaux principaux
        (7, 4),           // fréquence invalide
        (9, 1),           // bit réservé
        (17, 3),          // LFF invalide
        (22, 4),          // résolution source invalide
    ] {
        let bytes = header(Some((field, value)));
        assert!(
            CoreHeader::parse(&mut BitReader::new(&bytes)).is_err(),
            "champ {field}"
        );
    }
}
