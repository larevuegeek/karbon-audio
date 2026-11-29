# Codec FLAC

[Index](../README.md) · [Fichier FLAC natif](../formats/flac.md) · [Ogg](../formats/ogg.md)

FLAC compresse des échantillons PCM entiers **sans perte**. Il peut être stocké dans son format natif ou encapsulé dans Ogg. La signature du fichier et les trames du codec sont deux niveaux distincts. [Vue d'ensemble officielle Xiph](https://www.xiph.org/flac/documentation_format_overview.html), [mapping Ogg FLAC](https://www.xiph.org/flac/ogg_mapping.html).

## Comment penser le décodage

Un bloc sonore peut être représenté directement ou à l'aide d'une prédiction et d'un résidu. Le décodeur reconstruit les valeurs :

```text
échantillon = prédiction + résidu
```

Exemple inventé pour comprendre le principe : si la prédiction vaut 1000 et le résidu vaut -3, l'échantillon vaut 997. En conservant les valeurs exactes, cette reconstruction peut être sans perte.

FLAC emploie notamment des prédicteurs fixes ou linéaires et un codage de résidus de type Rice. La gestion des canaux peut aussi exploiter leur corrélation. [Architecture FLAC, Xiph](https://www.xiph.org/flac/documentation_format_overview.html).

## Notre première cible

Avant de décoder, lire STREAMINFO pour obtenir fréquence, canaux et profondeur. Ensuite étudier une trame, ses sous-trames et ses contrôles CRC. Le MD5 de STREAMINFO concerne les échantillons décodés, pas les octets du fichier compressé. [RFC 9639, sections 8.2 et 9](https://www.rfc-editor.org/rfc/rfc9639.html).

Dans notre code, `detect_audio_codec` identifie désormais `AudioCodec::Flac` pour un fichier FLAC natif ayant passé les contrôles initiaux : signature `fLaC`, premier bloc STREAMINFO et longueur annoncée de 34 octets. Aucune lecture supplémentaire n'est nécessaire pour nommer ce codec. Cette identification ne valide pas encore le contenu complet de STREAMINFO ni les trames ; Ogg FLAC reste à traiter dans le lecteur Ogg. Lire correctement STREAMINFO constitue une prochaine étape réalisable indépendamment du décodage.
