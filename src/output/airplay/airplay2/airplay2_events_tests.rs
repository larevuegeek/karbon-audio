use super::*;
use crate::output::airplay::airplay2::airplay2_channel::SharedSecret;
use crate::output::airplay::airplay2::airplay2_plist::dict;

fn command(sequence: u32, body: &[u8]) -> Vec<u8> {
    [format!("POST /command RTSP/1.0\r\nCSeq: {sequence}\r\nContent-Length: {}\r\n\r\n", body.len()).as_bytes(), body].concat()
}

#[test]
fn events_are_taken_whole_and_in_order() {
    let body = dict([("type", "updateMRSupportedCommands".into())]).to_bytes();
    let whole = [command(3, &body), command(4, &[])].concat();
    let cut = command(3, &body).len() - 1;
    let mut clear = whole[..cut].to_vec();
    assert_eq!(take_event(&mut clear).unwrap(), None);
    clear.extend_from_slice(&whole[cut..]);
    assert_eq!(take_event(&mut clear).unwrap(), Some(Event { sequence: 3, summary: "POST /command RTSP/1.0 (type)".into() }));
    assert_eq!(take_event(&mut clear).unwrap().unwrap().sequence, 4);
    assert!(clear.is_empty());
}

#[test]
fn oversized_or_unreadable_events_are_refused() {
    for head in ["POST / RTSP/1.0\r\nContent-Length: 99999999999\r\n\r\n", "POST / RTSP/1.0\r\nContent-Length: -1\r\n\r\n", "POST / RTSP/1.0\r\nContent-Length: 99999999999999999999999\r\n\r\n"] {
        assert!(take_event(&mut head.as_bytes().to_vec()).is_err());
    }
    assert!(take_event(&mut vec![b'a'; MAX_HEAD + 1]).is_err());
}

#[test]
fn closing_never_waits_for_a_silent_device() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let channel = EventChannel::open(listener.local_addr().unwrap(), SharedSecret::new(&[7; 32]).events(), Journal::default()).unwrap();
    let (device, _) = listener.accept().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let (done, closed) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        drop(channel);
        let _ = done.send(());
    });
    assert!(closed.recv_timeout(Duration::from_secs(3)).is_ok(), "fermeture bloquée");
    drop(device);
}
