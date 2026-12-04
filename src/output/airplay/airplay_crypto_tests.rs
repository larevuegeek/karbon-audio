use super::*;

fn hex(text: &str) -> Vec<u8> {
    (0..text.len()).step_by(2).map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap()).collect()
}

/// Clé RSA 2048 bits de test (générée pour ces tests, jamais utilisée ailleurs).
const TEST_MODULUS: &str = "a0554231d3fe97a496ade7d7991d0b83c5e620fdf0a8565433ba4f6deea5618714e4b601f672bd04cffc952c4170c88781f96c99d1f0f57e1b31813c12e3ab3d3cbeb761d73c59f42ea0f95e7cd85ce4c01514fd39a15c89831b469c402e826d8940a15d12d04d8bbd51a3c417401ef17e9934242c9a0bf044ea9747cfc634d8a935e6cf398aa6a8eda93c8be2a8a606a9b7fe3e4c3858821e7bbd0c413db23857448bf2940f72754456969f155b3684ea405f7f296fd084df883b3fe9d9a1642498449f108bec466b957e2e7c87b676bbf41b5c7c4e30e71b79989165d3992178263bcc963d47cde2c100f454432a35ad4087b931be9aeace72174fe72b9015";
const TEST_PRIVATE: &str = "7efba786915125470cb3c558230336f8718756ffe8575ab02b9bd686c9a89ffa7d58bab2093f4c6700571aca47360d0c0dabbf10808ee7cfadb7e293f29df0247af4cd86a7123c684179eaa6a418345253b31ec183a0420b03145a332c3de9bcd9249fe8781b141fa59c8028b1056ebc7338e16bf90b34836201ae3908dd01428a5f97eab872f8f455fbf6e8c7f21a02ede1c471e3086f4128b38f664c8b587f03f5b5f898c1fea2d672ef0c25f5765c635d648a96d2dede284c6bd5a80cc697dcf0cd18e2630024a60ae25797f1f2f75eae50d856f625f95eeeaa49fafdb1de21241f4b09bf1b81c15e4371259989639d7d8c631a3e380b3b1a9375e67cf1cd";
/// (1, 2, …, 199)^65537 mod TEST_MODULUS, calculé à part.
const TEST_POWER: &str = "919ef57ba10216b4f740b2dc9f9e139ee084f3ca20ecc95218d82cbf715036e2f9710e9b44ec417f8c21c5efcfd0d3d74cecd5f90cd5ea7d575951df9b4c2ceede0fb08f8cc0bea9fca56fb168f217d42acddb42f5e657bfd24da7e70456a258126a41a78d578fdb14a8758d790741febfefe2ba4044736bf80d714ec65723e2008efd7048f2c2931b348431e19a3065b02f98bd7625a87c39d043eaad8c9cc9012085f4da0787afcd9f5c97b825c564a08438bd26416ff70f173cdfaad4af7c691ef77987ac3373f63a4f87e871bbd5796683878d6cd161d86d4175af2e75cb8a4ccd8f1d19d302b4d47187211d843851797b3eb3c6b3cc57722cffb804b854";

#[test]
fn aes_matches_the_fips_197_vector() {
    let keys = expand_key(&hex("000102030405060708090a0b0c0d0e0f").try_into().unwrap());
    let mut block: [u8; 16] = hex("00112233445566778899aabbccddeeff").try_into().unwrap();
    encrypt_block(&keys, &mut block);
    assert_eq!(block.to_vec(), hex("69c4e0d86a7b0430d8cdb78070b4c55a"));
}

#[test]
fn cbc_matches_sp_800_38a_and_leaves_the_tail_clear() {
    let cipher = Cipher::new(hex("2b7e151628aed2a6abf7158809cf4f3c").try_into().unwrap(), hex("000102030405060708090a0b0c0d0e0f").try_into().unwrap());
    let mut data = hex("6bc1bee22e409f96e93d7e117393172aae2d8a571e03ac9c9eb76fac45af8e51");
    data.extend_from_slice(&[1, 2, 3]);
    cipher.encrypt(&mut data);
    assert_eq!(data[..32], hex("7649abac8119b246cee98e9b12e9197d5086cb9b507219ee95db113a917678b2"));
    assert_eq!(data[32..], [1, 2, 3], "fin de paquet en clair");
    // L'IV repart à chaque paquet : même entrée, même sortie.
    let mut again = hex("6bc1bee22e409f96e93d7e117393172a");
    cipher.encrypt(&mut again);
    assert_eq!(again, data[..16]);
}

#[test]
fn sha1_matches_fips_180() {
    assert_eq!(sha1(b"abc").to_vec(), hex("a9993e364706816aba3e25717850c26c9cd0d89d"));
    assert_eq!(sha1(b"").to_vec(), hex("da39a3ee5e6b4b0d3255bfef95601890afd80709"));
    let long = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
    assert_eq!(sha1(long).to_vec(), hex("84983e441c3bd26ebaae4aa1f95129e5e54670f1"));
}

#[test]
fn modular_power_matches_a_reference() {
    let base: Vec<u8> = (1..200).collect();
    assert_eq!(mod_pow(&base, &RSA_EXPONENT, &hex(TEST_MODULUS)), hex(TEST_POWER));
    // Petits nombres : 4^13 mod 497 = 445.
    assert_eq!(mod_pow(&[4], &[13], &[1, 0xF1]), vec![1, 0xBD]);
}

/// Déchiffrement OAEP, pour vérifier le chiffrement.
fn oaep_decrypt(modulus: &[u8], private: &[u8], cipher: &[u8]) -> Vec<u8> {
    let encoded = mod_pow(cipher, private, modulus);
    assert_eq!(encoded[0], 0);
    let (masked_seed, masked_db) = encoded[1..].split_at(20);
    let mut seed = masked_seed.to_vec();
    for (byte, mask) in seed.iter_mut().zip(mgf1(masked_db, 20)) {
        *byte ^= mask;
    }
    let mut db = masked_db.to_vec();
    let mask = mgf1(&seed, db.len());
    for (byte, mask) in db.iter_mut().zip(mask) {
        *byte ^= mask;
    }
    assert_eq!(db[..20], sha1(&[]), "empreinte de l'étiquette vide");
    let one = 20 + db[20..].iter().position(|&byte| byte != 0).unwrap();
    assert_eq!(db[one], 1);
    db[one + 1..].to_vec()
}

#[test]
fn oaep_round_trips_through_a_private_key() {
    let modulus = hex(TEST_MODULUS);
    for seed in [[0u8; 20], [0xA5; 20]] {
        let key = *b"0123456789abcdef";
        let cipher = rsa_oaep_encrypt(&modulus, &key, &seed).unwrap();
        assert_eq!(cipher.len(), 256);
        assert_eq!(oaep_decrypt(&modulus, &hex(TEST_PRIVATE), &cipher), key);
    }
}

#[test]
fn session_key_is_wrapped_for_an_airport() {
    let cipher = Cipher::random().unwrap();
    assert_ne!(cipher.raw_key, [0; 16]);
    assert_eq!(cipher.wrapped_key().unwrap().len(), 256);
    assert_eq!(base64_decode(AIRPORT_MODULUS).unwrap().len(), 256);
}
