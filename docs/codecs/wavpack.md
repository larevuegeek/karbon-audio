# Codec WavPack

[Index](../README.md) · [Structure du fichier WavPack](../formats/wavpack.md)

WavPack compresse du PCM entier (8 à 32 bits) ou flottant, **sans perte** ou en mode **hybride** : un fichier `.wv` avec perte, complété par un fichier de correction `.wvc` qui rend l'ensemble sans perte. Depuis la version 5, il compresse aussi le **DSD**. [Format WavPack 5](https://www.wavpack.com/WavPack5FileFormat.pdf), [bibliothèque de référence](https://github.com/dbry/WavPack), [décodeur de FFmpeg](https://github.com/FFmpeg/FFmpeg/blob/master/libavcodec/wavpack.c).

## Décodage d'un bloc PCM

1. **Résidus** : chaque valeur est d'abord située par un compte de bits à 1 parmi des intervalles adaptatifs, délimités par trois médianes par canal ; un code tronqué précise ensuite la valeur dans l'intervalle, puis vient le signe. Deux indicateurs (« holding one », « holding zero ») partagent un bit entre deux comptes successifs. Quand les médianes tombent au plus bas, les longues suites de zéros sont codées d'un bloc. Le flux de bits se lit **LSB-first**.
2. **Décorrélation** : jusqu'à 16 passes, appliquées dans l'ordre inverse du fichier. Chaque passe ajoute au résidu une prédiction pondérée, avec un poids adaptatif à 10 bits de fraction, tirée :
   - de l'échantillon reconstruit `n` rangs plus tôt (termes 1 à 8) ;
   - d'une extrapolation des deux précédents (17 : linéaire, 18 : amortie) ;
   - en stéréo, de l'autre canal (termes −1 à −3).
3. **Stéréo conjointe** : `droite −= gauche >> 1 ; gauche += droite`.
4. **Somme de contrôle** : `crc = crc · 3 + échantillon`, comparée à l'en-tête.
5. **Remise en forme** :
   - décalage des drapeaux ;
   - entiers étendus (bits faibles nuls, à 1, recopiés ou transmis à part) ;
   - flottants reconstitués à partir de la mantisse, de l'exposant maximal et des bits complémentaires (`0x0C`) ;
   - en hybride, bornes du format.

Médianes, poids, historiques et niveaux sont rangés en **logarithmes de base 2** à 8 bits de fraction (tables `256·2^(i/256)` et `256·log2(1 + i/256)`).

En **hybride**, le compte de bits à 1 ne situe que l'intervalle. La valeur est ensuite approchée par dichotomie jusqu'à une tolérance d'erreur, qui suit un débit cible. Avec le débit variable, le niveau lissé de chaque canal ajuste cette tolérance ; avec l'équilibrage, elle se répartit entre les deux canaux.

## DSD

Le sous-bloc `0x0E` commence par une puissance de 2, qui multiplie la fréquence indexée en octets par seconde (44 100 × 2³ × 8 bits = DSD64), puis par le mode :

| Mode | Codage |
| --- | --- |
| 0 | Octets bruts |
| 1 (« fast ») | Chaque octet est tiré d'une distribution choisie par l'octet précédent du canal ; codeur d'intervalle |
| 3 (« high ») | Chaque bit est prédit par une cascade de filtres passe-bas ; codeur d'intervalle binaire |

## Dans le moteur

Notre enum expose `AudioCodec::WavPack`. [`decoder/wavpack/`](../../src/decoder/wavpack/) contient :

| Fichier | Rôle |
| --- | --- |
| `wavpack_bit_reader.rs` | Lecture LSB-first par cache de 64 bits ; une lecture au-delà de la fin est signalée en fin de bloc, sans test dans la boucle |
| `wavpack_words.rs` | Décodage entropique, mode hybride compris |
| `wavpack_decorrelation.rs` | Passes appliquées par tranches de 128 échantillons : le processeur enchaîne la passe suivante pendant que s'achève la précédente. Les deux canaux stéréo avancent dans la même boucle. Sur un fichier hybride à cinq passes, la décorrélation passe ainsi de 2,13 s à 1,68 s |
| `wavpack_block_decoder.rs` | Métadonnées, résidus, passes, remise en forme, somme de contrôle (et celle des bits complémentaires) |
| `wavpack_dsd.rs` | Modes DSD 0, 1 et 3 |
| `wavpack_frame_decoder.rs` | Assemblage des blocs d'une trame dans les plans des canaux |
| `wavpack_decoder.rs` | Fichier `.wv` |
| `wavpack_packet_decoder.rs` | Trames Matroska |

Comportement :

- **Somme de contrôle fausse** : la trame est rendue telle que décodée, l'erreur est signalée à l'appel suivant, puis la lecture peut reprendre. Un bloc illisible est rendu muet.
- **Déplacement** : exact à l'échantillon ; en DSD, à l'octet.
- **Sorties** :
  - entiers à la largeur stockée (`Int { bits: 8 à 32 }`) ;
  - `Float` ;
  - `Dsd` à la fréquence en bits.
- **Non pris en charge** : le fichier de correction `.wvc`. Un fichier hybride est donc décodé avec perte, comme FFmpeg.

## Validation

50 fichiers comparés à FFmpeg 9.1, **tous identiques au bit près** :

- **26 échantillons FATE** produits par l'encodeur de référence : sans perte 8, 12, 16, 24 et 32 bits, flottant, DSD ; hybride 8 à 32 bits et flottant ; mono à 7.1 ; faux stéréo, bits faibles nuls, écrêtage ; 4 modes de vitesse ; un fichier hybride de 56 minutes à débit variable et équilibré.
- **15 fichiers encodés par FFmpeg** depuis des extraits réels : niveaux 0 à 8 ; 8, 16, 24 et 32 bits ; flottant ; mono ; 5.1 24 bits à 96 kHz.
- **4 MKA** `A_WAVPACK4` : deux stéréo, un 5.1 24 bits à 96 kHz, un 7.1 écrit par libmatroska.
- **5 fichiers de l'encodeur de test**.

Vitesse : de 1,0 à 1,2 fois celle de FFmpeg (temps processeur, un thread).

FFmpeg rend muet un bloc mono **sans passe de décorrélation** : il ne remplit la sortie que dans la boucle des passes. Nous rendons les résidus, comme la bibliothèque de référence. Les encodeurs courants ne produisent pas ce cas.
