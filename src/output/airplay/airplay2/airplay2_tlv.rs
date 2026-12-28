//! TLV8 de l'association HomeKit : type, longueur, valeur ; une valeur de plus de 255
//! octets est coupée en morceaux qui se suivent.

pub(crate) const METHOD: u8 = 0x00;
pub(crate) const IDENTIFIER: u8 = 0x01;
pub(crate) const SALT: u8 = 0x02;
pub(crate) const PUBLIC_KEY: u8 = 0x03;
pub(crate) const PROOF: u8 = 0x04;
pub(crate) const ENCRYPTED_DATA: u8 = 0x05;
pub(crate) const STATE: u8 = 0x06;
pub(crate) const ERROR: u8 = 0x07;
pub(crate) const SIGNATURE: u8 = 0x0A;
/// Nom affiché de l'émetteur (dictionnaire OPACK).
pub(crate) const NAME: u8 = 0x11;
pub(crate) const FLAGS: u8 = 0x13;

/// Champs lus, dans l'ordre.
pub(crate) struct Tlv(Vec<(u8, Vec<u8>)>);

pub(crate) fn write(items: &[(u8, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (kind, value) in items {
        let mut rest = *value;
        loop {
            let (chunk, after) = rest.split_at(rest.len().min(255));
            out.extend_from_slice(&[*kind, chunk.len() as u8]);
            out.extend_from_slice(chunk);
            rest = after;
            if rest.is_empty() {
                break;
            }
        }
    }
    out
}

impl Tlv {
    pub(crate) fn parse(mut bytes: &[u8]) -> Option<Self> {
        let mut items: Vec<(u8, Vec<u8>)> = Vec::new();
        let mut whole = false;
        while let [kind, length, rest @ ..] = bytes {
            let (value, after) = rest.split_at_checked(usize::from(*length))?;
            match items.last_mut() {
                // Suite de la valeur précédente, dont le morceau était plein.
                Some((last, held)) if last == kind && whole => held.extend_from_slice(value),
                _ => items.push((*kind, value.to_vec())),
            }
            whole = *length == 255;
            bytes = after;
        }
        bytes.is_empty().then_some(Self(items))
    }

    pub(crate) fn get(&self, kind: u8) -> Option<&[u8]> {
        self.0.iter().find(|(item, _)| *item == kind).map(|(_, value)| value.as_slice())
    }

    /// Valeur de longueur imposée.
    pub(crate) fn array<const N: usize>(&self, kind: u8) -> Option<[u8; N]> {
        self.get(kind)?.try_into().ok()
    }

    /// Code d'erreur donné par l'appareil.
    pub(crate) fn error(&self) -> Option<u8> {
        self.get(ERROR).map(|value| value.first().copied().unwrap_or(0))
    }
}

#[cfg(test)]
#[path = "airplay2_tlv_tests.rs"]
mod tests;
