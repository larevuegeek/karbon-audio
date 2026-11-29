# Flux DTS Core brut

[Index](../README.md) · [Codec DTS](../codecs/dts.md)

Le flux brut est une suite de trames, sans conteneur RIFF obligatoire. Le noyau DTS Core existe avec des mots de 16 bits ou 14 bits utiles, dans deux ordres d'octets. [Normalisation du flux DTS, FFmpeg](https://github.com/FFmpeg/FFmpeg/blob/master/libavcodec/dca.c).

| Signature initiale hexadécimale | Représentation |
| --- | --- |
| `7F FE 80 01` | 16 bits, big-endian |
| `FE 7F 01 80` | 16 bits, little-endian |
| `1F FF E8 00` | 14 bits utiles par mot de 16 bits, big-endian |
| `FF 1F 00 E8` | 14 bits utiles par mot de 16 bits, little-endian |

En 14 bits, les deux bits de poids fort de chaque mot sont écartés, puis les 14 bits utiles sont concaténés. Il ne suffit pas d'inverser les octets pour obtenir la représentation canonique.

## Champs examinés

Indices de bits dans le préfixe normalisé, à partir de zéro ; l'octet 0 commence par le bit 0 de ce tableau, lu du poids fort vers le poids faible.

| Premier bit | Nombre de bits | Champ |
| --- | --- | --- |
| 0 | 32 | Synchronisation canonique |
| 33 | 5 | Déficit : valeur stockée + 1, attendue à 32 |
| 39 | 7 | Nombre de blocs PCM : valeur stockée + 1, multiple de 8 |
| 46 | 14 | Taille de trame annoncée : valeur stockée + 1, au moins 96 octets |
| 60 | 6 | Mode audio ; notre lecteur accepte 0 à 9 |
| 66 | 4 | Code de fréquence Core ; codes usuels 1–3, 6–8 et 11–13 acceptés |
| 75 | 1 | Bit réservé, nul |
| 85 | 2 | Présence LFE : la valeur 3 est refusée |

Sources : [lecture de l'en-tête DTS Core](https://github.com/FFmpeg/FFmpeg/blob/master/libavcodec/dca.c), [modes et constantes Core](https://github.com/FFmpeg/FFmpeg/blob/master/libavcodec/dca_core.h).

## Notre détection

`source/codec/dts/dts_detector.rs` normalise seulement un préfixe de 12 octets sur la pile. Il faut 12 octets bruts en 16 bits ou 14 octets en représentation 14 bits ; cela tient dans la lecture initiale de 16 octets. Les contrôles ci-dessus donnent `Detected(Dts)` avec codec `Dts`.

La taille de trame annoncée n'est pas encore confrontée aux trames suivantes. Les champs ultérieurs, les CRC et les données ne sont pas validés. La présence d'un noyau Core n'identifie pas le profil DTS-HD ni ses extensions ; un flux uniquement DTS-HD sans Core reste inconnu. Les encapsulations DTS dans WAVE, IEC 61937 ou un autre conteneur demandent leur propre lecteur.
