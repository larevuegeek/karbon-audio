use super::super::sha512::{sha512, tests::hex};
use super::*;

fn array<const N: usize>(text: &str) -> [u8; N] {
    hex(text).try_into().unwrap()
}

/// RFC 8032 §7.1 : essais 1, 2, 3 et SHA(abc).
#[test]
fn signs_and_verifies_like_rfc_8032() {
    let cases = [
        (
            "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
            Vec::new(),
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        ),
        (
            "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
            vec![0x72],
            "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
        ),
        (
            "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7",
            "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
            vec![0xAF, 0x82],
            "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a",
        ),
        (
            "833fe62409237b9d62ec77587520911e9a759cec1d19755b7da901b96dca3d42",
            "ec172b93ad5e563bf4932c70e1245034c35467ef2efd4d64ebf819683467e2bf",
            sha512(&[b"abc"]).to_vec(),
            "dc2a4459e7369633a52b1bf277839a00201009a3efbf3ecb69bea2186c26b58909351fc9ac90b3ecfdfbc7c66431e0303dca179c138ac17ad9bef1177331a704",
        ),
    ];
    for (seed, public, message, signature) in cases {
        let (seed, public, signature) = (array(seed), array(public), array(signature));
        assert_eq!(public_key(&seed), public);
        assert_eq!(sign(&seed, &message), signature);
        assert!(verify(&public, &message, &signature));

        let mut longer = message.clone();
        longer.push(0);
        assert!(!verify(&public, &longer, &signature));
        for at in [0, 40] {
            let mut altered = signature;
            altered[at] ^= 1;
            assert!(!verify(&public, &message, &altered));
        }
        assert!(!verify(&public_key(&[9; 32]), &message, &signature));
    }
}

#[test]
fn refuses_a_response_beyond_the_group_order() {
    let seed = [3; 32];
    let mut signature = sign(&seed, b"message");
    // S + L : même point, autre écriture.
    let mut carry = 0u128;
    for (at, order) in ORDER.into_iter().enumerate() {
        let slot = &mut signature[32 + at * 8..40 + at * 8];
        let sum = u128::from(u64::from_le_bytes(slot.try_into().unwrap())) + u128::from(order) + carry;
        slot.copy_from_slice(&(sum as u64).to_le_bytes());
        carry = sum >> 64;
    }
    assert!(!verify(&public_key(&seed), b"message", &signature));
}

#[test]
fn refuses_what_is_not_a_point() {
    let signature = sign(&[3; 32], b"message");
    let outside = (0..=255u8).filter(|&byte| Point::from_bytes(&[[byte], [0; 1]].concat().repeat(16).try_into().unwrap()).is_none()).count();
    assert!(outside > 60, "la moitié des ordonnées n'a pas de point ({outside})");
    // y = p + 1 : écriture non réduite de 1.
    let mut unreduced = [0xFF; 32];
    (unreduced[0], unreduced[31]) = (0xEE, 0x7F);
    assert!(!verify(&unreduced, b"message", &signature));
}
