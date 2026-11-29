//! AudioSpecificConfig (ISO/IEC 14496-3, 1.6.2.1), GASpecificConfig et program_config_element
//! (4.4.1.1) : ce que le conteneur (esds MPEG-4) annonce du flux AAC.

use super::aac_tables::SAMPLE_RATES;
use crate::decoder::bit_reader::BitReader;
use crate::decoder::{invalid_data, unsupported};
use std::io;

pub(crate) const OBJECT_MAIN: u8 = 1;
pub(crate) const OBJECT_LC: u8 = 2;
pub(crate) const OBJECT_LTP: u8 = 4;
pub(crate) const OBJECT_SBR: u8 = 5;
pub(crate) const OBJECT_PS: u8 = 29;

/// Élément porteur de canaux d'un programme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PceElement {
    /// Paire de canaux (CPE) plutôt que canal simple (SCE).
    pub is_pair: bool,
    pub tag: u8,
}

/// program_config_element : composition des canaux quand channelConfiguration vaut 0.
/// Tableaux fixes : l'analyse d'un PCE en cours de flux n'alloue rien.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProgramConfig {
    pub tag: u8,
    pub object_type: u8,
    pub sampling_index: u8,
    front: [PceElement; 15],
    side: [PceElement; 15],
    back: [PceElement; 15],
    lfe: [u8; 3],
    counts: [u8; 4],
}

impl ProgramConfig {
    pub fn front(&self) -> &[PceElement] {
        &self.front[..usize::from(self.counts[0])]
    }

    pub fn side(&self) -> &[PceElement] {
        &self.side[..usize::from(self.counts[1])]
    }

    pub fn back(&self) -> &[PceElement] {
        &self.back[..usize::from(self.counts[2])]
    }

    pub fn lfe(&self) -> &[u8] {
        &self.lfe[..usize::from(self.counts[3])]
    }

    pub fn channels(&self) -> u16 {
        let paired = |elements: &[PceElement]| -> u16 {
            elements.iter().map(|element| 1 + u16::from(element.is_pair)).sum()
        };
        paired(self.front()) + paired(self.side()) + paired(self.back()) + self.lfe().len() as u16
    }

    /// Lit un PCE ; l'alignement d'octet du commentaire se fait par rapport au début du lecteur.
    pub(crate) fn read(reader: &mut BitReader<'_>) -> io::Result<Self> {
        let mut config = Self {
            tag: reader.read_bits(4)? as u8,
            object_type: reader.read_bits(2)? as u8,
            sampling_index: reader.read_bits(4)? as u8,
            ..Self::default()
        };
        for count in &mut config.counts[..3] {
            *count = reader.read_bits(4)? as u8;
        }
        config.counts[3] = reader.read_bits(2)? as u8;
        let assoc_data = reader.read_bits(3)?;
        let coupling = reader.read_bits(4)?;
        // Mixages mono, stéréo et matriciel : ignorés.
        if reader.read_bit()? {
            reader.read_bits(4)?;
        }
        if reader.read_bit()? {
            reader.read_bits(4)?;
        }
        if reader.read_bit()? {
            reader.read_bits(3)?;
        }
        let counts = config.counts;
        for (elements, &count) in [&mut config.front, &mut config.side, &mut config.back]
            .into_iter()
            .zip(&counts[..3])
        {
            for element in &mut elements[..usize::from(count)] {
                element.is_pair = reader.read_bit()?;
                element.tag = reader.read_bits(4)? as u8;
            }
        }
        for tag in &mut config.lfe[..usize::from(counts[3])] {
            *tag = reader.read_bits(4)? as u8;
        }
        reader.skip_bits(assoc_data as usize * 4 + coupling as usize * 5)?;
        reader.align_to_byte();
        let comment = reader.read_bits(8)?;
        reader.skip_bits(comment as usize * 8)?;
        Ok(config)
    }
}

/// Configuration décodée de l'esds (comme `codec_params.extra_data` chez Symphonia).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioSpecificConfig {
    /// Type d'objet du cœur AAC (2 = LC), une fois retirée l'enveloppe SBR/PS explicite.
    pub object_type: u8,
    /// Fréquence du cœur AAC.
    pub sample_rate: u32,
    /// 0 : composition donnée par `program_config`.
    pub channel_configuration: u8,
    pub channels: u16,
    /// Échantillons par trame et par canal : 1024 ou 960.
    pub frame_length: usize,
    /// SBR signalé (HE-AAC) : la fréquence de sortie complète est `extension_sample_rate`.
    pub sbr: bool,
    /// Parametric Stereo signalé (HE-AAC v2).
    pub ps: bool,
    /// La configuration tranche la présence du SBR (`sbr`) : signalisation hiérarchique ou
    /// extension 0x2B7. Sinon un SBR implicite reste possible (éléments FIL du flux).
    pub sbr_explicit: bool,
    /// La configuration tranche la présence du PS (`ps`) : type 29 ou extension 0x548.
    pub ps_explicit: bool,
    pub extension_sample_rate: Option<u32>,
    pub program_config: Option<ProgramConfig>,
}

fn read_object_type(reader: &mut BitReader<'_>) -> io::Result<u8> {
    let object_type = reader.read_bits(5)?;
    Ok(if object_type == 31 {
        32 + reader.read_bits(6)? as u8
    } else {
        object_type as u8
    })
}

fn read_sample_rate(reader: &mut BitReader<'_>) -> io::Result<u32> {
    let index = reader.read_bits(4)? as usize;
    let rate = match index {
        15 => reader.read_bits(24)?,
        _ => *SAMPLE_RATES
            .get(index)
            .ok_or_else(|| invalid_data("Index de fréquence AAC réservé"))?,
    };
    if rate == 0 {
        return Err(invalid_data("Fréquence AAC nulle"));
    }
    Ok(rate)
}

/// Nombre de canaux d'une configuration normalisée (0 : PCE).
pub(crate) fn configuration_channels(configuration: u8) -> Option<u16> {
    match configuration {
        1..=6 => Some(u16::from(configuration)),
        7 | 12 => Some(8),
        11 => Some(7),
        _ => None,
    }
}

impl AudioSpecificConfig {
    pub fn parse(data: &[u8]) -> io::Result<Self> {
        let mut reader = BitReader::new(data);
        let mut object_type = read_object_type(&mut reader)?;
        let sample_rate = read_sample_rate(&mut reader)?;
        let channel_configuration = reader.read_bits(4)? as u8;
        let mut config = Self {
            object_type,
            sample_rate,
            channel_configuration,
            channels: 0,
            frame_length: 1024,
            sbr: false,
            ps: false,
            sbr_explicit: false,
            ps_explicit: false,
            extension_sample_rate: None,
            program_config: None,
        };

        // Signalisation hiérarchique explicite : SBR/PS enveloppent le type du cœur.
        if object_type == OBJECT_SBR || object_type == OBJECT_PS {
            config.sbr = true;
            config.ps = object_type == OBJECT_PS;
            config.sbr_explicit = true;
            config.ps_explicit = config.ps;
            config.extension_sample_rate = Some(read_sample_rate(&mut reader)?);
            object_type = read_object_type(&mut reader)?;
            if object_type == 22 {
                reader.read_bits(4)?;
            }
            config.object_type = object_type;
        }

        if !matches!(object_type, 1..=4 | 6 | 7 | 17 | 19..=23) {
            return Err(unsupported("Type d'objet audio MPEG-4 non pris en charge"));
        }
        // Les champs qui suivent la configuration des canaux ne servent qu'à la marge : certains
        // encodeurs les tronquent (ex. dependsOnCoreCoder annoncé sans délai). Seul le PCE est
        // indispensable.
        match config.read_tail(&mut reader, object_type) {
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof && channel_configuration != 0 => {}
            result => result?,
        }

        config.channels = match channel_configuration {
            0 => config.program_config.as_ref().map_or(0, ProgramConfig::channels),
            configuration => configuration_channels(configuration)
                .ok_or_else(|| unsupported("Configuration de canaux AAC non prise en charge"))?,
        };
        if config.channels == 0 {
            return Err(invalid_data("Aucun canal AAC annoncé"));
        }
        Ok(config)
    }

    /// GASpecificConfig, epConfig puis extension SBR/PS compatible.
    fn read_tail(&mut self, reader: &mut BitReader<'_>, object_type: u8) -> io::Result<()> {
        self.frame_length = if reader.read_bit()? { 960 } else { 1024 };
        if reader.read_bit()? {
            reader.read_bits(14)?; // coreCoderDelay
        }
        let extension = reader.read_bit()?;
        if self.channel_configuration == 0 {
            self.program_config = Some(ProgramConfig::read(reader)?);
        }
        if object_type == 6 || object_type == 20 {
            reader.read_bits(3)?; // layerNr
        }
        if extension {
            if object_type == 22 {
                reader.read_bits(16)?;
            }
            if matches!(object_type, 17 | 19 | 20 | 23) {
                reader.read_bits(3)?;
            }
            reader.read_bit()?; // extensionFlag3
        }
        if matches!(object_type, 17 | 19..=27 | 39) {
            reader.read_bits(2)?; // epConfig
        }

        // Signalisation compatible : extension SBR/PS ajoutée après la configuration du cœur.
        if !self.sbr && reader.remaining_bits() >= 16 && reader.read_bits(11)? == 0x2B7 {
            let extension_type = read_object_type(reader)?;
            if extension_type == OBJECT_SBR {
                self.sbr = reader.read_bit()?;
                self.sbr_explicit = true;
                if self.sbr {
                    self.extension_sample_rate = Some(read_sample_rate(reader)?);
                    if reader.remaining_bits() >= 12 && reader.read_bits(11)? == 0x548 {
                        self.ps = reader.read_bit()?;
                        self.ps_explicit = true;
                    }
                }
            }
        }
        Ok(())
    }

    /// Le cœur se décode-t-il ici : AAC LC (ou Main/LTP sans prédiction), trame de 1024 ou 960.
    pub fn is_supported(&self) -> bool {
        matches!(self.object_type, OBJECT_MAIN | OBJECT_LC | OBJECT_LTP)
    }
}

#[cfg(test)]
#[path = "aac_config_tests.rs"]
mod tests;
