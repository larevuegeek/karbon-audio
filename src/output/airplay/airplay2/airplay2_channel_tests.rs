use super::*;

#[test]
fn blocks_survive_any_cut() {
    let data: Vec<u8> = (0..2500u32).map(|value| (value * 7) as u8).collect();
    let sealed = [Sealer::new([5; 32]).seal(&data[..100]), Vec::new()].concat();
    assert_eq!(sealed.len(), 2 + 100 + TAG);

    let mut sealer = Sealer::new([5; 32]);
    let mut stream = sealer.seal(&data);
    assert_eq!(stream.len(), data.len() + 3 * (2 + TAG));
    stream.extend(sealer.seal(b"suite"));
    for size in [1, 7, 1000, 5000] {
        let mut opener = Opener::new([5; 32]);
        let (mut pending, mut clear) = (Vec::new(), Vec::new());
        for part in stream.chunks(size) {
            pending.extend_from_slice(part);
            opener.open(&mut pending, &mut clear).unwrap();
        }
        assert!(pending.is_empty());
        assert_eq!(clear, [&data[..], b"suite"].concat());
    }
}

#[test]
fn an_altered_or_replayed_block_is_refused() {
    let mut sealer = Sealer::new([5; 32]);
    let first = sealer.seal(b"un");
    let mut altered = first.clone();
    altered[3] ^= 1;
    assert!(Opener::new([5; 32]).open(&mut altered, &mut Vec::new()).is_err());
    let mut twice = [first.clone(), first].concat();
    assert!(Opener::new([5; 32]).open(&mut twice, &mut Vec::new()).is_err());
}

#[test]
fn each_channel_and_direction_has_its_key() {
    let secret = SharedSecret::new(&[1; 32]);
    let ((control_out, control_in), (events_out, events_in)) = (secret.control(), secret.events());
    let keys = [control_out.key, control_in.key, events_out.key, events_in.key];
    for (index, key) in keys.iter().enumerate() {
        assert!(!keys[index + 1..].contains(key));
    }
}
