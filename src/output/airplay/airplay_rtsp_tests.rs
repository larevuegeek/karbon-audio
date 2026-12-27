use super::*;
use std::net::TcpListener;
use std::time::Instant;

#[test]
fn reads_status_and_transport() {
    assert_eq!(parse_status("RTSP/1.0 200 OK\r\n"), Some(200));
    assert_eq!(parse_status("HTTP/1.1 200 OK"), None);
    let transport = "RTP/AVP/UDP;unicast;mode=record;server_port=6000;control_port=6001;timing_port=6002";
    assert_eq!(transport_param(transport, "server_port"), Some(6000));
    assert_eq!(transport_param(transport, "timing_port"), Some(6002));
    assert_eq!(transport_param(transport, "port"), None);
}

/// Faux appareil : lit les requêtes une à une, répond après `delay` à la première.
fn slow_device(delay: Duration) -> (SocketAddr, JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut out = stream;
        let mut methods = Vec::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            let method = line.split_whitespace().next().unwrap_or("").to_string();
            let mut length = 0;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header.trim().is_empty() {
                    break;
                }
                if let Some(value) = header.strip_prefix("Content-Length: ") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0u8; length];
            reader.read_exact(&mut body).unwrap();
            if methods.is_empty() {
                std::thread::sleep(delay);
            }
            methods.push(method);
            if out.write_all(b"RTSP/1.0 200 OK\r\nContent-Length: 0\r\n\r\n").is_err() {
                break;
            }
        }
        methods
    });
    (address, server)
}

#[test]
fn a_slow_device_never_blocks_the_sender() {
    let (address, server) = slow_device(Duration::from_millis(1500));
    let worker = RtspWorker::spawn(Rtsp::connect(address).unwrap()).unwrap();
    let started = Instant::now();
    // Pochette, puis deux progressions : la plus ancienne en attente est sautée.
    worker.send("SET_PARAMETER", "image/jpeg", Vec::new(), Some(("image/jpeg", &[1, 2, 3])), false);
    std::thread::sleep(Duration::from_millis(50));
    worker.send("SET_PARAMETER", "text/parameters", Vec::new(), Some(("text/parameters", b"a")), false);
    worker.send("SET_PARAMETER", "text/parameters", Vec::new(), Some(("text/parameters", b"b")), false);
    assert!(started.elapsed() < Duration::from_millis(200), "l'envoi a attendu l'appareil");
    // FLUSH attend sa réponse, derrière la pochette lente.
    worker.call("FLUSH", Vec::new(), None, Duration::from_secs(5)).unwrap();
    assert!(started.elapsed() >= Duration::from_millis(1400));
    drop(worker);
    assert_eq!(server.join().unwrap(), ["SET_PARAMETER", "SET_PARAMETER", "FLUSH"]);
}

#[test]
fn a_lost_connection_is_reported_once() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || drop(listener.accept().unwrap()));
    let worker = RtspWorker::spawn(Rtsp::connect(address).unwrap()).unwrap();
    server.join().unwrap();
    worker.send("OPTIONS", "keepalive", Vec::new(), None, true);
    let started = Instant::now();
    while worker.error.lock().unwrap().is_none() && started.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(worker.error().is_some());
    assert!(worker.error().is_none(), "signalé une seule fois");
}

#[test]
fn talks_to_a_fake_device() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buffer = [0u8; 2048];
        let count = stream.read(&mut buffer).unwrap();
        let request = String::from_utf8_lossy(&buffer[..count]).to_string();
        stream.write_all(b"RTSP/1.0 200 OK\r\nCSeq: 1\r\nSession: 1A2B\r\nContent-Length: 2\r\n\r\nok").unwrap();
        request
    });
    let mut rtsp = Rtsp::connect(address).unwrap();
    let response = rtsp.request("OPTIONS", Some("*"), &[], None).unwrap();
    assert_eq!(response.header("session"), Some("1A2B"));
    assert_eq!(response.body, b"ok");
    let request = server.join().unwrap();
    assert!(request.starts_with("OPTIONS * RTSP/1.0\r\nCSeq: 1\r\n"));
    assert!(request.contains("DACP-ID: "));
}
