//! Trame ALAC « non compressée » : l'en-tête ALAC puis les échantillons 16 bits bruts.
//! AirPlay 1 n'exige pas de vraie compression ; c'est ce qu'envoient les émetteurs libres
//! (libraop, OwnTones).

/// Trames par paquet, valeur convenue dans l'annonce.
pub(crate) const FRAMES_PER_PACKET: usize = 352;

struct BitWriter<'a> {
    out: &'a mut Vec<u8>,
    accumulator: u64,
    bits: u32,
}

impl BitWriter<'_> {
    fn put(&mut self, value: u32, count: u32) {
        self.accumulator = (self.accumulator << count) | (u64::from(value) & ((1u64 << count) - 1));
        self.bits += count;
        while self.bits >= 8 {
            self.bits -= 8;
            self.out.push((self.accumulator >> self.bits) as u8);
        }
    }

    fn finish(self) {
        if self.bits > 0 {
            self.out.push((self.accumulator << (8 - self.bits)) as u8);
        }
    }
}

/// Encode des échantillons stéréo entrelacés (G, D, G, D…) en une trame ALAC.
pub(crate) fn encode_stereo(pcm: &[i16], out: &mut Vec<u8>) {
    let frames = pcm.len() / 2;
    out.clear();
    out.reserve(8 + frames * 4);
    let mut writer = BitWriter { out, accumulator: 0, bits: 0 };
    writer.put(1, 3); // élément stéréo
    writer.put(0, 4); // instance
    writer.put(0, 12);
    writer.put(1, 1); // nombre d'échantillons présent
    writer.put(0, 2); // octets décalés
    writer.put(1, 1); // non compressé
    writer.put(frames as u32, 32);
    for &sample in &pcm[..frames * 2] {
        writer.put(u32::from(sample as u16), 16);
    }
    writer.put(7, 3); // fin de trame
    writer.finish();
}

#[cfg(test)]
#[path = "airplay_alac_tests.rs"]
pub(crate) mod tests;
