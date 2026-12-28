use super::*;

#[test]
fn the_sender_name_is_short_opack_text() {
    assert_eq!(opack_name("Salon"), b"\xE1\x44name\x45Salon");
    // Coupé sans fendre une lettre.
    let long = opack_name(&"é".repeat(40));
    assert_eq!((long[6], &long[7..]), (0x60, "é".repeat(16).as_bytes()));
    assert_eq!(opack_name(&format!("a{}", "é".repeat(40)))[6], 0x40 + 31);
}

#[test]
fn identifiers_look_like_random_uuids() {
    let id = random_uuid().unwrap();
    assert_eq!(id.split('-').map(str::len).collect::<Vec<_>>(), [8, 4, 4, 4, 12]);
    assert!(id.as_bytes()[14] == b'4' && "89AB".contains(id.chars().nth(19).unwrap()));
    assert_ne!(id, random_uuid().unwrap());
}

#[test]
fn device_errors_become_a_cause() {
    let cause = |code, transient| AirplayFailure::of_opening(&refusal(code, transient));
    assert_eq!(cause(2, true), AirplayFailure::PairingRequired);
    assert_eq!(cause(2, false), AirplayFailure::WrongCode);
    assert_eq!(cause(7, false), AirplayFailure::Busy);
    for code in [0, 1, 3, 4, 5, 6, 255] {
        assert_eq!(cause(code, false), AirplayFailure::Refused);
    }
    assert_eq!(AirplayFailure::of_opening(&forgotten(refusal(2, false))), AirplayFailure::PairingRequired);
}

#[test]
fn encrypted_fields_are_bound_to_their_label() {
    let data = sealed(&[1; 32], b"PS-Msg05", &tlv::write(&[(tlv::STATE, &[1])]));
    assert!(unsealed(&[1; 32], b"PS-Msg05", Some(&data)).is_ok());
    assert!(unsealed(&[1; 32], b"PS-Msg06", Some(&data)).is_err());
    assert!(unsealed(&[1; 32], b"PS-Msg05", Some(&data[..10])).is_err());
    assert!(unsealed(&[1; 32], b"PS-Msg05", None).is_err());
}
