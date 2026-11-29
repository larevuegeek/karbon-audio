use super::*;

fn order(streams: &[StreamLocations]) -> Vec<Option<usize>> {
    let mask = streams.iter().fold(0, |mask, stream| mask | stream.mask());
    streams
        .iter()
        .flat_map(|stream| stream.locations[..stream.count].iter().map(move |&location| output_index(mask, location)))
        .collect()
}

#[test]
fn maps_coded_channels_to_wave_order() {
    // 3/2 + LFE codé L C R Ls Rs LFE : sortie FL FR FC LFE SL SR.
    assert_eq!(order(&[StreamLocations::new(7, true, None)]), [0, 2, 1, 4, 5, 3].map(Some));
    // 2/1 : L R S → FL FR BC ; 3/1 + LFE : FL FR FC LFE BC.
    assert_eq!(order(&[StreamLocations::new(4, false, None)]), [0, 1, 2].map(Some));
    assert_eq!(order(&[StreamLocations::new(5, true, None)]), [0, 2, 1, 4, 3].map(Some));
    assert_eq!(StreamLocations::new(1, true, None).mask(), FC | LFE);
    assert_eq!(StreamLocations::new(0, false, None).mask(), FL | FR);
}

#[test]
fn adds_dependent_substream_channels_for_7_1() {
    // Dépendant 2/2 portant Ls Rs Lrs Rrs (bits 3, 4 et 6) : FL FR FC LFE BL BR SL SR.
    let core = StreamLocations::new(7, true, None);
    let dependent = StreamLocations::new(6, false, Some((0x8000 >> 3) | (0x8000 >> 4) | (0x8000 >> 6)));
    assert_eq!(dependent.count, 4);
    assert_eq!((core.mask() | dependent.mask()).count_ones(), 8);
    let expected = [0, 2, 1, 6, 7, 3, 6, 7, 4, 5].map(Some);
    assert_eq!(order(&[core, dependent]), expected);
    // Carte incohérente avec acmod : emplacements par défaut.
    assert_eq!(StreamLocations::new(2, false, Some(0x8000)).mask(), FL | FR);
    assert_eq!(chan_loc_mask(0b10), 0b11 << 4);
}
