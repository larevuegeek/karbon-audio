# TTA : fichier `.tta`

[Index](../README.md) · [Codec TTA](../codecs/tta.md) · [Matroska](matroska.md)

True Audio (TTA) range un en-tête fixe, une table des tailles de trames, puis les trames compressées. Les tags (ID3v2 en tête, ID3v1 ou APEv2 en fin) sont facultatifs. Le site du format ne répondant plus, les sources citées sont celles de FFmpeg : [lecteur](https://github.com/FFmpeg/FFmpeg/blob/master/libavformat/tta.c), [décodeur](https://github.com/FFmpeg/FFmpeg/blob/master/libavcodec/tta.c).

## En-tête

22 octets, entiers little-endian, après un éventuel ID3v2.

| Indices inclus | Contenu |
| --- | --- |
| 0–3 | `TTA1` |
| 4–5 | Format : 1 PCM entier, 2 chiffré par mot de passe |
| 6–7 | Canaux |
| 8–9 | Bits par échantillon (8, 16 ou 24) |
| 10–13 | Fréquence d'échantillonnage |
| 14–17 | Durée en échantillons par canal |
| 18–21 | CRC-32 des octets 0 à 17 |

## Trames

Toutes les trames durent `256 · fréquence / 245` échantillons par canal, soit 46 080 à 44,1 kHz (un peu plus d'une seconde), sauf la dernière qui porte le reste. Après l'en-tête vient une **table des tailles** (4 octets par trame), suivie de son propre CRC-32 ; les trames s'enchaînent ensuite. Chaque trame se termine par le CRC-32 de ses octets et se décode sans les précédentes : la recherche se fait à la trame, puis à l'échantillon en écartant le début.

Le CRC-32 est celui de ZIP (polynôme `0xEDB88320` réfléchi), partagé avec APE dans [`util/crc32.rs`](../../src/util/crc32.rs).

## Lecture dans le moteur

- [`tta_header.rs`](../../src/source/format/tta/tta_header.rs) : en-tête, table des trames et positions. Comme FFmpeg, un CRC d'en-tête faux est toléré, mais chaque champ est contrôlé. Le format chiffré est refusé : le décodage demande le mot de passe.
- Détection : `TTA1`, format 1 ou 2, canaux, profondeur et fréquence non nuls.
- Fichier tronqué : les trames complètes sont rendues, puis le flux s'arrête.

En Matroska (`A_TTA1`), il n'y a ni en-tête ni table : la piste donne canaux, profondeur et fréquence, et la durée du segment donne le nombre d'échantillons, d'où la durée de la dernière trame. La dernière trame est reconnue quand, ayant atteint cette durée, il ne reste que son CRC (comme FFmpeg).
