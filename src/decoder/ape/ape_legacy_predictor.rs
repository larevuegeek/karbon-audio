//! Prédiction des versions 3.80 à 3.92, sur une trame entière par canal :
//! filtres longs (niveaux high et extra high), puis prédicteur à deux étages
//! (ordre 3 sur la sortie, ordre 2 sur l'étage intermédiaire), ou prédicteur d'ordre 1
//! du niveau fast. Coefficients initiaux du format Monkey's Audio : A = 64, 115, 64 ;
//! B = 740, 0 ; fast = 375. Les premiers échantillons de la trame sont seulement intégrés.

/// Signe inversé, comme le pas d'adaptation de la référence : 1 pour un négatif.
#[inline(always)]
fn negative_sign(value: i32) -> i32 {
    (value < 0) as i32 - (value > 0) as i32
}

/// Filtre long d'ordre `order` sur les sorties passées, après les `order` premières valeurs.
fn long_filter(buffer: &mut [i32], order: usize, shift: u32) {
    if order >= buffer.len() {
        return;
    }
    let mut coefficients = [0i32; 256];
    let coefficients = &mut coefficients[..order];
    for index in order..buffer.len() {
        let input = buffer[index];
        let direction = negative_sign(input);
        let mut dot = 0i32;
        for (coefficient, &past) in coefficients.iter_mut().zip(&buffer[index - order..index]) {
            dot = dot.wrapping_add(past.wrapping_mul(*coefficient));
            *coefficient = coefficient.wrapping_add(((past >> 31) | 1).wrapping_mul(direction));
        }
        buffer[index] = input.wrapping_sub(dot >> shift);
    }
}

/// Filtre d'ordre 8 sur les entrées passées (extra high, versions ≥ 3.83).
fn extra_high_filter(buffer: &mut [i32]) {
    let mut past = [0i32; 8];
    let mut coefficients = [0i32; 8];
    for value in buffer.iter_mut() {
        let input = *value;
        let direction = negative_sign(input);
        let mut dot = 0i32;
        for (coefficient, &past) in coefficients.iter_mut().zip(&past) {
            dot = dot.wrapping_add(past.wrapping_mul(*coefficient));
            *coefficient = coefficient.wrapping_add(((past >> 31) | 1).wrapping_mul(direction));
        }
        past.copy_within(..7, 1);
        past[0] = input;
        *value = input.wrapping_sub(dot >> 9);
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Stage {
    last: i32,
    output: i32,
    intermediate: i32,
    /// Valeurs `last` passées, la plus récente d'abord.
    history_a: [i32; 3],
    /// Valeurs `intermediate` passées.
    history_b: [i32; 2],
    coefficients_a: [i32; 3],
    coefficients_b: [i32; 2],
}

impl Stage {
    fn new(fast: bool) -> Self {
        Self {
            coefficients_a: if fast { [375, 0, 0] } else { [64, 115, 64] },
            coefficients_b: [740, 0],
            ..Self::default()
        }
    }

    fn step(&mut self, input: i32, position: usize, start: usize, shift: u32) -> i32 {
        let h = &mut self.history_a;
        *h = [self.last, h[0], h[1]];
        let g = &mut self.history_b;
        *g = [self.intermediate, g[0]];
        if position < start {
            self.output = input.wrapping_add(self.output);
            self.last = input;
            self.intermediate = input;
            return self.output;
        }
        let d2 = h[0];
        let d1 = h[0].wrapping_sub(h[1]).wrapping_mul(2);
        let d0 = h[0].wrapping_add(h[2].wrapping_sub(h[1]).wrapping_mul(8));
        let d3 = g[0].wrapping_mul(2).wrapping_sub(g[1]);
        let d4 = g[0];
        let c = &mut self.coefficients_a;
        let prediction_a = d0
            .wrapping_mul(c[0])
            .wrapping_add(d1.wrapping_mul(c[1]))
            .wrapping_add(d2.wrapping_mul(c[2]));
        let direction = negative_sign(input);
        c[0] = c[0].wrapping_add(if d0 < 0 { direction } else { -direction });
        c[1] = c[1].wrapping_add(if d1 < 0 { 4 * direction } else { -4 * direction });
        c[2] = c[2].wrapping_add(if d2 < 0 { 4 * direction } else { -4 * direction });
        let c = &mut self.coefficients_b;
        let prediction_b = d3.wrapping_mul(c[0]).wrapping_sub(d4.wrapping_mul(c[1]));
        self.last = input.wrapping_add(prediction_a >> 11);
        let direction = negative_sign(self.last);
        c[0] = c[0].wrapping_add(if d3 < 0 { 2 * direction } else { -2 * direction });
        c[1] = c[1].wrapping_sub(if d4 < 0 { direction } else { -direction });
        self.intermediate = self.last.wrapping_add(prediction_b >> shift);
        self.output = self.intermediate.wrapping_add(self.output.wrapping_mul(31) >> 5);
        self.output
    }

    fn step_fast(&mut self, input: i32, position: usize) -> i32 {
        let h = &mut self.history_a;
        *h = [self.last, h[0], h[1]];
        if position < 3 {
            self.last = input;
            self.output = input;
            return input;
        }
        let prediction = h[0].wrapping_mul(2).wrapping_sub(h[1]);
        self.last = input.wrapping_add(prediction.wrapping_mul(self.coefficients_a[0]) >> 9);
        if (input ^ prediction) > 0 {
            self.coefficients_a[0] = self.coefficients_a[0].wrapping_add(1);
        } else {
            self.coefficients_a[0] = self.coefficients_a[0].wrapping_sub(1);
        }
        self.output = self.output.wrapping_add(self.last);
        self.output
    }
}

/// Décode une trame entière d'un canal, en place.
pub(super) fn decode_legacy_channel(data: &mut [i32], version: u16, compression: u16) {
    let mut start = 4;
    let mut shift = 10;
    match compression {
        3000 => {
            start = 16;
            long_filter(data, 16, 9);
        }
        4000 => {
            let (order, long_shift) = if version >= 3830 {
                shift = 11;
                (256, 12)
            } else {
                (128, 11)
            };
            if version >= 3830 && data.len() > order {
                extra_high_filter(&mut data[order..]);
            }
            start = order;
            long_filter(data, order, long_shift);
        }
        _ => {}
    }
    let fast = compression == 1000;
    let mut stage = Stage::new(fast);
    for (position, value) in data.iter_mut().enumerate() {
        *value = if fast {
            stage.step_fast(*value, position)
        } else {
            stage.step(*value, position, start, shift)
        };
    }
}
