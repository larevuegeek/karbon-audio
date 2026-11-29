# Ogg

[Index](../README.md) · [Vorbis](../codecs/vorbis.md) · [Opus](../codecs/opus.md) · [FLAC](../codecs/flac.md) · [Speex](../codecs/speex.md)

Ogg est un conteneur de **pages**. Il peut contenir plusieurs flux logiques, y compris non audio.

## En-tête d'une page

Positions relatives au début de la page. Les entiers multioctets sont little-endian.

| Indices inclus | Champ |
| --- | --- |
| 0–3 | `OggS` |
| 4 | Version, actuellement 0 |
| 5 | Drapeaux : continuation, début, fin de flux |
| 6–13 | Position granulaire, interprétée selon le codec |
| 14–17 | Numéro du flux logique |
| 18–21 | Numéro de séquence de page |
| 22–25 | Somme de contrôle CRC |
| 26 | Nombre `n` de segments |
| 27… | Table de `n` longueurs, un octet chacune |
| `27 + n`… | Contenu des segments |

Une longueur 255 indique que le paquet continue ; une longueur inférieure à 255 termine le paquet. Un paquet peut traverser plusieurs pages. [Spécification Ogg, RFC 3533, sections 5–6](https://www.rfc-editor.org/rfc/rfc3533.html).

## Trouver le codec

Reconstruire le premier paquet du flux logique avant de tester sa signature : `01` suivi de `vorbis`, `OpusHead`, `7F` suivi de `FLAC`, ou `Speex` suivi de trois espaces. Ces signatures sont relatives au **paquet**, pas à une position fixe dans le fichier. [Identification des codecs, Xiph](https://wiki.xiph.org/MIMETypesCodecs), [encapsulation FLAC dans Ogg](https://www.xiph.org/flac/ogg_mapping.html).

## Notre analyseur

Il vérifie `OggS`, la version 0 à l'indice 4 et l'absence de bits de drapeaux inconnus à l'indice 5. Il demande au moins 6 octets pour ces contrôles ; la lecture initiale reste plafonnée à 16 octets.

Les trois drapeaux connus occupent les bits de poids faible : `0x01` (continuation), `0x02` (début), `0x04` (fin). Notre masque `0xF8`, soit `11111000`, isole les cinq autres bits : notre détecteur refuse un en-tête qui les utilise. [Description des champs par Xiph](https://www.xiph.org/ogg/doc/framing.html).

Avec 16 octets, nous n'avons pas l'en-tête fixe complet de 27 octets : ces contrôles ne valident pas une page entière ni sa somme de contrôle.

`source/format/ogg/ogg_codec_detector.rs` examine ensuite les pages initiales BOS (début de flux) et leurs tables de segments. Le premier paquet complet d'un flux permet d'identifier Vorbis, Opus, FLAC ou Speex ; les autres flux BOS sont sautés jusqu'à un codec audio reconnu. Le parcours s'arrête à la première page non BOS. Il lit au plus 64 Kio supplémentaires et 256 pages, avec un préfixe de paquet limité à 512 octets. Les contenus restants sont sautés avec `seek` et les limites des pages sont contrôlées par rapport au fichier.

Le module vérifie quelques champs d'identification : version, canaux et fréquence/blocs/framing Vorbis, version et canaux Opus, mapping et STREAMINFO Ogg FLAC, mode, version du flux et canaux Speex. Il ne valide pas les CRC ni tous les paramètres de configuration. Les premiers paquets répartis sur plusieurs pages restent non identifiés : aucun assembleur général de paquets n'est implémenté. Les tags et les échantillons ne sont pas décodés. Sources : [Vorbis I](https://xiph.org/vorbis/doc/Vorbis_I_spec.html), [Opus dans Ogg, RFC 7845](https://www.rfc-editor.org/rfc/rfc7845.html), [mapping FLAC](https://xiph.org/flac/ogg_mapping.html).
