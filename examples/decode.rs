//! Décode un fichier et affiche son format et sa durée : `cargo run --example decode -- piste.flac`.
use karbon_audio::decoder::{DecoderOptions, open_audio_decoder};

fn main() -> std::io::Result<()> {
    let path = std::env::args().nth(1).expect("chemin du fichier attendu");
    let mut decoder = open_audio_decoder(&path, DecoderOptions::default())?;
    let spec = decoder.spec();
    println!("{} Hz, {} canaux, {:?}", spec.sample_rate, spec.channels, spec.format);
    let mut frames = 0u64;
    while let Some(block) = decoder.next_block()? {
        // Tampons planaires, un par canal : `int_plane`, `float_plane` ou `dsd_plane`.
        frames += block.frames as u64;
    }
    println!("{frames} trames, {:.2} s", frames as f64 / f64::from(spec.sample_rate));
    Ok(())
}
