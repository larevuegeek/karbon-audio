use super::super::sha512::tests::hex;
use super::*;

/// Côté appareil, pour les faux récepteurs.
pub(crate) struct SrpServer {
    user: Vec<u8>,
    salt: Vec<u8>,
    verifier: Residue,
    ephemeral: Vec<u8>,
    pub(crate) public_key: [u8; BYTES],
}

impl SrpServer {
    pub(crate) fn new(user: &[u8], password: &[u8], salt: &[u8], ephemeral: &[u8]) -> Self {
        let generator = Residue::small(GENERATOR);
        let verifier = generator.power(&private_key(user, password, salt));
        let public_key = multiplier().mul(&verifier).add(&generator.power(ephemeral)).to_be_bytes();
        Self { user: user.to_vec(), salt: salt.to_vec(), verifier, ephemeral: ephemeral.to_vec(), public_key }
    }

    /// Preuve de l'appareil et clé partagée, si la preuve de l'émetteur est la bonne.
    pub(crate) fn finish(&self, client_key: &[u8], proof: &[u8]) -> Option<(Proof, [u8; 64])> {
        let client = Residue::from_be_bytes(client_key).filter(|key| !key.is_zero())?;
        let client_key = client.to_be_bytes();
        let scrambler = sha512(&[&client_key, &self.public_key]);
        let shared = client.mul(&self.verifier.power(&scrambler)).power(&self.ephemeral);
        let key = session_key(&shared);
        equal(&client_proof(&self.user, &self.salt, &client_key, &self.public_key, &key), proof).then(|| (sha512(&[&client_key, proof, &key]), key))
    }
}

// Vecteurs SRP de la spécification HomeKit (groupe de 3072 bits, SHA-512), tels que les
// essais du HomeKit ADK d'Apple les publient ; `a` est celui de la RFC 5054, annexe B.
const CLIENT_SECRET: &str = "60975527035cf2ad1989806f0407210bc81edc04e2762a56afd529ddda2d4393";
const SERVER_SECRET: &str = "e487cb59d31ac550471e81f00f6928e01dda08e974a004f49e61f5d105284d20";
const SALT: &str = "beb25379d1a8581eb5a727673a2441ee";
const CLIENT_KEY: &str = "fab6f5d2615d1e323512e7991cc37443f487da604ca8c9230fcb04e541dce6280b27ca4680b0374f179dc3bdc7553fe62459798c701ad864a91390a28c93b644adbf9c00745b942b79f9012a21b9b78782319d83a1f8362866fbd6f46bfc0ddb2e1ab6e4b45a9906b82e37f05d6f97f6a3eb6e182079759c4f6847837b62321ac1b4fa68641fcb4bb98dd697a0c73641385f4bab25b793584cc39fc8d48d4bd867a9a3c10f8ea12170268e34fe3bbe6ff89998d60da2f3e4283cbec1393d52af724a57230c604e9fbce583d7613e6bffd67596ad121a8707eec46944957033686a155f644d5c5863b48f61bdbf19a53eab6dad0a186b8c152e5f5d8cad4b0ef8aa4ea5008834c3cd342e5e0f167ad04592cd8bd279639398ef9e114dfaaab919e14e850989224ddd98576d79385d2210902e9f9b1f2d86cfa47ee244635465f71058421a0184be51dd10cc9d079e6f1604e7aa9b7cf7883c7d4ce12b06ebe16081e23f27a231d18432d7d1bb55c28ae21ffcf005f57528d15a88881bb3bbb7fe";
const SERVER_KEY: &str = "40f57088a482d4c7733384fe0d301fddca9080ad7d4f6fdf09a01006c3cb6d562e41639ae8fa21de3b5dba7585b275589bdb279863c562807b2b99083cd1429cdbe89e25bfbd7e3cad3173b2e3c5a0b174da6d5391e6a06e465f037a4006254839a56bf76da84b1c94e0ae208576156fe5c140a4ba4ffc9e38c3b07b88845fc6f7ddda93381fe0ca6084c4cd2d336e5451c464ccb6ec65e7d16e548a273e826284af2559b6264274215960fff47bdd63d3aff064d6137af769661c9d4fee47382603c88eaa0980581d07758461b777e4356dda5835198b51feea308d70f75450b71675c08c7d8302fd7539dd1ff2a11cb4258aa70d234436aa42b6a0615f3f915d55cc3b966b2716b36e4d1a06ce5e5d2ea3bee5a1270e8751da45b60b997b0ffdb0f9962fee4f03bee780ba0a845b1d9271421783ae6601a61ea2e342e4f2e8bc935a409ead19f221bd1b74e2964dd19fc845f60efc09338b60b6b256d8cac889cca306cc370a0b18c8b886e95da0af5235fef4393020d2b7f3056904759042";
const SESSION_KEY: &str = "5cbc219db052138ee1148c71cd4498963d682549ce91ca24f098468f06015beb6af245c2093f98c3651bca83ab8cab2b580bbf02184fefdf26142f73df95ac50";
const CLIENT_PROOF: &str = "5f7c14ab57ed0e94fd1d78c6b4dd09ed7e340b7e05d419a9fd760f6b35e523d1310777a1ae1d2826f596f3a85116cc457c7c964d4f44ded5559da818c88b617f";
const SERVER_PROOF: &str = "2fa0e81f5cb73b88fa0964270f321dd641f2227a5d805c40f1bfe96aaf6a19ffce8e23287965a39eab9d5a02215f89e128177ed2c4f103e655a045531bcbf7ad";

fn client(password: &[u8]) -> SrpClient {
    SrpClient::new(b"alice", password, &hex(CLIENT_SECRET).try_into().unwrap(), &hex(SALT), &hex(SERVER_KEY)).unwrap()
}

#[test]
fn both_sides_match_the_homekit_vectors() {
    let client = client(b"password123");
    assert_eq!(client.public_key.to_vec(), hex(CLIENT_KEY));
    assert_eq!(client.proof.to_vec(), hex(CLIENT_PROOF));
    assert_eq!(client.finish(&hex(SERVER_PROOF)).unwrap().to_vec(), hex(SESSION_KEY));

    let server = SrpServer::new(b"alice", b"password123", &hex(SALT), &hex(SERVER_SECRET));
    assert_eq!(server.public_key.to_vec(), hex(SERVER_KEY));
    let (proof, key) = server.finish(&hex(CLIENT_KEY), &hex(CLIENT_PROOF)).unwrap();
    assert_eq!((proof.to_vec(), key.to_vec()), (hex(SERVER_PROOF), hex(SESSION_KEY)));
}

#[test]
fn a_wrong_code_is_seen_by_both_sides() {
    let wrong = client(b"password124");
    let server = SrpServer::new(b"alice", b"password123", &hex(SALT), &hex(SERVER_SECRET));
    assert!(server.finish(&wrong.public_key, &wrong.proof).is_none());
    assert!(wrong.finish(&hex(SERVER_PROOF)).is_none());
    assert!(client(b"password123").finish(&[]).is_none());
}

#[test]
fn refuses_keys_outside_the_group() {
    let new = |key: &[u8]| SrpClient::new(b"alice", b"x", &[1; 32], &[2; 16], key);
    let beyond = [0xFF; BYTES];
    for key in [&[][..], &[0; BYTES], &prime_bytes(), &beyond, &[1; BYTES + 1]] {
        assert!(new(key).is_none());
    }
    assert!(new(&[2]).is_some());
}
