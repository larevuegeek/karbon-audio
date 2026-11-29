//! Affiche les tags et les propriétés audio d'un fichier : `cargo run --example tags -- piste.mp3`, ou d'une piste
//! d'image SACD : `cargo run --example tags -- disque.iso stereo/3`.
use karbon_audio::decoder::TrackId;
use karbon_audio::metadata::read_track_metadata;
use karbon_audio::tags::PictureData;

fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("chemin du fichier attendu");
    let track: TrackId = args.next().map_or(Ok(TrackId::WHOLE), |id| id.parse()).expect("piste invalide (1, stereo/3, multichannel/3)");
    let metadata = read_track_metadata(&path, track)?;
    let properties = &metadata.properties;
    println!(
        "{:?} / {:?} : {} Hz, {} canaux, {:?}, durée {:?}{}, {} kbit/s",
        properties.format,
        properties.codec,
        properties.sample_rate,
        properties.channels,
        properties.sample_format,
        properties.duration(),
        if properties.frames_estimated { " (estimée)" } else { "" },
        properties.bitrate().map_or(0, |bitrate| bitrate / 1000)
    );
    let tags = &metadata.tags;
    for item in tags.items() {
        println!("{} = {:?}", item.key, item.values);
    }
    for picture in &tags.pictures {
        let data = match &picture.data {
            PictureData::Loaded(bytes) => format!("{} octets en mémoire", bytes.len()),
            PictureData::Deferred { offset, len } => format!("{len} octets à la position {offset}"),
        };
        println!("image {:?} {} {:?} : {data}", picture.kind, picture.mime, picture.description);
    }
    Ok(())
}
