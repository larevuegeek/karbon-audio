use super::*;
use crate::output::airplay::airplay_device::{AirplayDisplay, AirplayEncryption};

fn first(id: &str, name: &str) -> AirplayDevice {
    AirplayDevice { id: id.into(), name: name.into(), model: "un".into(), ip: Ipv4Addr::LOCALHOST, port: 5000, encryption: AirplayEncryption::None, display: AirplayDisplay::default() }
}

fn second(id: &str, name: &str) -> Airplay2Device {
    Airplay2Device { id: id.into(), ..Airplay2Device::at(name, Ipv4Addr::LOCALHOST, 7000) }
}

#[test]
fn airplay_2_is_off_unless_asked() {
    assert!(!AirplayOptions::default().airplay2);
}

#[test]
fn a_device_seen_twice_appears_once() {
    let found = merge(
        vec![first("airplay:0011223344FF@Salon", "Salon"), first("airplay:AABBCCDDEEFF@Bureau", "Bureau")],
        vec![second("airplay:0011223344FF@Salon renommé", "Salon renommé"), second("airplay:0011223344FF@Salon", "Salon"), second("airplay:010203040506@Cuisine", "cuisine")],
    );
    let seen: Vec<_> = found.iter().map(|endpoint| (endpoint.id.as_str(), endpoint.airplay1.is_some(), endpoint.airplay2.is_some())).collect();
    assert_eq!(seen, [("airplay:AABBCCDDEEFF@Bureau", true, false), ("airplay:010203040506@Cuisine", false, true), ("airplay:0011223344FF@Salon", true, true)]);
}

/// Sans adresse annoncée, deux appareils distincts ne sont pas confondus.
#[test]
fn unknown_addresses_are_never_merged() {
    let found = merge(vec![first("airplay:@Salon", "Salon")], vec![second("airplay:@Bureau", "Bureau")]);
    assert_eq!(found.len(), 2);
}
