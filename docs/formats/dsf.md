# DSF

[Index](../README.md) · [Codec DSD](../codecs/dsd.md)

DSF stocke du DSD et des métadonnées. Les entiers sont little-endian. Structure standard, positions dans le fichier :

| Indices inclus | Champ |
| --- | --- |
| 0–3 | `DSD `, espace compris |
| 4–11 | Taille de ce premier chunk : 28 |
| 12–19 | Taille totale du fichier |
| 20–27 | Position absolue des métadonnées, 0 si absentes |
| 28–31 | `fmt ` |
| 32–39 | Taille du chunk `fmt ` : 52 |
| 40–43 | Version : 1 |
| 44–47 | Identifiant de format : 0 |
| 48–51 | Type de disposition des canaux |
| 52–55 | Nombre de canaux |
| 56–59 | Fréquence |
| 60–63 | Convention d'ordre des bits : valeur 1 ou 8 |
| 64–71 | Nombre d'échantillons par canal |
| 72–75 | Taille d'un bloc par canal : 4096 |
| 76–79 | Réservé |
| 80–83 | `data` |
| 84–91 | Taille du chunk de données |
| 92… | Données |

Les tailles de chunks incluent leurs en-têtes. Les canaux sont stockés en blocs, avec bourrage final possible. La valeur 1 à l'indice 60 indique les bits utiles du moins significatif au plus significatif ; 8 indique l'ordre inverse. Elle ne transforme pas le DSD en PCM 8 bits. Les tags pointés sont ID3v2. [Spécification Sony DSF v1.01, pages 2–4](https://dsd-guide.com/sites/default/files/white-papers/DSFFileFormatSpec_E.pdf).

## Notre analyseur

Le détecteur initial vérifie `DSD ` et la taille initiale 28, encodée aux indices 4–11 par `[28, 0, 0, 0, 0, 0, 0, 0]`. Ces contrôles demandent au moins 12 octets et tiennent dans notre lecture initiale de 16 octets.

Le lecteur complet délègue ensuite à `source/format/dsf/dsf_codec_detector.rs`. Il réutilise ces 16 octets et lit les 64 suivants, soit **80 octets au total hors préfixe ID3 éventuel**. Il vérifie que la taille totale tient dans le fichier, que `fmt ` occupe au moins 52 octets et reste dans les limites DSF, puis lit version et identifiant. La version 1 avec identifiant 0 annonce DSD : le résultat est `AudioCodec::Dsd` après contrôle de la disposition et du nombre de canaux, d'une fréquence non nulle, de l'ordre des bits 1/8, du bloc 4096 et du champ réservé nul. Les fréquences DSD supérieures aux deux valeurs de la spécification historique sont admises.

Une version ou un identifiant non géré conserve le format DSF avec codec `Unknown`. Une description tronquée ou une taille totale dépassant le fichier produit `UnexpectedEof` ; les incohérences structurelles produisent `InvalidData`. Les tailles sont interprétées depuis le début DSF, y compris si la source commence ailleurs. Des octets après la taille DSF annoncée sont tolérés.

Le lecteur s'arrête après la description : il ne lit ni `data`, ni les échantillons, ni les tags pointés. Il ne confronte pas encore le nombre d'échantillons à la longueur des données et n'expose pas les paramètres. Un résultat DSD n'est donc pas une validation du fichier entier.
