use super::*;
use crate::decoder::ac3::ac3_tables::BAP_TAB;

fn params() -> AllocationParams {
    let mut params = AllocationParams::default();
    params.set_codes(2, 1, 1, 2, 7);
    params
}

fn channel(delta: &DeltaAllocation, snr_offset: i32, end: usize) -> ChannelAllocation<'_> {
    ChannelAllocation {
        start: 0,
        end,
        snr_offset,
        fast_gain: 0x400,
        leak: None,
        lfe: false,
        delta,
    }
}

#[test]
fn louder_bins_get_more_bits_and_a_null_snr_offset_gets_none() {
    let mut exponents = [24u8; 256];
    exponents[10] = 2;
    exponents[11] = 8;
    let delta = DeltaAllocation::default();
    let mut bap = [0u8; 256];
    assert!(BitAllocator::new().allocate(&exponents, &params(), &channel(&delta, 0, 100), &BAP_TAB, &mut bap));
    assert!(bap[10] > bap[11] && bap[11] >= bap[50]);
    assert!(BitAllocator::new().allocate(&exponents, &params(), &channel(&delta, -960, 100), &BAP_TAB, &mut bap));
    assert!(bap[..100].iter().all(|&value| value == 0));
}

#[test]
fn rejects_delta_segments_beyond_the_last_band() {
    let exponents = [12u8; 256];
    let delta = DeltaAllocation {
        active: true,
        segments: 1,
        offsets: [45; 8],
        lengths: [15; 8],
        values: [7; 8],
    };
    let mut bap = [0u8; 256];
    assert!(!BitAllocator::new().allocate(&exponents, &params(), &channel(&delta, 0, 253), &BAP_TAB, &mut bap));
}
