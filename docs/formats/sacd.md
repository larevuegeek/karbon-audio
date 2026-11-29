# Image disque SACD (.iso)

[Index](../README.md) · [DSD et DST](../codecs/dsd.md) · [DFF](dff.md)

Une image SACD est la copie des secteurs de 2 048 octets de la couche haute résolution d'un Super Audio CD (format « Scarlet Book »). Elle ne porte aucune signature en tête : les premiers secteurs sont réservés, nuls, et les tables du disque commencent au secteur 510. Les entiers sont gros-boutistes ; les instants sont exprimés en minutes, secondes et trames de 1/75 s.

## Tables

| Secteur | Contenu |
| --- | --- |
| 510 | TOC maître `SACDMTOC` (copie au secteur 520) : positions et longueurs des TOC des deux zones |
| 511–518, 519 | Textes du disque, informations du fabricant |
| Selon le TOC maître | TOC de la zone stéréo `TWOCHTOC`, puis de la zone multicanal `MULCHTOC`, chacun en deux copies |

TOC maître, champs utiles :

| Octets | Champ |
| --- | --- |
| 0x40–0x47 | Première et seconde copie du TOC stéréo |
| 0x48–0x4F | Première et seconde copie du TOC multicanal |
| 0x54, 0x56 | Longueur de chaque TOC, en secteurs |

TOC d'une zone :

| Octets | Champ |
| --- | --- |
| 0x14 | Fréquence : 4 = 64 × 44 100 Hz (DSD64) |
| 0x15 | Codage (4 bits bas) : 0 = DST, 2 et 3 = DSD brut |
| 0x20 | Canaux (2 en stéréo, 5 ou 6 en multicanal) |
| 0x40–0x42 | Durée de la zone |
| 0x45 | Nombre de pistes |
| 0x48–0x4F | Premier et dernier secteur audio |

Les secteurs suivants du TOC contiennent notamment `SACDTRL1`, qui donne le premier secteur et la longueur en secteurs de chaque piste (255 entrées). `SACDTRL2` donne l'instant de début et la durée de chaque piste. On y trouve aussi les index (`SACD_IGL`), une table d'accès (`SACD_ACC`) et les textes des pistes.

## Secteurs audio

| Partie | Contenu |
| --- | --- |
| 1 octet | Nombre de paquets (3 bits forts), nombre de trames qui commencent dans le secteur (3 bits), drapeau DST (bit 0) |
| 2 octets par paquet | Début de trame (bit 15), type (2 : audio, 3 : données annexes, 7 : remplissage), longueur sur 11 bits |
| 3 ou 4 octets par trame | Instant de chaque trame qui commence dans le secteur (4 octets en DST) |
| Le reste | Contenu des paquets, dans l'ordre |

Une trame de 1/75 s (4 704 octets DSD par canal) s'étend sur plusieurs paquets et secteurs. En DST, sa taille varie, et c'est une trame DST complète, la même que dans un DSDIFF compressé. En DSD brut, les octets des canaux sont entrelacés un à un.

## Lecture dans le moteur

- [`sacd_toc.rs`](../../src/source/format/sacd/sacd_toc.rs) : TOC maître et TOC des zones, avec repli sur les copies si la première est illisible, et pistes.
- [`sacd_sector.rs`](../../src/source/format/sacd/sacd_sector.rs) : en-tête des secteurs audio.
- [`sacd_decoder.rs`](../../src/decoder/sacd/sacd_decoder.rs) :
  - secteurs lus par lots de 64 et trames réassemblées à partir des paquets audio ;
  - trames DST confiées au décodeur DST du DSDIFF, trames DSD brutes désentrelacées ;
  - déplacement à l'octet : les trames sont indépendantes, et une dichotomie sur les instants des trames trouve le secteur où commence la trame visée ;
  - trame illisible : silence DSD, puis l'erreur est signalée.
- Détection : 16 octets nuls en tête (sans ID3), puis `SACDMTOC` au secteur 510 ou 520. La sonde est partagée par les lecteurs de référence des bancs d'optimisation, et les autres fichiers inconnus ne coûtent aucune lecture de plus.
- **Pistes** : `list_audio_tracks` rend les pistes de la zone stéréo, puis celles de la zone multicanal, chacune marquée de sa zone (`stereo/3`, `multichannel/3`) et de ses canaux. Le serveur choisit ce qu'il montre.
  - `open_audio_track` lit la plage de trames de la piste, prise dans `SACDTRL2`. Position et durée sont relatives à la piste.
  - Les pistes sont contiguës : mises bout à bout, elles redonnent la zone octet pour octet, sans le prégap de zone (3 s avant la première sur les disques testés).
  - Une zone sans liste de pistes forme une seule piste.
  - Les titres, stockés dans `SACDTTxt`, viendront avec la lecture des tags.
- **Fichier entier** (`open_audio_decoder`, ou `TrackId::WHOLE`) : la zone stéréo, à défaut la multicanal, entière, prégap compris.

## Validation

FFmpeg ne lit pas les images SACD. Le disque réel testé est « A Trick Of The Tail » (Genesis, 2007), avec une zone stéréo et une zone 6 canaux, toutes deux en DST. La validation passe par trois étapes :

1. Un script Python indépendant réempaquette les trames DST des deux zones dans des DSDIFF, sans les décoder (2 minutes en stéréo, 1 minute en multicanal).
2. FFmpeg décode ces DSDIFF à l'identique de notre décodeur DST, au bit près.
3. Notre lecture de l'image rend exactement les mêmes octets DSD que ces DSDIFF : 85 Mo en stéréo, 127 Mo en multicanal, aucun écart. Les déplacements aussi.

Le disque entier a été décodé sans erreur, soit 231 408 trames : exactement la durée du TOC, 51:25:33. Le décodage prend 120 s, soit 26 fois le temps réel. Des images synthétiques couvrent en plus le DSD brut, le repli sur les copies des tables et la détection.
