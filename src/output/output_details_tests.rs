use super::*;
use std::collections::HashMap;

fn props(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect();
    move |key| map.get(key).cloned()
}

#[test]
fn windows_bus_follows_the_form_factor_then_the_parent_enumerator() {
    assert_eq!(windows_bus(Some("HDAUDIO"), Some(9)), Some(DeviceBus::Hdmi));
    assert_eq!(windows_bus(Some("USB"), Some(1)), Some(DeviceBus::Usb));
    assert_eq!(windows_bus(Some("BTHENUM"), Some(3)), Some(DeviceBus::Bluetooth));
    assert_eq!(windows_bus(Some("BTHLEDevice"), None), Some(DeviceBus::Bluetooth));
    assert_eq!(windows_bus(Some("HDAUDIO"), Some(1)), Some(DeviceBus::Internal));
    assert_eq!(windows_bus(Some("ROOT"), Some(1)), Some(DeviceBus::Virtual));
    assert_eq!(windows_bus(None, Some(0)), Some(DeviceBus::Network));
    assert_eq!(windows_bus(Some("SOMETHING"), Some(1)), None);
    assert_eq!(windows_bus(None, None), None);
}

#[test]
fn coreaudio_bus_reads_the_transport_type() {
    let code = |text: &[u8; 4]| u32::from_be_bytes(*text);
    assert_eq!(coreaudio_bus(code(b"usb ")), Some(DeviceBus::Usb));
    assert_eq!(coreaudio_bus(code(b"bltn")), Some(DeviceBus::Internal));
    assert_eq!(coreaudio_bus(code(b"blue")), Some(DeviceBus::Bluetooth));
    assert_eq!(coreaudio_bus(code(b"dprt")), Some(DeviceBus::DisplayPort));
    assert_eq!(coreaudio_bus(code(b"airp")), Some(DeviceBus::Network));
    assert_eq!(coreaudio_bus(code(b"grup")), Some(DeviceBus::Virtual));
    assert_eq!(coreaudio_bus(code(b"????")), None);
}

#[test]
fn sound_server_bus_of_pulseaudio_and_pipewire_sinks() {
    let usb = props(&[("device.bus", "usb"), ("device.api", "alsa")]);
    assert_eq!(sound_server_bus("alsa_output.usb-Fosi_Audio_K7-00.analog-stereo", usb), Some(DeviceBus::Usb));
    let hdmi = props(&[("device.bus", "pci"), ("device.profile.name", "hdmi-stereo")]);
    assert_eq!(sound_server_bus("alsa_output.pci-0000_01_00.1.hdmi-stereo", hdmi), Some(DeviceBus::Hdmi));
    let analog = props(&[("device.bus", "pci")]);
    assert_eq!(sound_server_bus("alsa_output.pci-0000_00_1f.3.analog-stereo", analog), Some(DeviceBus::Internal));
    let headset = props(&[("device.api", "bluez5"), ("api.bluez5.address", "00:11:22:33:44:55")]);
    assert_eq!(sound_server_bus("bluez_output.00_11_22_33_44_55.1", headset), Some(DeviceBus::Bluetooth));
    // Sans device.bus, le nom du sink suffit.
    assert_eq!(sound_server_bus("alsa_output.usb-Topping_E30-00.analog-stereo", props(&[])), Some(DeviceBus::Usb));
    assert_eq!(sound_server_bus("raop_sink.Salon", props(&[])), Some(DeviceBus::Network));
    assert_eq!(sound_server_bus("effects", props(&[("device.class", "filter")])), Some(DeviceBus::Virtual));
    assert_eq!(sound_server_bus("mystery", props(&[])), None);
}

#[test]
fn sound_server_card_reads_both_naming_schemes() {
    assert_eq!(sound_server_card(props(&[("alsa.card", "2"), ("alsa.device", "0")])), Some((2, 0)));
    assert_eq!(sound_server_card(props(&[("api.alsa.pcm.card", "1"), ("api.alsa.pcm.device", "3")])), Some((1, 3)));
    assert_eq!(sound_server_card(props(&[("alsa.card", "4")])), Some((4, 0)));
    assert_eq!(sound_server_card(props(&[("device.api", "bluez5")])), None);
}

#[test]
fn hw_card_accepts_numbers_and_identifiers() {
    assert_eq!(hw_card("hw:1,0"), Some("1"));
    assert_eq!(hw_card("hw:CARD=K7,DEV=0"), Some("K7"));
    assert_eq!(hw_card("hw:PCH"), Some("PCH"));
    assert_eq!(hw_card("plughw:1,0"), None);
    assert_eq!(hw_card("hw:"), None);
}

const STREAM0: &str = "Fosi Audio K7 at usb-0000:00:14.0-2, high speed : USB Audio

Playback:
  Status: Stop
  Interface 1
    Altset 1
    Format: S16_LE
    Channels: 2
    Endpoint: 0x01 (1 OUT) (ASYNC)
    Rates: 44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000
  Interface 1
    Altset 2
    Format: S32_LE
    Channels: 2
    Rates: 44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000, 705600, 768000

Capture:
  Interface 2
    Altset 1
    Format: S24_3LE
    Channels: 8
    Rates: 8000 - 48000 (continuous)
";

#[test]
fn usb_stream_reads_only_the_playback_section() {
    let stream = parse_usb_stream(STREAM0).unwrap();
    assert_eq!(stream.rates, PROBE_RATES.to_vec());
    assert_eq!(stream.bits, [16, 32]);
    assert!(!stream.float);
    assert_eq!(stream.channels, 2);
    let capabilities = stream.capabilities();
    assert_eq!(capabilities.exclusive_bits, [16, 32]);
    assert_eq!(capabilities.dop_rates, DSD_RATES.to_vec());
}

#[test]
fn usb_stream_with_a_continuous_range_and_no_dop() {
    let stream0 = "Playback:\n    Format: S16_LE\n    Channels: 6\n    Rates: 32000 - 96000 (continuous)\n";
    let stream = parse_usb_stream(stream0).unwrap();
    assert_eq!(stream.rates, [44_100, 48_000, 88_200, 96_000]);
    assert_eq!(stream.channels, 6);
    assert!(stream.capabilities().dop_rates.is_empty());
    assert_eq!(parse_usb_stream("Capture:\n    Format: S16_LE\n"), None);
}
