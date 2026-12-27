use super::*;

#[test]
fn levels_become_decibels_and_back() {
    assert_eq!(volume_body(1.0), "volume: 0.000000\r\n");
    assert_eq!(volume_body(0.5), "volume: -15.000000\r\n");
    assert_eq!(volume_body(0.0), "volume: -144.000000\r\n");
    for level in [0.0, 0.25, 0.5, 1.0] {
        assert_eq!(parse_volume(volume_body(level).as_bytes()), Some(level));
    }
    // shairport-sync commence sa réponse par une ligne vide.
    assert_eq!(parse_volume(b"\r\nvolume: -15.000000\r\n"), Some(0.5));
    for silent in [&b""[..], b"volume: ", b"volume: nan", b"progress: 1/2/3", b"\xFF"] {
        assert_eq!(parse_volume(silent), None);
    }
}

#[test]
fn a_setting_waits_for_the_next_session() {
    let volume = DeviceVolume::default();
    assert!(!volume.set(0.5), "volume de l'appareil inconnu");
    volume.opened(Some(0.4));
    assert_eq!((volume.level(), volume.take_wanted()), (Some(0.4), None), "rien n'est imposé à l'ouverture");
    assert!(volume.set(2.0));
    volume.opened(Some(0.4));
    assert_eq!((volume.level(), volume.take_wanted()), (Some(1.0), Some(1.0)));
    volume.opened(None);
    assert_eq!((volume.level(), volume.set(0.5)), (None, false));
}
