# Flux AC-3 brut

[Index](../README.md) · [Codec AC-3](../codecs/ac3.md)

Le flux brut est une suite de trames commençant par `0B 77`. Certains transports inversent les octets de chaque mot de 16 bits, donnant `77 0B` ; notre préfixe est alors normalisé avant lecture. [Analyseur AC-3 de FFmpeg](https://github.com/FFmpeg/FFmpeg/blob/master/libavcodec/ac3_parser.c).

## Début normalisé d'une trame

| Indices inclus | Champ |
| --- | --- |
| 0–1 | Synchronisation `0B 77` |
| 2–3 | Premier CRC, non validé par notre détecteur |
| 4 | Code de fréquence sur 2 bits, puis code de taille sur 6 bits |
| 5 | `bsid` sur les 5 bits de poids fort, puis mode du flux sur 3 bits |
| 6… | Mode de canaux et champs conditionnels |

Notre détection demande au moins 8 octets. Le code de fréquence 3 et les codes de taille supérieurs à 37 sont refusés. Les `bsid` 0 à 10 sont traités comme AC-3 ; les valeurs 11 à 16 désignent E-AC-3, dont le layout n'est pas interprété ici. [Distinction AC-3 / E-AC-3](https://github.com/FFmpeg/FFmpeg/blob/master/libavcodec/ac3_parser.c).

## Longueur d'une trame

Le code de taille sélectionne un débit nominal `B` en kbit/s : 32 à 640. À partir du code de fréquence :

| Fréquence nominale | Taille en octets |
| --- | --- |
| 48 kHz | `4 × B` |
| 44,1 kHz | `2 × (floor(320 × B / 147) + (code_taille & 1))` |
| 32 kHz | `6 × B` |

Les `bsid` 9 et 10 abaissent la fréquence et le débit effectifs, tout en conservant la longueur calculée par ces codes. [Table de tailles AC-3, issue d'ATSC A/52](https://github.com/FFmpeg/FFmpeg/blob/master/libavcodec/ac3tab.c).

## Notre détection

`source/codec/ac3/ac3_detector.rs` renvoie d'abord `Candidate(Ac3)` et un codec provisoire `Ac3`. Le lecteur prolonge le tampon jusqu'à 8 Kio maximum, en comptant les octets déjà lus. Il exige trois en-têtes aux positions annoncées, avec le même `bsid`, la même fréquence effective et le même ordre d'octets. Les débits et le padding peuvent varier. Il n'y a pas de recherche arbitraire d'une signature ailleurs dans le fichier.

Deux tailles maximales de 3840 octets et le troisième en-tête de 8 octets tiennent dans cette fenêtre. Une suite cohérente donne `Detected(Ac3)` ; sinon, le candidat reste provisoire. Le contenu et les CRC ne sont pas validés, et seule la présence du troisième en-tête complet est requise. Le saut ID3 commun s'applique avant cette recherche. E-AC-3 et les transports encapsulés restent à implémenter.
