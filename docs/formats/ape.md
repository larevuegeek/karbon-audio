# Monkey's Audio : fichier APE

[Index](../README.md) · [Codec APE](../codecs/ape.md)

La signature native est `MAC `, quatre octets ASCII. Les entiers suivants sont little-endian. L'extension `.ape` est un indice ; notre lecteur utilise les octets. Le fichier peut conserver un en-tête WAV original à l'intérieur : cela ne transforme pas le fichier compressé en WAVE. [Lecteur APE de FFmpeg](https://github.com/FFmpeg/FFmpeg/blob/master/libavformat/ape.c).

## Début d'un fichier à partir de la version 3980

Les indices sont relatifs au début du fichier APE, après un éventuel tag initial.

| Indices inclus | Contenu |
| --- | --- |
| 0–3 | `MAC ` |
| 4–5 | Version numérique, par exemple 3990 pour 3.99 |
| 6–7 | Bourrage réservé, nul |
| 8–11 | Longueur du descripteur, au moins 52 octets |
| 12–15 | Longueur de l'en-tête audio qui suit le descripteur, au moins 24 octets |
| 16… | Autres champs du descripteur, puis en-tête, table de positions et données |

La longueur du descripteur inclut le début du fichier. La longueur de l'en-tête audio est celle d'une autre structure : ces deux nombres ne sont pas des positions absolues. [Structure et lecture des champs](https://github.com/FFmpeg/FFmpeg/blob/master/libavformat/ape.c).

## Versions antérieures

Pour 3800 à 3979, il n'y a pas ce descripteur : après la version viennent le niveau de compression (6–7), les drapeaux (8–9), les canaux (10–11) et la fréquence (12–15). Les tailles modernes ne doivent donc pas être utilisées sur ce layout.

## Notre détection

`source/format/ape/ape_format_detector.rs` contrôle la signature et les 16 premiers octets. Pour les versions 3980 à 3990, il vérifie le bourrage et les tailles minimales annoncées. Pour 3800 à 3979, il vérifie le niveau de compression connu, des canaux non nuls et une fréquence non nulle. Une version hors de ces plages reste `Candidate(Ape)` ; une structure reconnue donne `Detected(Ape)` avec codec `Ape`.

Aucun octet supplémentaire n'est lu pour confirmer la présence des structures annoncées. Ce contrôle initial ne valide ni la table des positions, ni les données compressées, ni leur intégrité. Un préfixe valide peut donc appartenir à un fichier tronqué plus loin. Le tag initial ID3v2.3/2.4 est sauté par le lecteur commun.
