# Sun/NeXT AU

[Index](../README.md) · [Codec PCM](../codecs/pcm.md)

Le format AU (`.au`, `.snd`) vient de Sun et NeXT. Son en-tête fixe tient en 24 octets **big-endian**, éventuellement suivi d'une annotation libre ; les échantillons, entrelacés, sont eux aussi big-endian.

| Indices dans le fichier | Taille | Champ |
| --- | --- | --- |
| 0–3 | 4 | `.snd` (`2E 73 6E 64`) |
| 4–7 | 4 | Position des données (au moins 24) |
| 8–11 | 4 | Taille des données, `0xFFFFFFFF` si inconnue |
| 12–15 | 4 | Codage |
| 16–19 | 4 | Fréquence en Hz |
| 20–23 | 4 | Nombre de canaux |
| 24… | Variable | Annotation, jusqu'à la position des données |

| Codage | Contenu | Pris en charge |
| --- | --- | --- |
| 1 | G.711 loi µ, 8 bits | oui |
| 2, 3, 4, 5 | Entier signé 8, 16, 24, 32 bits | oui |
| 6, 7 | Flottant IEEE 32, 64 bits | oui |
| 27 | G.711 loi A, 8 bits | oui |
| 23 à 26 | ADPCM G.721, G.722, G.723 | non (codec `Unknown`) |

Contrairement au WAVE, l'entier 8 bits est **signé**. Codages relevés dans le lecteur de référence de FFmpeg, [`libavformat/au.c`](https://github.com/FFmpeg/FFmpeg/blob/master/libavformat/au.c).

## Lecture dans le moteur

[`au_reader.rs`](../../src/source/format/au/au_reader.rs) reconnaît `.snd` avec une position de données d'au moins 24, lit le codec dans les 16 premiers octets, puis décrit les échantillons pour le [décodeur PCM](../codecs/pcm.md). Une taille inconnue ou plus grande que le fichier est ramenée à la fin physique, au dernier échantillon entier. La variante little-endian `dns.` des stations DEC n’est pas reconnue.

Validation : 9 fichiers produits par FFmpeg (huit codages, mono et 5.1), tous identiques au bit près à son décodage.
