use super::*;

fn credentials() -> AirplayCredentials {
    AirplayCredentials { sender_id: "0F-é".into(), sender_key: [0xA5; 32], device_id: b"AA:BB".to_vec(), device_key: [7; 32] }
}

#[test]
fn the_application_gives_back_what_it_kept() {
    let text = credentials().export();
    assert_eq!(AirplayCredentials::import(&text), Some(credentials()));
    assert_eq!(AirplayCredentials::import(&format!(" {text}\r\n")), Some(credentials()));
}

#[test]
fn a_damaged_text_is_refused() {
    let text = credentials().export();
    for damaged in ["", "airplay2-1", "airplay2-1::::", &text[1..], &text[..text.len() - 1], &text[..text.len() - 2], &format!("{text}:00"), &text.replace("a5a5", "zz")] {
        assert_eq!(AirplayCredentials::import(damaged), None, "{damaged}");
    }
}

#[test]
fn debug_hides_the_keys() {
    let shown = format!("{:?}", credentials());
    assert!(!shown.contains("a5") && !shown.contains("165") && !shown.contains("0F"), "{shown}");
}
