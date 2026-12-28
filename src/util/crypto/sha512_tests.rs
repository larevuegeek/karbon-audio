use super::*;
use sha2::Digest;

/// Octets d'une suite hexadécimale (espaces ignorés).
pub(crate) fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<u8> = text.chars().filter_map(|digit| digit.to_digit(16)).map(|digit| digit as u8).collect();
    assert!(digits.len().is_multiple_of(2));
    digits.chunks(2).map(|pair| pair[0] << 4 | pair[1]).collect()
}

/// FIPS 180-4, exemples du NIST.
#[test]
fn sha512_matches_the_published_examples() {
    let abc = "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f";
    assert_eq!(sha512(&[b"abc"]).to_vec(), hex(abc));
    assert_eq!(sha512(&[b"a", b"", b"bc"]).to_vec(), hex(abc));
    let empty = "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e";
    assert_eq!(sha512(&[]).to_vec(), hex(empty));
}

#[test]
fn sha512_agrees_with_another_implementation_at_every_length() {
    let data: Vec<u8> = (0..700u32).map(|index| (index * 31 + 7) as u8).collect();
    for length in 0..data.len() {
        let expected = sha2::Sha512::digest(&data[..length]);
        assert_eq!(sha512(&[&data[..length / 3], &data[length / 3..length]])[..], expected[..], "{length}");
    }
}

/// RFC 4231, cas 1, 2 et 6 (clé plus longue qu'un bloc).
#[test]
fn hmac_matches_rfc_4231() {
    let cases: [(Vec<u8>, &[u8], &str); 3] = [
        (vec![0x0B; 20], b"Hi There", "87aa7cdea5ef619d4ff0b4241a1d6cb02379f4e2ce4ec2787ad0b30545e17cdedaa833b7d6b8a702038b274eaea3f4e4be9d914eeb61f1702e696c203a126854"),
        (b"Jefe".to_vec(), b"what do ya want for nothing?", "164b7a7bfcf819e2e395fbe73b56e0a387bd64222e831fd610270cd7ea2505549758bf75c05a994a6d034f65f8f0e6fdcaeab1a34d4a6b4b636e070a38bce737"),
        (vec![0xAA; 131], b"Test Using Larger Than Block-Size Key - Hash Key First", "80b24263c7c1a3ebb71493c1dd7be8b49b46d1f41b4aeec1121b013783f8f3526b56d037e05f2598bd0fd2215d6a1e5295e64f73f63f0aec8b915a985d786598"),
    ];
    for (key, message, expected) in cases {
        assert_eq!(hmac_sha512(&key, &[message]).to_vec(), hex(expected));
    }
}

/// Entrées du cas 1 de la RFC 5869 avec SHA-512 (valeur reprise par les essais du HomeKit ADK).
#[test]
fn hkdf_matches_the_sha512_vector() {
    let okm: [u8; 42] = hkdf_sha512(&[0x0B; 22], &hex("000102030405060708090a0b0c"), &hex("f0f1f2f3f4f5f6f7f8f9"));
    assert_eq!(okm.to_vec(), hex("832390086cda71fb47625bb5ceb168e4c8e26a1a16ed34d9fc7fe92c1481579338da362cb8d9f925d7cb"));
    // Plus d'un bloc : le début ne change pas.
    let long: [u8; 100] = hkdf_sha512(&[0x0B; 22], &hex("000102030405060708090a0b0c"), &hex("f0f1f2f3f4f5f6f7f8f9"));
    assert_eq!(long[..42], okm);
}
