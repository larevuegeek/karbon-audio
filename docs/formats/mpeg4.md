# MPEG-4 : M4A, M4B et MP4

[Index](../README.md) · [AAC](../codecs/aac.md) · [ALAC](../codecs/alac.md) · [AMR](../codecs/amr.md)

Cette famille utilise des *boxes*, proches des atoms QuickTime. Les entiers sont big-endian.

## Une box ordinaire

Positions relatives au début de la box :

| Indices inclus | Champ |
| --- | --- |
| 0–3 | Taille totale, en-tête compris |
| 4–7 | Type, par exemple `ftyp` |
| 8… | Contenu |

Si la taille vaut 1, une taille étendue sur 64 bits suit le type ; le contenu commence alors à 16. Une taille 0 s'étend jusqu'à la fin du fichier. [Structure des atoms, documentation Apple](https://developer.apple.com/library/archive/documentation/QuickTime/QTFF/QTFFChap1/qtff1.html).

Pour une `ftyp` avec en-tête ordinaire, le contenu commence par une marque principale de 4 octets, une version mineure de 4, puis des marques compatibles. `M4A `, `M4B `, `mp41`, `mp42` et `isom` sont des marques, pas des codecs. Des fichiers d'autres usages partagent cette organisation. [Registre officiel des marques MP4RA](https://mp4ra.org/registered-types/brands).

## Trouver le codec

Parcourir les pistes dans `moov`, identifier les pistes audio, puis leurs descriptions `stsd`. L'entrée `alac` désigne ALAC ; `samr` et `sawb` désignent AMR-NB et AMR-WB (fichiers 3GP), chaque échantillon contenant une ou plusieurs trames au format de stockage AMR ; `mp4a` nécessite d'examiner sa configuration pour identifier précisément le type audio. Ne pas conclure « AAC » à partir de `.m4a`. [Registre des descriptions de codecs](https://mp4ra.org/registered-types/codecs), [lecteur MOV/MP4 de FFmpeg](https://ffmpeg.org/doxygen/trunk/mov_8c_source.html).

## Notre analyseur

Le détecteur cherche une `ftyp` au début et utilise au maximum les 16 octets disponibles :

| Cas | Contrôle et résultat |
| --- | --- |
| Taille ordinaire | Au moins 16, puis marques compatibles par groupes de 4 octets |
| Taille 0 | Box étendue jusqu'à la fin du fichier ; sa longueur réelle reste à vérifier |
| Taille 1 | Taille étendue sur 64 bits : au moins 24, puis groupes de 4 ; renvoie un candidat car la marque est hors du tampon |
| Marques `M4A `, `M4B `, `M4P `, `M4V `, `mp41`, `mp42` | `Detected(Mpeg4)` |
| Marques `isom`, `iso2` à `iso9`, `isoa`, `isob`, `isoc`, `dash` | `Candidate(Mpeg4)` : famille ISO à préciser |
| Autre marque principale | `Unknown`, même si une marque compatible reconnue se trouve plus loin |

Le registre distingue les marques MPEG-4 des marques ISO génériques ; celles-ci ne prouvent pas la présence d'audio. [Données du registre officiel MP4RA](https://raw.githubusercontent.com/mp4ra/mp4ra.github.io/main/data/brands.csv).

Les tailles sont contrôlées comme des valeurs annoncées ; leur correspondance au fichier réel reste à vérifier. Avec une taille étendue, les indices 8–15 contiennent la taille, donc ne doivent pas être interprétés comme une marque. [Lecteur des boxes MOV/MP4 de FFmpeg](https://raw.githubusercontent.com/FFmpeg/FFmpeg/master/libavformat/mov.c).

Les boxes précédant `ftyp` et les marques compatibles restent à gérer. La détection du format sur les 16 octets est complétée par `source/format/mpeg4/mpeg4_codec_detector.rs` pour le codec : parcours de `moov/trak/mdia`, handler `soun`, puis `minf/stbl/stsd`. La première piste audio est utilisée ; les préférences de piste par défaut ne sont pas encore interprétées.

Le module identifie AAC via les descripteurs `esds` et ALAC via l'entrée et sa configuration `alac`. Il saute les contenus sans intérêt avec `seek`, notamment `mdat` et les pochettes, même lorsque `moov` est à la fin. Il ne charge pas tout le fichier ni toute la box `moov`. Les lectures supplémentaires sont plafonnées à 64 Kio et la configuration `esds` à 4 Kio. Une configuration absente, une limite atteinte, une version non gérée ou plusieurs descriptions de codecs différents laissent le codec `Unknown`. Les tailles incohérentes et erreurs de lecture remontent à l'appelant. Voir [les limites détaillées de l'implémentation](../implementation.md).
