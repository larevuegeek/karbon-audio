# MP3 : MPEG Audio Layer III

[Index](../README.md) · [Structure MPEG Audio](../formats/mpeg-audio.md)

MP3 est un codec avec perte : le décodage ne restitue pas exactement les échantillons originaux. Le Layer III peut utiliser plusieurs versions MPEG ; « MPEG Audio » ne veut donc pas toujours dire « MP3 ».

## L'identifier

Le champ layer du deuxième octet d'en-tête doit valoir `01`. Les bits de version déterminent ensuite comment interpréter fréquence et débit. La détection actuelle accepte aussi les Layers I et II : elle ne doit pas leur attribuer `AudioCodec::Mp3`. [Lecture des en-têtes MPEG, FFmpeg](https://ffmpeg.org/doxygen/trunk/mpegaudiodecheader_8h_source.html).

## Pourquoi un en-tête ne suffit pas au décodeur

Une trame Layer III comprend un en-tête, éventuellement un CRC, des informations latérales et les données principales. Le réservoir de bits peut faire dépendre une trame de données transportées précédemment. Le décodage demande notamment une lecture de codes Huffman, une reconstruction fréquentielle et une synthèse du signal. [Implémentation primaire du décodeur MPEG Audio de FFmpeg](https://ffmpeg.org/doxygen/trunk/mpegaudiodec__template_8c_source.html).

Notre code expose désormais `AudioCodec::Mp1`, `Mp2` et `Mp3`. Le layer d'un en-tête plausible indique le codec ; le niveau de confiance reste celui du résultat de format associé. Après resynchronisation, le codec est lu depuis le premier en-tête de la suite cohérente retenue. Un candidat Layer I isolé ne doit pas masquer une suite Layer III ultérieure. Nous identifions ces codecs, sans les décoder.

Les candidats initiaux à débit indexé sont désormais confirmés par trois en-têtes cohérents dans une fenêtre de 8 Kio maximum. Sans cette suite, ils restent candidats ; le free format reste également provisoire. Suite du travail proposée : traiter les cas restants, exposer fréquence/canaux/débit, puis étudier le décodage séparément.
