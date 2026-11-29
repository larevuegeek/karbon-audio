# WMA : une famille de codecs

[Index](../README.md) · [Conteneur ASF](../formats/asf.md)

WMA ne désigne pas un seul codage interchangeable. Microsoft distingue notamment Standard, Professional et Lossless. Les variantes Standard et Professional sont avec perte ; Lossless est sans perte.

## Identifier la variante

Dans la description du flux audio, le code de format permet notamment de distinguer :

| Code | Catégorie |
| --- | --- |
| `0x0161` | WMA Standard, `WMAUDIO2` |
| `0x0162` | WMA Professional, `WMAUDIO3` |
| `0x0163` | WMA Lossless |

Cette table présente les catégories de l'encodeur Microsoft cité ; elle ne recense pas tous les identifiants historiques WMA. [Formats de sortie officiels Microsoft](https://learn.microsoft.com/en-us/windows/win32/medfound/windowsmediaaudioencoder).

## Comment aborder notre code

Le GUID initial ASF reconnaît le conteneur. Il faut ensuite atteindre les propriétés du flux audio et sa description avant de conclure WMA.

La variante actuelle `AudioCodec::Wma` regroupe toute la famille. Pour décrire précisément un morceau et préparer son décodage, nous devrons conserver la variante et sa configuration, avec fréquence et canaux.

Les 16 premiers octets ASF ne contiennent pas ces informations. Nous commencerons par l'analyse des objets ASF ; les différents décodeurs WMA viendront ensuite.
