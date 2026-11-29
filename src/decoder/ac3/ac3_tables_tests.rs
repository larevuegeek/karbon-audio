use super::*;

#[test]
fn kbd_window_matches_table_6_33() {
    let window = kbd_window();
    // Tableau 6.33 (5 décimales) : adresses 0, 1, 50, 100, 128, 200 et 255.
    for (index, expected) in [
        (0, 0.00014),
        (1, 0.00024),
        (50, 0.07261),
        (100, 0.44030),
        (128, 0.71150),
        (190, 0.98905),
        (200, 0.99558),
        (255, 1.0),
    ] {
        assert!((window[index] - expected).abs() < 6e-6, "w[{index}] = {}", window[index]);
    }
    // Princen-Bradley : w[n]² + w[255 - n]² = 1.
    for index in 0..256 {
        assert!((window[index].powi(2) + window[255 - index].powi(2) - 1.0).abs() < 1e-6);
    }
}

#[test]
fn frame_sizes_follow_table_4_13() {
    for (fscod, code, words) in [
        (0, 0, 64),
        (1, 0, 69),
        (1, 1, 70),
        (2, 0, 96),
        (0, 37, 1280),
        (1, 37, 1394),
        (2, 37, 1920),
        (1, 18, 348),
    ] {
        assert_eq!(frame_words(fscod, code), Some(words));
    }
    assert_eq!(frame_words(3, 0), None);
    assert_eq!(frame_words(0, 38), None);
}

#[test]
fn band_tables_are_consistent() {
    assert_eq!((MASK_TAB[0], MASK_TAB[27], MASK_TAB[28], MASK_TAB[30], MASK_TAB[31]), (0, 27, 28, 28, 29));
    assert_eq!((MASK_TAB[228], MASK_TAB[229], MASK_TAB[252], MASK_TAB[253]), (48, 49, 49, 0));
    assert_eq!(GROUP_3[26], [symmetric(2, 3); 3]);
    assert_eq!(symmetric(0, 3), -2.0 / 3.0);
    assert_eq!(LEVELS_15[14], 14.0 / 15.0);
    assert_eq!(BAP_TAB.iter().filter(|&&bap| bap == 15).count(), 9);
}
