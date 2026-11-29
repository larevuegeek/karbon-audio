use super::*;

#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    bits: usize,
}

impl BitWriter {
    fn push(&mut self, value: u32, count: usize) -> &mut Self {
        for bit in (0..count).rev() {
            if self.bits % 8 == 0 {
                self.bytes.push(0);
            }
            if value >> bit & 1 != 0 {
                *self.bytes.last_mut().unwrap() |= 0x80 >> (self.bits % 8);
            }
            self.bits += 1;
        }
        self
    }
}

#[test]
fn parses_plain_lc_stereo() {
    let config = AudioSpecificConfig::parse(&[0x12, 0x10]).unwrap();
    assert_eq!(config.object_type, OBJECT_LC);
    assert_eq!(config.sample_rate, 44100);
    assert_eq!((config.channel_configuration, config.channels), (2, 2));
    assert_eq!(config.frame_length, 1024);
    assert!(!config.sbr && !config.ps && config.is_supported());
}

#[test]
fn parses_explicit_and_backward_compatible_sbr() {
    // Type 5 (SBR) à 24 kHz, extension 48 kHz, cœur LC.
    let config = AudioSpecificConfig::parse(&[0x2B, 0x11, 0x88, 0x00]).unwrap();
    assert_eq!((config.object_type, config.sample_rate), (OBJECT_LC, 24000));
    assert!(config.sbr && !config.ps);
    assert_eq!(config.extension_sample_rate, Some(48000));
    // LC 24 kHz suivi de l'extension 0x2B7 : SBR présent, 48 kHz.
    let config = AudioSpecificConfig::parse(&[0x13, 0x10, 0x56, 0xE5, 0x98]).unwrap();
    assert!(config.sbr);
    assert_eq!(config.extension_sample_rate, Some(48000));
    // Type 29 (PS) : PS et SBR.
    let mut writer = BitWriter::default();
    writer.push(29, 5).push(6, 4).push(1, 4).push(3, 4).push(2, 5).push(0, 3);
    let config = AudioSpecificConfig::parse(&writer.bytes).unwrap();
    assert!(config.sbr && config.ps);
    assert_eq!(config.channels, 1);
}

#[test]
fn parses_program_config_element() {
    let mut writer = BitWriter::default();
    writer.push(2, 5).push(3, 4).push(0, 4).push(0, 3);
    // PCE : 2 éléments avant (SCE, CPE), 1 arrière (CPE), 1 LFE.
    writer.push(0, 4).push(1, 2).push(3, 4).push(2, 4).push(0, 4).push(1, 4).push(1, 2);
    writer.push(0, 3).push(0, 4).push(0, 1).push(0, 1).push(0, 1);
    writer.push(0, 1).push(0, 4).push(1, 1).push(1, 4).push(1, 1).push(2, 4).push(0, 4);
    let aligned = writer.bits.next_multiple_of(8) - writer.bits;
    writer.push(0, aligned).push(2, 8).push(0x41, 8).push(0x42, 8);
    let config = AudioSpecificConfig::parse(&writer.bytes).unwrap();
    assert_eq!(config.channel_configuration, 0);
    assert_eq!(config.channels, 6);
    let program = config.program_config.unwrap();
    assert_eq!(program.front().len(), 2);
    assert!(!program.front()[0].is_pair && program.front()[1].is_pair);
    assert_eq!(program.back(), &[PceElement { is_pair: true, tag: 2 }]);
    assert_eq!(program.lfe().len(), 1);
}

#[test]
fn rejects_invalid_configurations() {
    assert!(AudioSpecificConfig::parse(&[]).is_err());
    assert!(AudioSpecificConfig::parse(&[0x12]).is_err());
    // Index de fréquence 13 (réservé).
    assert!(AudioSpecificConfig::parse(&[0x16, 0x90]).is_err());
    // Configuration de canaux 8 (réservée).
    assert!(AudioSpecificConfig::parse(&[0x12, 0x40]).is_err());
    // SSR (type 3) : lu mais non décodable.
    let config = AudioSpecificConfig::parse(&[0x1A, 0x10]).unwrap();
    assert!(!config.is_supported());
}

#[test]
fn tolerates_truncated_ga_specific_config() {
    // LC 44,1 kHz stéréo annonçant dependsOnCoreCoder sans le délai qui doit suivre.
    let config = AudioSpecificConfig::parse(&[0x12, 0x12]).unwrap();
    assert_eq!((config.sample_rate, config.channels, config.frame_length), (44100, 2, 1024));
}
