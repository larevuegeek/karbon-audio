use super::*;

#[test]
fn matches_the_direct_formula() {
    for size in [32usize, 64, 128] {
        let input: Vec<f32> = (0..size)
            .map(|k| ((k * 37 % 11) as f32 - 5.0) / 7.0)
            .collect();
        let mut output = vec![0.0f32; 2 * size];
        let mut imdct = LbrImdct::new(size, 0.5);
        imdct.inverse(&input, &mut output);
        for (n, &value) in output.iter().enumerate() {
            let expected: f64 = input
                .iter()
                .enumerate()
                .map(|(k, &x)| {
                    f64::from(x)
                        * (PI / size as f64
                            * (n as f64 + 0.5 + size as f64 / 2.0)
                            * (k as f64 + 0.5))
                            .cos()
                })
                .sum::<f64>()
                * 0.5;
            assert!(
                (f64::from(value) - expected).abs() < 1e-4,
                "{size} {n} : {value} / {expected}"
            );
        }
    }
}
