use super::*;
use std::f64::consts::PI;

#[test]
fn hebap_table_follows_table_e_2_1() {
    let count = |value: u8| HEBAP_TAB.iter().filter(|&&bap| bap == value).count();
    assert_eq!((count(8), count(9), count(10), count(18), count(19)), (4, 3, 4, 8, 9));
    assert!(HEBAP_TAB.windows(2).all(|pair| pair[0] <= pair[1]));
    assert_eq!(BITS[4], 5);
    assert_eq!(VQ_TABLES.map(<[_]>::len), [4, 8, 16, 32, 128, 256, 512]);
}

#[test]
fn inverse_dct_follows_the_standard_equation() {
    let input = [0.3f32, -0.2, 0.7, 0.1, -0.5, 0.25];
    let mut values = input;
    idct6(&mut values);
    for (m, &value) in values.iter().enumerate() {
        let expected: f64 = (0..6)
            .map(|j| {
                let weight = if j == 0 { 1.0 / 2f64.sqrt() } else { 1.0 };
                let angle = PI * j as f64 * (2 * m + 1) as f64 / 12.0;
                2f64.sqrt() * weight * f64::from(input[j]) * angle.cos()
            })
            .sum();
        assert!((f64::from(value) - expected).abs() < 1e-6);
    }
}
