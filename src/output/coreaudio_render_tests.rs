use super::*;
use crate::output::dop_encoder::{DOP_MARKER_FIRST, DOP_MARKER_SECOND};

/// Octet de marqueur d'un mot DoP flottant.
fn marker_of(sample: f32) -> u8 {
    ((sample * 8_388_608.0) as i32).to_be_bytes()[1]
}

/// Les 16 bits DSD d'un mot DoP flottant.
fn payload_of(sample: f32) -> [u8; 2] {
    let [_, _, first, second] = ((sample * 8_388_608.0) as i32).to_be_bytes();
    [first, second]
}

#[test]
fn file_boucle_sans_perte() {
    let ring = SampleRing::new(6);
    assert_eq!(ring.capacity(), 8);
    let mut next = 0.0f32;
    let mut expected = 0.0f32;
    for _ in 0..100 {
        let batch: Vec<f32> = (0..5).map(|_| { next += 1.0; next }).collect();
        assert_eq!(ring.push(&batch), 5);
        assert_eq!(ring.len(), 5);
        let mut read = Vec::new();
        assert_eq!(ring.pop_with(5, |_, value| read.push(value)), 5);
        for value in read {
            expected += 1.0;
            assert_eq!(value, expected);
        }
    }
    assert_eq!(ring.push(&[0.0; 20]), 8, "pas plus que la capacité");
    assert_eq!(ring.push(&[0.0]), 0);
    ring.discard_to(ring.head());
    assert_eq!(ring.len(), 0);
}

#[test]
fn file_partagee_entre_deux_threads() {
    let shared = RenderShared::new(2, 64);
    shared.set_consuming(true);
    let producer = {
        let shared = Arc::clone(&shared);
        std::thread::spawn(move || {
            let mut value = 0.0f32;
            let mut frame = [0.0f32; 2];
            while value < 20_000.0 {
                frame[0] = value;
                frame[1] = -value;
                if shared.push_frames(&frame) == 1 {
                    value += 1.0;
                } else {
                    std::thread::yield_now();
                }
            }
        })
    };
    let mut renderer = Renderer::new(Arc::clone(&shared), false);
    let mut out = [0.0f32; 32];
    let mut expected = 0.0f32;
    while expected < 20_000.0 {
        let before = shared.rendered_frames();
        renderer.render(&mut out, 2);
        let music = (shared.rendered_frames() - before) as usize;
        // La musique d'abord, dans l'ordre ; le manque de données est complété par des zéros.
        for (index, frame) in out.as_chunks::<2>().0.iter().enumerate() {
            if index < music {
                assert_eq!(*frame, [expected, -expected]);
                expected += 1.0;
            } else {
                assert_eq!(*frame, [0.0, 0.0]);
            }
        }
    }
    producer.join().unwrap();
}

#[test]
fn silence_tant_que_non_amorce_puis_musique() {
    let shared = RenderShared::new(2, 16);
    let mut renderer = Renderer::new(Arc::clone(&shared), false);
    assert_eq!(shared.push_frames(&[0.5, -0.5, 0.25, -0.25]), 2);
    let mut out = [9.0f32; 8];
    renderer.render(&mut out, 2);
    assert_eq!(out, [0.0; 8], "pas encore amorcé : silence, rien consommé");
    assert_eq!(shared.queued_frames(), 2);
    shared.set_consuming(true);
    renderer.render(&mut out, 2);
    assert_eq!(out, [0.5, -0.5, 0.25, -0.25, 0.0, 0.0, 0.0, 0.0]);
    assert_eq!(shared.rendered_frames(), 2);
    assert_eq!(shared.callbacks(), 2);
}

#[test]
fn canaux_de_sortie_en_trop_a_zero() {
    let shared = RenderShared::new(2, 16);
    shared.set_consuming(true);
    shared.push_frames(&[0.5, -0.5]);
    let mut renderer = Renderer::new(Arc::clone(&shared), false);
    let mut out = [9.0f32; 9];
    renderer.render(&mut out, 4);
    assert_eq!(out, [0.5, -0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
}

#[test]
fn vidage_abandonne_la_file_et_remet_le_compteur() {
    let shared = RenderShared::new(1, 16);
    shared.set_consuming(true);
    let mut renderer = Renderer::new(Arc::clone(&shared), false);
    shared.push_frames(&[1.0; 10]);
    let mut out = [0.0f32; 4];
    renderer.render(&mut out, 1);
    assert_eq!(shared.rendered_frames(), 4);
    let epoch = shared.request_flush();
    assert!(!shared.flush_done(epoch));
    assert!(!shared.is_consuming());
    renderer.render(&mut out, 1);
    assert!(shared.flush_done(epoch));
    assert_eq!(out, [0.0; 4]);
    assert_eq!(shared.queued_frames(), 0);
    assert_eq!(shared.rendered_frames(), 0);
    // La file repart après le vidage.
    shared.push_frames(&[2.0; 3]);
    shared.set_consuming(true);
    renderer.render(&mut out, 1);
    assert_eq!(out, [2.0, 2.0, 2.0, 0.0]);
    assert_eq!(shared.rendered_frames(), 3);
}

#[test]
fn dop_marqueurs_continus_entre_musique_et_silence() {
    let shared = RenderShared::new(2, 64);
    let mut renderer = Renderer::new(Arc::clone(&shared), true);
    // Musique encodée avec des marqueurs qui ne suivent pas la phase du rendu (encodeur remis à zéro).
    let word = |marker, a, b| dop_word_f32(marker, a, b);
    let music: Vec<f32> = (0..5u8)
        .flat_map(|frame| [word(DOP_MARKER_FIRST, frame, 0x11), word(DOP_MARKER_FIRST, frame, 0x22)])
        .collect();
    let mut markers = Vec::new();
    let mut out = [0.0f32; 6];
    // 3 trames de silence (non amorcé), puis 5 trames de musique, puis du silence.
    renderer.render(&mut out, 2);
    markers.extend(out.as_chunks::<2>().0.iter().map(|frame| (marker_of(frame[0]), marker_of(frame[1]))));
    assert!(out.as_chunks::<2>().0.iter().all(|frame| payload_of(frame[0]) == [0x69, 0x69]));
    shared.push_frames(&music);
    shared.set_consuming(true);
    for _ in 0..3 {
        renderer.render(&mut out, 2);
        markers.extend(out.as_chunks::<2>().0.iter().map(|frame| (marker_of(frame[0]), marker_of(frame[1]))));
        for frame in out.as_chunks::<2>().0 {
            let payload = payload_of(frame[0]);
            assert!(payload == [0x69, 0x69] || payload[1] == 0x11, "musique intacte ou silence DoP");
        }
    }
    for (index, &(left, right)) in markers.iter().enumerate() {
        let expected = if index % 2 == 0 { DOP_MARKER_FIRST } else { DOP_MARKER_SECOND };
        assert_eq!((left, right), (expected, expected), "trame {index}");
    }
    assert_eq!(shared.rendered_frames(), 5);
}

#[test]
fn dop_silence_en_pause_et_apres_vidage() {
    let shared = RenderShared::new(1, 16);
    let mut renderer = Renderer::new(Arc::clone(&shared), true);
    shared.push_frames(&[dop_word_f32(DOP_MARKER_FIRST, 1, 2); 8]);
    shared.set_consuming(false);
    let mut out = [0.0f32; 5];
    renderer.render(&mut out, 1);
    let epoch = shared.request_flush();
    renderer.render(&mut out[..4], 1);
    assert!(shared.flush_done(epoch));
    // Aucun zéro : un remplissage nul casserait le verrouillage du DAC.
    assert!(out.iter().all(|&sample| payload_of(sample) == [0x69, 0x69]));
    // Cinq trames puis quatre : la sixième (index 5) reprend sur 0xFA.
    assert_eq!(marker_of(out[0]), DOP_MARKER_SECOND);
}
