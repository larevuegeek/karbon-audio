//! Essais sur le matériel réel : `cargo test --release output_factory -- --ignored --nocapture`.

use super::*;
use crate::decoder::{AudioSpec, SampleFormat};
use crate::output::{OutputDevice, OutputOptions};

#[test]
#[ignore = "dépend des cartes son de la machine"]
fn opens_dsd64_as_dop_or_refuses_clearly() {
    let spec = AudioSpec { sample_rate: 2_822_400, channels: 2, format: SampleFormat::Dsd };
    for device in list_output_devices().unwrap() {
        let options = OutputOptions { device_id: Some(device.id.clone()), exclusive: true, ..OutputOptions::default() };
        match open_audio_output(spec, &options) {
            Ok(output) => {
                let format = output.format();
                println!("{} : {format}", device.name);
                assert!(format.dop && format.exclusive && format.sample_rate == 176_400);
            }
            Err(error) => {
                println!("{} : {error}", device.name);
                assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
            }
        }
    }
}

fn devices() -> Vec<OutputDevice> {
    [
        ("{0.0.0.00000000}.{a}", "Haut-parleurs (Realtek(R) Audio)"),
        ("{0.0.0.00000000}.{b}", "Haut-parleurs (Realtek(R) Audio) 2"),
        ("{0.0.0.00000000}.{c}", "Casque (Realtek(R) Audio)"),
        ("{0.0.0.00000000}.{d}", "Speakers (Topping D90)"),
        ("BuiltInSpeakerDevice", "MacBook Pro Speakers"),
    ]
    .into_iter()
    .map(|(id, name)| OutputDevice { id: id.into(), name: name.into(), is_default: false })
    .collect()
}

fn found(query: &str) -> Option<String> {
    find_output_device(&devices(), query).unwrap().map(|device| device.name)
}

#[test]
fn finds_the_saved_device_by_id_name_number_or_part_of_its_name() {
    assert_eq!(found("{0.0.0.00000000}.{c}").as_deref(), Some("Casque (Realtek(R) Audio)"));
    // Nom exact d'abord : « X » n'est pas ambigu à côté de « X 2 ».
    assert_eq!(found("Haut-parleurs (Realtek(R) Audio)").as_deref(), Some("Haut-parleurs (Realtek(R) Audio)"));
    assert_eq!(found("haut-parleurs (realtek(r) audio) 2").as_deref(), Some("Haut-parleurs (Realtek(R) Audio) 2"));
    assert_eq!(found("4").as_deref(), Some("Speakers (Topping D90)"));
    assert_eq!(found("topping").as_deref(), Some("Speakers (Topping D90)"));
    // « Nom (Fabricant) » enregistré par CPAL (macOS) : retrouvé par son nom.
    assert_eq!(found("MacBook Pro Speakers (Apple Inc.)").as_deref(), Some("MacBook Pro Speakers"));
}

#[test]
fn a_missing_device_is_not_an_error_and_an_ambiguous_one_is() {
    assert_eq!(found("Speakers (FiiO K7)"), None);
    assert_eq!(found("12"), None);
    assert_eq!(find_output_device(&devices(), "Realtek").unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
    assert_eq!(find_output_device(&[], "Casque").unwrap(), None);
}

#[test]
#[ignore = "dépend des cartes son de la machine"]
fn a_missing_device_falls_back_to_the_default_one() {
    let spec = AudioSpec { sample_rate: 44_100, channels: 2, format: SampleFormat::Int { bits: 16 } };
    let options = OutputOptions { device_id: Some("Sortie débranchée (Nulle part)".into()), ..OutputOptions::default() };
    let output = open_audio_output(spec, &options).unwrap();
    let note = output.format().note.clone().unwrap_or_default();
    println!("{}", output.format());
    assert!(note.contains("introuvable, sortie par défaut"), "{note}");
}

#[test]
fn fallback_reason_follows_the_error_kind() {
    use crate::output::OutputFallback;
    use std::io::{Error, ErrorKind};
    assert_eq!(OutputFallback::from_error(&Error::new(ErrorKind::ResourceBusy, "")), OutputFallback::DeviceBusy);
    assert_eq!(OutputFallback::from_error(&Error::new(ErrorKind::Unsupported, "")), OutputFallback::FormatRefused);
    assert_eq!(OutputFallback::from_error(&Error::other("")), OutputFallback::Unavailable);
}

#[cfg(feature = "serde")]
#[test]
fn fallback_reason_is_serialized_in_snake_case() {
    use crate::output::OutputFallback;
    assert_eq!(serde_json::to_string(&OutputFallback::DeviceBusy).unwrap(), "\"device_busy\"");
    assert_eq!(serde_json::to_string(&OutputFallback::DopRefused).unwrap(), "\"dop_refused\"");
}
