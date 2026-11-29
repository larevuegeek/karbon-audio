# AAC transporté en ADTS

[Index](../README.md) · [Codec AAC](../codecs/aac.md)

ADTS est un transport par trames pour AAC. Une extension `.aac` seule ne garantit pas ADTS.

## Début d'une trame

Positions relatives à la trame :

| Octet(s) | Champs utiles |
| --- | --- |
| 0 et bits 7–4 de 1 | Synchronisation sur 12 bits : tous à 1 |
| 1 | Identifiant MPEG, layer sur 2 bits (doit valoir 0), protection CRC |
| 2 | Profil sur 2 bits, indice de fréquence sur 4 bits, début de configuration des canaux |
| 2–3 | Configuration des canaux, répartie sur 3 bits |
| 3–5 | Longueur totale de trame sur 13 bits |
| 5–6 | Remplissage du tampon et nombre de blocs AAC |

L'en-tête fixe et variable fait 7 octets. Pour le cas usuel d'un seul bloc, la présence de CRC ajoute 2 octets ; plusieurs blocs demandent des règles supplémentaires. La configuration de canaux 0 renvoie à une description dans le flux. [Parseur ADTS de FFmpeg](https://ffmpeg.org/doxygen/trunk/adts__header_8c_source.html).

## À prévoir dans notre code

ADTS n'est pas encore détecté. Tester seulement `FF F…` pourrait confondre plusieurs flux : vérifier le layer, l'indice de fréquence et les longueurs, puis rechercher une trame suivante cohérente.

Les 16 premiers octets peuvent fournir un candidat ; ils ne garantissent pas une seconde trame. Des tags initiaux peuvent aussi déplacer le début de l'audio. Il faudra distinguer `AudioFileFormat` pour le transport et `AudioCodec::Aac` pour le codage.
