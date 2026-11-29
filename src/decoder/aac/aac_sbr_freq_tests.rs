use super::*;

fn params(start: u8, stop: u8, xover: u8, scale: u8, alter: u8, noise: u8) -> SpectrumParams {
    SpectrumParams {
        start_freq: start,
        stop_freq: stop,
        xover_band: xover,
        freq_scale: scale,
        alter_scale: alter,
        noise_bands: noise,
    }
}

/// En-tête du flux de conformité al_sbr_cm_48_2 (48 kHz), dont le rendu est validé contre
/// la référence de conformité et FFmpeg.
#[test]
fn derives_known_tables() {
    let tables = FrequencyTables::new(&params(12, 9, 0, 2, 1, 3), 48000, 2).unwrap();
    assert_eq!((tables.k0, tables.kx, tables.m), (22, 22, 23));
    assert_eq!(tables.bands(1), &[22, 23, 25, 27, 29, 31, 33, 36, 39, 42, 45]);
    assert_eq!(tables.bands(0), &[22, 25, 29, 33, 39, 45]);
    assert_eq!(&tables.noise[..=tables.n_q], &[22, 25, 33, 45]);
    assert_eq!(&tables.limiter[..=tables.n_lim], &[22, 29, 42, 45]);
    assert_eq!(tables.patches, 2);
    assert_eq!((&tables.patch_bands[..2], &tables.patch_start[..2]), (&[20, 3][..], &[2, 18][..]));
}

/// Toutes les combinaisons d'en-tête à toutes les fréquences : tables cohérentes ou refus,
/// jamais de panique.
#[test]
fn every_header_gives_consistent_tables_or_none() {
    let mut accepted = 0;
    for rate in [16000, 22050, 24000, 32000, 44100, 48000, 64000, 88200, 96000, 11025] {
        for start in 0..16 {
            for stop in 0..16 {
                for xover in 0..8 {
                    for scale in 0..4 {
                        for alter in 0..2 {
                            for noise in 0..4 {
                                let header = params(start, stop, xover, scale, alter, noise);
                                for limiter in 0..4 {
                                    let Some(tables) = FrequencyTables::new(&header, rate, limiter) else { continue };
                                    accepted += 1;
                                    check(&tables);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(accepted > 10_000, "{accepted}");
}

fn check(tables: &FrequencyTables) {
    let high = tables.bands(1);
    let low = tables.bands(0);
    assert_eq!(usize::from(high[0]), tables.kx);
    assert_eq!(usize::from(high[high.len() - 1]), tables.kx + tables.m);
    assert!(tables.kx + tables.m <= 64 && tables.kx <= 32);
    assert!(high.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(low.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(low.iter().all(|band| high.contains(band)));
    assert_eq!((low[0], low[low.len() - 1]), (high[0], high[high.len() - 1]));
    let noise = &tables.noise[..=tables.n_q];
    assert!((1..=5).contains(&tables.n_q));
    // Plus de bandes de bruit que de bandes basses : bornes répétées, comme la référence.
    assert!(noise.windows(2).all(|pair| pair[0] <= pair[1]));
    assert!(noise.iter().all(|band| low.contains(band)));
    let limiter = &tables.limiter[..=tables.n_lim];
    assert!(limiter.windows(2).all(|pair| pair[0] < pair[1]), "{limiter:?}");
    // Comme la référence, la dernière borne peut tomber si elle n'est pas une borne de patch.
    assert!(limiter[0] == low[0] && limiter[limiter.len() - 1] <= low[low.len() - 1]);
    // Les patchs couvrent [kx, kx + M) au plus, à partir de sous-bandes basses existantes.
    assert!((1..=MAX_PATCHES).contains(&tables.patches));
    let mut covered = 0;
    for patch in 0..tables.patches {
        let (start, count) = (usize::from(tables.patch_start[patch]), usize::from(tables.patch_bands[patch]));
        assert!(count > 0 && start + count <= tables.k0, "{tables:?}");
        covered += count;
    }
    assert!(covered <= tables.m);
}

#[test]
fn rejects_unsupported_rates_and_crossovers() {
    assert!(FrequencyTables::new(&params(5, 5, 0, 2, 1, 2), 14700, 2).is_none());
    // Bande de croisement au-delà de la table maîtresse.
    assert!(FrequencyTables::new(&params(15, 0, 7, 3, 0, 0), 44100, 2).is_none());
}
