# Matroska et WebM

[Index](../README.md) · [Opus](../codecs/opus.md) · [Vorbis](../codecs/vorbis.md) · [FLAC](../codecs/flac.md) · [AAC](../codecs/aac.md)

Matroska (`.mka`, `.mkv`) est un conteneur ouvert construit sur EBML ; WebM (`.webm`, `.weba`) en est un sous-ensemble (Opus, Vorbis). [Spécification Matroska (RFC 9559)](https://www.rfc-editor.org/rfc/rfc9559), [codecs Matroska](https://www.matroska.org/technical/codec_specs.html).

## EBML

Chaque élément est un **identifiant**, une **taille** et un contenu. Identifiant et taille sont des entiers à longueur variable (« vint ») : le nombre de zéros en tête du premier octet donne la longueur, de 1 à 8 octets.

| Premier octet | Longueur | Bits utiles de la taille |
| --- | --- | --- |
| `1xxx xxxx` | 1 | 7 |
| `01xx xxxx` | 2 | 14 |
| `001x xxxx` | 3 | 21 |
| … | … | … |
| `0000 0001` | 8 | 56 |

L'identifiant garde son marqueur (`1A 45 DF A3` pour l'en-tête EBML), la taille le retire. Une taille entièrement à 1 signifie **inconnue** : l'élément (segment ou cluster d'un flux en direct) court jusqu'au prochain élément de même niveau.

## Organisation

| Élément | Rôle |
| --- | --- |
| `EBML` | En-tête : `DocType` vaut `matroska` ou `webm` |
| `Segment` | Tout le reste ; les positions du `SeekHead` et des `Cues` sont relatives au début de ses données |
| `SeekHead` | Positions des autres éléments de premier niveau (`Cues` est souvent écrit à la fin) |
| `Info` | `TimestampScale` (nanosecondes par unité, 1 000 000 par défaut : la milliseconde) et `Duration` |
| `Tracks` → `TrackEntry` | `TrackNumber`, `TrackType` (2 = audio), `CodecID`, `CodecPrivate`, `CodecDelay`, `SeekPreRoll`, `Audio` (fréquence, canaux, profondeur), `ContentEncodings` |
| `Cluster` | `Timestamp` du cluster, puis des `SimpleBlock` ou des `BlockGroup` (`Block`, `DiscardPadding`) |
| `Cues` | Index : instant → position d'un cluster |

Un bloc commence par le numéro de piste (vint), un horodatage relatif au cluster (entier signé sur 16 bits) et un octet de drapeaux dont les bits 1–2 donnent le **laçage** : plusieurs trames dans un même bloc, de tailles codées à la manière de Xiph (sommes d'octets 255), en vints EBML (première taille puis écarts signés) ou égales (laçage fixe). Seule la première trame d'un bloc laçé est datée.

`ContentEncodings` peut annoncer un **retrait d'en-tête** (`ContentCompAlgo` 3) : un préfixe commun à toutes les trames (`0B 77` de l'AC-3, `FF FB` du MP3…) est retiré du fichier et doit être remis en tête de chaque trame. mkvmerge l'a longtemps appliqué par défaut.

## Codecs

| `CodecID` | `CodecPrivate` | Décodage |
| --- | --- | --- |
| `A_OPUS` | `OpusHead` | Opus ; amorce `CodecDelay` (à défaut le pré-saut d'`OpusHead`), `SeekPreRoll` de 80 ms |
| `A_VORBIS` | trois en-têtes laçés Xiph | Vorbis ; l'amorce est la sortie du premier paquet |
| `A_FLAC` | `fLaC` + blocs de métadonnées | FLAC |
| `A_AAC`, `A_AAC/MPEG4/LC/SBR`… | AudioSpecificConfig (absent des anciens fichiers : reconstitué d'après l'identifiant) | AAC, HE-AAC |
| `A_ALAC` | cookie ALAC | ALAC |
| `A_AC3`, `A_EAC3` | — (configuration lue dans la première trame) | AC-3, E-AC-3 |
| `A_DTS`, `A_DTS/LOSSLESS`… | — (disposition lue dans les premiers paquets) | DTS Core, XLL, LBR… |
| `A_TRUEHD`, `A_MLP` | — (disposition lue dans la première synchronisation majeure) | [TrueHD, MLP](../codecs/truehd.md) ; un paquet = une unité de 1/1200 s |
| `A_MPEG/L1`, `L2`, `L3` | — | MP1, MP2, MP3 |
| `A_PCM/INT/LIT`, `A_PCM/INT/BIG`, `A_PCM/FLOAT/IEEE` | — | PCM ; l'entier 8 bits est non signé (comme FFmpeg) |
| `A_WAVPACK4` | version des blocs (2 octets) | [WavPack](../codecs/wavpack.md) ; en-têtes de blocs réduits, reconstitués avant décodage |
| `A_TTA1` | — (canaux, profondeur et fréquence de la piste ; durée du segment) | [TTA](../codecs/tta.md) |

Non décodé : `A_MS/ACM`. La première piste audio active dont le codec est décodé est retenue. Les pistes chiffrées et la compression zlib/bzip2/LZO (rarissime en audio) sont refusées.

## Lecture dans le moteur

- [`ebml.rs`](../../src/source/format/matroska/ebml.rs) : vints, en-têtes d'éléments, enfants d'un élément maître chargé en mémoire.
- [`matroska_reader.rs`](../../src/source/format/matroska/matroska_reader.rs) : en-tête, éléments de premier niveau jusqu'au premier cluster (puis `Tracks` et `Cues` retrouvés par le `SeekHead`), lecture des blocs de la piste par un tampon de 64 Kio, laçage, retrait d'en-tête, clusters de taille inconnue. La recherche s'appuie sur `Cues` ; sans index, les clusters sont recensés une fois en sautant de l'un à l'autre, sans lire leurs blocs.
- [`matroska_decoder.rs`](../../src/decoder/matroska/matroska_decoder.rs) : décodeur de paquets du codec, positions comptées au décodage (les horodatages à la milliseconde ne servent qu'à se recaler après un déplacement), amorce `CodecDelay` retirée en tête et `DiscardPadding` en fin de flux en mode sans blanc. `CodecDelay` est arrondi à l'échantillon le plus proche (5 333 333 ns = 256 échantillons à 48 kHz).
- La durée annoncée (`Duration`) n'est qu'une estimation, arrondie à l'unité d'horodatage.

## Validation

24 fichiers produits par FFmpeg depuis des extraits stéréo et 5.1 réels, et 6 variantes reconstruites avec laçage Xiph, EBML ou fixe et retrait d'en-tête (AC-3, MP3, DTS, FLAC, Opus, PCM), relues sans erreur par FFmpeg :

- PCM (7 codages), FLAC, ALAC : identiques au bit près ;
- AAC stéréo et 5.1, AC-3, E-AC-3, DTS 5.1, MP2, MP3, Vorbis stéréo et 5.1 : équivalents (≥ 119,9 dB) ;
- variantes laçées et à en-tête retiré : mêmes résultats que les fichiers d'origine ;
- WavPack : 4 fichiers (deux stéréo, 5.1 24 bits à 96 kHz, 7.1 écrit par libmatroska), identiques au bit près ;
- TTA : 2 fichiers (stéréo 16 bits, 5.1 24 bits à 96 kHz), identiques au bit près.

Opus : le décodage d'un MKA est identique à celui des mêmes paquets en Ogg (écart au niveau de la quantification 24 bits). Sur ces flux encodés par le libopus de FFmpeg 9.1, le décodeur libopus de ce même build s'écarte à la fois du décodeur natif de FFmpeg et du nôtre (≈ 46 dB), tandis que nous restons à ≈ 75 dB du décodeur natif sur les flux stéréo : écart de codec à analyser, indépendant du conteneur.

Pour le banc FFmpeg, MP1 et MP2 sont décodés par `mp1float` et `mp2float` : les décodeurs choisis par défaut travaillent en virgule fixe (MP2 : 61 dB contre 119,9 dB avec le décodeur flottant).
