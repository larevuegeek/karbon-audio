use super::super::dts_exss::{EXSS_SYNC, EXSS_XLL, ExssAsset, ExssParser};
use super::super::dts_stream::DtsStream;
use super::super::dts_test_streams::{FRAME_SAMPLES, XllSpec, test_signal, xll_frame};
use super::super::dts_xll_filter::XllOutput;
use super::*;

const SPEC: XllSpec = XllSpec {
    bits: 16,
    fixed_order: [1, 0],
    decorrelation: 2,
    frames: 3,
};

fn asset() -> ExssAsset {
    ExssAsset {
        extension_mask: EXSS_XLL,
        one_to_one: true,
        ..ExssAsset::default()
    }
}

fn frames() -> (Vec<Vec<u8>>, [Vec<i32>; 2]) {
    let signal = test_signal(&SPEC);
    let frames = (0..SPEC.frames)
        .map(|frame| {
            let range = frame * FRAME_SAMPLES..(frame + 1) * FRAME_SAMPLES;
            xll_frame(&SPEC, [&signal[0][range.clone()], &signal[1][range]])
        })
        .collect();
    (frames, signal)
}

fn reconstruct(decoder: &mut XllDecoder) -> [Vec<i32>; 2] {
    let mut output = XllOutput::new();
    decoder.filter(None, false, &mut output).unwrap();
    assert_eq!(output.samples, FRAME_SAMPLES);
    std::array::from_fn(|channel| output.speaker(decoder, 1 + channel).unwrap().to_vec())
}

#[test]
fn reads_and_reconstructs_a_standalone_frame() {
    let (frames, signal) = frames();
    let mut decoder = XllDecoder::new();
    assert_eq!(
        decoder.parse(&frames[0], &asset()).unwrap(),
        XllStatus::Decoded
    );
    assert_eq!(
        (decoder.chset_count, decoder.segments, decoder.frame_samples),
        (1, 2, 512)
    );
    let chset = &decoder.chsets[0];
    assert_eq!(
        (chset.channels, chset.mask, chset.storage_bits),
        (2, 0b110, 16)
    );
    assert!(chset.is_standalone());
    let [left, right] = reconstruct(&mut decoder);
    assert_eq!(left, signal[0][..FRAME_SAMPLES]);
    assert_eq!(right, signal[1][..FRAME_SAMPLES]);
}

#[test]
fn completes_a_frame_spread_over_two_components() {
    // Lissage du débit crête : la fin de la trame 1 arrive avec le sous-flux suivant.
    let (frames, signal) = frames();
    let split = frames[1].len() / 2;
    let first: Vec<u8> = frames[0]
        .iter()
        .chain(&frames[1][..split])
        .copied()
        .collect();
    let second: Vec<u8> = frames[1][split..]
        .iter()
        .chain(&frames[2])
        .copied()
        .collect();
    let mut decoder = XllDecoder::new();
    assert_eq!(decoder.parse(&first, &asset()).unwrap(), XllStatus::Decoded);
    let [left, _] = reconstruct(&mut decoder);
    assert_eq!(left, signal[0][..FRAME_SAMPLES]);
    assert_eq!(
        decoder.parse(&second, &asset()).unwrap(),
        XllStatus::Decoded
    );
    let [left, _] = reconstruct(&mut decoder);
    assert_eq!(left, signal[0][FRAME_SAMPLES..2 * FRAME_SAMPLES]);
}

#[test]
fn waits_for_the_announced_synchronisation_then_its_delay() {
    let (frames, signal) = frames();
    let tail = &frames[0][10..];
    let entry: Vec<u8> = tail.iter().chain(&frames[1]).copied().collect();
    let mut delayed = asset();
    delayed.xll_sync_present = true;
    delayed.xll_sync_offset = tail.len();
    delayed.xll_delay_frames = 1;
    let mut decoder = XllDecoder::new();
    // Entrée au milieu d'une trame : la suivante est gardée, décodée au sous-flux d'après.
    assert_eq!(decoder.parse(&entry, &delayed).unwrap(), XllStatus::Waiting);
    assert_eq!(
        decoder.parse(&frames[2], &asset()).unwrap(),
        XllStatus::Decoded
    );
    let [left, _] = reconstruct(&mut decoder);
    assert_eq!(left, signal[0][FRAME_SAMPLES..2 * FRAME_SAMPLES]);
    // Sans synchronisation annoncée, une composante qui ne commence pas par elle attend.
    let mut decoder = XllDecoder::new();
    assert_eq!(decoder.parse(tail, &asset()).unwrap(), XllStatus::Waiting);
}

#[test]
fn never_panics_on_corrupted_frames() {
    let (frames, _) = frames();
    let mut seed = 7u32;
    let mut output = XllOutput::new();
    for round in 0..2000 {
        let mut frame = frames[round % 3].clone();
        for _ in 0..1 + round % 5 {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            let at = 4 + (seed >> 8) as usize % (frame.len() - 4);
            frame[at] ^= 1 << (seed % 8);
        }
        frame.truncate(frame.len() - round % 7);
        let mut decoder = XllDecoder::new();
        if let Ok(XllStatus::Decoded) = decoder.parse(&frame, &asset()) {
            let _ = decoder.filter(None, round % 2 == 0, &mut output);
        }
    }
}

#[test]
fn maps_signed_codes_and_rounds_products() {
    let mut reader = BitReader::new(&[0b0000_0001, 0b0000_0010]);
    assert_eq!(read_linear(&mut reader, 8).unwrap(), -1);
    assert_eq!(read_linear(&mut reader, 8).unwrap(), 1);
    assert_eq!(mul(3, 1 << 15, 16), 2);
    assert_eq!(mul(-3, 1 << 15, 16), -1);
}

/// Paramètres XLL des paquets de `DTS_XLL_IN` (diagnostic).
#[test]
#[ignore]
fn print_xll_parameters() {
    let Some(input) = std::env::var_os("DTS_XLL_IN") else {
        return;
    };
    let bytes = std::fs::read(input).unwrap();
    let start = bytes
        .windows(8)
        .position(|w| w == b"STRMDATA")
        .map_or(0, |position| position + 16);
    let end = bytes.len() as u64;
    let (mut stream, _) =
        DtsStream::open(Box::new(std::io::Cursor::new(bytes)), start as u64, end).unwrap();
    let mut exss = ExssParser::default();
    let mut xll = XllDecoder::new();
    let mut count = 0;
    while let Some(mark) = stream.next_frame(true).unwrap() {
        let data = stream.frame_data().to_vec();
        let position = (0..data.len().saturating_sub(4))
            .step_by(4)
            .find(|&at| u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) == EXSS_SYNC);
        let Some(position) = position else { continue };
        let Ok((_, asset)) = exss.parse(&data[position..]) else {
            continue;
        };
        let exss_data = &data[position..];
        let component = &exss_data[asset.xll.offset..asset.xll.offset + asset.xll.size];
        let status = xll.parse(component, &asset);
        print!(
            "paquet {count} @{} : {status:?} taille {} délai {} sync {}",
            mark.offset, asset.xll.size, asset.xll_delay_frames, asset.xll_sync_offset
        );
        if matches!(status, Ok(XllStatus::Decoded)) {
            print!(
                " trame {} seg {}×{} lsb {} fixe {}",
                xll.frame_size,
                xll.segments,
                xll.segment_samples,
                xll.scalable_lsbs,
                xll.fixed_lsb_width
            );
            for chset in &xll.chsets[..xll.chset_count] {
                print!(
                    " | {} can. masque {:#x} rés {:#x} pcm {} sto {} f {} bandes {} prim {} hier {} dmix {} decor {:?} ordre {:?} coef {:?} adapt {:?} fixe {:?} lsbs {:?} adj {:?} lsbsize {}",
                    chset.channels,
                    chset.mask,
                    chset.residual_encode,
                    chset.pcm_bits,
                    chset.storage_bits,
                    chset.frequency,
                    chset.band_count,
                    chset.primary,
                    chset.hierarchical,
                    chset.downmix_embedded,
                    chset.bands[0].decorrelation,
                    &chset.bands[0].original_order[..chset.channels],
                    &chset.bands[0].decorrelation_coefficients[..chset.channels / 2],
                    &chset.bands[0].adaptive_order[..chset.channels],
                    &chset.bands[0].fixed_order[..chset.channels],
                    &chset.bands[0].scalable_lsbs[..chset.channels],
                    &chset.bands[0].bit_width_adjust[..chset.channels],
                    chset.bands[0].lsb_section_size,
                );
            }
        }
        println!();
        count += 1;
        if count > 8 {
            break;
        }
    }
}
