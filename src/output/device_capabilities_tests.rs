use super::*;

#[test]
fn a_usb_dac_is_described_by_its_accepted_formats() {
    let mut asked = Vec::new();
    // DAC USB : 44,1 à 192 kHz, 16 bits et 24 bits dans 32, pas de flottant.
    let capabilities = DeviceCapabilities::probe(false, |rate, candidate| {
        asked.push((rate, candidate.sample, candidate.valid_bits));
        rate <= 192_000 && matches!((candidate.sample, candidate.valid_bits), (HardwareSample::S16Le, 16) | (HardwareSample::S32Le, 24))
    });
    assert_eq!(capabilities.exclusive_rates, [44_100, 48_000, 88_200, 96_000, 176_400, 192_000]);
    assert_eq!(capabilities.exclusive_bits, [16, 24]);
    assert!(!capabilities.exclusive_float);
    assert_eq!(capabilities.dop_rates, [2_822_400], "porteur du DSD128 (352,8 kHz) refusé");
    let mut unique = asked.clone();
    unique.sort_by_key(|&(rate, sample, bits)| (rate, sample as u8, bits));
    unique.dedup();
    assert_eq!(unique.len(), asked.len(), "chaque combinaison demandée une fois");
}

#[test]
fn a_device_refusing_everything_has_empty_capabilities() {
    assert_eq!(DeviceCapabilities::probe(true, |_, _| false), DeviceCapabilities::default());
}
