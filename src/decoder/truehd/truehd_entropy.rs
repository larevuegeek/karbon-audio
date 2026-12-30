//! Codes de Huffman des résidus. Les trois codes du format partagent une même forme, dont
//! les tables sont déduites :
//! - `1` puis `centre` bits : l'une des valeurs centrales, à partir de 7 ;
//! - `00…01` : valeurs basses, une de moins par zéro (6 pour `001`) ;
//! - `010…01` : valeurs hautes, une de plus par zéro.

const LOOKUP_BITS: u32 = 9;
/// Valeur centrale du code, la même pour les trois.
pub(crate) const CODE_ORIGIN: i32 = 7;
const NOT_A_CODE: u8 = 0xFF;

#[derive(Clone, Copy)]
pub(crate) struct Code {
    pub value: u8,
    pub length: u8,
}

impl Code {
    #[inline(always)]
    pub fn is_valid(self) -> bool {
        self.value != NOT_A_CODE
    }
}

pub(crate) type Codebook = [Code; 1 << LOOKUP_BITS];

const fn build(centre_bits: u32) -> Codebook {
    let mut codebook = [Code {
        value: NOT_A_CODE,
        length: 0,
    }; 1 << LOOKUP_BITS];
    let mut index = 0;
    while index < codebook.len() {
        let bits = (index as u32) << (32 - LOOKUP_BITS);
        // Zéros qui suivent les deux premiers bits, bornés par la longueur du plus long code.
        let zeros = (bits << 2).leading_zeros();
        if bits >> 31 == 1 {
            codebook[index] = Code {
                value: CODE_ORIGIN as u8 + (bits << 1 >> 1 >> (31 - centre_bits)) as u8,
                length: 1 + centre_bits as u8,
            };
        } else if zeros < LOOKUP_BITS - 2 {
            let value = if bits >> 30 == 0 {
                CODE_ORIGIN as u8 - 1 - zeros as u8
            } else {
                CODE_ORIGIN as u8 + (1 << centre_bits) + zeros as u8
            };
            codebook[index] = Code {
                value,
                length: 3 + zeros as u8,
            };
        }
        index += 1;
    }
    codebook
}

/// Le code 0 est l'absence de code : valeur nulle, sans bit lu.
static CODEBOOKS: [Codebook; 4] = [
    [Code {
        value: 0,
        length: 0,
    }; 1 << LOOKUP_BITS],
    build(2),
    build(1),
    build(0),
];

pub(crate) fn codebook(index: u8) -> &'static Codebook {
    &CODEBOOKS[usize::from(index & 3)]
}

#[inline(always)]
pub(crate) fn lookup(codebook: &Codebook, window: u64) -> Code {
    codebook[(window >> (64 - LOOKUP_BITS)) as usize]
}

#[cfg(test)]
#[path = "truehd_entropy_tests.rs"]
mod tests;
