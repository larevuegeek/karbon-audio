use super::super::airplay2_credentials::AirplayCredentials;
use super::super::airplay2_endpoint::AirplayEndpoint;
use super::super::airplay2_fake_receiver::{Behaviour, CODE, FakeReceiver};
use super::super::airplay2_pairing::AirplayPairing;
use super::*;
use crate::decoder::SampleFormat;
use crate::output::airplay::airplay_output::AirplayTarget;
use crate::output::airplay::airplay_session::NowPlaying;
use crate::output::airplay::airplay_session::tests::{FakeDevice, ramp, spec, wait_for, write_int};
use crate::output::{AudioOutput, OutputOptions};

fn options(credentials: Option<AirplayCredentials>) -> AirplayOptions {
    AirplayOptions { airplay2: true, credentials, sender_name: "Essai".into() }
}

fn target(fake: &FakeReceiver, credentials: Option<AirplayCredentials>) -> AirplayTarget {
    AirplayTarget::with_options(&fake.device.clone().into(), &options(credentials))
}

fn open_output(target: &AirplayTarget) -> io::Result<Box<dyn AudioOutput>> {
    target.open(spec(2, SampleFormat::Int { bits: 16 }), &OutputOptions::default())
}

/// Échantillons entrelacés attendus pour `planes`.
fn interleaved(planes: &[Vec<i32>]) -> Vec<i16> {
    planes[0].iter().zip(&planes[1]).flat_map(|(left, right)| [*left as i16, *right as i16]).collect()
}

#[test]
fn the_teardown_body_is_an_empty_dictionary() {
    assert_eq!(Plist::from_bytes(Airplay2Link::TEARDOWN_BODY.1), Some(dict([])));
}

#[test]
fn streams_exactly_what_was_written_without_a_code() {
    let fake = FakeReceiver::start(Behaviour::default());
    let target = target(&fake, None);
    let mut output = open_output(&target).unwrap();
    assert!(target.is_airplay2() && output.format().bit_perfect);
    assert!(output.format().note.as_deref().unwrap().starts_with("AirPlay 2 — "));
    let frames = FRAMES_PER_PACKET * 20 + 100;
    let planes = ramp(frames);
    write_int(output.as_mut(), &planes);
    output.drain().unwrap();
    assert_eq!(output.played_frames().unwrap(), frames as u64);
    drop(output);
    target.close();

    let methods = fake.methods();
    assert_eq!(methods[..7], ["GET /info", "POST /pair-setup", "POST /pair-setup", "SETUP", "RECORD", "SETUP", "SET_PARAMETER"]);
    assert!(methods.iter().any(|method| method == "POST /feedback"));
    assert_eq!(methods.last().unwrap(), "TEARDOWN");
    let requests = fake.seen.requests.lock().unwrap();
    assert!(requests[3..].iter().all(|request| request.encrypted));
    assert_eq!(requests[6].body, b"volume: -15.000000\r\n", "volume de l'appareil laissé tel quel");
    assert_eq!(requests.last().unwrap().body, Airplay2Link::TEARDOWN_BODY.1);
    drop(requests);

    assert_eq!(*fake.seen.garbled.lock().unwrap(), 0);
    let packets = fake.seen.packets.lock().unwrap();
    assert!(packets[0].marker);
    for pair in packets.windows(2) {
        assert_eq!(pair[1].sequence, pair[0].sequence.wrapping_add(1));
        assert_eq!(pair[1].timestamp, pair[0].timestamp.wrapping_add(FRAMES_PER_PACKET as u32));
    }
    let received: Vec<i16> = packets.iter().flat_map(|packet| packet.samples.iter().copied()).collect();
    let expected = interleaved(&planes);
    assert_eq!(received[..expected.len()], expected[..]);
    assert!(received[expected.len()..].iter().all(|&sample| sample == 0));
    assert!(*fake.seen.syncs.lock().unwrap() >= 2);
    assert!(fake.seen.event_answer.lock().unwrap().starts_with("RTSP/1.0 200 OK\r\nCSeq: 12\r\n"));

    let report = target.airplay2_report().unwrap();
    assert_eq!((report.step, report.error, report.clock_requests, report.packets_resent), (Airplay2Step::Sound, None, 1, 0));
    assert_eq!(report.packets_sent as usize, packets.len());
}

#[test]
fn a_code_is_asked_once_then_the_keys_are_enough() {
    let fake = FakeReceiver::start(Behaviour { access: Airplay2Access::Code, ..Behaviour::default() });
    // Sans clé : dit tout de suite, sans rien faire afficher par l'appareil.
    let unpaired = target(&fake, None);
    assert!(open_output(&unpaired).is_err());
    assert_eq!(unpaired.failure(), Some(AirplayFailure::PairingRequired));
    assert_eq!(unpaired.airplay2_report().unwrap().step, Airplay2Step::Pairing);
    assert_eq!(fake.methods(), ["GET /info"]);

    let wrong = AirplayPairing::start(&fake.device).unwrap().finish("0428", "Essai").unwrap_err();
    assert_eq!(AirplayFailure::of_opening(&wrong), AirplayFailure::WrongCode);
    assert!(fake.seen.paired.lock().unwrap().is_empty());
    let credentials = AirplayPairing::start(&fake.device).unwrap().finish(&format!(" {CODE}\r\n"), "Essai").unwrap();
    assert_eq!(*fake.seen.sender_name.lock().unwrap(), b"\xE1\x44name\x45Essai");

    // L'application garde les clés sous forme de texte.
    let kept = AirplayCredentials::import(&credentials.export()).unwrap();
    let paired = target(&fake, Some(kept.clone()));
    let mut output = open_output(&paired).unwrap();
    let planes = ramp(FRAMES_PER_PACKET * 4);
    write_int(output.as_mut(), &planes);
    assert!(wait_for(Duration::from_secs(3), || fake.packet_count() >= 4));
    let received: Vec<i16> = fake.seen.packets.lock().unwrap()[..4].iter().flat_map(|packet| packet.samples.clone()).collect();
    assert_eq!(received, interleaved(&planes));
    let log = paired.airplay2_report().unwrap().log.join("\n");
    assert!(!log.contains(CODE) && !log.contains(&fake.device.name), "{log}");
    drop(output);
    paired.close();

    // Association supprimée sur l'appareil.
    fake.seen.paired.lock().unwrap().clear();
    let forgotten = target(&fake, Some(kept));
    assert!(open_output(&forgotten).is_err());
    assert_eq!(forgotten.failure(), Some(AirplayFailure::PairingRequired));
}

#[test]
fn another_device_at_the_same_address_is_noticed() {
    let fake = FakeReceiver::start(Behaviour { access: Airplay2Access::Code, ..Behaviour::default() });
    let mut credentials = AirplayPairing::start(&fake.device).unwrap().finish(CODE, "Essai").unwrap();
    credentials.device_key[0] ^= 1;
    let target = target(&fake, Some(credentials));
    assert!(open_output(&target).is_err());
    assert_eq!(target.failure(), Some(AirplayFailure::PairingRequired));
    assert_eq!(fake.count("POST /pair-verify"), 1, "notre identité n'est pas donnée");
}

#[test]
fn a_refused_code_free_pairing_asks_for_a_code() {
    let fake = FakeReceiver::start(Behaviour { refuses_transient: true, ..Behaviour::default() });
    let target = target(&fake, None);
    assert!(open_output(&target).is_err());
    assert_eq!(target.failure(), Some(AirplayFailure::PairingRequired));
}

#[test]
fn a_password_is_reported() {
    let fake = FakeReceiver::start(Behaviour { access: Airplay2Access::Password, ..Behaviour::default() });
    let target = target(&fake, None);
    assert!(open_output(&target).is_err());
    assert_eq!(target.failure(), Some(AirplayFailure::PasswordRequired));
}

#[test]
fn a_ptp_only_device_falls_back_to_airplay_1() {
    let fake = FakeReceiver::start(Behaviour { ptp_only: true, ..Behaviour::default() });
    let alone = target(&fake, None);
    assert!(open_output(&alone).is_err());
    assert_eq!(alone.failure(), Some(AirplayFailure::ClockRefused));
    assert_eq!(alone.airplay2_report().unwrap().step, Airplay2Step::Clock);

    let first = FakeDevice::start(false);
    let mut endpoint = AirplayEndpoint::from(first.device.clone());
    endpoint.airplay2 = Some(fake.device.clone());
    let both = AirplayTarget::with_options(&endpoint, &options(None));
    assert_eq!(both.device().id, first.device.id);
    let mut output = open_output(&both).unwrap();
    assert!(!both.is_airplay2());
    assert_eq!(both.failure(), None);
    write_int(output.as_mut(), &ramp(FRAMES_PER_PACKET * 2));
    assert!(wait_for(Duration::from_secs(3), || first.packet_count() >= 2));
    drop(output);
    both.close();
}

#[test]
fn airplay_1_is_used_unless_airplay_2_is_allowed() {
    let fake = FakeReceiver::start(Behaviour::default());
    let first = FakeDevice::start(false);
    let mut endpoint = AirplayEndpoint::from(first.device.clone());
    endpoint.airplay2 = Some(fake.device.clone());
    let target = AirplayTarget::with_options(&endpoint, &AirplayOptions::default());
    assert_eq!(target.device(), &first.device);
    drop(open_output(&target).unwrap());
    target.close();
    let only_second = AirplayTarget::with_options(&fake.device.clone().into(), &AirplayOptions::default());
    assert_eq!(open_output(&only_second).err().unwrap().kind(), io::ErrorKind::Unsupported);
    assert!(fake.methods().is_empty(), "AirPlay 2 jamais contacté");
}

#[test]
fn a_lost_packet_is_sent_again() {
    let fake = FakeReceiver::start(Behaviour { loses: Some(3), ..Behaviour::default() });
    let target = target(&fake, None);
    let mut output = open_output(&target).unwrap();
    let planes = ramp(FRAMES_PER_PACKET * 8);
    write_int(output.as_mut(), &planes);
    assert!(wait_for(Duration::from_secs(3), || fake.packet_count() >= 8 && fake.seen.packets.lock().unwrap().iter().any(|packet| packet.resent)));
    let mut packets = fake.seen.packets.lock().unwrap().clone();
    let first = packets[0].timestamp;
    packets.sort_by_key(|packet| packet.timestamp.wrapping_sub(first));
    let received: Vec<i16> = packets.iter().take(8).flat_map(|packet| packet.samples.clone()).collect();
    assert_eq!(received, interleaved(&planes));
    assert_eq!(target.airplay2_report().unwrap().packets_resent, 1);
    drop(output);
    target.close();
}

#[test]
fn pause_volume_and_titles_go_through_the_encrypted_channel() {
    let fake = FakeReceiver::start(Behaviour::default());
    let mut device = fake.device.clone();
    device.features |= 1 << 15 | 1 << 16 | 1 << 17;
    let target = AirplayTarget::with_options(&device.into(), &options(None));
    let mut output = open_output(&target).unwrap();
    assert_eq!(target.volume(), Some(0.5));
    write_int(output.as_mut(), &ramp(FRAMES_PER_PACKET * 8));
    assert!(wait_for(Duration::from_secs(3), || fake.packet_count() >= 4));
    output.pause().unwrap();
    assert!(wait_for(Duration::from_secs(3), || fake.count("FLUSH") == 1));
    assert!(target.set_volume(1.0));
    // Pochette plus grande qu'un bloc chiffré.
    let artwork: Vec<u8> = (0..50_000u32).map(|value| (value * 31) as u8).collect();
    target.set_now_playing(NowPlaying { title: "Titre".into(), artwork_jpeg: Some(artwork.clone()), duration_seconds: Some(10.0), ..NowPlaying::default() }, 0.0);
    assert!(wait_for(Duration::from_secs(3), || fake.count("SET_PARAMETER") == 5));
    let requests = fake.seen.requests.lock().unwrap();
    assert!(requests.iter().any(|request| request.body == b"volume: 0.000000\r\n" || request.body == b"volume: -0.000000\r\n"));
    assert!(requests.iter().any(|request| request.header("Content-Type") == Some("image/jpeg") && request.body == artwork));
    drop(requests);
    drop(output);
    target.close();
}

#[test]
fn an_absent_device_is_unreachable() {
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let target = AirplayTarget::with_options(&Airplay2Device::at("", std::net::Ipv4Addr::LOCALHOST, port).into(), &options(None));
    assert!(open_output(&target).is_err());
    assert_eq!(target.failure(), Some(AirplayFailure::Unreachable));
    assert_eq!(target.airplay2_report().unwrap().step, Airplay2Step::Connection);
}

#[test]
fn the_invented_address_is_local_and_stable() {
    let credentials = AirplayCredentials { sender_id: "A".into(), sender_key: [0; 32], device_id: vec![1], device_key: [0; 32] };
    let address = sender_address(Some(&credentials));
    assert_eq!(address, sender_address(Some(&credentials)));
    assert_eq!(address.len(), 17);
    assert_eq!(u8::from_str_radix(&address[..2], 16).unwrap() & 3, 2);
    assert_ne!(sender_address(None), sender_address(None));
}

#[test]
fn a_blocked_clock_is_named_without_a_long_wait() {
    let fake = FakeReceiver::start(Behaviour { clock_blocked: true, ..Behaviour::default() });
    let target = target(&fake, None);
    let started = std::time::Instant::now();
    assert!(open_output(&target).is_err());
    assert!(started.elapsed() < Duration::from_secs(14), "{:?}", started.elapsed());
    assert_eq!(target.failure(), Some(AirplayFailure::ClockRefused));
    let report = target.airplay2_report().unwrap();
    assert_eq!((report.step, report.clock_requests), (Airplay2Step::Clock, 0));
    assert!(report.error.unwrap().contains("pare-feu"));
}
