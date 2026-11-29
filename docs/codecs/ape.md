# Codec Monkey's Audio (APE)

[Index](../README.md) · [Structure du fichier APE](../formats/ape.md)

Monkey's Audio compresse des échantillons PCM sans perte. Le format natif commence par `MAC ` ; le niveau de compression annoncé décrit le mode de l'encodeur, sans constituer une validation des données. [Projet Monkey's Audio](https://www.monkeysaudio.com/), [lecteur primaire APE de FFmpeg](https://github.com/FFmpeg/FFmpeg/blob/master/libavformat/ape.c).

Notre enum expose `AudioCodec::Ape`. Il est identifié depuis l'en-tête natif ; avec une version inconnue du format, le résultat reste candidat et le codec reste provisoire. La fréquence, la profondeur et les canaux ne sont pas encore exposés, et les données ne sont pas décodées.

La suite consiste à lire l'en-tête complet, contrôler les limites et la table des trames, puis extraire les métadonnées et les paramètres. L'extension `.ape` ne suffit pas à sélectionner ce codec.
