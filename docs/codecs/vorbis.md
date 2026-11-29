# Vorbis

[Index](../README.md) · [Conteneur Ogg](../formats/ogg.md)

Vorbis est un codec avec perte, souvent transporté dans Ogg. Ses trois premiers paquets sont l'identification, les commentaires et la configuration de décodage.

## Paquet d'identification

Positions relatives au **paquet Vorbis assemblé**, entiers little-endian :

| Indices inclus | Champ |
| --- | --- |
| 0 | Type de paquet : `0x01` |
| 1–6 | `vorbis` |
| 7–10 | Version : 0 |
| 11 | Nombre de canaux |
| 12–15 | Fréquence |
| 16–19 | Débit maximal indicatif |
| 20–23 | Débit nominal indicatif |
| 24–27 | Débit minimal indicatif |
| 28 | Deux exposants de tailles de blocs |
| 29 | Bit de cadrage |

Le paquet de commentaires commence par `0x03` + `vorbis`, celui de configuration par `0x05` + `vorbis`. Les commentaires contiennent notamment des champs texte. La configuration transmet les structures nécessaires au décodage ; le paquet d'identification seul ne suffit pas. [Spécification Vorbis I, sections 4–5](https://www.xiph.org/vorbis/doc/Vorbis_I_spec.html).

## Notre analyseur

La détection des codecs Ogg est reportée : `detect_audio_codec` retourne encore `Unknown` pour ce conteneur. Pour le moment, nous reconnaissons uniquement le conteneur Ogg. Les indices de cette table sont relatifs au paquet, pas au fichier ; son extraction et l'identification de Vorbis viendront dans le traitement dédié à Ogg.
