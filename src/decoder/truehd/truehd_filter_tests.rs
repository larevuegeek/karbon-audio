use super::*;

/// Les deux chemins doivent laisser les mêmes échantillons et le même passé.
#[test]
fn the_fir_path_matches_the_general_one() {
    for order in 0..=MAX_FIR_ORDER {
        let fir = Filter {
            order,
            shift: 9,
            coefficients: [700, -300, 120, -64, 32, 90, -17, 5],
            history: [9, -8, 700, 6, 5, -400, 3, 2],
        };
        let mut fast = Predictor {
            fir,
            ..Predictor::default()
        };
        let mut slow = fast;
        for count in [8, 40, 9, 160] {
            let mut a: Vec<i32> = (0..count).map(|i| (i * 7919 % 211 - 100) << 2).collect();
            let mut b = a.clone();
            fast.run(&mut a, !3);
            slow.run_iir(&mut b, !3);
            assert_eq!(a, b);
            assert_eq!(fast.fir.history, slow.fir.history);
            assert_eq!(fast.iir.history, slow.iir.history);
        }
    }
}
