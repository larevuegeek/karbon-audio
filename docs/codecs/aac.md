# AAC

[Index](../README.md) · [MPEG-4](../formats/mpeg4.md) · [ADTS](../formats/adts.md)

AAC est une famille de codages audio avec perte. Le transport peut être un conteneur MPEG-4 ou un flux ADTS ; reconnaître l'un ne remplace pas l'analyse de la configuration du codec.

## Quelles informations chercher ?

Dans MPEG-4, étudier l'entrée de piste audio et sa configuration `AudioSpecificConfig`. Elle contient notamment un type d'objet audio, une fréquence et une configuration de canaux. Les types et extensions distinguent plusieurs profils et outils : éviter de considérer tous les flux AAC comme un unique cas AAC-LC. [Parseur MPEG-4 Audio de FFmpeg](https://ffmpeg.org/doxygen/trunk/mpeg4audio_8c_source.html).

Dans ADTS, le profil, l'indice de fréquence et la configuration des canaux sont accessibles dans l'en-tête ; certaines informations complémentaires peuvent se trouver dans les données AAC. [Parseur ADTS](https://ffmpeg.org/doxygen/trunk/adts__header_8c_source.html).

## Découpage du travail

1. Identifier le transport.
2. Extraire une configuration cohérente et conserver le profil.
3. Isoler les paquets AAC.
4. Étudier la transformation de ces paquets en échantillons.

`AudioCodec::Aac` est désormais identifié dans MPEG-4 par le module `source/format/mpeg4/mpeg4_codec_detector.rs`. Il examine la première piste audio, l'entrée `mp4a` puis ses descripteurs `esds`. Les types MPEG-2 AAC `0x66` à `0x68` sont reconnus directement ; le type MPEG-4 Audio `0x40` demande aussi un AudioSpecificConfig dont le type d'objet est AAC, SBR/PS ou une variante AAC ER reconnue. Un objet CELP ou ALS ne reçoit pas le codec AAC. Le parcours ne valide pas encore la totalité de la configuration, n'expose pas les paramètres et ne décode aucun paquet. L'extension `.aac` ou `.m4a` et le texte `mp4a` seuls ne suffisent pas. ADTS reste à implémenter. Voir [l'état et les limites du lecteur](../implementation.md).
