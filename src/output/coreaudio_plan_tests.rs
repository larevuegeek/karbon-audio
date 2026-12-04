use super::*;
use crate::decoder::SampleFormat;
use crate::output::dop_pcm_rate;

fn integer(bits: u32, bytes: u32, channels: u32) -> StreamDescription {
    StreamDescription {
        sample_rate: 0.0,
        format_id: FORMAT_LINEAR_PCM,
        format_flags: FLAG_IS_SIGNED_INTEGER | FLAG_IS_PACKED,
        bytes_per_packet: bytes * channels,
        frames_per_packet: 1,
        bytes_per_frame: bytes * channels,
        channels_per_frame: channels,
        bits_per_channel: bits,
        reserved: 0,
    }
}

fn ranged(format: StreamDescription, min: f64, max: f64) -> RangedFormat {
    RangedFormat { format, rate_min: min, rate_max: max }
}

#[test]
fn frequences_declarees_discretes_et_plages() {
    let ranges = [(44_100.0, 44_100.0), (48_000.0, 48_000.0), (88_200.0, 192_000.0)];
    assert!(rate_declared(&ranges, 44_100));
    assert!(rate_declared(&ranges, 96_000));
    assert!(rate_declared(&ranges, 176_400));
    assert!(!rate_declared(&ranges, 352_800));
    assert!(!rate_declared(&ranges, 22_050));
    // Bornes flottantes pas tout à fait entières.
    assert!(rate_declared(&[(176_399.9, 176_399.9)], 176_400));
    // Liste vide (propriété lue dans le mauvais scope) : tout est refusé.
    assert!(!rate_declared(&[], 44_100));
    assert_eq!(describe_rates(&ranges), "44100, 48000, 88200–192000");
    assert_eq!(describe_rates(&[]), "aucune");
}

#[test]
fn porteur_dop_declare_ou_non() {
    // DAC UAC1 plafonné à 96 kHz : aucun porteur DoP.
    let uac1 = [(44_100.0, 44_100.0), (48_000.0, 48_000.0), (96_000.0, 96_000.0)];
    assert!(!rate_declared(&uac1, dop_pcm_rate(2_822_400)));
    let uac2 = [(44_100.0, 384_000.0)];
    assert!(rate_declared(&uac2, dop_pcm_rate(2_822_400)));
    assert!(rate_declared(&uac2, dop_pcm_rate(5_644_800)));
    assert!(!rate_declared(&uac2, dop_pcm_rate(11_289_600)));
}

#[test]
fn prefere_24_bits_entier_puis_32() {
    let list = [
        ranged(integer(16, 2, 2), 44_100.0, 192_000.0),
        ranged(integer(32, 4, 2), 44_100.0, 192_000.0),
        ranged(integer(24, 4, 2), 44_100.0, 192_000.0),
    ];
    let chosen = choose_physical_format(&list, None, 96_000, 2, 16, false).unwrap();
    assert_eq!(chosen.bits_per_channel, 24);
    assert_eq!(chosen.sample_rate, 96_000.0);
    // Sans 24 bits, le 32 bits convient aussi.
    let chosen = choose_physical_format(&list[..2], None, 96_000, 2, 24, false).unwrap();
    assert_eq!(chosen.bits_per_channel, 32);
}

#[test]
fn format_courant_garde_a_egalite() {
    let packed = integer(24, 3, 2);
    let in32 = integer(24, 4, 2);
    let list = [ranged(packed, 44_100.0, 96_000.0), ranged(in32, 44_100.0, 96_000.0)];
    let chosen = choose_physical_format(&list, Some(&in32), 44_100, 2, 24, false).unwrap();
    assert_eq!(chosen.bytes_per_frame, 8);
    let chosen = choose_physical_format(&list, None, 44_100, 2, 24, false).unwrap();
    assert_eq!(chosen.bytes_per_frame, 6);
}

#[test]
fn ecarte_flottant_non_mixable_mauvais_canaux_et_frequence() {
    let mut float = integer(32, 4, 2);
    float.format_flags = FLAG_IS_FLOAT | FLAG_IS_PACKED;
    let mut non_mixable = integer(24, 4, 2);
    non_mixable.format_flags |= FLAG_IS_NON_MIXABLE;
    let mut ac3 = integer(16, 2, 2);
    ac3.format_id = u32::from_be_bytes(*b"ac-3");
    let list = [
        ranged(float, 44_100.0, 192_000.0),
        ranged(non_mixable, 44_100.0, 192_000.0),
        ranged(ac3, 44_100.0, 192_000.0),
        ranged(integer(24, 4, 8), 44_100.0, 192_000.0),
        ranged(integer(24, 4, 2), 44_100.0, 48_000.0),
    ];
    // À 96 kHz, seul le flottant reste : dernier recours en PCM, jamais en DoP.
    let chosen = choose_physical_format(&list, None, 96_000, 2, 24, false).unwrap();
    assert!(!chosen.is_integer());
    assert_eq!(choose_physical_format(&list, None, 96_000, 2, 24, true), None);
    assert_eq!(choose_physical_format(&list[1..], None, 96_000, 2, 24, false), None);
    let chosen = choose_physical_format(&list, None, 48_000, 2, 24, false).unwrap();
    assert_eq!(chosen.bits_per_channel, 24);
    assert!(chosen.is_integer());
    assert_eq!(chosen.channels_per_frame, 2);
}

#[test]
fn entier_trop_etroit_avant_flottant() {
    let mut float = integer(32, 4, 2);
    float.format_flags = FLAG_IS_FLOAT | FLAG_IS_PACKED;
    let list = [ranged(float, 44_100.0, 96_000.0), ranged(integer(16, 2, 2), 44_100.0, 96_000.0)];
    assert_eq!(choose_physical_format(&list, None, 44_100, 2, 24, false).unwrap().bits_per_channel, 16);
}

#[test]
fn dop_exige_24_bits() {
    let only16 = [ranged(integer(16, 2, 2), 44_100.0, 352_800.0)];
    assert_eq!(choose_physical_format(&only16, None, 176_400, 2, 24, true), None);
    let with24 = [ranged(integer(16, 2, 2), 44_100.0, 352_800.0), ranged(integer(24, 3, 2), 44_100.0, 352_800.0)];
    assert_eq!(choose_physical_format(&with24, None, 176_400, 2, 24, true).unwrap().bits_per_channel, 24);
}

#[test]
fn pcm_profondeur_moindre_en_dernier_recours() {
    let only16 = [ranged(integer(16, 2, 2), 44_100.0, 48_000.0)];
    // Source 16 bits : le 16 bits suffit (bit-perfect).
    assert_eq!(choose_physical_format(&only16, None, 44_100, 2, 16, false).unwrap().bits_per_channel, 16);
    // Source 24 bits : accepté faute de mieux, le verdict dira « non bit-perfect ».
    assert_eq!(choose_physical_format(&only16, None, 44_100, 2, 24, false).unwrap().bits_per_channel, 16);
    // Entre deux formats trop étroits, le plus large.
    let narrow = [ranged(integer(16, 2, 2), 44_100.0, 48_000.0), ranged(integer(20, 3, 2), 44_100.0, 48_000.0)];
    assert_eq!(choose_physical_format(&narrow, None, 44_100, 2, 24, false).unwrap().bits_per_channel, 20);
}

fn physical(bits: u32) -> StreamDescription {
    StreamDescription { sample_rate: 96_000.0, ..integer(bits, 4, 2) }
}

#[test]
fn verdict_bit_perfect() {
    let p24 = physical(24);
    let p16 = physical(16);
    let ok = |source, physical: &StreamDescription| {
        bit_perfect_verdict(&ExclusiveCheck { source, hog: true, rate_confirmed: true, physical: Some(physical) })
    };
    assert!(ok(SampleFormat::Int { bits: 16 }, &p24).is_ok());
    assert!(ok(SampleFormat::Int { bits: 24 }, &p24).is_ok());
    assert!(ok(SampleFormat::Int { bits: 16 }, &p16).is_ok());
    assert!(ok(SampleFormat::Dsd, &p24).is_ok());
    assert!(ok(SampleFormat::Dsd, &physical(32)).is_ok());
    assert!(ok(SampleFormat::Int { bits: 24 }, &p16).unwrap_err().contains("16 bits"));
    assert!(ok(SampleFormat::Int { bits: 32 }, &physical(32)).unwrap_err().contains("32 bits entiers"));
    assert!(ok(SampleFormat::Float, &p24).is_err());
    let mut float = p24;
    float.format_flags = FLAG_IS_FLOAT;
    assert!(ok(SampleFormat::Int { bits: 16 }, &float).is_err());
}

#[test]
fn verdict_sans_hog_ni_frequence() {
    let p24 = physical(24);
    let source = SampleFormat::Int { bits: 16 };
    let check = ExclusiveCheck { source, hog: false, rate_confirmed: true, physical: Some(&p24) };
    assert!(bit_perfect_verdict(&check).unwrap_err().contains("hog"));
    let check = ExclusiveCheck { source, hog: true, rate_confirmed: false, physical: Some(&p24) };
    assert!(bit_perfect_verdict(&check).unwrap_err().contains("fréquence"));
    let check = ExclusiveCheck { source, hog: true, rate_confirmed: true, physical: None };
    assert!(bit_perfect_verdict(&check).is_err());
}

#[test]
fn disposition_memoire_asbd() {
    // AudioStreamBasicDescription : un f64 puis huit u32.
    assert_eq!(size_of::<StreamDescription>(), 40);
    assert_eq!(align_of::<StreamDescription>(), 8);
}

#[test]
fn physical_formats_tell_which_containers_a_rate_accepts() {
    let mut non_mixable = integer(32, 4, 2);
    non_mixable.format_flags |= FLAG_IS_NON_MIXABLE;
    let available = [ranged(integer(24, 4, 2), 44_100.0, 192_000.0), ranged(integer(16, 2, 2), 44_100.0, 48_000.0), ranged(non_mixable, 44_100.0, 384_000.0), ranged(integer(24, 3, 8), 44_100.0, 384_000.0)];
    assert!(physical_accepts(&available, 96_000, 4, 24, false));
    assert!(!physical_accepts(&available, 96_000, 3, 24, false), "24 bits packé seulement en 8 canaux");
    assert!(!physical_accepts(&available, 96_000, 2, 16, false), "16 bits limité à 48 kHz");
    assert!(!physical_accepts(&available, 384_000, 4, 32, false), "format non mixable ignoré");
    assert!(!physical_accepts(&available, 48_000, 4, 32, true), "pas de Float32 déclaré");
}
