//! Stéréo d'intensité de Speex : un canal mono, réparti à gauche et à droite selon l'équilibre
//! et le rapport d'énergie transmis dans le flux, avec un lissage par échantillon. Calcul
//! sur les échantillons 16 bits, comme `speex_decode_stereo_int`.

use super::speex_narrowband::StereoRequest;

const E_RATIO_QUANT: [f32; 4] = [0.25, 0.315, 0.397, 0.5];

#[derive(Debug, Clone, Copy)]
pub(super) struct StereoState {
    balance: f32,
    e_ratio: f32,
    smooth_left: f32,
    smooth_right: f32,
}

impl Default for StereoState {
    fn default() -> Self {
        Self { balance: 1.0, e_ratio: 0.5, smooth_left: 1.0, smooth_right: 1.0 }
    }
}

impl StereoState {
    pub(super) fn apply(&mut self, request: StereoRequest) {
        let sign = if request.negative { -1.0 } else { 1.0 };
        self.balance = (sign * 0.25 * f64::from(request.exponent)).exp() as f32;
        self.e_ratio = E_RATIO_QUANT[request.ratio as usize];
    }

    /// Étend les `frames` échantillons mono en tête de `data` en paires gauche, droite.
    pub(super) fn decode(&mut self, data: &mut [i16], frames: usize) {
        let e_right = 1.0f32 / ((f64::from(self.e_ratio) * (1.0 + f64::from(self.balance))).sqrt() as f32);
        let e_left = (f64::from(self.balance).sqrt() as f32) * e_right;
        for i in (0..frames).rev() {
            let mono = f32::from(data[i]);
            self.smooth_left = self.smooth_left * 0.98 + e_left * 0.02;
            self.smooth_right = self.smooth_right * 0.98 + e_right * 0.02;
            data[2 * i] = (self.smooth_left * mono) as i32 as i16;
            data[2 * i + 1] = (self.smooth_right * mono) as i32 as i16;
        }
    }
}
