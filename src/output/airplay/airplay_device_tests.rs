use super::*;

fn service(txt: &[(&str, &str)]) -> MdnsService {
    MdnsService {
        instance: "0011223344@Onkyo TX-RZ900".into(),
        port: 7000,
        ip: Some(Ipv4Addr::new(192, 168, 1, 30)),
        txt: txt.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect(),
    }
}

#[test]
fn keeps_what_we_can_play() {
    let device = from_service(&service(&[("et", "0,3,5"), ("cn", "0,1,2,3"), ("tp", "UDP"), ("am", "TX-RZ900")])).unwrap();
    assert_eq!(device.name, "Onkyo TX-RZ900");
    assert_eq!(device.id, "airplay:0011223344@Onkyo TX-RZ900");
    assert_eq!(device.encryption, AirplayEncryption::None);
    assert_eq!(device.model, "TX-RZ900");
    assert_eq!(device.display, AirplayDisplay { text: true, artwork: false, progress: false });
    let onkyo = from_service(&service(&[("md", "0,1,2")])).unwrap();
    assert_eq!(onkyo.display, AirplayDisplay { text: true, artwork: true, progress: true });
    // AirPort Express d'origine : RSA seulement.
    assert_eq!(from_service(&service(&[("et", "1"), ("cn", "0,1")])).unwrap().encryption, AirplayEncryption::Rsa);
}

#[test]
fn rejects_what_we_cannot_play() {
    assert!(from_service(&service(&[("pw", "true")])).is_err());
    assert!(from_service(&service(&[("et", "3,5")])).is_err());
    assert!(from_service(&service(&[("cn", "2,3")])).is_err());
    assert!(from_service(&service(&[("tp", "TCP")])).is_err());
}

/// Recherche réelle sur le réseau local :
/// `cargo test --lib airplay_devices_here -- --ignored --nocapture`.
#[test]
#[ignore = "réseau local"]
fn airplay_devices_here() {
    println!("{:#?}", discover_airplay_devices(Duration::from_secs(3)).unwrap());
}
