use super::*;

#[test]
fn neighbouring_silences_make_one_gap() {
    let mut timeline = Timeline::new(1);
    timeline.push_gap(100);
    timeline.push_gap(50);
    timeline.written += 1000;
    timeline.push_gap(30);
    assert_eq!(timeline.gaps, [(0, 150), (1150, 30)], "une heure de pause garde un seul trou");
    assert_eq!(timeline.audio_at(timeline.written), 1000);
}

#[test]
fn a_continuing_stream_counts_from_the_new_track() {
    // 500 trames déjà écrites (silence d'attente), puis 40 de silence : la piste suivante
    // part de 540 et ses positions comptent depuis là.
    let mut timeline = Timeline::continuing(16, 500);
    assert_eq!(timeline.audio_at(500), 0);
    timeline.push_gap(40);
    assert_eq!(timeline.gaps, [(0, 540)]);
    timeline.written += 200;
    assert_eq!(timeline.audio_at(640) - timeline.audio_at(540), 100);
}
