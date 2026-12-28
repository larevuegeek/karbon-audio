use super::*;

fn service(txt: &[(&str, &str)]) -> MdnsService {
    MdnsService { instance: "Salon".into(), port: 7000, ip: Some(Ipv4Addr::LOCALHOST), txt: txt.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect() }
}

/// Champs annoncés par une Apple TV 4K sous tvOS 27.
#[test]
fn an_apple_tv_asks_for_a_code() {
    let device = Airplay2Device::from_service(&service(&[("deviceid", "00:11:22:aa:bb:cc"), ("features", "0x4A7FDFD5,0x3C177FDE"), ("flags", "0x644"), ("model", "AppleTV14,1"), ("srcvers", "1005.13.2")])).unwrap();
    assert_eq!(device.id, "airplay:001122AABBCC@Salon");
    assert_eq!((device.features, device.flags), (0x3C17_7FDE_4A7F_DFD5, 0x644));
    assert_eq!(device.access(), Airplay2Access::Code);
    assert!(device.supports_ptp());
    let seen = device.as_device();
    assert_eq!((seen.id, seen.port, seen.encryption), (device.id, 7000, AirplayEncryption::None));
    assert_eq!(seen.display, AirplayDisplay { text: true, artwork: true, progress: true });
}

#[test]
fn a_speaker_is_open_unless_it_has_a_password() {
    let features = ("features", "0x445F8A00,0x1C340");
    assert_eq!(Airplay2Device::from_service(&service(&[features, ("flags", "0x4")])).unwrap().access(), Airplay2Access::Open);
    assert_eq!(Airplay2Device::from_service(&service(&[features])).unwrap().access(), Airplay2Access::Open);
    assert_eq!(Airplay2Device::from_service(&service(&[features, ("flags", "0x84")])).unwrap().access(), Airplay2Access::Password);
    assert_eq!(Airplay2Device::from_service(&service(&[features, ("pw", "true")])).unwrap().access(), Airplay2Access::Password);
}

/// Un appareil resté à AirPlay 1 peut annoncer `_airplay._tcp` sans l'association d'AirPlay 2.
#[test]
fn older_or_silent_devices_are_left_aside() {
    assert_eq!(Airplay2Device::from_service(&service(&[("features", "0x444F8A00")])), Err("AirPlay 1 seulement"));
    assert_eq!(Airplay2Device::from_service(&service(&[("features", "0x1,0x14000")])), Err("pas de son"));
    for features in ["", "0x", "0x1,0x2,0x3", "0x1,0x1FFFFFFFF", "-5"] {
        assert!(Airplay2Device::from_service(&service(&[("features", features)])).is_err(), "{features}");
    }
    assert!(Airplay2Device::from_service(&service(&[])).is_err());
}
