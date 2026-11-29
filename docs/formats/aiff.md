# AIFF et AIFF-C

[Index](../README.md) · [Codec PCM](../codecs/pcm.md)

| Indices dans le fichier | Taille | Champ |
| --- | --- | --- |
| 0–3 | 4 | `FORM` |
| 4–7 | 4 | Taille du contenu FORM, big-endian |
| 8–11 | 4 | `AIFF` ou `AIFC` |
| 12… | Variable | Chunks : identifiant 4 octets, taille 4, contenu |

Les chunks de taille impaire sont complétés pour conserver un alignement pair. `COMM` décrit le son ; `SSND` contient un offset, une taille de bloc puis les données sonores.

Dans le **contenu de COMM** :

| Indices relatifs inclus | Champ |
| --- | --- |
| 0–1 | Nombre de canaux |
| 2–5 | Nombre de trames d'échantillons |
| 6–7 | Bits par échantillon |
| 8–17 | Fréquence au format flottant étendu 80 bits |
| 18–21 | AIFF-C : identifiant de compression |

AIFF transporte du PCM entier big-endian. AIFF-C ajoute un type : par exemple `NONE` pour PCM big-endian et `sowt` pour PCM little-endian. D'autres types existent. [Référence d'implémentation primaire : lecteur AIFF de FFmpeg](https://ffmpeg.org/doxygen/trunk/aiffdec_8c_source.html).

## Notre analyseur

Le détecteur vérifie `FORM`, le type `AIFF`/`AIFC` et une taille big-endian d'au moins 4, pour inclure ce type. Ces contrôles demandent 12 octets et tiennent dans notre lecture initiale de 16 octets ; ils ne valident pas les chunks suivants.

`source/format/aiff/aiff_codec_detector.rs` parcourt ensuite au plus 4096 chunks, contrôle leurs limites et respecte le padding impair. Il lit les 18 premiers octets de COMM en AIFF, ou 22 en AIFC. PCM entier (`NONE`, `twos`, `sowt`) et flottant (`fl32`/`FL32`, `fl64`/`FL64`) sont identifiés avec contrôle des canaux, profondeur et représentation positive/finie de la fréquence étendue. Les autres compressions restent `Unknown`.

Les échantillons SSND sont sautés, y compris s'ils précèdent COMM. Une description absente ou un budget atteint conserve le codec inconnu ; les tailles incohérentes sont rejetées. Le module s'arrête au premier COMM exploitable : il ne valide pas FVER, le nom de compression, la présence de SSND ni sa correspondance au nombre de trames. Il n'expose pas encore les paramètres et ne convertit pas la fréquence 80 bits. Pour une future lecture de SSND, il faudra appliquer son offset avant les échantillons.

Pour notre documentation, la source citée est une implémentation de référence à étudier ; elle n'est pas présentée comme la spécification normative Apple.
