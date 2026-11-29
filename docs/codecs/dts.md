# Codec DTS

[Index](../README.md) · [Structure DTS Core brut](../formats/dts.md)

DTS désigne une famille de codages et de profils. Le noyau DTS Core peut être transporté dans un flux brut ou encapsulé, avec des extensions éventuelles. Un en-tête Core ne suffit pas à conclure qu'un fichier est DTS-HD Master Audio. [Analyse des profils et extensions, FFmpeg](https://github.com/FFmpeg/FFmpeg/blob/master/libavcodec/dca_parser.c).

Notre variante `AudioCodec::Dts` identifie uniquement la famille depuis un préfixe DTS Core vérifié. Elle ne distingue pas encore les profils, ne décrit pas les extensions et ne décode aucun paquet. Les représentations 14/16 bits et big/little-endian concernent l'emballage des bits compressés ; elles ne sont pas la profondeur PCM obtenue après décodage.

La suite consiste à parcourir les trames, contrôler leurs limites et leur cohérence, puis lire les paramètres et extensions avant d'aborder le décodage.
