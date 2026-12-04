use super::*;

/// Réponse typique : PTR, puis SRV/TXT/A en section additionnelle, noms compressés.
fn response() -> Vec<u8> {
    let mut packet = vec![0, 0, 0x84, 0, 0, 0, 0, 1, 0, 0, 0, 3];
    let service_at = packet.len();
    write_name(&mut packet, "_raop._tcp.local");
    packet.extend_from_slice(&[0, 12, 0, 1, 0, 0, 0x11, 0x94]);
    let instance = {
        let mut data = vec![10];
        data.extend_from_slice(b"0011@Salon");
        data.extend_from_slice(&[0xC0, service_at as u8]);
        data
    };
    packet.extend_from_slice(&(instance.len() as u16).to_be_bytes());
    let instance_at = packet.len();
    packet.extend_from_slice(&instance);
    // SRV : port 7000, hôte onkyo.local
    packet.extend_from_slice(&[0xC0, instance_at as u8, 0, 33, 0x80, 1, 0, 0, 0, 120]);
    let mut srv = vec![0, 0, 0, 0, 0x1B, 0x58];
    let host_at = packet.len() + 2 + srv.len();
    srv.push(5);
    srv.extend_from_slice(b"onkyo");
    srv.push(5);
    srv.extend_from_slice(b"local");
    srv.push(0);
    packet.extend_from_slice(&(srv.len() as u16).to_be_bytes());
    packet.extend_from_slice(&srv);
    // TXT
    packet.extend_from_slice(&[0xC0, instance_at as u8, 0, 16, 0x80, 1, 0, 0, 0, 120]);
    let mut txt = Vec::new();
    for entry in ["et=0,3,5", "cn=0,1", "am=TX-RZ900", "flag"] {
        txt.push(entry.len() as u8);
        txt.extend_from_slice(entry.as_bytes());
    }
    packet.extend_from_slice(&(txt.len() as u16).to_be_bytes());
    packet.extend_from_slice(&txt);
    // A
    packet.extend_from_slice(&[0xC0, host_at as u8, 0, 1, 0x80, 1, 0, 0, 0, 120, 0, 4, 192, 168, 1, 30]);
    packet
}

#[test]
fn reads_a_compressed_answer() {
    let mut records = Records::default();
    records.read_packet(&response(), Ipv4Addr::new(192, 168, 1, 99));
    let found = records.services("_raop._tcp.local");
    assert_eq!(found.len(), 1);
    let service = &found[0];
    assert_eq!(service.instance, "0011@Salon");
    assert_eq!(service.port, 7000);
    assert_eq!(service.ip, Some(Ipv4Addr::new(192, 168, 1, 30)));
    assert_eq!(service.txt("et"), Some("0,3,5"));
    assert_eq!(service.txt("AM"), Some("TX-RZ900"));
    assert_eq!(service.txt("flag"), Some(""));
}

#[test]
fn falls_back_to_the_sender_address() {
    let mut packet = response();
    // Sans l'enregistrement A (16 derniers octets).
    packet.truncate(packet.len() - 16);
    packet[11] = 2;
    let mut records = Records::default();
    records.read_packet(&packet, Ipv4Addr::new(192, 168, 1, 99));
    assert_eq!(records.services("_raop._tcp.local")[0].ip, Some(Ipv4Addr::new(192, 168, 1, 99)));
}

#[test]
fn rejects_pointer_loops_and_queries() {
    assert!(read_name(&[0xC0, 0], 0).is_none());
    let mut records = Records::default();
    records.read_packet(&build_query("_raop._tcp.local"), Ipv4Addr::LOCALHOST);
    assert!(records.services("_raop._tcp.local").is_empty());
}

#[test]
fn multicast_socket_binds_to_an_interface() {
    // Bouclage : le réglage de la carte multicast passe par l'appel système.
    multicast_socket(Ipv4Addr::LOCALHOST).unwrap();
    multicast_socket(Ipv4Addr::UNSPECIFIED).unwrap();
}
