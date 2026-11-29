# WavPack : fichier `.wv`

[Index](../README.md) · [Codec WavPack](../codecs/wavpack.md) · [Matroska](matroska.md)

Un fichier WavPack est une suite de **blocs** autonomes, chacun commençant par `wvpk`. Il n'y a pas d'en-tête de fichier : le premier bloc donne les caractéristiques du flux, et chaque bloc se décode sans les précédents. Les tags (APEv2, plus rarement ID3v1) sont rangés après le dernier bloc. [Format WavPack 5 (David Bryant)](https://www.wavpack.com/WavPack5FileFormat.pdf), [bibliothèque de référence](https://github.com/dbry/WavPack), [lecteur de FFmpeg](https://github.com/FFmpeg/FFmpeg/blob/master/libavformat/wvdec.c).

## En-tête de bloc

32 octets, entiers little-endian.

| Indices inclus | Contenu |
| --- | --- |
| 0–3 | `wvpk` |
| 4–7 | Taille du bloc moins 8 (paire, au moins 24) |
| 8–9 | Version : `0x402` à `0x410` |
| 10 | Octet haut (bits 32–39) de l'indice du bloc |
| 11 | Octet haut de la durée totale |
| 12–15 | Durée totale du flux en échantillons ; `0xFFFFFFFF` : inconnue |
| 16–19 | Indice du premier échantillon du bloc |
| 20–23 | Échantillons par canal du bloc (octets en DSD) ; 0 : bloc sans audio |
| 24–27 | Drapeaux |
| 28–31 | Somme de contrôle des échantillons décodés |

La durée totale tient sur 40 bits, mais chaque unité de l'octet haut vaut 2³² − 1 et non 2³² : la valeur `0xFFFFFFFF` des 32 bits bas reste ainsi réservée à « inconnue ».

Principaux drapeaux :

| Bits | Sens |
| --- | --- |
| 0–1 | Octets par échantillon moins 1 (1 à 4) |
| 2 | Bloc mono (sinon stéréo) |
| 3 | Mode hybride (avec perte sans le fichier de correction `.wvc`) |
| 4 | Stéréo conjointe (milieu/côté) |
| 7 | Flottants 32 bits |
| 8 | Entiers étendus (bits de poids faible constants ou transmis à part) |
| 9–10 | Hybride : débit variable, équilibrage entre canaux |
| 11 / 12 | Premier / dernier bloc de la trame |
| 13–17 | Décalage à gauche des échantillons décodés |
| 23–26 | Fréquence indexée (6 000 à 192 000 Hz) ; 15 : dans `ID_SAMPLE_RATE` |
| 30 | Faux stéréo : deux canaux identiques, un seul codé |
| 31 | DSD (WavPack 5) |

## Trames multicanal

Un bloc porte un ou deux canaux. Au-delà, une **trame** réunit plusieurs blocs de même indice et de même durée, du drapeau « premier » au drapeau « dernier ». Les canaux suivent l'ordre du masque WAVE, annoncé dans le premier bloc par `ID_CHANNEL_INFO` (nombre de canaux, puis masque de 0 à 4 octets). L'encodeur de référence code un 5.1 en un bloc stéréo (avant gauche et droit), deux blocs mono (centre, LFE) et un bloc stéréo (arrière) ; celui de FFmpeg en trois blocs stéréo.

## Sous-blocs de métadonnées

Après l'en-tête vient une suite de sous-blocs : un octet d'identifiant, puis la taille **en mots de 16 bits** (un octet, ou trois si le bit `0x80` est levé). Le bit `0x40` signale une taille impaire : le dernier octet n'est qu'un remplissage. Les identifiants `0x20` et au-delà sont facultatifs ; un identifiant obligatoire inconnu rend le bloc indécodable.

| Identifiant | Contenu |
| --- | --- |
| `0x02` | Termes de décorrélation (un octet par passe) |
| `0x03` | Poids initiaux |
| `0x04` | Historique initial des passes |
| `0x05` | Médianes du codeur entropique |
| `0x06` | Profil hybride (débit, niveaux) |
| `0x08`, `0x09` | Paramètres des flottants, des entiers étendus |
| `0x0A` | Flux de bits des résidus |
| `0x0B`, `0x0C` | Flux de correction (`.wvc`), bits complémentaires sans perte |
| `0x0D` | Nombre de canaux et masque |
| `0x0E` | Données DSD |
| `0x21`, `0x22` | En-tête et fin du fichier WAV d'origine |
| `0x26` | MD5 de l'audio d'origine |
| `0x27` | Fréquence non indexée (3 octets) |

## Lecture dans le moteur

- [`wavpack_block.rs`](../../src/source/format/wavpack/wavpack_block.rs) : en-tête, sous-blocs, caractéristiques du flux (canaux, masque, fréquence, entier, flottant ou DSD).
- [`wavpack_reader.rs`](../../src/source/format/wavpack/wavpack_reader.rs) : trames lues d'un seul tenant, blocs sans audio sautés, octets étrangers franchis (recherche de l'en-tête suivant sur 1 Mio), fin du flux devant un tag ou un bloc tronqué. La recherche s'appuie sur un index des trames construit à la demande, en sautant d'en-tête en en-tête sans lire les données.
- Détection : un en-tête `wvpk` de version valide en tête du fichier, après un éventuel ID3v2.

En Matroska (`A_WAVPACK4`), l'en-tête est réduit : la trame donne la durée, puis pour chaque bloc ses drapeaux, sa somme de contrôle et, s'il y a plusieurs blocs, sa taille ; la version vient de `CodecPrivate`. Le moteur reconstitue les en-têtes avant de décoder. [Codecs Matroska](https://www.matroska.org/technical/codec_specs.html).
