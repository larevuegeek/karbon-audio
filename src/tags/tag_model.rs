//! Modèle commun des tags : des clés partagées par tous les formats (`TagKey`), plusieurs
//! valeurs par clé, les champs propres à un format conservés sous leur nom natif, et les
//! images avec leur type et leur position dans le fichier.

use std::fmt;

/// Champ d'un tag. Les noms suivent l'usage de MusicBrainz Picard et foobar2000 ; `Native`
/// garde un champ sans équivalent commun sous son nom dans le format : description d'un
/// `TXXX` (`FOO`), `COMM:description`, nom d'un champ libre MP4 (`iTunNORM`), `WM/Foo` en
/// ASF, `FOO` en Vorbis ou APEv2. Écrit sous ce nom, il se relit sous le même.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TagKey {
    Title,
    TitleSort,
    Subtitle,
    Album,
    AlbumSort,
    DiscSubtitle,
    Grouping,
    Work,
    Movement,
    MovementNumber,
    MovementTotal,
    Artist,
    ArtistSort,
    AlbumArtist,
    AlbumArtistSort,
    Composer,
    ComposerSort,
    Conductor,
    Lyricist,
    Writer,
    Arranger,
    Producer,
    Engineer,
    Remixer,
    DjMixer,
    Mixer,
    Performer,
    Label,
    TrackNumber,
    TrackTotal,
    DiscNumber,
    DiscTotal,
    Date,
    OriginalDate,
    Genre,
    Mood,
    Bpm,
    InitialKey,
    Comment,
    Description,
    Lyrics,
    Copyright,
    Language,
    Script,
    Isrc,
    Barcode,
    CatalogNumber,
    Compilation,
    EncodedBy,
    Encoder,
    EncoderSettings,
    Media,
    ReplayGainTrackGain,
    ReplayGainTrackPeak,
    ReplayGainAlbumGain,
    ReplayGainAlbumPeak,
    MusicBrainzTrackId,
    MusicBrainzReleaseTrackId,
    MusicBrainzAlbumId,
    MusicBrainzArtistId,
    MusicBrainzAlbumArtistId,
    MusicBrainzReleaseGroupId,
    MusicBrainzWorkId,
    MusicBrainzDiscId,
    AcoustidId,
    Native(String),
}

impl TagKey {
    /// Nom canonique (celui des commentaires Vorbis, qui sert aussi d'identifiant stable).
    pub fn name(&self) -> &str {
        match self {
            Self::Title => "TITLE",
            Self::TitleSort => "TITLESORT",
            Self::Subtitle => "SUBTITLE",
            Self::Album => "ALBUM",
            Self::AlbumSort => "ALBUMSORT",
            Self::DiscSubtitle => "DISCSUBTITLE",
            Self::Grouping => "GROUPING",
            Self::Work => "WORK",
            Self::Movement => "MOVEMENTNAME",
            Self::MovementNumber => "MOVEMENT",
            Self::MovementTotal => "MOVEMENTTOTAL",
            Self::Artist => "ARTIST",
            Self::ArtistSort => "ARTISTSORT",
            Self::AlbumArtist => "ALBUMARTIST",
            Self::AlbumArtistSort => "ALBUMARTISTSORT",
            Self::Composer => "COMPOSER",
            Self::ComposerSort => "COMPOSERSORT",
            Self::Conductor => "CONDUCTOR",
            Self::Lyricist => "LYRICIST",
            Self::Writer => "WRITER",
            Self::Arranger => "ARRANGER",
            Self::Producer => "PRODUCER",
            Self::Engineer => "ENGINEER",
            Self::Remixer => "REMIXER",
            Self::DjMixer => "DJMIXER",
            Self::Mixer => "MIXER",
            Self::Performer => "PERFORMER",
            Self::Label => "LABEL",
            Self::TrackNumber => "TRACKNUMBER",
            Self::TrackTotal => "TRACKTOTAL",
            Self::DiscNumber => "DISCNUMBER",
            Self::DiscTotal => "DISCTOTAL",
            Self::Date => "DATE",
            Self::OriginalDate => "ORIGINALDATE",
            Self::Genre => "GENRE",
            Self::Mood => "MOOD",
            Self::Bpm => "BPM",
            Self::InitialKey => "KEY",
            Self::Comment => "COMMENT",
            Self::Description => "DESCRIPTION",
            Self::Lyrics => "LYRICS",
            Self::Copyright => "COPYRIGHT",
            Self::Language => "LANGUAGE",
            Self::Script => "SCRIPT",
            Self::Isrc => "ISRC",
            Self::Barcode => "BARCODE",
            Self::CatalogNumber => "CATALOGNUMBER",
            Self::Compilation => "COMPILATION",
            Self::EncodedBy => "ENCODEDBY",
            Self::Encoder => "ENCODER",
            Self::EncoderSettings => "ENCODERSETTINGS",
            Self::Media => "MEDIA",
            Self::ReplayGainTrackGain => "REPLAYGAIN_TRACK_GAIN",
            Self::ReplayGainTrackPeak => "REPLAYGAIN_TRACK_PEAK",
            Self::ReplayGainAlbumGain => "REPLAYGAIN_ALBUM_GAIN",
            Self::ReplayGainAlbumPeak => "REPLAYGAIN_ALBUM_PEAK",
            Self::MusicBrainzTrackId => "MUSICBRAINZ_TRACKID",
            Self::MusicBrainzReleaseTrackId => "MUSICBRAINZ_RELEASETRACKID",
            Self::MusicBrainzAlbumId => "MUSICBRAINZ_ALBUMID",
            Self::MusicBrainzArtistId => "MUSICBRAINZ_ARTISTID",
            Self::MusicBrainzAlbumArtistId => "MUSICBRAINZ_ALBUMARTISTID",
            Self::MusicBrainzReleaseGroupId => "MUSICBRAINZ_RELEASEGROUPID",
            Self::MusicBrainzWorkId => "MUSICBRAINZ_WORKID",
            Self::MusicBrainzDiscId => "MUSICBRAINZ_DISCID",
            Self::AcoustidId => "ACOUSTID_ID",
            Self::Native(name) => name,
        }
    }
}

impl fmt::Display for TagKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

/// Un champ et ses valeurs, dans l'ordre du fichier.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TagItem {
    pub key: TagKey,
    pub values: Vec<String>,
}

/// Type d'image, numérotation de l'APIC d'ID3v2 (reprise par FLAC et APEv2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum PictureKind {
    Other,
    FileIcon,
    OtherFileIcon,
    FrontCover,
    BackCover,
    Leaflet,
    Media,
    LeadArtist,
    Artist,
    Conductor,
    Band,
    Composer,
    Lyricist,
    RecordingLocation,
    DuringRecording,
    DuringPerformance,
    ScreenCapture,
    BrightFish,
    Illustration,
    BandLogo,
    PublisherLogo,
}

impl PictureKind {
    const ALL: [Self; 21] = [
        Self::Other,
        Self::FileIcon,
        Self::OtherFileIcon,
        Self::FrontCover,
        Self::BackCover,
        Self::Leaflet,
        Self::Media,
        Self::LeadArtist,
        Self::Artist,
        Self::Conductor,
        Self::Band,
        Self::Composer,
        Self::Lyricist,
        Self::RecordingLocation,
        Self::DuringRecording,
        Self::DuringPerformance,
        Self::ScreenCapture,
        Self::BrightFish,
        Self::Illustration,
        Self::BandLogo,
        Self::PublisherLogo,
    ];

    /// Code de l'APIC ; un code inconnu vaut `Other`.
    pub fn from_code(code: u32) -> Self {
        Self::ALL.get(code as usize).copied().unwrap_or(Self::Other)
    }

    pub fn code(self) -> u8 {
        Self::ALL.iter().position(|&kind| kind == self).unwrap_or(0) as u8
    }
}

/// Contenu d'une image : chargé, ou position dans le fichier pour une lecture à la demande.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum PictureData {
    Loaded(Vec<u8>),
    Deferred { offset: u64, len: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Picture {
    pub kind: PictureKind,
    /// Type MIME (`image/jpeg`), vide s'il est inconnu.
    pub mime: String,
    pub description: String,
    pub data: PictureData,
}

/// Type MIME d'une image d'après ses premiers octets (JPEG, PNG, GIF, BMP, WebP).
pub(crate) fn sniff_mime(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if head.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some("image/png")
    } else if head.starts_with(b"GIF8") {
        Some("image/gif")
    } else if head.starts_with(b"BM") {
        Some("image/bmp")
    } else if head.len() >= 12 && head.starts_with(b"RIFF") && &head[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

/// Type MIME rangé (« image/jpg », « JPG », « png »… → `image/jpeg`, `image/png`) ; vide
/// s'il est vide, incomplet (« image/ ») ou nu et inconnu.
pub(crate) fn clean_mime(mime: &str) -> String {
    let lower = mime.trim().trim_end_matches('\0').to_ascii_lowercase();
    let (sub, prefixed) = match lower.strip_prefix("image/") {
        Some(sub) => (sub, true),
        None if lower.contains('/') => return lower,
        None => (lower.as_str(), false),
    };
    let known = match sub {
        "jpg" | "jpeg" | "jpe" | "pjpeg" => "jpeg",
        "png" | "x-png" => "png",
        "bmp" | "x-bmp" | "x-ms-bmp" => "bmp",
        "gif" | "webp" | "tiff" => sub,
        "tif" => "tiff",
        "" => return String::new(),
        _ if prefixed => return lower,
        _ => return String::new(),
    };
    format!("image/{known}")
}

/// Type MIME rangé, deviné d'après `head` (premiers octets de l'image) s'il manque.
pub(crate) fn resolved_mime(mime: &str, head: &[u8]) -> String {
    let mime = clean_mime(mime);
    if mime.is_empty() { sniff_mime(head).unwrap_or_default().to_string() } else { mime }
}

/// Valeurs ReplayGain converties : gains en dB, crêtes en amplitude linéaire.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ReplayGain {
    pub track_gain: Option<f32>,
    pub track_peak: Option<f32>,
    pub album_gain: Option<f32>,
    pub album_peak: Option<f32>,
}

/// Tags d'un fichier.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Tags {
    items: Vec<TagItem>,
    pub pictures: Vec<Picture>,
}

impl Tags {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.pictures.is_empty()
    }

    pub fn items(&self) -> &[TagItem] {
        &self.items
    }

    /// Première valeur du champ.
    pub fn get(&self, key: &TagKey) -> Option<&str> {
        self.get_all(key).first().map(String::as_str)
    }

    pub fn get_all(&self, key: &TagKey) -> &[String] {
        self.items.iter().find(|item| &item.key == key).map_or(&[], |item| &item.values)
    }

    /// Remplace les valeurs du champ.
    pub fn set(&mut self, key: TagKey, value: impl Into<String>) {
        self.set_all(key, vec![value.into()]);
    }

    pub fn set_all(&mut self, key: TagKey, values: Vec<String>) {
        match self.items.iter_mut().find(|item| item.key == key) {
            Some(item) => item.values = values,
            None => self.items.push(TagItem { key, values }),
        }
    }

    /// Ajoute une valeur au champ (valeurs multiples : plusieurs artistes…) ; une valeur
    /// déjà présente n'est pas répétée (même champ écrit deux fois par un logiciel).
    pub fn add(&mut self, key: TagKey, value: impl Into<String>) {
        let value = value.into();
        match self.items.iter_mut().find(|item| item.key == key) {
            Some(item) => {
                if !item.values.contains(&value) {
                    item.values.push(value);
                }
            }
            None => self.items.push(TagItem { key, values: vec![value] }),
        }
    }

    pub fn remove(&mut self, key: &TagKey) {
        self.items.retain(|item| &item.key != key);
    }

    /// Retire les notes `POPM` lues : l'écriture recopie les frames d'origine.
    pub(crate) fn remove_popm(&mut self) {
        self.items.retain(|item| !matches!(&item.key, TagKey::Native(name) if name.starts_with(POPM_PREFIX)));
    }

    /// Complète avec les champs et images d'un tag de moindre priorité.
    /// Complète avec les champs absents d'un autre tag (les noms natifs sont comparés sans
    /// casse : APEv2 et Vorbis les mettent en majuscules, ID3v2 non).
    pub(crate) fn merge_missing(&mut self, other: Tags) {
        for item in other.items {
            let present = match &item.key {
                TagKey::Native(name) => self.items.iter().any(|known| matches!(&known.key, TagKey::Native(other) if other.eq_ignore_ascii_case(name))),
                key => !self.get_all(key).is_empty(),
            };
            if !present {
                self.items.push(item);
            }
        }
        if self.pictures.is_empty() {
            self.pictures = other.pictures;
        }
    }

    pub fn title(&self) -> Option<&str> {
        self.get(&TagKey::Title)
    }

    pub fn artist(&self) -> Option<&str> {
        self.get(&TagKey::Artist)
    }

    pub fn album(&self) -> Option<&str> {
        self.get(&TagKey::Album)
    }

    pub fn album_artist(&self) -> Option<&str> {
        self.get(&TagKey::AlbumArtist)
    }

    /// Numéro de piste (la partie avant `/` si le total y est accolé).
    /// Numéro de piste ; 0 vaut absence.
    pub fn track_number(&self) -> Option<u32> {
        leading_number(self.get(&TagKey::TrackNumber)?).filter(|&number| number > 0)
    }

    pub fn track_total(&self) -> Option<u32> {
        self.get(&TagKey::TrackTotal).and_then(leading_number).or_else(|| trailing_total(self.get(&TagKey::TrackNumber)?))
    }

    /// Numéro de disque ; 0 vaut absence.
    pub fn disc_number(&self) -> Option<u32> {
        leading_number(self.get(&TagKey::DiscNumber)?).filter(|&number| number > 0)
    }

    pub fn disc_total(&self) -> Option<u32> {
        self.get(&TagKey::DiscTotal).and_then(leading_number).or_else(|| trailing_total(self.get(&TagKey::DiscNumber)?))
    }

    /// Année (4 premiers chiffres de la date).
    pub fn year(&self) -> Option<i32> {
        let date = self.get(&TagKey::Date)?.trim();
        // « 23/08/2019 » : l'année est à la fin.
        let last = date.rsplit(['/', '.', '-']).next().filter(|part| part.len() == 4 && date.len() == 10);
        last.or_else(|| date.get(..4)).and_then(|year| year.parse().ok())
    }

    pub fn front_cover(&self) -> Option<&Picture> {
        self.pictures.iter().find(|picture| picture.kind == PictureKind::FrontCover).or_else(|| self.pictures.first())
    }

    /// ReplayGain des champs `REPLAYGAIN_*` (`-6.5 dB`, `+3,2 dB`, `0.98`). Une crête
    /// nulle, négative (écrite en dB par certains outils) ou illisible est ignorée.
    pub fn replay_gain(&self) -> ReplayGain {
        let value = |key: TagKey| {
            let text = self.get(&key)?.trim();
            let number = text.trim_end_matches(|c: char| c.is_ascii_alphabetic() || c.is_whitespace());
            number.trim().replace(',', ".").parse::<f32>().ok().filter(|value| value.is_finite())
        };
        let peak = |key: TagKey| value(key).filter(|peak| *peak > 0.0);
        ReplayGain {
            track_gain: value(TagKey::ReplayGainTrackGain),
            track_peak: peak(TagKey::ReplayGainTrackPeak),
            album_gain: value(TagKey::ReplayGainAlbumGain),
            album_peak: peak(TagKey::ReplayGainAlbumPeak),
        }
    }

    /// Note de 0 à 1 (5 étoiles = 1), `None` sans note ou à 0. Champs lus, dans l'ordre :
    /// `POPM` d'ID3v2, `FMPS_RATING` (0 à 1), `RATING` en Vorbis, APEv2 ou `TXXX` (sur 5,
    /// sinon sur 100), atome MP4 `rate` (sur 100), `WM/SharedUserRating` en ASF.
    pub fn rating(&self) -> Option<f32> {
        let natives = || {
            self.items.iter().filter_map(|item| match &item.key {
                TagKey::Native(name) => Some((name.as_str(), item.values.first()?.trim())),
                _ => None,
            })
        };
        let field = |wanted: &str| natives().find(|(name, _)| name.eq_ignore_ascii_case(wanted)).and_then(|(_, value)| value.replace(',', ".").parse::<f32>().ok()).filter(|value| value.is_finite() && *value > 0.0);
        let popm = natives().filter(|(name, _)| name.starts_with(POPM_PREFIX)).find_map(|(_, value)| value.parse::<u8>().ok().filter(|&rating| rating > 0));
        if let Some(rating) = popm {
            return Some(nearest_stars(rating.into(), &POPM_STARS) / 5.0);
        }
        if let Some(fraction) = field("FMPS_RATING") {
            return Some(fraction.min(1.0));
        }
        if let Some(rating) = field("RATING") {
            return (rating <= 100.0).then(|| if rating <= 5.0 { rating / 5.0 } else { rating / 100.0 });
        }
        if let Some(rating) = field("rate") {
            return Some((rating / 100.0).min(1.0));
        }
        field("WM/SharedUserRating").map(|rating| nearest_stars(rating.round().min(99.0) as u32, &ASF_STARS) / 5.0)
    }
}

/// Préfixe des notes `POPM` (suivi de l'adresse du logiciel) : lues, jamais réécrites
/// depuis le modèle (la frame d'origine est recopiée).
pub(crate) const POPM_PREFIX: &str = "POPM:";

/// Valeurs POPM de Windows Media Player (étoiles entières) et de MediaMonkey (demi-étoiles).
const POPM_STARS: [(u32, f32); 10] = [(1, 1.0), (13, 0.5), (54, 1.5), (64, 2.0), (118, 2.5), (128, 3.0), (186, 3.5), (196, 4.0), (242, 4.5), (255, 5.0)];
/// `WM/SharedUserRating` de Windows Media Player.
const ASF_STARS: [(u32, f32); 5] = [(1, 1.0), (25, 2.0), (50, 3.0), (75, 4.0), (99, 5.0)];

/// Étoiles de la valeur connue la plus proche (la plus haute en cas d'égalité).
fn nearest_stars(value: u32, table: &[(u32, f32)]) -> f32 {
    table.iter().min_by_key(|(known, stars)| (known.abs_diff(value), std::cmp::Reverse((*stars * 2.0) as u32))).map_or(0.0, |(_, stars)| *stars)
}

fn leading_number(text: &str) -> Option<u32> {
    let digits: String = text.trim().chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn trailing_total(text: &str) -> Option<u32> {
    leading_number(text.split_once('/')?.1)
}
