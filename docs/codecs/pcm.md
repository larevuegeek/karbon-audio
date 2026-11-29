# PCM : comprendre les échantillons

[Index](../README.md) · [WAVE](../formats/wave.md) · [AIFF](../formats/aiff.md)

En PCM linéaire, les données représentent directement une suite d'amplitudes échantillonnées. Pour les interpréter, il faut connaître fréquence, canaux, profondeur, représentation numérique et ordre des octets.

WAVE distingue notamment PCM entier et flottant. En PCM WAVE classique, 8 bits est non signé, alors que 16 bits est signé. L'extension WAVEFORMATEXTENSIBLE peut distinguer bits valides et taille de stockage. [WAVEFORMATEX](https://learn.microsoft.com/en-us/windows/win32/api/mmeapi/ns-mmeapi-waveformatex), [WAVEFORMATEXTENSIBLE](https://learn.microsoft.com/en-us/windows/win32/api/mmreg/ns-mmreg-waveformatextensible).

## Exemple entier signé 16 bits little-endian

```text
01 00 -> 1
FF FF -> -1
00 80 -> -32768
```

En Rust : `i16::from_le_bytes([0x01, 0x00])` donne 1. Pour le big-endian, utiliser `from_be_bytes`.

Pour deux canaux entrelacés, une trame d'échantillons rassemble une valeur gauche et une valeur droite. Elle est différente d'une trame compressée MP3.

## Calculer un débit

Exemple PCM 44 100 Hz, stéréo, 16 bits stockés :

```text
octets par trame = 2 canaux × 2 octets = 4
octets par seconde = 44100 × 4 = 176400
bits par seconde = 176400 × 8 = 1411200
```

Ces calculs concernent les données PCM seules. Les en-têtes et tags s'ajoutent à la taille du fichier.

Notre variante `Pcm` reste générale : il faudra conserver séparément signé/flottant, profondeur, stockage et endianness pour lire correctement le son.

Elle est désormais renseignée pour RIFF/WAVE par `source/format/wave/wave_codec_detector.rs`, à partir du chunk `fmt ` : PCM entier, flottant 32/64 bits et sous-formats PCM/flottant de WAVEFORMATEXTENSIBLE. Les canaux, la fréquence, le débit, l'alignement et les bits de stockage sont contrôlés pour cette identification, mais ne sont pas encore exposés dans `AudioAnalysis`. Les échantillons ne sont ni lus ni décodés. Voir [le parcours WAVE et ses limites](../formats/wave.md).
