use super::*;

#[test]
// 0,7071 : borne documentée du dither (arrondie), pas une approximation de 1/√2.
#[allow(clippy::approx_constant)]
fn values_stay_within_their_documented_ranges() {
    let mut random = Ac3Random::new();
    for _ in 0..100_000 {
        assert!(random.dither().abs() <= 0.7071);
        assert!(random.aht_dither().abs() <= 0.5);
        assert!(random.noise().abs() <= 1.0);
    }
}

#[test]
fn reseeding_restarts_the_same_sequence() {
    let mut random = Ac3Random::new();
    let first: Vec<u32> = (0..200).map(|_| random.next()).collect();
    random.reseed(0);
    let second: Vec<u32> = (0..200).map(|_| random.next()).collect();
    assert_eq!(first, second);
    // Les huit premiers mots de l'état sont nuls : la suite n'est pas triviale pour autant.
    assert!(first.iter().filter(|&&value| value == 0).count() < 5);
}
