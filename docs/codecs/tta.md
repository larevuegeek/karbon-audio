# Codec TTA

[Index](../README.md) · [Structure du fichier TTA](../formats/tta.md)

TTA compresse sans perte du PCM entier de 8, 16 ou 24 bits, mono ou multicanal. C'est un codec simple et rapide : pas de paramètres par trame, un état remis à zéro au début de chaque trame. [Décodeur de FFmpeg](https://github.com/FFmpeg/FFmpeg/blob/master/libavcodec/tta.c), [filtre](https://github.com/FFmpeg/FFmpeg/blob/master/libavcodec/ttadsp.c).

## Décodage d'un échantillon

Pour chaque échantillon, les canaux se suivent dans l'ordre WAVE.

1. **Code de Rice adaptatif** (flux de bits LSB-first) :
   - un unaire de bits à 1 terminé par un 0 ;
   - unaire nul : la valeur tient sur `k0` bits ;
   - sinon, le reste de l'unaire et `k1` bits donnent l'écart au-delà de `2^k0`.

   Chaque paramètre suit la moyenne glissante des valeurs : il baisse sous `2^(k+4)` et monte au-delà de `2^(k+5)`. La valeur est enfin repliée : 0, 1, −1, 2, −2…
2. **Filtre adaptatif d'ordre 8** sur les huit dernières sorties et leurs différences. Les coefficients avancent ou reculent d'un pas selon le signe de l'erreur précédente, ce qui en fait un filtre « signe-signe ». Le décalage vaut 10 bits en 8 et 24 bits, 9 bits en 16 bits.
3. **Prédiction fixe d'ordre 1** : on ajoute `x · (2^k − 1) / 2^k` de l'échantillon précédent, avec `k` = 4 en 8 bits et 5 au-delà.

## Décorrélation des canaux

Une fois tous les canaux d'un instant décodés :
- le dernier reçoit la moitié de l'avant-dernier (division arrondie vers zéro) ;
- puis chaque canal, du dernier au premier, devient la différence entre son voisin suivant et lui-même.

En stéréo, on code donc la différence et une moyenne.

## Dans le moteur

Notre enum expose `AudioCodec::Tta`. [`decoder/tta/`](../../src/decoder/tta/) contient :

| Fichier | Rôle |
| --- | --- |
| `tta_frame_decoder.rs` | Trame complète, avec contrôle de son CRC-32 |
| `tta_decoder.rs` | Fichier `.tta` |
| `tta_packet_decoder.rs` | Matroska `A_TTA1` |

Le lecteur de bits LSB-first est partagé avec WavPack : [`decoder/lsb_bit_reader.rs`](../../src/decoder/lsb_bit_reader.rs). La mise à jour des coefficients du filtre est écrite sans branchement : le signe de l'erreur est imprévisible, et la boucle devient vectorisable. Le temps de décodage baisse ainsi de 15 %.

Comportement :
- **CRC faux** : la trame est rendue telle que décodée, puis l'erreur est signalée à l'appel suivant. Une trame illisible est rendue muette.
- **Déplacement** : exact à l'échantillon.
- **Sortie** : `Int { bits: 8, 16 ou 24 }`.
- **Non pris en charge** : le format chiffré.

## Validation

15 fichiers comparés à FFmpeg 9.1, **tous identiques au bit près** :
- 2 échantillons FATE, dont un fichier coupé en pleine trame ;
- 6 fichiers encodés par FFmpeg depuis des extraits réels : 8, 16 et 24 bits, mono, stéréo, 5.1 24 bits à 96 kHz, fichier de 0,3 s ;
- 2 MKA ;
- 5 fichiers de l'encodeur de test, en mono, stéréo et 6 canaux.

Le troisième échantillon FATE, chiffré, est refusé par les deux moteurs.

Vitesse : de 1,0 à 1,3 fois celle de FFmpeg (temps processeur, un thread), qui dispose pourtant d'une version assembleur x86 de ce filtre.
