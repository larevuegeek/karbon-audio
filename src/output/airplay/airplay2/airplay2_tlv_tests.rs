use super::*;

#[test]
fn long_values_are_cut_and_joined() {
    let long: Vec<u8> = (0..600u32).map(|value| value as u8).collect();
    let bytes = write(&[(STATE, &[1]), (PUBLIC_KEY, &long), (PROOF, &[]), (SALT, &long[..255])]);
    assert_eq!(bytes[..5], [STATE, 1, 1, PUBLIC_KEY, 255]);
    let tlv = Tlv::parse(&bytes).unwrap();
    assert_eq!(tlv.get(PUBLIC_KEY), Some(&long[..]));
    assert_eq!(tlv.get(PROOF), Some(&[][..]));
    assert_eq!(tlv.array::<255>(SALT).unwrap()[..], long[..255]);
    assert_eq!((tlv.array::<16>(SALT), tlv.get(FLAGS), tlv.error()), (None, None, None));
}

#[test]
fn reads_the_error() {
    assert_eq!(Tlv::parse(&[STATE, 1, 4, ERROR, 1, 2]).unwrap().error(), Some(2));
    assert_eq!(Tlv::parse(&[ERROR, 0]).unwrap().error(), Some(0));
}

#[test]
fn refuses_what_is_cut_short() {
    for bytes in [&[STATE][..], &[STATE, 2, 1], &[STATE, 1, 1, SALT]] {
        assert!(Tlv::parse(bytes).is_none());
    }
}
