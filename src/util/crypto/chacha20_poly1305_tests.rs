use super::super::sha512::tests::hex;
use super::*;

const SUNSCREEN: &[u8] = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";

fn array<const N: usize>(text: &str) -> [u8; N] {
    hex(text).try_into().unwrap()
}

/// Poly1305 d'un message de longueur quelconque (dernier bloc terminé par un 1).
fn poly1305(key: &Key, message: &[u8]) -> [u8; TAG] {
    let mut mac = Poly1305::new(key);
    let (blocks, rest) = message.as_chunks::<16>();
    blocks.iter().for_each(|bytes| mac.block(bytes, 1));
    if !rest.is_empty() {
        let mut last = [0u8; 16];
        last[..rest.len()].copy_from_slice(rest);
        last[rest.len()] = 1;
        mac.block(&last, 0);
    }
    mac.finish()
}

/// RFC 8439 §2.3.2 et §2.4.2.
#[test]
fn chacha20_matches_rfc_8439() {
    let key: Key = array("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f");
    let first = block(&key, &array("000000090000004a00000000"), 1);
    assert_eq!(first.to_vec(), hex("10f1e7e4d13b5915500fdd1fa32071c4c7d1f4c733c068030422aa9ac3d46c4ed2826446079faa0914c2d705d98b02a2b5129cd1de164eb9cbd083e8a2503c4e"));
    let mut text = SUNSCREEN.to_vec();
    apply_stream(&key, &array("000000000000004a00000000"), 1, &mut text);
    assert_eq!(
        text,
        hex("6e2e359a2568f98041ba0728dd0d6981e97e7aec1d4360c20a27afccfd9fae0bf91b65c5524733ab8f593dabcd62b3571639d624e65152ab8f530c359f0861d807ca0dbf500d6a6156a38e088a22b65e52bc514d16ccf806818ce91ab77937365af90bbf74a35be6b40b8eedf2785e42874d")
    );
}

/// RFC 8439 §2.5.2, et les cas limites de l'annexe A.3 (retenues autour de 2¹³⁰ − 5).
#[test]
fn poly1305_matches_rfc_8439() {
    let key: Key = array("85d6be7857556d337f4452fe42d506a80103808afb0db2fd4abff6af4149f51b");
    assert_eq!(poly1305(&key, b"Cryptographic Forum Research Group"), array("a8061dc1305136c6c22b8baf0c0127a9"));
    let r = |text: &str| -> Key { array(&format!("{text:0<64}")) };
    let cases: [(Key, String, &str); 6] = [
        (r("02"), "ff".repeat(16), "03000000000000000000000000000000"),
        (array(&format!("02{}{}", "00".repeat(15), "ff".repeat(16))), format!("02{}", "00".repeat(15)), "03000000000000000000000000000000"),
        (r("01"), format!("{}f0{}11{}", "ff".repeat(16), "ff".repeat(15), "00".repeat(15)), "05000000000000000000000000000000"),
        (r("01"), format!("{}fb{}{}", "ff".repeat(16), "fe".repeat(15), "01".repeat(16)), "00000000000000000000000000000000"),
        (r("02"), format!("fd{}", "ff".repeat(15)), "faffffffffffffffffffffffffffffff"),
        (r("01000000000000000400000000000000"), "e33594d7505e43b900000000000000003394d7505e4379cd01000000000000000000000000000000000000000000000001000000000000000000000000000000".into(), "14000000000000005500000000000000"),
    ];
    for (key, message, expected) in cases {
        assert_eq!(poly1305(&key, &hex(&message)), array(expected), "{message}");
    }
}

/// RFC 8439 §2.8.2.
#[test]
fn seals_and_opens_like_rfc_8439() {
    let key: Key = array("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f");
    let nonce: Nonce = array("070000004041424344454647");
    let associated = hex("50515253c0c1c2c3c4c5c6c7");
    let mut data = SUNSCREEN.to_vec();
    let tag = seal(&key, &nonce, &associated, &mut data);
    assert_eq!(
        data,
        hex("d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d63dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b3692ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc3ff4def08e4b7a9de576d26586cec64b6116")
    );
    assert_eq!(tag, array("1ae10b594f09e26a7e902ecbd0600691"));

    let sealed = data.clone();
    for (associated, tag) in [(&associated[1..], tag), (&associated[..], [0; 16])] {
        assert!(!open(&key, &nonce, associated, &mut data, &tag));
        assert_eq!(data, sealed, "rien n'est déchiffré");
    }
    assert!(!open(&key, &nonce, &associated, &mut data, &tag[..15]));
    assert!(open(&key, &nonce, &associated, &mut data, &tag));
    assert_eq!(data, SUNSCREEN);
}

#[test]
fn counter_nonces_are_little_endian() {
    assert_eq!(counter_nonce(0x0102), [0, 0, 0, 0, 2, 1, 0, 0, 0, 0, 0, 0]);
}
