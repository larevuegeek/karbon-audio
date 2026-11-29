//! Construction de petits fichiers Matroska pour les tests.

/// Élément EBML : identifiant (avec marqueur) et taille sur 8 octets.
pub(crate) fn element(id: u32, payload: &[u8]) -> Vec<u8> {
    let mut bytes: Vec<u8> = id.to_be_bytes().into_iter().skip_while(|&byte| byte == 0).collect();
    bytes.push(0x01);
    bytes.extend(&(payload.len() as u64).to_be_bytes()[1..]);
    bytes.extend_from_slice(payload);
    bytes
}

/// Élément de taille inconnue (flux en direct).
pub(crate) fn open_element(id: u32) -> Vec<u8> {
    let mut bytes: Vec<u8> = id.to_be_bytes().into_iter().skip_while(|&byte| byte == 0).collect();
    bytes.push(0xFF);
    bytes
}

pub(crate) fn uint(id: u32, value: u64) -> Vec<u8> {
    element(id, &value.to_be_bytes())
}

pub(crate) fn float(id: u32, value: f64) -> Vec<u8> {
    element(id, &value.to_be_bytes())
}

/// Piste audio : numéro 1, codec, fréquence, canaux, profondeur, éléments supplémentaires.
pub(crate) fn audio_track(codec: &str, private: &[u8], rate: f64, channels: u64, bits: u64, extra: &[Vec<u8>]) -> Vec<u8> {
    let audio = [float(0xB5, rate), uint(0x9F, channels), uint(0x6264, bits)].concat();
    let mut entry = [uint(0xD7, 1), uint(0x83, 2), element(0x86, codec.as_bytes()), element(0xE1, &audio)].concat();
    if !private.is_empty() {
        entry.extend(element(0x63A2, private));
    }
    entry.extend(extra.concat());
    element(0xAE, &entry)
}

/// Bloc simple de la piste 1 sans laçage.
pub(crate) fn simple_block(relative: i16, frame: &[u8]) -> Vec<u8> {
    let mut payload = vec![0x81];
    payload.extend(relative.to_be_bytes());
    payload.push(0x80);
    payload.extend_from_slice(frame);
    element(0xA3, &payload)
}

/// Bloc simple de la piste 1 avec laçage Xiph.
pub(crate) fn xiph_laced_block(relative: i16, frames: &[&[u8]]) -> Vec<u8> {
    let mut payload = vec![0x81];
    payload.extend(relative.to_be_bytes());
    payload.push(0x80 | (1 << 1));
    payload.push((frames.len() - 1) as u8);
    for frame in &frames[..frames.len() - 1] {
        let mut size = frame.len();
        while size >= 255 {
            payload.push(255);
            size -= 255;
        }
        payload.push(size as u8);
    }
    for frame in frames {
        payload.extend_from_slice(frame);
    }
    element(0xA3, &payload)
}

pub(crate) fn cluster(time: u64, blocks: &[Vec<u8>]) -> Vec<u8> {
    let mut payload = uint(0xE7, time);
    payload.extend(blocks.concat());
    element(0x1F43_B675, &payload)
}

/// Fichier complet : en-tête EBML, Info, Tracks, éventuels Cues, puis les clusters.
pub(crate) fn file(doc_type: &str, tracks: &[Vec<u8>], cues: Option<Vec<u8>>, clusters: &[Vec<u8>]) -> Vec<u8> {
    let header = element(0x1A45_DFA3, &element(0x4282, doc_type.as_bytes()));
    let info = element(0x1549_A966, &uint(0x2A_D7B1, 1_000_000));
    let mut segment = info;
    segment.extend(element(0x1654_AE6B, &tracks.concat()));
    if let Some(cues) = cues {
        segment.extend(cues);
    }
    segment.extend(clusters.concat());
    [header, element(0x1853_8067, &segment)].concat()
}
