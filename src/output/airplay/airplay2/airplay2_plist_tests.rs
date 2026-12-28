use super::*;
use crate::util::crypto::sha512::tests::hex;

/// Écrite par `plistlib` (Python) : une autre implémentation que la nôtre.
const REFERENCE: &str = "62706c6973743030da0102030405060708090a0b0c0d0e0f1011121319596576656e74506f72745d696e697469616c566f6c756d655b737461747573466c616773546e616d6553626967536e6567526f6e537261775773747265616d73546c6f6e6711c0ba23c03480000000000011064464005400e9006c00e9140000000000000000800000000000000513fffffffffffffffd094f1014000102030405060708090a0b0c0d0e0f10111213a114d21516171854747970655864617461506f727410601117705f102878787878787878787878787878787878787878787878787878787878787878787878787878787878081d273541464a4e51555d62656e717a8b9495acaeb3b8c1c3c60000000000000101000000000000001a000000000000000000000000000000f1";

#[test]
fn reads_what_another_implementation_wrote() {
    let plist = Plist::from_bytes(&hex(REFERENCE)).unwrap();
    assert_eq!(plist.get("eventPort").and_then(Plist::as_port), Some(49_338));
    assert_eq!(plist.get("initialVolume").and_then(Plist::as_real), Some(-20.5));
    assert_eq!(plist.get("statusFlags").and_then(Plist::as_int), Some(0x644));
    assert_eq!(plist.get("name"), Some(&Plist::from("Télé")));
    assert_eq!(plist.get("big"), Some(&Plist::Int((1 << 63) + 5)));
    assert_eq!(plist.get("neg").and_then(Plist::as_real), Some(-3.0));
    assert_eq!(plist.get("on"), Some(&Plist::Bool(true)));
    assert_eq!(plist.get("raw"), Some(&Plist::Data((0..20).collect())));
    assert_eq!(plist.get("long"), Some(&Plist::Text("x".repeat(40))));
    let streams = plist.get("streams").unwrap().as_array();
    assert_eq!(streams[0].get("dataPort").and_then(Plist::as_port), Some(6000));
    assert!(plist.keys().starts_with("eventPort, initialVolume"));
}

#[test]
fn reads_back_what_it_wrote() {
    let plist = dict([
        ("streams", Plist::Array(vec![dict([("shk", Plist::Data(vec![7; 32])), ("sr", Plist::Int(44_100)), ("isMedia", Plist::Bool(true))])])),
        ("name", "Écran du salon — été".into()),
        ("empty", dict([])),
        ("numbers", Plist::Array([0, 255, 256, 65_536, u64::from(u32::MAX) + 1].map(Plist::Int).to_vec())),
        ("real", Plist::Real(-144.0)),
        ("many", Plist::Array(vec![Plist::Bool(false); 300])),
    ]);
    assert_eq!(Plist::from_bytes(&plist.to_bytes()), Some(plist));
    assert_eq!(Plist::from_bytes(&dict([]).to_bytes()), Some(dict([])));
}

/// Rien de ce que l'appareil envoie ne doit faire paniquer la lecture.
#[test]
fn survives_damaged_lists() {
    let good = hex(REFERENCE);
    for length in 0..good.len() {
        let _ = Plist::from_bytes(&good[..length]);
    }
    for at in 0..good.len() {
        for value in [0x00, 0x7F, 0xFF, good[at] ^ 1, good[at] ^ 0xF0] {
            let mut damaged = good.clone();
            damaged[at] = value;
            let _ = Plist::from_bytes(&damaged);
        }
    }
}

/// Liste qui se contient elle-même, et liste qui double à chaque niveau.
#[test]
fn refuses_endless_lists() {
    let wrap = |objects: &[&[u8]]| {
        let mut out = MAGIC.to_vec();
        let mut offsets = Vec::new();
        for object in objects {
            offsets.push(out.len() as u8);
            out.extend_from_slice(object);
        }
        let table = out.len() as u64;
        out.extend_from_slice(&offsets);
        out.extend_from_slice(&[0, 0, 0, 0, 0, 0, 1, 1]);
        for number in [objects.len() as u64, 0, table] {
            out.extend_from_slice(&number.to_be_bytes());
        }
        out
    };
    assert_eq!(Plist::from_bytes(&wrap(&[&[0xA1, 0]])), None);
    let levels: Vec<Vec<u8>> = (1..=15u8).map(|next| [&[0xA8][..], &[next; 8]].concat()).chain([vec![0x08]]).collect();
    let levels: Vec<&[u8]> = levels.iter().map(Vec::as_slice).collect();
    assert_eq!(Plist::from_bytes(&wrap(&levels)), None);
    assert_eq!(Plist::from_bytes(&wrap(&[&[0xA1, 1], &[0x09]])), Some(Plist::Array(vec![Plist::Bool(true)])));
}
