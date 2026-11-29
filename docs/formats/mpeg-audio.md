# MPEG Audio : MP1, MP2 et MP3

[Index](../README.md) · [Codec MP3](../codecs/mp3.md) · [Tags ID3](../tags.md)

Une suite de trames transporte l'audio. MP3 désigne le **Layer III** ; les Layers I et II appartiennent aussi à MPEG Audio.

## En-tête d'une trame : quatre octets

Les indices sont relatifs au début de la trame. Les bits sont numérotés de 7, à gauche, à 0, à droite.

| Octet | Découpage des bits |
| --- | --- |
| 0 | Synchronisation : huit bits à 1 |
| 1 | Synchronisation 7–5 ; version 4–3 ; layer 2–1 ; protection CRC 0 |
| 2 | Indice débit 7–4 ; indice fréquence 3–2 ; padding 1 ; privé 0 |
| 3 | Mode canaux 7–6 ; extension 5–4 ; copyright 3 ; original 2 ; emphase 1–0 |

Version : `00` = 2.5, `01` réservé, `10` = 2, `11` = 1. Layer : `00` réservé, `01` = III, `10` = II, `11` = I. Débit et fréquence sont des **indices de tables**, dépendant de la version et du layer. [Validation des en-têtes, implémentation FFmpeg](https://ffmpeg.org/doxygen/trunk/mpegaudiodecheader_8h_source.html).

## Confirmer une trame

Exemple : `FF FB 90 00` correspond à MPEG-1 Layer III, 128 000 bit/s, 44 100 Hz. Sans padding, la longueur est `floor(144 × 128000 / 44100) = 417` octets, en-tête compris. Le prochain en-tête attendu se trouve donc 417 octets plus loin. D'autres versions/layers changent la formule ; le débit « free format », indice 0, demande un traitement distinct. [Calcul des paramètres, FFmpeg](https://ffmpeg.org/doxygen/trunk/mpegaudiodecheader_8c_source.html).

## Notre analyseur

Le détecteur vérifie les champs initiaux décrits ci-dessus et refuse aussi la valeur d'emphase réservée `10`, dans les deux bits de droite du quatrième octet. L'indice de débit 0 (« free format ») reste accepté comme candidat. [Vérification des en-têtes dans LAME](https://raw.githubusercontent.com/lameproject/lame/master/mpglib/common.c).

Un en-tête plausible produit toujours `Candidate(MpegAudio)`. Cela n'établit pas le Layer III ni la présence d'autres trames. Un tag ID3 initial masque ce premier en-tête : son parcours sera ajouté dans le traitement dédié, ainsi que la vérification de trames successives. Aucune lecture supplémentaire ni détection de codec n'est effectuée actuellement.
