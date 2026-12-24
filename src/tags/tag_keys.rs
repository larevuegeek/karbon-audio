//! Correspondance entre les noms natifs des champs et `TagKey`, d'après les usages de
//! MusicBrainz Picard, foobar2000 et Mp3tag (table « Tag Mapping » de Hydrogenaudio).

use super::tag_model::TagKey;

/// Frames texte d'ID3v2.3 / 2.4 (les frames 2.2 sont d'abord renommées).
const ID3V2_FRAMES: [(&str, TagKey); 37] = [
    ("TIT2", TagKey::Title),
    ("TSOT", TagKey::TitleSort),
    ("TIT3", TagKey::Subtitle),
    ("TALB", TagKey::Album),
    ("TSOA", TagKey::AlbumSort),
    ("TSST", TagKey::DiscSubtitle),
    ("TIT1", TagKey::Grouping),
    ("GRP1", TagKey::Grouping),
    ("MVNM", TagKey::Movement),
    ("MVIN", TagKey::MovementNumber),
    ("TPE1", TagKey::Artist),
    ("TSOP", TagKey::ArtistSort),
    ("TPE2", TagKey::AlbumArtist),
    ("TSO2", TagKey::AlbumArtistSort),
    ("TCOM", TagKey::Composer),
    ("TSOC", TagKey::ComposerSort),
    ("TPE3", TagKey::Conductor),
    ("TEXT", TagKey::Lyricist),
    ("TPE4", TagKey::Remixer),
    ("TPUB", TagKey::Label),
    ("TRCK", TagKey::TrackNumber),
    ("TPOS", TagKey::DiscNumber),
    ("TDRC", TagKey::Date),
    ("TYER", TagKey::Date),
    ("TDOR", TagKey::OriginalDate),
    ("TORY", TagKey::OriginalDate),
    ("TCON", TagKey::Genre),
    ("TMOO", TagKey::Mood),
    ("TBPM", TagKey::Bpm),
    ("TKEY", TagKey::InitialKey),
    ("TCOP", TagKey::Copyright),
    ("TLAN", TagKey::Language),
    ("TSRC", TagKey::Isrc),
    ("TCMP", TagKey::Compilation),
    ("TENC", TagKey::EncodedBy),
    ("TSSE", TagKey::EncoderSettings),
    ("TMED", TagKey::Media),
];

/// Identifiants ID3v2.2 (3 caractères) → ID3v2.3.
const ID3V22_FRAMES: [(&str, &str); 46] = [
    ("TT1", "TIT1"),
    ("TT2", "TIT2"),
    ("TT3", "TIT3"),
    ("TAL", "TALB"),
    ("TP1", "TPE1"),
    ("TP2", "TPE2"),
    ("TP3", "TPE3"),
    ("TP4", "TPE4"),
    ("TCM", "TCOM"),
    ("TXT", "TEXT"),
    ("TPB", "TPUB"),
    ("TRK", "TRCK"),
    ("TPA", "TPOS"),
    ("TYE", "TYER"),
    ("TDA", "TDAT"),
    ("TIM", "TIME"),
    ("TOR", "TORY"),
    ("TCO", "TCON"),
    ("TBP", "TBPM"),
    ("TKE", "TKEY"),
    ("TCR", "TCOP"),
    ("TLA", "TLAN"),
    ("TRC", "TSRC"),
    ("TEN", "TENC"),
    ("TSS", "TSSE"),
    ("TMT", "TMED"),
    ("TXX", "TXXX"),
    ("COM", "COMM"),
    ("ULT", "USLT"),
    ("PIC", "APIC"),
    ("UFI", "UFID"),
    ("TCP", "TCMP"),
    ("TS2", "TSO2"),
    ("TSA", "TSOA"),
    ("TSP", "TSOP"),
    ("TST", "TSOT"),
    ("TSC", "TSOC"),
    ("TOA", "TOPE"),
    ("TOL", "TOLY"),
    ("TOT", "TOAL"),
    ("TLE", "TLEN"),
    ("TFT", "TFLT"),
    ("TOF", "TOFN"),
    ("TSI", "TSIZ"),
    ("WXX", "WXXX"),
    ("POP", "POPM"),
];

/// Nom ID3v2.3 d'une frame ID3v2.2 (inchangé s'il est inconnu).
pub(crate) fn id3v22_to_id3v23(id: &str) -> String {
    ID3V22_FRAMES.iter().find(|(old, _)| *old == id).map_or_else(|| id.to_string(), |(_, new)| (*new).to_string())
}

/// Champ d'une frame texte ID3v2 ; les frames sans équivalent commun gardent leur nom.
pub(crate) fn id3v2_frame_key(id: &str) -> TagKey {
    ID3V2_FRAMES.iter().find(|(frame, _)| *frame == id).map_or_else(|| TagKey::Native(id.to_string()), |(_, key)| key.clone())
}

/// Descriptions des frames `TXXX` reconnues (comparaison sans casse).
const TXXX_KEYS: [(&str, TagKey); 25] = [
    ("MusicBrainz Album Id", TagKey::MusicBrainzAlbumId),
    ("MusicBrainz Artist Id", TagKey::MusicBrainzArtistId),
    ("MusicBrainz Album Artist Id", TagKey::MusicBrainzAlbumArtistId),
    ("MusicBrainz Release Group Id", TagKey::MusicBrainzReleaseGroupId),
    ("MusicBrainz Release Track Id", TagKey::MusicBrainzReleaseTrackId),
    ("MusicBrainz Work Id", TagKey::MusicBrainzWorkId),
    ("MusicBrainz Disc Id", TagKey::MusicBrainzDiscId),
    ("MusicBrainz Track Id", TagKey::MusicBrainzTrackId),
    ("Acoustid Id", TagKey::AcoustidId),
    ("BARCODE", TagKey::Barcode),
    ("CATALOGNUMBER", TagKey::CatalogNumber),
    ("SCRIPT", TagKey::Script),
    ("WORK", TagKey::Work),
    ("ALBUMARTISTSORT", TagKey::AlbumArtistSort),
    ("ORIGINALDATE", TagKey::OriginalDate),
    ("REPLAYGAIN_TRACK_GAIN", TagKey::ReplayGainTrackGain),
    ("REPLAYGAIN_TRACK_PEAK", TagKey::ReplayGainTrackPeak),
    ("REPLAYGAIN_ALBUM_GAIN", TagKey::ReplayGainAlbumGain),
    ("REPLAYGAIN_ALBUM_PEAK", TagKey::ReplayGainAlbumPeak),
    ("DISCSUBTITLE", TagKey::DiscSubtitle),
    ("MOVEMENTTOTAL", TagKey::MovementTotal),
    ("TOTALTRACKS", TagKey::TrackTotal),
    ("TOTALDISCS", TagKey::DiscTotal),
    ("LABEL", TagKey::Label),
    ("MEDIA", TagKey::Media),
];

/// Champ d'une frame `TXXX` : noms de Picard, puis noms communs (`PERFORMER`, …) ; sinon
/// la description telle quelle, pour qu'un champ écrit sous ce nom se relise sous le même.
/// Une description qui ressemble à un identifiant de frame texte ou URL (`TEST`, `WXYZ`,
/// que l'écriture prendrait pour une frame) ou à un nom préfixé
/// (`COMM:…`) garde le préfixe `TXXX:`, faute de quoi elle serait réécrite autrement.
pub(crate) fn id3v2_txxx_key(description: &str) -> TagKey {
    if let Some((_, key)) = TXXX_KEYS.iter().find(|(name, _)| name.eq_ignore_ascii_case(description)) {
        return key.clone();
    }
    match text_key(description) {
        TagKey::Native(_) => {
            let frame_like = description.len() == 4
                && (description.starts_with('T') || description.starts_with('W'))
                && description.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit());
            let prefixed = ["TXXX:", "COMM:", "WXXX:", "TIPL:", "IPLS:"].iter().any(|prefix| description.starts_with(prefix));
            if frame_like || prefixed || description.is_empty() { TagKey::Native(format!("TXXX:{description}")) } else { TagKey::Native(description.to_string()) }
        }
        key => key,
    }
}

/// Atomes texte et numériques de l'`ilst` MP4 (iTunes) ; `©` est l'octet 0xA9.
const MP4_ITEMS: [(&[u8; 4], TagKey); 27] = [
    (b"\xA9nam", TagKey::Title),
    (b"\xA9ART", TagKey::Artist),
    (b"aART", TagKey::AlbumArtist),
    (b"\xA9alb", TagKey::Album),
    (b"\xA9wrt", TagKey::Composer),
    (b"\xA9gen", TagKey::Genre),
    (b"\xA9day", TagKey::Date),
    (b"\xA9cmt", TagKey::Comment),
    (b"\xA9lyr", TagKey::Lyrics),
    (b"\xA9grp", TagKey::Grouping),
    (b"\xA9wrk", TagKey::Work),
    (b"\xA9mvn", TagKey::Movement),
    (b"\xA9mvi", TagKey::MovementNumber),
    (b"\xA9mvc", TagKey::MovementTotal),
    (b"\xA9too", TagKey::Encoder),
    (b"\xA9enc", TagKey::EncodedBy),
    (b"\xA9con", TagKey::Conductor),
    (b"\xA9st3", TagKey::Subtitle),
    (b"cprt", TagKey::Copyright),
    (b"desc", TagKey::Description),
    (b"soal", TagKey::AlbumSort),
    (b"soar", TagKey::ArtistSort),
    (b"soaa", TagKey::AlbumArtistSort),
    (b"sonm", TagKey::TitleSort),
    (b"soco", TagKey::ComposerSort),
    (b"tmpo", TagKey::Bpm),
    (b"cpil", TagKey::Compilation),
];

/// Champ d'un atome de l'`ilst` ; les atomes inconnus gardent leur nom.
pub(crate) fn mp4_item_key(atom: &[u8; 4]) -> TagKey {
    MP4_ITEMS
        .iter()
        .find(|(name, _)| *name == atom)
        .map_or_else(|| TagKey::Native(atom.iter().map(|&byte| char::from(byte)).collect()), |(_, key)| key.clone())
}

/// Atome `ilst` d'un champ commun, s'il en a un.
pub(crate) fn mp4_item_atom(key: &TagKey) -> Option<[u8; 4]> {
    MP4_ITEMS.iter().find(|(_, known)| known == key).map(|(atom, _)| **atom)
}

/// Atome écrit en entier (`tmpo`, `cpil`, mouvements) plutôt qu'en texte.
pub(crate) fn mp4_integer_atom(atom: &[u8; 4]) -> Option<usize> {
    match atom {
        b"tmpo" | b"\xA9mvi" | b"\xA9mvc" => Some(2),
        b"cpil" => Some(1),
        _ => None,
    }
}

/// Champ libre (`----`, `com.apple.iTunes:nom`) : noms de Picard, puis noms communs.
pub(crate) fn mp4_freeform_key(name: &str) -> TagKey {
    match id3v2_txxx_key(name) {
        TagKey::Native(_) => TagKey::Native(name.to_string()),
        key => key,
    }
}

/// Attributs ASF (Windows Media) reconnus (comparaison sans casse).
const ASF_ATTRIBUTES: [(&str, TagKey); 42] = [
    ("Title", TagKey::Title),
    ("Author", TagKey::Artist),
    ("Copyright", TagKey::Copyright),
    ("Description", TagKey::Comment),
    ("WM/AlbumTitle", TagKey::Album),
    ("WM/AlbumArtist", TagKey::AlbumArtist),
    ("WM/Composer", TagKey::Composer),
    ("WM/Conductor", TagKey::Conductor),
    ("WM/Writer", TagKey::Lyricist),
    ("WM/Producer", TagKey::Producer),
    ("WM/ModifiedBy", TagKey::Remixer),
    ("WM/Genre", TagKey::Genre),
    ("WM/Year", TagKey::Date),
    ("WM/OriginalReleaseYear", TagKey::OriginalDate),
    ("WM/TrackNumber", TagKey::TrackNumber),
    ("WM/PartOfSet", TagKey::DiscNumber),
    ("WM/Lyrics", TagKey::Lyrics),
    ("WM/ContentGroupDescription", TagKey::Grouping),
    ("WM/SubTitle", TagKey::Subtitle),
    ("WM/SetSubTitle", TagKey::DiscSubtitle),
    ("WM/Publisher", TagKey::Label),
    ("WM/EncodedBy", TagKey::EncodedBy),
    ("WM/EncodingSettings", TagKey::EncoderSettings),
    ("WM/ToolName", TagKey::Encoder),
    ("WM/ISRC", TagKey::Isrc),
    ("WM/Barcode", TagKey::Barcode),
    ("WM/CatalogNo", TagKey::CatalogNumber),
    ("WM/BeatsPerMinute", TagKey::Bpm),
    ("WM/Mood", TagKey::Mood),
    ("WM/InitialKey", TagKey::InitialKey),
    ("WM/Language", TagKey::Language),
    ("WM/IsCompilation", TagKey::Compilation),
    ("WM/AlbumSortOrder", TagKey::AlbumSort),
    ("WM/ArtistSortOrder", TagKey::ArtistSort),
    ("WM/AlbumArtistSortOrder", TagKey::AlbumArtistSort),
    ("WM/TitleSortOrder", TagKey::TitleSort),
    ("WM/ComposerSortOrder", TagKey::ComposerSort),
    ("MusicBrainz/Track Id", TagKey::MusicBrainzTrackId),
    ("MusicBrainz/Album Id", TagKey::MusicBrainzAlbumId),
    ("MusicBrainz/Artist Id", TagKey::MusicBrainzArtistId),
    ("MusicBrainz/Album Artist Id", TagKey::MusicBrainzAlbumArtistId),
    ("Acoustid/Id", TagKey::AcoustidId),
];

/// Nom d'attribut ASF d'un champ : table Windows Media, identifiants MusicBrainz, sinon le
/// nom canonique (ou natif).
pub(crate) fn asf_attribute_name(key: &TagKey) -> String {
    if let TagKey::Native(name) = key {
        return name.clone();
    }
    if let Some((name, _)) = ASF_ATTRIBUTES.iter().find(|(_, known)| known == key) {
        return (*name).to_string();
    }
    let description = id3v2_txxx_description(key);
    match description.strip_prefix("MusicBrainz ") {
        Some(rest) => format!("MusicBrainz/{rest}"),
        None => description,
    }
}

/// Champ d'un attribut ASF : table Windows Media, puis noms communs ; sinon le nom tel quel.
pub(crate) fn asf_attribute_key(name: &str) -> TagKey {
    if let Some((_, key)) = ASF_ATTRIBUTES.iter().find(|(attribute, _)| attribute.eq_ignore_ascii_case(name)) {
        return key.clone();
    }
    if let Some(rest) = name.strip_prefix("MusicBrainz/") {
        let key = id3v2_txxx_key(&format!("MusicBrainz {rest}"));
        if !matches!(key, TagKey::Native(_)) {
            return key;
        }
    }
    match text_key(name) {
        TagKey::Native(_) => TagKey::Native(name.to_string()),
        key => key,
    }
}

/// Sous-chunks de `LIST`/`INFO` (RIFF).
const RIFF_INFO: [(&[u8; 4], TagKey); 14] = [
    (b"INAM", TagKey::Title),
    (b"IART", TagKey::Artist),
    (b"IPRD", TagKey::Album),
    (b"ICMT", TagKey::Comment),
    (b"ICRD", TagKey::Date),
    (b"IGNR", TagKey::Genre),
    (b"ITRK", TagKey::TrackNumber),
    (b"IPRT", TagKey::TrackNumber),
    (b"ICOP", TagKey::Copyright),
    (b"ISFT", TagKey::Encoder),
    (b"IENG", TagKey::Engineer),
    (b"ITCH", TagKey::EncodedBy),
    (b"ILNG", TagKey::Language),
    (b"ISRC", TagKey::Isrc),
];

/// Champ d'un sous-chunk `INFO` ; les autres gardent leur identifiant.
pub(crate) fn riff_info_key(id: &[u8; 4]) -> TagKey {
    RIFF_INFO
        .iter()
        .find(|(name, _)| *name == id)
        .map_or_else(|| TagKey::Native(id.iter().map(|&byte| char::from(byte)).collect()), |(_, key)| key.clone())
}

/// Sous-chunk `INFO` d'un champ (le premier de la table) ; `Native` de 4 caractères
/// majuscules gardé tel quel.
pub(crate) fn riff_info_id(key: &TagKey) -> Option<[u8; 4]> {
    if let TagKey::Native(name) = key {
        let bytes: [u8; 4] = name.as_bytes().try_into().ok()?;
        return bytes.iter().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit()).then_some(bytes);
    }
    RIFF_INFO.iter().find(|(_, known)| known == key).map(|(id, _)| **id)
}

/// Clé `info` CAF d'un champ : nom d'Apple, sinon le nom canonique en minuscules.
pub(crate) fn caf_info_name(key: &TagKey) -> String {
    match key {
        TagKey::Native(name) => name.clone(),
        _ => CAF_INFO.iter().find(|(_, known)| known == key).map_or_else(|| key.name().to_ascii_lowercase(), |(name, _)| (*name).to_string()),
    }
}

/// Clés du chunk `info` de CAF (CAFInfoStrings d'Apple).
const CAF_INFO: [(&str, TagKey); 15] = [
    ("title", TagKey::Title),
    ("artist", TagKey::Artist),
    ("album", TagKey::Album),
    ("track number", TagKey::TrackNumber),
    ("year", TagKey::Date),
    ("recorded date", TagKey::Date),
    ("genre", TagKey::Genre),
    ("composer", TagKey::Composer),
    ("lyricist", TagKey::Lyricist),
    ("comments", TagKey::Comment),
    ("copyright", TagKey::Copyright),
    ("encoding application", TagKey::Encoder),
    ("tempo", TagKey::Bpm),
    ("key signature", TagKey::InitialKey),
    ("album artist", TagKey::AlbumArtist),
];

/// Champ d'une clé CAF : table d'Apple, puis noms communs ; sinon la clé telle quelle.
pub(crate) fn caf_info_key(name: &str) -> TagKey {
    if let Some((_, key)) = CAF_INFO.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)) {
        return key.clone();
    }
    match text_key(name) {
        TagKey::Native(_) => TagKey::Native(name.to_string()),
        key => key,
    }
}

/// Champ d'un `SimpleTag` Matroska selon le niveau visé (30 piste, 50 album, 60 et plus
/// coffret) ; `None` pour les champs d'un niveau supérieur sans équivalent.
pub(crate) fn matroska_tag_key(name: &str, level: u64) -> Option<TagKey> {
    let upper = name.trim().to_ascii_uppercase();
    // Statistiques écrites par mkvmerge et FFmpeg, sans rapport avec l'œuvre.
    if matches!(upper.as_str(), "DURATION" | "BPS" | "NUMBER_OF_FRAMES" | "NUMBER_OF_BYTES") || upper.starts_with("_STATISTICS") {
        return None;
    }
    if level >= 60 {
        return (upper == "TOTAL_PARTS").then_some(TagKey::DiscTotal);
    }
    let album = level >= 50;
    let key = match upper.as_str() {
        "TITLE" if album => TagKey::Album,
        "ARTIST" if album => TagKey::AlbumArtist,
        "PART_NUMBER" if album => TagKey::DiscNumber,
        "PART_NUMBER" => TagKey::TrackNumber,
        "TOTAL_PARTS" if album => TagKey::TrackTotal,
        "REPLAYGAIN_GAIN" if album => TagKey::ReplayGainAlbumGain,
        "REPLAYGAIN_GAIN" => TagKey::ReplayGainTrackGain,
        "REPLAYGAIN_PEAK" if album => TagKey::ReplayGainAlbumPeak,
        "REPLAYGAIN_PEAK" => TagKey::ReplayGainTrackPeak,
        "ALBUM_ARTIST" => TagKey::AlbumArtist,
        "LEAD_PERFORMER" => TagKey::Performer,
        "DATE_RELEASED" => TagKey::Date,
        "CATALOG_NUMBER" => TagKey::CatalogNumber,
        "PUBLISHER" => TagKey::Label,
        "MIXED_BY" => TagKey::Mixer,
        "REMIXED_BY" => TagKey::Remixer,
        "ENCODER_SETTINGS" => TagKey::EncoderSettings,
        _ => text_key(&upper),
    };
    Some(key)
}

/// Frame texte écrite pour un champ (`None` : `TXXX` ou frame dédiée). En 2.3, les frames
/// propres à 2.4 sont remplacées par `TXXX`, sauf les tris que iTunes écrit en 2.3 aussi.
pub(crate) fn id3v2_text_frame(key: &TagKey, v24: bool) -> Option<&'static str> {
    let frame = match key {
        TagKey::Title => "TIT2",
        TagKey::TitleSort => "TSOT",
        TagKey::Subtitle => "TIT3",
        TagKey::Album => "TALB",
        TagKey::AlbumSort => "TSOA",
        TagKey::DiscSubtitle if v24 => "TSST",
        TagKey::Grouping => "TIT1",
        TagKey::Movement => "MVNM",
        TagKey::Artist => "TPE1",
        TagKey::ArtistSort => "TSOP",
        TagKey::AlbumArtist => "TPE2",
        TagKey::AlbumArtistSort => "TSO2",
        TagKey::Composer => "TCOM",
        TagKey::ComposerSort => "TSOC",
        TagKey::Conductor => "TPE3",
        TagKey::Lyricist => "TEXT",
        TagKey::Remixer => "TPE4",
        TagKey::Label => "TPUB",
        TagKey::Genre => "TCON",
        TagKey::Mood if v24 => "TMOO",
        TagKey::Bpm => "TBPM",
        TagKey::InitialKey => "TKEY",
        TagKey::Copyright => "TCOP",
        TagKey::Language => "TLAN",
        TagKey::Isrc => "TSRC",
        TagKey::Compilation => "TCMP",
        TagKey::EncodedBy => "TENC",
        TagKey::EncoderSettings => "TSSE",
        TagKey::Media => "TMED",
        _ => return None,
    };
    Some(frame)
}

/// Description `TXXX` d'un champ : nom de Picard s'il en a un, sinon le nom canonique.
pub(crate) fn id3v2_txxx_description(key: &TagKey) -> String {
    match key {
        TagKey::Native(name) => name.strip_prefix("TXXX:").unwrap_or(name).to_string(),
        _ => TXXX_KEYS.iter().find(|(_, known)| known == key).map_or_else(|| key.name().to_string(), |(name, _)| (*name).to_string()),
    }
}

/// Rôle `TIPL` / `IPLS` d'un champ.
pub(crate) fn involvement_role(key: &TagKey) -> Option<String> {
    let role = match key {
        TagKey::Arranger => "arranger",
        TagKey::Engineer => "engineer",
        TagKey::Producer => "producer",
        TagKey::DjMixer => "DJ-mix",
        TagKey::Mixer => "mix",
        TagKey::Native(name) => return name.strip_prefix("TIPL:").or_else(|| name.strip_prefix("IPLS:")).map(str::to_string),
        _ => return None,
    };
    Some(role.to_string())
}

/// Rôles des frames TIPL / IPLS.
pub(crate) fn involvement_key(role: &str) -> Option<TagKey> {
    match role.to_ascii_lowercase().as_str() {
        "arranger" => Some(TagKey::Arranger),
        "engineer" => Some(TagKey::Engineer),
        "producer" => Some(TagKey::Producer),
        "dj-mix" => Some(TagKey::DjMixer),
        "mix" => Some(TagKey::Mixer),
        "composer" => Some(TagKey::Composer),
        "lyricist" => Some(TagKey::Lyricist),
        _ => None,
    }
}

/// Tous les champs communs, pour la recherche par nom canonique.
const COMMON_KEYS: [TagKey; 65] = [
    TagKey::Title,
    TagKey::TitleSort,
    TagKey::Subtitle,
    TagKey::Album,
    TagKey::AlbumSort,
    TagKey::DiscSubtitle,
    TagKey::Grouping,
    TagKey::Work,
    TagKey::Movement,
    TagKey::MovementNumber,
    TagKey::MovementTotal,
    TagKey::Artist,
    TagKey::ArtistSort,
    TagKey::AlbumArtist,
    TagKey::AlbumArtistSort,
    TagKey::Composer,
    TagKey::ComposerSort,
    TagKey::Conductor,
    TagKey::Lyricist,
    TagKey::Writer,
    TagKey::Arranger,
    TagKey::Producer,
    TagKey::Engineer,
    TagKey::Remixer,
    TagKey::DjMixer,
    TagKey::Mixer,
    TagKey::Performer,
    TagKey::Label,
    TagKey::TrackNumber,
    TagKey::TrackTotal,
    TagKey::DiscNumber,
    TagKey::DiscTotal,
    TagKey::Date,
    TagKey::OriginalDate,
    TagKey::Genre,
    TagKey::Mood,
    TagKey::Bpm,
    TagKey::InitialKey,
    TagKey::Comment,
    TagKey::Description,
    TagKey::Lyrics,
    TagKey::Copyright,
    TagKey::Language,
    TagKey::Script,
    TagKey::Isrc,
    TagKey::Barcode,
    TagKey::CatalogNumber,
    TagKey::Compilation,
    TagKey::EncodedBy,
    TagKey::Encoder,
    TagKey::EncoderSettings,
    TagKey::Media,
    TagKey::ReplayGainTrackGain,
    TagKey::ReplayGainTrackPeak,
    TagKey::ReplayGainAlbumGain,
    TagKey::ReplayGainAlbumPeak,
    TagKey::MusicBrainzTrackId,
    TagKey::MusicBrainzReleaseTrackId,
    TagKey::MusicBrainzAlbumId,
    TagKey::MusicBrainzArtistId,
    TagKey::MusicBrainzAlbumArtistId,
    TagKey::MusicBrainzReleaseGroupId,
    TagKey::MusicBrainzWorkId,
    TagKey::MusicBrainzDiscId,
    TagKey::AcoustidId,
];

/// Autres noms en usage dans les commentaires Vorbis et APEv2 (en majuscules).
const ALIASES: [(&str, TagKey); 25] = [
    ("TOTALTRACKS", TagKey::TrackTotal),
    ("TOTALDISCS", TagKey::DiscTotal),
    ("DISKTOTAL", TagKey::DiscTotal),
    ("DISK", TagKey::DiscNumber),
    ("DISKNUMBER", TagKey::DiscNumber),
    ("ALBUM ARTIST", TagKey::AlbumArtist),
    ("YEAR", TagKey::Date),
    ("TRACK", TagKey::TrackNumber),
    ("DISC", TagKey::DiscNumber),
    ("ORGANIZATION", TagKey::Label),
    ("PUBLISHER", TagKey::Label),
    ("ENCODED-BY", TagKey::EncodedBy),
    ("ENCODED BY", TagKey::EncodedBy),
    ("ENCODING", TagKey::EncoderSettings),
    ("ENCODER SETTINGS", TagKey::EncoderSettings),
    ("UNSYNCEDLYRICS", TagKey::Lyrics),
    ("UNSYNCED LYRICS", TagKey::Lyrics),
    ("INITIALKEY", TagKey::InitialKey),
    ("INITIAL_KEY", TagKey::InitialKey),
    ("EAN/UPC", TagKey::Barcode),
    ("UPC", TagKey::Barcode),
    ("CATALOG", TagKey::CatalogNumber),
    ("LABELNO", TagKey::CatalogNumber),
    ("ARTIST SORT", TagKey::ArtistSort),
    ("MUSICBRAINZ_RELEASETRACK_ID", TagKey::MusicBrainzReleaseTrackId),
];

/// Champ d'un commentaire Vorbis ou d'un item APEv2 (noms sans casse) ; les autres gardent
/// leur nom en majuscules.
pub(crate) fn text_key(name: &str) -> TagKey {
    let upper = name.trim().to_ascii_uppercase();
    if let Some(key) = COMMON_KEYS.iter().find(|key| key.name() == upper) {
        return key.clone();
    }
    if let Some((_, key)) = ALIASES.iter().find(|(alias, _)| *alias == upper) {
        return key.clone();
    }
    TagKey::Native(upper)
}

/// Genres numérotés d'ID3v1 et de l'extension Winamp (0 à 191).
pub(crate) const ID3V1_GENRES: [&str; 192] = [
    "Blues", "Classic Rock", "Country", "Dance", "Disco", "Funk", "Grunge", "Hip-Hop", "Jazz", "Metal", "New Age", "Oldies", "Other", "Pop",
    "R&B", "Rap", "Reggae", "Rock", "Techno", "Industrial", "Alternative", "Ska", "Death Metal", "Pranks", "Soundtrack", "Euro-Techno",
    "Ambient", "Trip-Hop", "Vocal", "Jazz+Funk", "Fusion", "Trance", "Classical", "Instrumental", "Acid", "House", "Game", "Sound Clip",
    "Gospel", "Noise", "AlternRock", "Bass", "Soul", "Punk", "Space", "Meditative", "Instrumental Pop", "Instrumental Rock", "Ethnic",
    "Gothic", "Darkwave", "Techno-Industrial", "Electronic", "Pop-Folk", "Eurodance", "Dream", "Southern Rock", "Comedy", "Cult",
    "Gangsta", "Top 40", "Christian Rap", "Pop/Funk", "Jungle", "Native American", "Cabaret", "New Wave", "Psychadelic", "Rave",
    "Showtunes", "Trailer", "Lo-Fi", "Tribal", "Acid Punk", "Acid Jazz", "Polka", "Retro", "Musical", "Rock & Roll", "Hard Rock", "Folk",
    "Folk-Rock", "National Folk", "Swing", "Fast Fusion", "Bebob", "Latin", "Revival", "Celtic", "Bluegrass", "Avantgarde", "Gothic Rock",
    "Progressive Rock", "Psychedelic Rock", "Symphonic Rock", "Slow Rock", "Big Band", "Chorus", "Easy Listening", "Acoustic", "Humour",
    "Speech", "Chanson", "Opera", "Chamber Music", "Sonata", "Symphony", "Booty Bass", "Primus", "Porn Groove", "Satire", "Slow Jam",
    "Club", "Tango", "Samba", "Folklore", "Ballad", "Power Ballad", "Rhythmic Soul", "Freestyle", "Duet", "Punk Rock", "Drum Solo",
    "A capella", "Euro-House", "Dance Hall", "Goa", "Drum & Bass", "Club-House", "Hardcore", "Terror", "Indie", "BritPop", "Negerpunk",
    "Polsk Punk", "Beat", "Christian Gangsta Rap", "Heavy Metal", "Black Metal", "Crossover", "Contemporary Christian", "Christian Rock",
    "Merengue", "Salsa", "Thrash Metal", "Anime", "JPop", "Synthpop", "Abstract", "Art Rock", "Baroque", "Bhangra", "Big Beat", "Breakbeat",
    "Chillout", "Downtempo", "Dub", "EBM", "Eclectic", "Electro", "Electroclash", "Emo", "Experimental", "Garage", "Global", "IDM",
    "Illbient", "Industro-Goth", "Jam Band", "Krautrock", "Leftfield", "Lounge", "Math Rock", "New Romantic", "Nu-Breakz", "Post-Punk",
    "Post-Rock", "Psytrance", "Shoegaze", "Space Rock", "Trop Rock", "World Music", "Neoclassical", "Audiobook", "Audio Theatre",
    "Neue Deutsche Welle", "Podcast", "Indie Rock", "G-Funk", "Dubstep", "Garage Rock", "Psybient",
];
