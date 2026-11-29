# DSDIFF, généralement nommé DFF

[Index](../README.md) · [DSD et DST](../codecs/dsd.md)

Les entiers sont big-endian. Positions dans le fichier :

| Indices inclus | Champ |
| --- | --- |
| 0–3 | `FRM8` |
| 4–11 | Taille du contenu du chunk principal |
| 12–15 | Type de forme `DSD ` |
| 16… | Sous-chunks |

Chaque sous-chunk contient un identifiant de 4 octets, une taille de 8, puis son contenu. La taille exclut cet en-tête de 12 octets et le bourrage éventuel jusqu'à une position paire.

`FVER` indique la version. `PROP` de type `SND ` contient notamment `FS  ` pour la fréquence, `CHNL` pour les canaux et `CMPR` pour la compression. `CMPR` distingue `DSD ` non compressé et `DST `, compression sans perte du DSD. Les données suivent dans le chunk correspondant. Des chunks peuvent aussi porter des commentaires et informations de morceau. [Spécification Philips DSDIFF v1.5](https://www.sonicstudio.com/pdf/dsd/DSDIFF_1.5_Spec.pdf).

## Notre analyseur

Le détecteur vérifie `FRM8`, le type `DSD ` et une taille big-endian sur 8 octets d'au moins 4, pour inclure ce type. Ces contrôles utilisent exactement les 16 octets initiaux.

Le lecteur délègue ensuite à `source/format/dff/dff_codec_detector.rs`. Il contrôle la limite `début + 12 + taille FRM8` par rapport au fichier physique. Il parcourt les chunks principaux, entre uniquement dans les `PROP` de type `SND `, puis lit les cinq premiers octets du premier `CMPR` trouvé : identifiant sur quatre octets et longueur du nom sur un octet. `DSD ` donne `AudioCodec::Dsd`, `DST ` donne `AudioCodec::Dst`. Le nom descriptif n'est pas chargé ; sa longueur doit tenir dans le chunk.

Chaque taille et son bourrage sont contrôlés par rapport au parent. Les autres contenus, y compris les échantillons, sont sautés avec `seek`. Un budget partagé de **4096 en-têtes de chunks** couvre les deux niveaux : il ne se réinitialise pas dans chaque propriété. Au maximum sont lus 4096 × 12 octets d'en-têtes, 4096 × 4 octets de types de propriétés et 5 octets de compression, en plus des 16 octets initiaux et du saut ID3 éventuel. Aucune allocation ne dépend des tailles annoncées.

Une compression inconnue, un `CMPR` absent ou le budget atteint conserve DFF avec codec `Unknown`. Une taille FRM8 dépassant le fichier produit `UnexpectedEof` ; les tailles internes incohérentes produisent `InvalidData`. Le lecteur s'arrête au premier `CMPR` : il ne valide pas l'unicité des propriétés, la version `FVER`, les paramètres `FS `/`CHNL`, ni la présence ou la validité des trames. Reconnaître DST ne signifie pas savoir le décompresser.

Piège à retenir : dans DSF les tailles incluent les en-têtes ; ici elles les excluent. Les mêmes calculs de saut ne conviennent pas aux deux formats.
