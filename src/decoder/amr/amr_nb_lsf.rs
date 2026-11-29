//! AMR-NB : déquantification des LSF. Prédiction MA (ou AR en 12,2 kbit/s) du résidu
//! quantifié par sous-vecteurs : 3 dictionnaires par trame, ou 5 pour deux jeux de LSF en
//! 12,2 kbit/s. Trame perdue : LSF ramenées vers leur moyenne.

use super::amr_nb_filters::{lsf_lsp, reorder_lsf, M};
use super::amr_nb_tables::{
    DICO1_LSF_3, DICO1_LSF_5, DICO2_LSF_3, DICO2_LSF_5, DICO3_LSF_3, DICO3_LSF_5, DICO4_LSF_5, DICO5_LSF_5, MEAN_LSF_3, MEAN_LSF_5,
    MR515_3_LSF, MR795_1_LSF, PAST_RQ_INIT, PRED_FAC_3,
};
use super::amr_ops::{add, mult, negate, shl, sub};
use super::Mode;

const LSF_GAP: i16 = 205;
const LSP_PRED_FAC_MR122: i16 = 21299;

pub(super) struct LsfDecoder {
    past_r_q: [i16; M],
    pub(super) past_lsf_q: [i16; M],
}

impl Default for LsfDecoder {
    fn default() -> Self {
        Self { past_r_q: [0; M], past_lsf_q: MEAN_LSF_5 }
    }
}

impl LsfDecoder {
    pub(super) fn init_past_rq(&mut self, index: i16) {
        self.past_r_q.copy_from_slice(&PAST_RQ_INIT[index as usize * M..][..M]);
    }

    pub(super) fn clear_past_rq(&mut self) {
        self.past_r_q = [0; M];
    }

    /// Un jeu de LSF par trame (tous les débits sauf 12,2 kbit/s) : LSP dans `lsp`.
    pub(super) fn decode_3(&mut self, mode: Mode, bfi: bool, indices: &[i16], lsp: &mut [i16; M]) {
        const ALPHA: i16 = 29491;
        const ONE_ALPHA: i16 = 3277;
        let mut lsf1_q = [0i16; M];
        if bfi {
            for i in 0..M {
                lsf1_q[i] = add(mult(MEAN_LSF_3[i], ONE_ALPHA), mult(self.past_lsf_q[i], ALPHA));
            }
            for i in 0..M {
                let temp = if mode != Mode::MrDtx {
                    add(MEAN_LSF_3[i], mult(self.past_r_q[i], PRED_FAC_3[i]))
                } else {
                    add(MEAN_LSF_3[i], self.past_r_q[i])
                };
                self.past_r_q[i] = sub(lsf1_q[i], temp);
            }
        } else {
            let (cb1, cb3): (&[i16], &[i16]) = match mode {
                Mode::Mr475 | Mode::Mr515 => (&DICO1_LSF_3, &MR515_3_LSF),
                Mode::Mr795 => (&MR795_1_LSF, &DICO3_LSF_3),
                _ => (&DICO1_LSF_3, &DICO3_LSF_3),
            };
            let mut lsf1_r = [0i16; M];
            let index = indices[0];
            let start = (index + (index << 1)).min((cb1.len() - 3) as i16) as usize;
            lsf1_r[..3].copy_from_slice(&cb1[start..start + 3]);
            let mut index = indices[1];
            if matches!(mode, Mode::Mr475 | Mode::Mr515) {
                index <<= 1;
            }
            let start = (index + (index << 1)).min((DICO2_LSF_3.len() - 3) as i16) as usize;
            lsf1_r[3..6].copy_from_slice(&DICO2_LSF_3[start..start + 3]);
            let start = (indices[2] << 2).min((cb3.len() - 4) as i16) as usize;
            lsf1_r[6..].copy_from_slice(&cb3[start..start + 4]);
            for i in 0..M {
                let temp = if mode != Mode::MrDtx {
                    add(MEAN_LSF_3[i], mult(self.past_r_q[i], PRED_FAC_3[i]))
                } else {
                    add(MEAN_LSF_3[i], self.past_r_q[i])
                };
                lsf1_q[i] = add(lsf1_r[i], temp);
                self.past_r_q[i] = lsf1_r[i];
            }
        }
        reorder_lsf(&mut lsf1_q, LSF_GAP);
        self.past_lsf_q = lsf1_q;
        lsf_lsp(&lsf1_q, lsp);
    }

    /// 12,2 kbit/s : LSP des sous-trames 2 (`lsp1`) et 4 (`lsp2`).
    pub(super) fn decode_5(&mut self, bfi: bool, indices: &[i16], lsp1: &mut [i16; M], lsp2: &mut [i16; M]) {
        const ALPHA: i32 = 31128;
        const ONE_ALPHA: i32 = 1639;
        let mut lsf1_q = [0i16; M];
        let mut lsf2_q = [0i16; M];
        if bfi {
            for i in 0..M {
                let temp = ((i32::from(self.past_lsf_q[i]) * ALPHA) >> 15) as i16;
                let mean = ((i32::from(MEAN_LSF_5[i]) * ONE_ALPHA) >> 15) as i16;
                lsf1_q[i] = add(mean, temp);
                lsf2_q[i] = lsf1_q[i];
                let temp = ((i32::from(self.past_r_q[i]) * i32::from(LSP_PRED_FAC_MR122)) >> 15) as i16;
                let temp = add(MEAN_LSF_5[i], temp);
                self.past_r_q[i] = sub(lsf2_q[i], temp);
            }
        } else {
            let mut lsf1_r = [0i16; M];
            let mut lsf2_r = [0i16; M];
            let books: [&[i16]; 5] = [&DICO1_LSF_5, &DICO2_LSF_5, &DICO3_LSF_5, &DICO4_LSF_5, &DICO5_LSF_5];
            for (part, book) in books.iter().enumerate() {
                let (index, negative) = if part == 2 { (indices[2] >> 1, indices[2] & 1 != 0) } else { (indices[part], false) };
                let entry = &book[shl(index, 2) as usize..][..4];
                let value = |k: usize| if negative { negate(entry[k]) } else { entry[k] };
                lsf1_r[2 * part] = value(0);
                lsf1_r[2 * part + 1] = value(1);
                lsf2_r[2 * part] = value(2);
                lsf2_r[2 * part + 1] = value(3);
            }
            for i in 0..M {
                let temp = add(MEAN_LSF_5[i], mult(self.past_r_q[i], LSP_PRED_FAC_MR122));
                lsf1_q[i] = add(lsf1_r[i], temp);
                lsf2_q[i] = add(lsf2_r[i], temp);
                self.past_r_q[i] = lsf2_r[i];
            }
        }
        reorder_lsf(&mut lsf1_q, LSF_GAP);
        reorder_lsf(&mut lsf2_q, LSF_GAP);
        self.past_lsf_q = lsf2_q;
        lsf_lsp(&lsf1_q, lsp1);
        lsf_lsp(&lsf2_q, lsp2);
    }
}
