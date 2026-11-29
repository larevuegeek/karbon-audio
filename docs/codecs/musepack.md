# Codec Musepack

[Index](../README.md) · [Structure du fichier Musepack](../formats/musepack.md)

Musepack est un codec avec perte dérivé du MPEG-1 Layer II : 32 sous-bandes de 36 échantillons par trame (1 152 échantillons par canal), une résolution choisie par sous-bande, trois facteurs d'échelle par sous-bande et par trame, et une stéréo milieu/côté par sous-bande. Le décodeur du moteur est un portage de **libmpcdec**, la bibliothèque de référence (licence BSD, mention reproduite dans [`NOTICE`](../../NOTICE)).

## Décodage d'une trame

1. **Résolutions** de chaque sous-bande et de chaque canal :
   - de −1 (bruit de substitution) à 17 ;
   - en SV7 : écarts codés par Huffman d'une sous-bande à l'autre ;
   - en SV8 : de la dernière sous-bande vers la première, avec des tables choisies selon la résolution voisine.
2. **Drapeaux milieu/côté** :
   - en SV7 : un bit par sous-bande utilisée ;
   - en SV8 : le nombre de sous-bandes concernées, puis leur combinaison codée par son rang parmi les combinaisons possibles.
3. **Facteurs d'échelle** :
   - un ordre de transmission (SCFI) dit lesquels des trois facteurs sont répétés ;
   - les valeurs sont des écarts au facteur précédent, de la trame précédente pour le premier ;
   - en SV8, chaque paquet repart d'une trame clé à valeurs absolues.
4. **Échantillons**. Selon la résolution :
   - triplets ou paires groupés en un seul code (3 et 5 niveaux) ;
   - codes de Huffman avec deux tables, choisies par un bit en SV7, ou par l'énergie récente en SV8 ;
   - valeurs brutes de 7 à 16 bits ;
   - en SV8 : positions des valeurs non nulles, puis leurs signes ;
   - bruit pseudo-aléatoire pour la résolution −1.
5. **Requantification** : échantillon × pas de quantification × facteur d'échelle. Le facteur vaut 1/32 768 · 0,83298^(indice − 1), soit environ 1,58 dB par pas. Puis reconstitution gauche/droite.
6. **Synthèse polyphasée** : transformée rapide de Byeong Gi Lee et fenêtre de 512 points, en virgule flottante.

## Retard et durée

Le banc de synthèse retarde le signal de **481 échantillons**. Par défaut, en mode sans blanc, comme libmpcdec :
- ce retard est retiré ;
- le silence initial annoncé par l'encodeur (SV8) est retiré ;
- la fin est coupée à la durée exacte (SV7 avec fin sans blanc, SV8) ;
- le banc est vidé par une trame muette si les données s'arrêtent avant cette durée.

Sans ce mode, toutes les trames sont rendues telles quelles, comme le fait FFmpeg.

## Dans le moteur

Notre enum expose `AudioCodec::Musepack`. [`decoder/musepack/`](../../src/decoder/musepack/) contient :

| Fichier | Rôle |
| --- | --- |
| `musepack_tables.rs` | 53 tables, converties automatiquement depuis la source de libmpcdec |
| `musepack_huffman.rs` | Décodage par table d'accès direct de 256 entrées, avec repli par parcours au-delà de 8 bits |
| `musepack_frame.rs` | Lecture des trames SV7 et SV8 |
| `musepack_synthesis.rs` | Requantification et synthèse |
| `musepack_decoder.rs` | Fichiers, durée, déplacement |

Les coefficients binomiaux du codage des combinaisons (SV8) sont recalculés à la compilation plutôt que recopiés. Les constantes flottantes reprennent les littéraux de libmpcdec chiffre pour chiffre, pour un arrondi identique.

Comportement :
- **Trame illisible** : rendue muette, puis l'erreur est signalée à l'appel suivant.
- **Déplacement** : exact à l'échantillon.
  - En SV7, les facteurs d'échelle sont codés par écarts. 32 trames sont donc décodées avant la cible, comme libmpcdec, pour qu'ils convergent.
  - En SV8, le décodage repart de la trame clé du paquet.
- **Sortie** : `Float`, mono ou stéréo. Les dépassements de ±1 sont conservés.

## Validation

FFmpeg n'encode pas Musepack ; il sert de référence de décodage, en virgule fixe 16 bits, sans retrait du retard ni du silence initial. Le banc compare donc notre mode brut à sa sortie, nos valeurs écrêtées comme les siennes, et juge l'écart en pas de quantification 16 bits.

| Source | Résultat |
| --- | --- |
| 2 échantillons FATE (SV7, SV8) et leurs PCM de référence | à 1 LSB près, y compris l'extrait SV8 pris à 8,39 s ; nos sorties SV7 et SV8 du même morceau sont identiques |
| 5 morceaux SV7 de samples.ffmpeg.org (de 2 à 12 Mo) | tous équivalents à FFmpeg (écart maximal ≈ 1,1 LSB 16 bits), mêmes durées |

Les seuls écarts au-delà de 1 LSB venaient de l'écrêtage du 16 bits de FFmpeg sur des crêtes que notre sortie flottante conserve. Les fichiers testés n'utilisent pas le bruit de substitution : là où il servirait, nos valeurs suivraient le générateur de libmpcdec, et non celui de FFmpeg.

Vitesse : 2 à 2,6 fois celle de FFmpeg (temps processeur, un thread).
