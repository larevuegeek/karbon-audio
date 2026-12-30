# Comprendre les fichiers audio

Ce dossier accompagne notre analyseur maison. Il sert à comprendre les octets avant d'écrire leur traitement en Rust. Les exemples sont pédagogiques ; les liens vers les spécifications permettent d'approfondir les règles exactes.

## Par où commencer ?

1. Lire [les bases : octets, indices, bits et longueurs](bases.md).
2. Étudier [FLAC](formats/flac.md), en reprenant les octets de notre premier fichier.
3. Consulter [l'état du code et les prochaines étapes](implementation.md), puis [le décodage, la lecture et le transcodage](decodage.md).
   Pour brancher le moteur dans une application (bibliothèque, lecteur, streaming HTTP) : [intégrer Karbon Audio](integration.md).
4. Ouvrir la fiche du format puis celle de son codec.

## Format, codec et tags

Le **format de fichier** organise les données. Un **conteneur** peut réunir des pistes, leur configuration et des métadonnées. Le **codec** définit comment les données sonores sont représentées ou compressées. Les **tags** décrivent le morceau : titre, artiste, pochette…

Le même nom peut désigner plusieurs choses : FLAC est à la fois un codec et le nom de son format natif. À l'inverse, connaître un conteneur Ogg ou MPEG-4 ne suffit pas à connaître son codec.

## Fiches des formats

Les associations ci-dessous orientent la lecture ; elles ne constituent pas une liste exhaustive des codecs possibles. Chaque fiche donne ses sources.

| Format ou famille | Extensions indicatives | Fiche codec associée | Variante Rust actuelle |
| --- | --- | --- | --- |
| FLAC natif | `.flac` | [FLAC](codecs/flac.md) | `Flac` |
| MPEG Audio | `.mp1`, `.mp2`, `.mp3`, `.mpa` | [MP3 et distinction des layers](codecs/mp3.md) | `MpegAudio` |
| RIFF/WAVE | `.wav`, `.wave` | [PCM](codecs/pcm.md), selon `fmt ` | `Wave` |
| Sony Wave64 | `.w64` | [PCM](codecs/pcm.md), selon `fmt ` | `W64` |
| AIFF / AIFF-C | `.aif`, `.aiff`, `.aifc` | [PCM](codecs/pcm.md), selon `COMM` | `Aiff` |
| Sun/NeXT AU | `.au`, `.snd` | [PCM](codecs/pcm.md), G.711 | `Au` |
| MPEG-4 / famille ISO BMFF, 3GP | `.m4a`, `.m4b`, `.mp4`, `.3gp` | [AAC](codecs/aac.md), [ALAC](codecs/alac.md), [AMR](codecs/amr.md), selon la piste | `Mpeg4` |
| Apple CAF | `.caf` | [PCM](codecs/pcm.md), [ALAC](codecs/alac.md), [AAC](codecs/aac.md), FLAC, AC-3, MP3, selon `desc` | `Caf` |
| Matroska / WebM | `.mka`, `.mkv`, `.webm`, `.weba` | [Opus](codecs/opus.md), [Vorbis](codecs/vorbis.md), [FLAC](codecs/flac.md), [AAC](codecs/aac.md), AC-3, DTS, [TrueHD et MLP](codecs/truehd.md), MP3, PCM, [WavPack](codecs/wavpack.md), [TTA](codecs/tta.md), selon `CodecID` | `Matroska` |
| Ogg | `.ogg`, `.oga`, `.opus`, `.spx` | [Vorbis](codecs/vorbis.md), [Opus](codecs/opus.md), [FLAC](codecs/flac.md), [Speex](codecs/speex.md) | `Ogg` |
| ASF | `.asf`, `.wma` | [WMA](codecs/wma.md), selon le flux | `Asf` |
| DSF | `.dsf` | [DSD](codecs/dsd.md) | `Dsf` |
| DSDIFF / DFF | `.dff` | [DSD ou DST](codecs/dsd.md) | `Dff` |
| Image disque SACD | `.iso` | [DST ou DSD](codecs/dsd.md) | `SacdIso` |
| Monkey's Audio natif | `.ape`, `.mac` | [APE](codecs/ape.md) | `Ape` |
| WavPack natif | `.wv` | [WavPack](codecs/wavpack.md) | `WavPack` |
| True Audio | `.tta` | [TTA](codecs/tta.md) | `Tta` |
| AMR (stockage) | `.amr`, `.awb` | [AMR-NB, AMR-WB](codecs/amr.md) | `Amr` |
| Musepack SV7 / SV8 | `.mpc` | [Musepack](codecs/musepack.md) | `Musepack` |
| DTS Core brut | `.dts` | [DTS](codecs/dts.md) | `Dts` |
| AC-3 brut | `.ac3` | [AC-3](codecs/ac3.md) | `Ac3` |
| AAC transporté en ADTS | `.aac` | [AAC](codecs/aac.md) | À ajouter |

Fiches : [FLAC](formats/flac.md) · [MPEG Audio](formats/mpeg-audio.md) · [WAVE](formats/wave.md) · [Wave64](formats/w64.md) · [AIFF](formats/aiff.md) · [AU](formats/au.md) · [MPEG-4](formats/mpeg4.md) · [CAF](formats/caf.md) · [Matroska](formats/matroska.md) · [Ogg](formats/ogg.md) · [ASF](formats/asf.md) · [DSF](formats/dsf.md) · [DFF](formats/dff.md) · [SACD ISO](formats/sacd.md) · [APE](formats/ape.md) · [WavPack](formats/wavpack.md) · [TTA](formats/tta.md) · [AMR](formats/amr.md) · [Musepack](formats/musepack.md) · [DTS](formats/dts.md) · [AC-3](formats/ac3.md) · [ADTS](formats/adts.md).

## Règles de lecture

Tous les indices commencent à **zéro**. Les intervalles Rust, comme `5..8`, excluent leur borne finale. Une table indique si ses positions sont relatives au fichier, à un bloc ou à un paquet.

Une signature reconnue ne prouve pas que tout le fichier est valide. Une extension constitue seulement un indice. Lecture des tags et des propriétés audio : [tags et métadonnées](tags.md).

## Portée

Ces fiches couvrent les familles actuellement nommées dans notre code, avec ADTS en préparation. Elles expliquent la structure et la démarche de parsing ; elles ne remplacent pas les spécifications complètes nécessaires pour écrire chaque décodeur.

Plus tard : autres transports AAC et autres codecs. Écartés faute de source sous licence permissive : TAK, ATRAC (seuls les décodeurs LGPL de FFmpeg les décrivent) et OptimFROG (format fermé). Leur présence dans ces listes ne signifie pas qu'ils sont pris en charge.
