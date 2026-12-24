# Métadonnées et tags

[Index](README.md)

Le format, le codec et les tags répondent à trois questions différentes : comment le fichier est organisé, comment le son est représenté, comment le morceau est décrit.

## API

```rust
use karbon_audio::metadata::read_metadata;
use karbon_audio::tags::{TagKey, WriteOptions, load_picture, read_tags, write_tags};

let tags = read_tags("piste.flac")?;
println!("{:?} — {:?}", tags.artist(), tags.title());
let isrc = tags.get(&TagKey::Isrc);

// Tags et propriétés en une lecture.
let metadata = read_metadata("piste.m4a")?;
println!("{:?}, {} Hz", metadata.properties.duration(), metadata.properties.sample_rate);

// Pochette : lue seulement à la demande.
if let Some(cover) = tags.front_cover() {
    let bytes = load_picture(&mut std::fs::File::open("piste.flac")?, cover)?;
}

// Écriture : lire, modifier, écrire.
let mut tags = read_tags("piste.flac")?;
tags.set(TagKey::Title, "Nouveau titre");
tags.remove(&TagKey::Comment);
let outcome = write_tags("piste.flac", &tags, &WriteOptions::default())?; // InPlace ou Rewritten
```

| Fonction | Rôle |
| --- | --- |
| `tags::read_tags(path)`, `read_tags_from(source)` | Tags d'un fichier ou d'une source `Read + Seek` |
| `tags::read_track_tags(path, id)`, `read_track_tags_from` | Tags d'une piste désignée comme pour `open_audio_track` (piste de SACD) |
| `tags::load_picture(source, &picture)` | Octets d'une image |
| `tags::read_chapters(path)`, `read_chapters_from(source)` | Chapitres (voir [Chapitres](#chapitres)) |
| `tags::write_tags(path, &tags, &options)` | Écrit les tags (voir [Écriture](#écriture)) |
| `metadata::read_metadata(path)`, `read_metadata_from` | Tags et `AudioProperties` |
| `metadata::read_track_metadata(path, id)`, `read_track_metadata_from` | Idem pour une piste |

Exemple : `cargo run --release --example tags -- piste.flac` ou `-- disque.iso stereo/3`.

## Modèle

`Tags` est une liste ordonnée de champs `TagItem { key, values }`, chacun pouvant avoir plusieurs valeurs (plusieurs artistes…), et de `pictures`.

- `TagKey` nomme une soixantaine de champs communs à tous les formats (`Title`, `Artist`, `AlbumArtist`, `TrackNumber`, `TrackTotal`, `Date`, `Genre`, `Isrc`, `ReplayGainTrackGain`, identifiants MusicBrainz…). Leur nom canonique (`key.name()`) est celui des commentaires Vorbis : `TITLE`, `ALBUMARTIST`, `TRACKNUMBER`…
- Un champ sans équivalent commun garde son nom d'origine dans `TagKey::Native` : description d'un `TXXX` en ID3v2, `COMM:description`, `WM/Provider` en ASF, `iTunNORM` en MP4. Rien n'est perdu, et un champ écrit sous un nom se relit sous le même.
- Les numéros « 3/12 » sont séparés en `TrackNumber` 3 et `TrackTotal` 12 (de même pour les disques) ; un numéro 0 vaut absence pour `track_number()` et `disc_number()`.
- Raccourcis : `title`, `artist`, `album`, `album_artist`, `track_number`, `track_total`, `disc_number`, `disc_total`, `year` (4 premiers chiffres de la date), `front_cover`, `replay_gain`, `rating`. Accès : `get`, `get_all`, `set`, `set_all`, `add`, `remove`.
- `rating()` : note de 0 à 1 (5 étoiles = 1), `None` sans note. Elle est lue dans cet ordre :
  - `POPM` d'ID3v2, lu sous `Native("POPM:<adresse>")` avec sa valeur de 0 à 255. Les valeurs de Windows Media Player (1, 64, 128, 196, 255 : 1 à 5 étoiles) et de MediaMonkey (13, 54, 118, 186, 242 : demi-étoiles) sont rendues exactement ; une autre valeur prend la note la plus proche ;
  - `FMPS_RATING` (de 0 à 1) ;
  - `RATING` en Vorbis, APEv2 ou `TXXX` (sur 5 jusqu'à 5, sinon sur 100) ;
  - l'atome MP4 `rate` (sur 100) ;
  - `WM/SharedUserRating` en ASF (1, 25, 50, 75, 99).

  La note est en lecture seule : les clés `POPM:` ne sont jamais écrites, et la frame `POPM` d'origine est recopiée.
- `Picture { kind, mime, description, data }` : `kind` reprend les 21 types d'APIC (couverture avant, arrière, artiste…). `data` vaut `Deferred { offset, len }` quand l'image est lisible telle quelle dans le fichier (cas courant : aucune image n'est chargée), sinon `Loaded` (image en base64 d'un commentaire Vorbis, ID3v2 désynchronisé). `mime` est rangé à la lecture : casse, `image/jpg` ou `jpg` nu deviennent `image/jpeg` (de même `png`, `image/x-png`, `bmp`, `gif`, `webp`) ; vide ou incomplet (`image/`, fréquent dans les DSF), il est deviné d'après les premiers octets de l'image (JPEG, PNG, GIF, BMP, WebP), sinon laissé vide. À l'écriture, un type vide ou incomplet n'est jamais écrit : il est deviné de même, JPEG à défaut.

`AudioProperties` : format, codec, fréquence (en bits pour le DSD), canaux, forme des échantillons (`Int { bits }`, `Float`, `Dsd`), durée en échantillons, taille du fichier. `duration()`, `bits_per_sample()` (formats sans perte et PCM), `bitrate()` (taille sur durée, tags compris, comme FFmpeg ; aucun pour une image SACD). La durée vient de l'en-tête du décodeur ouvert sans rien décoder ; un MP3 à débit constant sans en-tête Xing a une durée estimée d'après sa taille et son débit (`frames_estimated`).

## Où sont les tags

| Format | Emplacement | Lu par |
| --- | --- | --- |
| MP3, AAC brut, DTS, AC-3 | ID3v2 en tête ; en fin de fichier ID3v1, Lyrics3v2 (sauté), APEv2, ID3v2 à pied `3DI` | [`tag_reader.rs`](../src/tags/tag_reader.rs), [`id3/`](../src/tags/id3/), [`ape/`](../src/tags/ape/) |
| APE, WavPack, TTA, Musepack | APEv2 en fin de fichier (prioritaire), ID3 | idem |
| FLAC | Blocs `VORBIS_COMMENT` et `PICTURE` après `fLaC` | [`vorbis/`](../src/tags/vorbis/) |
| Ogg Vorbis, Opus, Speex, Ogg FLAC | Paquet de commentaires du premier flux audio | idem |
| MPEG-4 (M4A, M4B, 3GP) | `moov/udta/meta/ilst` (atomes iTunes, `----`, `covr`) | [`mp4/`](../src/tags/mp4/) |
| ASF (WMA) | Description du contenu, description étendue, Metadata et Metadata Library | [`asf/`](../src/tags/asf/) |
| WAV, RF64 | `LIST`/`INFO`, chunk `id3 ` | [`chunks/`](../src/tags/chunks/) |
| AIFF | Chunk `ID3 `, `NAME`, `AUTH`, `(c) `, `ANNO` | idem |
| DSF | ID3v2 désigné par l'en-tête `DSD ` | idem |
| DFF | Chunk `ID3 `, `DIIN` (`DITI`, `DIAR`) | idem |
| CAF | Chunk `info` | idem |
| Matroska, WebM | `Tags` (souvent en fin, trouvés par le SeekHead), `Info/Title`, nom de la piste, pièces jointes image | [`matroska/`](../src/tags/matroska/) |
| Image SACD | Textes du TOC maître et des TOC de zone | [`sacd/`](../src/tags/sacd/) |

Règles communes :

- Un ID3v2 placé devant un conteneur (FLAC, WAV…) est lu et complète les tags du format ; FFmpeg l'écarte dès que le format a les siens.
- Quand plusieurs tags coexistent, le principal donne ses champs et les autres complètent ceux qui manquent : ID3v2 > APEv2 > ID3v1 pour un MP3, APEv2 d'abord pour APE, WavPack, TTA et Musepack ; ID3v2 avant `INFO` ou les chunks texte d'AIFF.
- Un fichier abîmé ou mal nommé garde ses tags d'extrémités (la sonde de format n'est pas bloquante).
- Seules les zones de métadonnées sont lues, par fenêtres de 64 Kio ([`cached_source.rs`](../src/tags/cached_source.rs)) : quelques requêtes par fichier, ce qui compte sur un partage réseau.

### ID3v2

Versions 2.2, 2.3 et 2.4. Frames texte (encodages ISO-8859-1, UTF-16 avec ou sans BOM, UTF-8), `TXXX`, `COMM`, `USLT`, `UFID` (MusicBrainz), `APIC`/`PIC`, `TIPL`/`IPLS`/`TMCL`, URL. `TYER` + `TDAT` (JJMM) forment la date ; un `TDAT` qui contient une date complète (`2019-08-23`, `23/08/2019`) la donne, année comprise, quand `TYER` manque ou a la même année (un `TDAT` JJMM seul ne donne rien) ; sans `TYER`, `TDRC` donne la date et `TORY` la date d'origine ; les genres `(13)` deviennent leur nom ID3v1. Les frames compressées ou chiffrées sont sautées ; une frame à identifiant invalide (taille mal écrite par un logiciel) est sautée par sa taille, comme le fait FFmpeg. En v2.4, la taille des frames écrite à tort sans synchsafe (iTunes) est reconnue.

`TXXX` : les descriptions de Picard (`MusicBrainz Album Id`…) et les noms communs (`PERFORMER`, `BARCODE`…) donnent un champ commun ; les autres gardent leur description (`TXXX:` est ajouté seulement si elle ressemble à un identifiant de frame).

En-tête du tag (positions relatives à son début) :

| Indices inclus | Champ |
| --- | --- |
| 0–2 | `ID3` |
| 3 | Version majeure, par exemple 3 ou 4 |
| 4 | Révision |
| 5 | Drapeaux |
| 6–9 | Taille sur quatre octets *synchsafe* |
| 10… | Contenu du tag |

Synchsafe : chaque octet apporte 7 bits utiles, son bit de poids fort est nul. Pour `a, b, c, d` : `taille = a × 2097152 + b × 16384 + c × 128 + d`. En v2.3 la taille exclut l'en-tête de 10 octets ; en v2.4 un drapeau annonce un pied de 10 octets, également exclu. [ID3v2.3](https://id3.org/id3v2.3.0), [structure ID3v2.4](https://id3.org/id3v2.4.0-structure).

Pour la sonde de format, [`id3_detector.rs`](../src/tags/id3_detector.rs) saute un ou plusieurs tags initiaux sans les lire (`skip_id3_tag`) ; la signature audio qui suit décide du format.

### Textes hors Unicode

Les textes ISO-8859-1 (ID3v1, ID3v2 en encodage 0, et APEv2 ou chunks texte dont l'UTF-8 est invalide) sont lus octet pour octet : l'octet 0x92 devient U+0092. Un texte écrit en réalité dans un code page Windows (1250, 1251, 1252) peut ainsi être relu dans le bon code page par l'application.

### Commentaires Vorbis

Chaîne du vendeur puis champs `NOM=valeur` en UTF-8, longueurs sur 32 bits petit-boutistes. Les synonymes courants (`ALBUM ARTIST`, `TOTALTRACKS`, `DISK`, `DISKTOTAL`, `YEAR`…) sont lus sous le champ commun et réécrits sous son nom canonique : aucun synonyme ne reste à côté d'une valeur modifiée ou retirée. Images : `METADATA_BLOCK_PICTURE` (bloc PICTURE de FLAC en base64) ou l'ancien `COVERART` / `COVERARTMIME`. En FLAC natif, le bloc PICTURE est noté sans charger l'image. [Spécification](https://xiph.org/vorbis/doc/v-comment.html).

### MP4

Atomes `©nam`, `©ART`, `aART`, `©alb`, `©wrt`, `©gen`, `gnre` (genre ID3v1), `©day`, `trkn`, `disk`, `tmpo`, `cpil`, tris `so**`… Champs libres `----` (`mean`, `name`, `data`) : noms de Picard ou noms communs. `tmpo` et `cpil` à 0, écrits par défaut par iTunes, valent absence. `covr` ne dit pas le type de ses images : la première est la pochette avant (`FrontCover`), les suivantes `Other` ; à l'écriture, la première `FrontCover` des tags passe en tête et les autres images suivent dans leur ordre, si bien que remplacer la pochette garde les autres images. Seuls les en-têtes des boxes sont lus pour descendre jusqu'à `ilst` : ni les tables d'échantillons ni `mdat` ne sont chargées.

### Matroska

Chaque `Tag` peut viser un niveau (`TargetTypeValue` ou `TargetType`) : 30 pour la piste, 50 pour l'album. Au niveau 50, `TITLE` et `ARTIST` sont l'album et l'artiste de l'album, `PART_NUMBER` le disque et `TOTAL_PARTS` le nombre de pistes. Sans niveau explicite (FFmpeg, tags propres à un flux), les noms sont lus à plat comme des champs de piste : la spécification dit 50 par défaut, mais les fichiers audio courants l'entendent ainsi. Les statistiques de mkvmerge (`DURATION`, `BPS`, `NUMBER_OF_FRAMES`…) sont écartées. [Spécification des tags](https://www.matroska.org/technical/tagging.html).

### SACD

TOC maître : album, artiste, éditeur, copyright (à défaut ceux du disque), rang et taille du coffret, numéro de catalogue, genre, date du disque. TOC de zone : titre, interprète, auteur, compositeur, arrangeur et message de chaque piste. `read_tags(iso)` donne l'album ; `read_track_tags(iso, "stereo/3".parse()?)` y ajoute la piste, et échoue si le disque ne l'a pas. Les jeux de caractères latins (ISO 646, ISO 8859-1) sont lus et préférés ; les autres (Shift-JIS, KSC 5601, GB 2312, Big5) sont lus comme de l'UTF-8.

## Chapitres

`read_chapters(path)` rend les chapitres d'un fichier dans l'ordre de lecture, liste vide s'il n'en a pas. Chaque `Chapter` donne son début et sa fin en secondes, son titre et un lien.

| Format | Source | Ordre et fin |
| --- | --- | --- |
| ID3v2 en tête (MP3, AAC brut, FLAC précédé d'un ID3) | frames `CHAP` (titre `TIT2`, lien `WXXX`) | Ordre de la table principale `CTOC`, sous-tables dépliées, puis les chapitres hors table par début ; fin annoncée, absente si nulle |
| MPEG-4 (M4A, M4B) | liste Nero `moov/udta/chpl`, débuts en centaines de nanosecondes | Ordre du fichier ; fin = début du suivant |
| Ogg (Vorbis, Opus), FLAC | champs `CHAPTER001`, `CHAPTER001NAME`, `CHAPTER001URL` (`HH:MM:SS.mmm`) | Par numéro ; un chapitre sans heure lisible est écarté ; fin = début du suivant |

À l'écriture des tags, les frames `CHAP` et `CTOC` et l'atome `chpl` sont recopiés tels quels ; quand la version d'ID3v2 change (2.3 ↔ 2.4), seules les tailles de leurs sous-frames sont réécrites.

## Validation

`karbon-audio --compare-tags <dossier> --ffprobe <chemin> [--ext flac] [--per-group N]` (fonctionnalité `compare-symphonia`) compare fichier par fichier nos titre, artiste, album, artiste de l'album, compositeur, genre, année, numéros de piste et de disque, ainsi que fréquence, canaux, profondeur et durée, avec ce que lit ffprobe. Les champs que nous lisons et qu'ffprobe ne donne pas sont comptés à part (« en plus »).

Résultats sur une bibliothèque réelle (partage réseau) et des fichiers produits par FFmpeg :

| Format | Fichiers | Sans écart | Remarques |
| --- | --- | --- | --- |
| MP3 | 1 000 | 999 | Un fichier n'est pas lisible par ffprobe ; « en plus » : ID3v1 qu'ffprobe ignore derrière un ID3v2 |
| FLAC | 1 000 | 1 000 | « En plus » : ID3v2 placé devant `fLaC` |
| M4A | 194 | 194 | |
| DSF | 440 | 440 | Durée non comparée : FFmpeg la déduit de la taille, ID3 et pochette compris |
| WAV | 304 | 304 | Dont un WAV précédé d'un ID3v2 |
| APE, Ogg, WMA | 17, 17, 15 | tous | |
| Opus, Speex, Ogg FLAC, AIFF, CAF, RF64, MKA, WebM | 1 à 2 chacun (FFmpeg) | tous | Pochettes en `METADATA_BLOCK_PICTURE`, pièces jointes Matroska |
| SACD ISO | 15 disques | — | Titres d'album et de pistes vérifiés un à un (pas de référence FFmpeg) |

Lecture des tags : environ 3 ms par fichier hors ouverture ; sur un partage SMB, l'ouverture à froid (environ 36 ms) domine.

## Écriture

`write_tags(path, &tags, &options)` : les `Tags` passés sont l'état voulu (lire, modifier, écrire). Un champ compris absent est supprimé ; ce que le modèle ne représente pas est recopié depuis l'original (notes `POPM`, `PRIV`, `GEOB`, chapitres, atomes MP4 binaires, attributs ASF binaires ou GUID, blocs FLAC inconnus, chunks inconnus, pièces jointes Matroska qui ne sont pas des images). Les images `Deferred` désignent des positions dans le fichier écrit et y sont relues avant toute modification ; une image venue d'un autre fichier doit être `Loaded`. Un champ `Native` écrit sous un nom se relit sous le même.

`WriteOptions` : `id3v2_version` (`V24` par défaut, UTF-8 ; `V23` : ISO-8859-1 ou UTF-16, pour les vieux lecteurs ; `Original` : version du tag existant, une 2.2 passant en 2.3, et 2.3 pour un fichier sans tag), `padding` (4 Kio par défaut), `write_read_only` (faux par défaut : un fichier en lecture seule est refusé avec `PermissionDenied` ; vrai : l'attribut est levé le temps de l'écriture, puis remis, pour une bibliothèque restaurée d'une sauvegarde ou copiée d'un CD).

Deux manières d'écrire (`WriteOutcome`) :

- `InPlace` : le nouveau tag tient dans l'espace de l'ancien, remplissage compris ; seules les zones de tags sont écrites. Les tags de fin de fichier (APEv2, ID3v1) sont réécrits à leur place même si leur taille change : le fichier s'allonge ou raccourcit, l'audio qui les précède n'est pas touché (une coupure pendant l'écriture ne peut abîmer que ces tags) ;
- `Rewritten` : le fichier est réécrit dans un temporaire du même dossier (audio recopié tel quel, jamais réencodé), synchronisé sur le disque puis renommé par-dessus l'original, avec ses droits ; une erreur laisse l'original intact. Le renommage est retenté cinq fois en 600 ms : sous Windows, un indexeur ou un antivirus garde un instant le fichier qu'il vient d'ouvrir. Le remplissage laissé permet l'écriture suivante sur place.

| Format | Tag écrit | Mis à jour s'il existe | Remplissage |
| --- | --- | --- | --- |
| MP3, AAC brut, DTS, AC-3 | ID3v2 en tête | ID3v1, APEv2 (fin réécrite à sa place) | ID3v2 |
| APE, WavPack, TTA, Musepack | APEv2 en fin | ID3v2 de tête, ID3v1 | aucun : la fin du fichier (APEv2, Lyrics3, ID3v1) est réécrite à sa place, l'audio n'est jamais touché |
| FLAC | VORBIS_COMMENT, PICTURE | — | bloc PADDING ; un ID3v2 placé devant `fLaC` est retiré |
| Ogg Opus, Ogg FLAC | paquet de commentaires (`METADATA_BLOCK_PICTURE`) | — | dans le paquet ; pages suivantes renumérotées si leur nombre change |
| Ogg Vorbis, Speex | paquet de commentaires | — | aucun (compatibilité des lecteurs) |
| MP4 | `moov/udta/meta/ilst` | — | `free` dans `meta` ; à la réécriture, positions `stco`/`co64` décalées |
| WAV, RF64 | chunk `id3 ` | `LIST`/`INFO` | ID3v2, `JUNK` après `INFO` |
| AIFF, DFF | chunk `ID3 ` | `NAME`, `AUTH`, `(c) `, `ANNO` ; `DIIN` | ID3v2 |
| DSF | ID3v2 en fin, pointeur de l'en-tête | — | ID3v2 |
| CAF | chunk `info` (avant `data`) | — | chunk `free` |
| ASF (WMA) | description, description étendue, Metadata Library | — | objet Padding |
| Matroska, WebM | `Tags` (niveaux 50, 60, 30), images en pièces jointes | `Info/Title`, nom de la piste | `Void` ; à la réécriture, nouveaux éléments en fin de segment, SeekHead mis à jour, clusters jamais déplacés |
| Image SACD | — (lecture seule) | | |

### APEv2 de fin d'un MP3

Un MP3 passé par mp3gain ou un vieux logiciel porte un APEv2 en fin de fichier, à côté de l'ID3v2. Chaque bloc garde ses champs :

- un champ propre à l'APEv2 (présent dans l'APEv2, absent de l'ID3v2) et inchangé reste dans l'APEv2 seul : `MP3GAIN_MINMAX`, `MP3GAIN_UNDO`, gains d'mp3gain ou pochette ne sont pas recopiés dans l'ID3v2 ;
- un champ modifié est écrit dans l'ID3v2 et mis à jour dans l'APEv2 s'il y figure ; un champ vidé est retiré de tous les blocs ; l'APEv2 ne reçoit jamais de champ ni de pochette nouveaux ;
- une pochette de l'APEv2 n'est remplacée que si les images ont changé, par celle du même type, et retirée s'il n'y en a plus ;
- un APEv2 sans rapport avec les champs modifiés reste identique octet pour octet, items dans leur ordre ;
- un APEv2 abîmé (en-tête et pied en désaccord, item qui déborde, clé illisible, nombre d'items faux) est laissé tel quel, et l'ID3v2 et l'ID3v1 sont écrits quand même. Pour APE, WavPack, TTA et Musepack, où l'APEv2 est le tag principal, l'écriture est alors refusée (`InvalidData`) sans toucher au fichier.

### Validation de l'écriture

`karbon-audio --compare-tag-writing <dossier> --scratch <copies> --ffprobe <chemin> [--ext mp3] [--per-group N]` travaille sur des copies : tags réécrits sans changement (relus à l'identique), puis modifiés (titre, champ ajouté, champ retiré ; titre relu aussi par ffprobe), puis réécriture forcée ; à chaque étape, l'empreinte MD5 de l'audio décodé doit rester celle de l'original.

| Format | Fichiers | Réussis |
| --- | --- | --- |
| MP3 | 200 | 198 (2 non décodables, hors banc) |
| FLAC | 100 | 100 |
| M4A | 194 | 194 |
| WAV | 60 | 60 |
| DSF, DFF | 20, 3 | tous |
| APE, Ogg, WMA | 17, 17, 15 | tous |
| Opus, Speex, Ogg FLAC, AIFF, CAF, MKA, WebM (FFmpeg) | 1 à 2 chacun | tous |

Les tests unitaires couvrent en plus ID3v2.3 en Unicode, les frames inconnues, ID3v1 et APEv2 de fin (bloc gardé octet pour octet, APEv2 abîmé), plusieurs images `covr`, la date complète dans `TDAT`, les types MIME rangés ou devinés, FLAC précédé d'un ID3v2, MP4 avec `moov` avant ou après `mdat` et `co64`, les CRC et séquences Ogg, RF64, les enregistrements ASF propres à un flux et les images de plus de 64 Kio, les niveaux et le SeekHead Matroska.

## Limites

- ID3v2 : frames compressées (zlib) ou chiffrées sautées.
- MP4 : textes QuickTime de `udta` hors `meta` (`©nam` à longueur et langue) non lus ; chapitres QuickTime en piste texte non lus (seule la liste Nero `chpl` l'est).
- Écriture : un WAV, AIFF ou CAF précédé d'un ID3v2 est refusé, de même qu'un APE, WavPack, TTA ou Musepack dont l'APEv2 est abîmé ; un MP4 fragmenté n'est réécrit que si `moov` suit les fragments ; un Matroska sans SeekHead n'est modifié que sur place ; seul le premier maillon d'un Ogg chaîné est modifié.
- Les WAV contenant du MP3 (format 0x55) gardent leurs tags, mais `read_metadata` échoue : le décodeur ne les prend pas encore en charge.
- AC-3, E-AC-3 et DTS bruts : durée estimée d'après la taille des premières trames (juste à débit fixe).
