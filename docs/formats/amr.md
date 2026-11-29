# Fichier AMR (.amr, .awb)

[Index](../README.md) · [Codec AMR](../codecs/amr.md) · [MPEG-4 / 3GP](mpeg4.md)

Le format de stockage des trames AMR est défini par la RFC 4867, section 5. C'est le format des fichiers `.amr` (bande étroite) et `.awb` (large bande). Les enregistrements des téléphones utilisent surtout le conteneur 3GP, une variante de MPEG-4 ; ses pistes `samr` et `sawb` transportent les mêmes trames.

## Structure

| Partie | Contenu |
| --- | --- |
| Signature | `#!AMR\n` (6 octets) ou `#!AMR-WB\n` (9 octets) |
| Trames | Un octet d'en-tête, puis les données de la trame |

En-tête d'une trame :

| Bits | Champ |
| --- | --- |
| 7 | Zéro |
| 6 à 3 | Type de trame : débit, SID ou « pas de données » |
| 2 | Indicateur de qualité (trame intacte) |
| 1 à 0 | Zéro |

Taille des données selon le type :

| Variante | Débits 0 à 7 (ou 8) | SID | Pas de données (15) et types réservés |
| --- | --- | --- | --- |
| AMR-NB | 12, 13, 15, 17, 19, 20, 26, 31 octets | 5 (type 8) | 0 |
| AMR-WB | 17, 23, 32, 36, 40, 46, 50, 58, 60 octets | 5 (type 9) | 0 |

Les bits de chaque trame sont rangés par ordre d'importance, poids fort en tête. Le dernier octet est complété par des zéros. Une trame SID contient 35 bits de paramètres, son type (premier ou mise à jour), puis le débit de la parole qui l'entoure. Le fichier ne contient ni durée ni index : la durée se déduit du nombre de trames, à raison de 20 ms par trame.

Les variantes multicanales (`#!AMR_MC1.0\n`, `#!AMR-WB_MC1.0\n`) ne sont pas reconnues.

## Dans le moteur

- [`source/format/amr/`](../../src/source/format/amr/) reconnaît les deux signatures et en déduit `AudioCodec::AmrNb` ou `AmrWb`.
- [`decoder/amr/amr_decoder.rs`](../../src/decoder/amr/amr_decoder.rs) :
  - parcourt les trames une fois à l'ouverture, pour la durée et la position d'une trame sur 50 ;
  - décode par lots de 25 trames ;
  - ignore une dernière trame tronquée.
- En MPEG-4 / 3GP, `samr` et `sawb` sont lues par le lecteur MPEG-4. Chaque échantillon y contient une ou plusieurs trames au format de stockage, et la liste d'éditions est appliquée.
