# Musepack : fichier `.mpc`

[Index](../README.md) · [Codec Musepack](../codecs/musepack.md)

Musepack existe en deux versions de flux, toutes deux décodées. La documentation de référence est la source de libmpcdec, sur le [site du projet](https://www.musepack.net/) ([archive des sources r475](https://files.musepack.net/source/musepack_src_r475.tar.gz)) ; les pages de spécification du projet ne répondent plus.

## SV7

| Indices inclus | Contenu |
| --- | --- |
| 0–2 | `MP+` |
| 3 | Version : 7 dans les 4 bits bas (bits hauts : profil de bruit) |
| 4… | Mots de 32 bits **petit-boutistes**, lus bit à bit depuis le bit de poids fort |

Les champs qui suivent, en bits :

| Bits | Champ |
| --- | --- |
| 32 | Nombre de trames |
| 1 + 1 + 6 | Stéréo d'intensité (inutilisée), milieu/côté, plus haute sous-bande |
| 4 + 2 + 2 + 16 | Profil, lien, fréquence (44,1, 48, 37,8 ou 32 kHz), niveau maximal |
| 64 | ReplayGain titre et album (gain, crête) |
| 1 + 11 | Fin sans blanc, échantillons de la dernière trame |
| 1 + 19 + 8 | Recherche rapide, inutilisé, version de l'encodeur |

Les trames suivent sans alignement : un champ de 20 bits donne la taille de la trame en bits, puis viennent ses données. On ne peut donc trouver une trame qu'en lisant toutes les tailles qui la précèdent. Le lecteur les indexe au fil du décodage, ou en ne lisant que ces champs lors d'un déplacement.

## SV8

Après `MPCK` viennent des **paquets** : une clé de deux majuscules, puis une taille sur un ou plusieurs octets (7 bits utiles, bit fort de continuation, en-tête compris). Le paquet `SH` (vérifié par un CRC-32) donne la version, la durée, le silence initial, la fréquence, le nombre de sous-bandes, les canaux (1 ou 2), la stéréo milieu/côté et le nombre de trames par paquet audio (`2^k`).

| Clé | Rôle |
| --- | --- |
| `SH` | Caractéristiques du flux |
| `RG` | ReplayGain |
| `EI` | Encodeur et profil |
| `SO`, `ST` | Position et contenu de la table de recherche |
| `AP` | Trames audio, la première étant une trame clé |
| `CT` | Chapitres |
| `SE` | Fin du flux |

Un paquet audio se décode à partir de sa trame clé : c'est l'unité de recherche. Le lecteur recense les paquets `AP` en sautant d'en-tête en en-tête, sans lire la table `ST`.

## Lecture dans le moteur

- [`musepack_header.rs`](../../src/source/format/musepack/musepack_header.rs) : en-têtes SV7 et SV8, paquets ; un ID3v2 initial est sauté.
- Détection : `MP+` version 7 ou `MPCK`. Un `MP+` d'une autre version (SV4 à SV6) reste candidat et son décodage est refusé.
- Les tags (APEv2 en fin de fichier) ne sont pas encore lus.
