# ALAC : Apple Lossless

[Index](../README.md) · [MPEG-4](../formats/mpeg4.md)

ALAC compresse du PCM sans perte. La configuration du codec accompagne les paquets, notamment dans un conteneur M4A ou CAF. Il faut accéder à cette configuration par le conteneur, plutôt que chercher arbitrairement le texte `alac` dans tout le fichier. [Documentation Apple du magic cookie ALAC](https://github.com/macosforge/alac/blob/master/ALACMagicCookieDescription.txt).

## ALACSpecificConfig : 24 octets

Indices relatifs au **début de cette configuration**, pas au fichier ni à la box qui l'englobe. Les entiers multioctets sont big-endian.

| Indices inclus | Champ |
| --- | --- |
| 0–3 | `frameLength` |
| 4 | Version compatible |
| 5 | Profondeur en bits |
| 6–8 | Paramètres `pb`, `mb`, `kb` |
| 9 | Nombre de canaux |
| 10–11 | `maxRun` |
| 12–15 | Taille maximale de trame |
| 16–19 | Débit moyen |
| 20–23 | Fréquence |

Le magic cookie complet peut aussi contenir des informations de disposition de canaux. [Description des champs par Apple](https://github.com/macosforge/alac/blob/master/ALACMagicCookieDescription.txt).

## Notre objectif initial

Le module `source/format/mpeg4/mpeg4_codec_detector.rs` identifie désormais `AudioCodec::Alac` dans MPEG-4 : il localise la première piste audio et son entrée `alac` dans `stsd`, puis vérifie la présence d'une box de configuration `alac` avec un FullBox version/drapeaux 0 et au moins les 24 octets de configuration. Les 16 octets initiaux du fichier ne contiennent généralement pas ces informations. L'extraction et la validation des valeurs de fréquence, de canaux et de profondeur restent à faire ; le type du codec est identifié sans décoder les paquets. Voir [les limites du parcours de boxes](../implementation.md).

Le décodage des paquets constituera une étape séparée ; la lecture de ces 24 octets décrit le flux sans décoder sa musique.
