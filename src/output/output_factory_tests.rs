//! Essais sur le matériel réel : `cargo test --release output_factory -- --ignored --nocapture`.

use super::*;
use crate::decoder::{AudioSpec, SampleFormat};
use crate::output::OutputOptions;

#[test]
#[ignore = "dépend des cartes son de la machine"]
fn ouvre_le_dsd64_en_dop_ou_refuse_clairement() {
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
