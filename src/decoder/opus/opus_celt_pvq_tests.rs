use super::*;

/// V(n, k) par dénombrement direct : vecteurs entiers de n composantes et de norme L1 k.
fn brute_count(n: usize, k: i32) -> u32 {
    if n == 0 {
        return u32::from(k == 0);
    }
    (-k..=k).map(|value| brute_count(n - 1, k - value.abs())).sum()
}

#[test]
fn table_rows_match_the_recurrence() {
    let mut row = vec![0u32; MAX_PULSES + 2];
    let table = pvq_table();
    for n in [2, 3, 10, 176] {
        pvq_row(n, 40, &mut row);
        assert_eq!(&table[n * ROW..n * ROW + 42], &row[..42]);
    }
    assert_eq!(table[ROW..ROW + 4], [0, 1, 1, 1]);
}

#[test]
fn pvq_rows_count_all_codewords() {
    let mut row = vec![0u32; MAX_PULSES + 2];
    for n in 2..=7 {
        for k in 1..=6 {
            pvq_row(n, k, &mut row);
            assert_eq!(row[k] + row[k + 1], brute_count(n, k as i32), "V({n}, {k})");
        }
    }
}

#[test]
fn every_index_gives_a_distinct_vector_of_the_right_norm() {
    let mut row = vec![0u32; MAX_PULSES + 2];
    for n in 2..=6 {
        for k in 1..=5 {
            pvq_row(n, k, &mut row);
            let total = row[k] + row[k + 1];
            let mut seen = std::collections::HashSet::new();
            for index in 0..total {
                let mut vector = vec![0i32; n];
                index_to_pulses(&mut vector, k, index, pvq_table());
                assert_eq!(vector.iter().map(|value| value.abs()).sum::<i32>(), k as i32);
                assert!(seen.insert(vector), "indice {index} en double pour ({n}, {k})");
            }
        }
    }
}

#[test]
fn renormalise_gives_the_requested_norm() {
    let mut x: Vec<f32> = (0..24).map(|i| (i as f32 * 0.37).sin()).collect();
    renormalise(&mut x, 0.5);
    let norm: f32 = x.iter().map(|value| value * value).sum::<f32>().sqrt();
    assert!((norm - 0.5).abs() < 1e-5);
}

#[test]
fn spreading_rotation_preserves_energy() {
    let mut x: Vec<f32> = (0..32).map(|i| if i % 5 == 0 { 1.0 } else { 0.0 }).collect();
    let before: f32 = x.iter().map(|value| value * value).sum();
    exp_rotation(&mut x, 2, 3, 2);
    let after: f32 = x.iter().map(|value| value * value).sum();
    assert!((before - after).abs() < 1e-4);
    assert!(x.iter().filter(|value| value.abs() > 1e-3).count() > 7);
}
