//! Fiche détaillée d'une sortie : fabricant, adaptateur, liaison, canaux, accès direct.
//! Les correspondances propres à chaque système sont pures, testées partout.

use super::audio_output::OutputDevice;
use super::device_capabilities::{DSD_RATES, DeviceCapabilities, PROBE_RATES};
use super::audio_output::dop_pcm_rate;

/// Liaison entre l'ordinateur et la sortie.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize), serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum DeviceBus {
    /// Carte intégrée ou interne (PCI, carte mère).
    Internal,
    Usb,
    Hdmi,
    DisplayPort,
    Bluetooth,
    Thunderbolt,
    FireWire,
    /// AirPlay, flux réseau.
    Network,
    /// Sortie logicielle (agrégat, câble virtuel, sink nul).
    Virtual,
}

/// Une sortie de [`list_output_details`](super::list_output_details), avec ce que le
/// système en dit. Windows et macOS : les sorties de `list_output_devices`. Linux : les
/// sorties du serveur son (`sink:…`), puis les cartes en accès direct (`hw:…`).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct OutputDeviceDetails {
    /// Identifiant stable à repasser dans `OutputOptions::device_id`.
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub manufacturer: Option<String>,
    /// Matériel derrière la sortie : interface Windows, carte ALSA.
    pub adapter: Option<String>,
    pub bus: Option<DeviceBus>,
    /// Canaux de la sortie (au plus, quand le système le dit).
    pub max_channels: Option<u16>,
    /// Ce qui s'ouvre en exclusif ou en DoP : l'identifiant lui-même, ou sous Linux la
    /// carte `hw:` derrière une sortie du serveur son. `None` : pas d'accès direct.
    pub direct_id: Option<String>,
}

impl OutputDeviceDetails {
    pub(crate) fn new(id: String, name: String, is_default: bool) -> Self {
        Self { id, name, is_default, manufacturer: None, adapter: None, bus: None, max_channels: None, direct_id: None }
    }

    pub fn device(&self) -> OutputDevice {
        OutputDevice { id: self.id.clone(), name: self.name.clone(), is_default: self.is_default }
    }
}

/// Windows : énumérateur du nœud parent (« USB », « HDAUDIO », « BTHENUM »…) et
/// `PKEY_AudioEndpoint_FormFactor`.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) fn windows_bus(enumerator: Option<&str>, form_factor: Option<u32>) -> Option<DeviceBus> {
    match form_factor {
        Some(0) => return Some(DeviceBus::Network),        // RemoteNetworkDevice
        Some(9) => return Some(DeviceBus::Hdmi),           // DigitalAudioDisplayDevice
        _ => {}
    }
    let enumerator = enumerator?.to_ascii_uppercase();
    Some(match enumerator.as_str() {
        "USB" => DeviceBus::Usb,
        name if name.starts_with("BTH") => DeviceBus::Bluetooth,
        "HDAUDIO" | "PCI" | "INTELAUDIO" | "ACPI" | "SST" => DeviceBus::Internal,
        "SWD" | "ROOT" => DeviceBus::Virtual,
        _ => return None,
    })
}

/// macOS : `kAudioDevicePropertyTransportType`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn coreaudio_bus(transport: u32) -> Option<DeviceBus> {
    Some(match &transport.to_be_bytes() {
        b"bltn" | b"pci " => DeviceBus::Internal,
        b"usb " => DeviceBus::Usb,
        b"hdmi" => DeviceBus::Hdmi,
        b"dprt" => DeviceBus::DisplayPort,
        b"blue" | b"blea" => DeviceBus::Bluetooth,
        b"thun" => DeviceBus::Thunderbolt,
        b"1394" => DeviceBus::FireWire,
        b"airp" | b"eavb" => DeviceBus::Network,
        b"grup" | b"virt" => DeviceBus::Virtual,
        _ => return None,
    })
}

/// Linux : propriétés d'un sink PulseAudio ou PipeWire.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn sound_server_bus(name: &str, property: impl Fn(&str) -> Option<String>) -> Option<DeviceBus> {
    let api = property("device.api").unwrap_or_default();
    if api.starts_with("bluez") || property("api.bluez5.address").is_some() || name.starts_with("bluez_") {
        return Some(DeviceBus::Bluetooth);
    }
    let hdmi = |text: &str| {
        let text = text.to_ascii_lowercase();
        text.contains("hdmi") || text.contains("displayport")
    };
    let says_hdmi = hdmi(name)
        || property("device.profile.name").is_some_and(|profile| hdmi(&profile))
        || property("device.description").is_some_and(|description| hdmi(&description));
    match property("device.bus").as_deref() {
        Some("usb") => return Some(DeviceBus::Usb),
        Some("bluetooth") => return Some(DeviceBus::Bluetooth),
        Some("firewire") => return Some(DeviceBus::FireWire),
        Some("pci" | "isa" | "platform") => return Some(if says_hdmi { DeviceBus::Hdmi } else { DeviceBus::Internal }),
        _ => {}
    }
    if name.starts_with("alsa_output.usb-") {
        return Some(DeviceBus::Usb);
    }
    if name.starts_with("alsa_output.") {
        return Some(if says_hdmi { DeviceBus::Hdmi } else { DeviceBus::Internal });
    }
    if name.starts_with("raop") || name.starts_with("tunnel") || name.starts_with("rtp") || api == "raop" {
        return Some(DeviceBus::Network);
    }
    match property("device.class").as_deref() {
        Some("abstract" | "filter") => Some(DeviceBus::Virtual),
        _ => None,
    }
}

/// Linux : préfixe des identifiants des sorties du serveur son.
pub(crate) const SINK_PREFIX: &str = "sink:";

/// Carte d'un nom `hw:` : `hw:1,0` → « 1 », `hw:CARD=K7,DEV=0` → « K7 ».
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn hw_card(name: &str) -> Option<&str> {
    let card = name.strip_prefix("hw:")?.split(',').next()?;
    let card = card.strip_prefix("CARD=").unwrap_or(card);
    (!card.is_empty()).then_some(card)
}

/// Linux : carte et périphérique ALSA d'un sink (PulseAudio : `alsa.*`, PipeWire : `api.alsa.*`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn sound_server_card(property: impl Fn(&str) -> Option<String>) -> Option<(u32, u32)> {
    let number = |keys: &[&str]| keys.iter().find_map(|key| property(key)?.trim().parse::<u32>().ok());
    let card = number(&["alsa.card", "api.alsa.pcm.card", "api.alsa.card"])?;
    let device = number(&["alsa.device", "api.alsa.pcm.device"]).unwrap_or(0);
    Some((card, device))
}

/// Section « Playback » d'un `/proc/asound/cardN/stream0` (carte USB) : lisible même
/// quand la carte est tenue par le serveur son, contrairement à une sonde.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct UsbStream {
    pub rates: Vec<u32>,
    pub bits: Vec<u8>,
    pub float: bool,
    pub channels: u16,
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_usb_stream(stream0: &str) -> Option<UsbStream> {
    let start = stream0.find("Playback:")?;
    let playback = &stream0[start..];
    let playback = playback.split("\nCapture:").next().unwrap_or(playback);
    let mut stream = UsbStream::default();
    for line in playback.lines().map(str::trim) {
        if let Some(format) = line.strip_prefix("Format:") {
            match format.trim() {
                "S16_LE" => stream.bits.push(16),
                "S24_3LE" | "S24_LE" => stream.bits.push(24),
                "S32_LE" => stream.bits.push(32),
                "FLOAT_LE" => stream.float = true,
                _ => {}
            }
        } else if let Some(channels) = line.strip_prefix("Channels:") {
            stream.channels = stream.channels.max(channels.trim().parse().unwrap_or(0));
        } else if let Some(rates) = line.strip_prefix("Rates:") {
            // « 44100, 48000 » ou « 8000 - 192000 (continuous) ».
            let numbers: Vec<u32> = rates.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).collect();
            if rates.contains(" - ") {
                if let [low, high, ..] = numbers[..] {
                    stream.rates.extend(PROBE_RATES.iter().filter(|&&rate| low <= rate && rate <= high));
                }
            } else {
                stream.rates.extend(numbers.into_iter().filter(|rate| PROBE_RATES.contains(rate)));
            }
        }
    }
    stream.rates.sort_unstable();
    stream.rates.dedup();
    stream.bits.sort_unstable();
    stream.bits.dedup();
    (!stream.rates.is_empty() && (!stream.bits.is_empty() || stream.float)).then_some(stream)
}

impl UsbStream {
    /// Capacités en exclusif : le DoP demande un conteneur d'au moins 24 bits au porteur.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn capabilities(&self) -> DeviceCapabilities {
        let mut capabilities = DeviceCapabilities {
            exclusive_rates: self.rates.clone(),
            exclusive_bits: self.bits.clone(),
            exclusive_float: self.float,
            ..DeviceCapabilities::default()
        };
        if self.bits.iter().any(|&bits| bits >= 24) {
            capabilities.dop_rates = DSD_RATES.into_iter().filter(|&rate| self.rates.contains(&dop_pcm_rate(rate))).collect();
        }
        capabilities
    }
}

#[cfg(test)]
#[path = "output_details_tests.rs"]
mod tests;
