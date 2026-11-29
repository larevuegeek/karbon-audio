# ASF

[Index](../README.md) · [Famille WMA](../codecs/wma.md)

ASF organise des objets : un en-tête, des données, éventuellement des index. Chaque objet débute par un GUID sur 16 octets puis une taille totale sur 8 octets little-endian.

## Début du Header Object

| Indices dans le fichier | Champ |
| --- | --- |
| 0–15 | GUID de l'objet en-tête |
| 16–23 | Taille totale de cet objet |
| 24–27 | Nombre d'objets enfants |
| 28–29 | Deux champs réservés |
| 30… | Objets enfants |

Ce découpage binaire est visible dans [la lecture de l'en-tête ASF par FFmpeg](https://ffmpeg.org/doxygen/trunk/asfdec__f_8c_source.html).

Signature stockée dans le fichier :

```text
30 26 B2 75 8E 66 CF 11 A6 D9 00 AA 00 62 CE 6C
```

Sa représentation textuelle est `75B22630-668E-11CF-A6D9-00AA0062CE6C`. Les champs du GUID ont une convention d'ordre propre ; ne pas inverser uniformément les 16 octets. [Structure ASF, Microsoft](https://learn.microsoft.com/en-us/windows/win32/medfound/asf-file-structure).

## Trouver le codec

Lire les objets de propriétés de flux, distinguer audio et vidéo, puis analyser le format audio associé. ASF peut transporter plusieurs flux ; il ne signifie pas automatiquement WMA. [Profil ASF et formats des flux](https://learn.microsoft.com/en-us/windows/win32/medfound/asf-profile).

## Notre analyseur

Les 16 premiers octets permettent seulement de reconnaître le GUID. Le code ne lit pas encore la taille de l'objet, ses enfants ou les tags. Pour progresser : vérifier les limites de chaque objet, identifier un flux audio, puis lire sa configuration et ses métadonnées.
