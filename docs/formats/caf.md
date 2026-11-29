# Apple Core Audio Format (CAF)

[Index](../README.md) · [MPEG-4](mpeg4.md) · [PCM](../codecs/pcm.md) · [ALAC](../codecs/alac.md) · [AAC](../codecs/aac.md)

CAF (`.caf`) est le conteneur audio d'Apple : un flux unique, sans limite de taille, décrit par des chunks big-endian. Il porte du PCM comme des codecs compressés (ALAC, AAC, FLAC, AC-3, MP3, Opus, IMA4…). [Spécification CAF, Apple](https://developer.apple.com/library/archive/documentation/MusicAudio/Reference/CAFSpec/CAF_intro/CAF_intro.html).

| Indices dans le fichier | Taille | Champ |
| --- | --- | --- |
| 0–3 | 4 | `caff` |
| 4–5 | 2 | Version : 1 |
| 6–7 | 2 | Drapeaux (réservés, 0) |
| 8… | Variable | Chunks : type sur 4 octets, taille signée sur 8 octets, contenu |

Une taille de −1 n'est permise que pour un chunk `data` final, qui court alors jusqu'à la fin du fichier (enregistrement en continu).

## Chunks lus

| Chunk | Rôle |
| --- | --- |
| `desc` | Obligatoire, en premier : fréquence (flottant 64 bits), identifiant du format (`lpcm`, `alac`, `aac `…), drapeaux, octets et trames par paquet (0 = variable), canaux, bits par canal |
| `kuki` | Configuration du codec : cookie ALAC (enveloppé dans des atomes `frma`/`alac`), ES_Descriptor de l'AAC |
| `pakt` | Nombre de paquets, trames valides, amorce de l'encodeur, remplissage final, puis pour chaque paquet sa taille et/ou sa durée quand elles varient, en entiers de longueur variable (7 bits par octet, poids forts d'abord, bit 7 = suite) |
| `data` | Compteur d'éditions sur 4 octets, puis les paquets, contigus |

Pour `lpcm`, le drapeau 1 annonce du flottant et le drapeau 2 du little-endian ; l'entier 8 bits est signé. FFmpeg écrit `pakt` **après** `data` : le parcours continue au-delà des données.

## Lecture dans le moteur

[`caf_reader.rs`](../../src/source/format/caf/caf_reader.rs) lit les chunks puis prend l'un de deux chemins :

- **PCM, loi A, loi µ** : description des échantillons pour le [décodeur PCM](../codecs/pcm.md).
- **Codecs compressés** : les données étant contiguës, la table `pakt` devient une table de paquets MPEG-4 en un seul morceau ; le [décodeur MPEG-4](mpeg4.md) la lit avec ses décodeurs de paquets (ALAC, AAC dont HE-AAC, FLAC, AC-3/E-AC-3, MP1/MP2/MP3). L'amorce, le remplissage et le nombre de trames valides de `pakt` jouent le rôle d'iTunSMPB pour la lecture sans blanc.

Configurations absentes : FFmpeg n'écrit pas de cookie pour le FLAC, l'AC-3 ni le MP3. Le STREAMINFO FLAC est alors reconstitué d'après `desc` et l'en-tête de la première trame (profondeur), la configuration `dac3`/`dec3` d'après l'en-tête de la première trame AC-3, et la fréquence et les canaux MPEG d'après la première trame.

Limites : IMA4 (ADPCM d'Apple) et les autres ADPCM ne sont pas décodés ; l'Opus en CAF ne l'est pas non plus, faute de fichier de référence pour en fixer la configuration. Un fichier tronqué garde ses paquets entiers ; une fréquence fractionnaire est refusée.

## Validation

16 fichiers face à FFmpeg, issus d'un extrait stéréo et d'un extrait 5.1 réels : PCM (entiers 8 à 32 bits, flottants 32/64 bits, les deux boutismes), lois A et µ, ALAC stéréo et 5.1/96 kHz, FLAC, AC-3 5.1 et MP3 produits par FFmpeg ; AAC stéréo et 5.1 reconditionnés depuis l'ADTS (FFmpeg n'écrit pas d'AAC en CAF). PCM, G.711, FLAC et ALAC sont identiques au bit près ; AAC, AC-3 et MP3 équivalents (≥ 121,9 dB). Sur l'ALAC 5.1, FFmpeg rend 1 792 échantillons de moins que les 1 440 000 trames valides annoncées par `pakt` (le remplissage final est retiré deux fois) ; notre durée suit le conteneur, et les échantillons communs sont identiques.
