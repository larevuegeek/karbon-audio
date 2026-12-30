# Codecs TrueHD et MLP

[Index](../README.md) · [Matroska](../formats/matroska.md)

Dolby TrueHD est le codec sans perte des Blu-ray. Il prolonge MLP (Meridian Lossless Packing), celui du DVD-Audio. Source : [description publique du flux, Dolby](https://developer.dolby.com/globalassets/technology/dolby-truehd/dolbytruehdhighlevelbitstreamdescription.pdf).

## Le flux

Une **unité d'accès** porte 40 échantillons par canal à 48 kHz, 80 à 96 kHz, 160 à 192 kHz : 1/1200 s (1/1102,5 s pour les multiples de 44,1 kHz). Elle contient jusqu'à quatre **sous-flux**.

| Présentation | Sous-flux |
| --- | --- |
| Stéréo | le premier |
| 5.1 | les deux premiers |
| 7.1 | les trois premiers |
| Objets Atmos | le quatrième, ignoré : le 7.1 est déjà un mixage complet |

Une **synchronisation majeure** ouvre au moins une unité sur 128. Elle décrit le flux et remet les paramètres à zéro : c'est le seul point où le décodage peut commencer.

## Décodage

1. **Contrôles** : parité de l'en-tête, CRC de la synchronisation majeure, parité et CRC de chaque sous-flux.
2. **Résidus** : code de Huffman, puis bits de poids faible.
3. **Prédiction** : un filtre sur les échantillons passés (ordre 8 au plus), un autre sur les écarts de prédiction (ordre 4 au plus).
4. **Matrices** : chaque canal peut devenir une combinaison des autres, plus un bruit pseudo-aléatoire reproductible.

## Dans le moteur

Notre enum expose `AudioCodec::TrueHd` et `AudioCodec::Mlp`. [`decoder/truehd/`](../../src/decoder/truehd/) contient :

| Fichier | Rôle |
| --- | --- |
| `truehd_units.rs`, `truehd_major_sync.rs` | Découpage en unités et en sous-flux, description du flux |
| `truehd_substream.rs`, `truehd_entropy.rs`, `truehd_filter.rs`, `truehd_matrix.rs` | Décodage d'un sous-flux |
| `truehd_decoder.rs` | Présentation voulue, unités en entrée, plans en sortie |
| `truehd_packet_decoder.rs` | Matroska `A_TRUEHD`, `A_MLP` |

Comportement :
- **Présentation** : la plus complète. `AudioDecoder::select_stereo`, appelé avant le premier bloc, choisit le mixage stéréo prévu par l'encodeur : deux à quatre fois moins de calcul que le multicanal. Une piste déjà mono ou stéréo ne change pas.
- **Sortie** : `Int { bits: 24 }`, canaux dans l'ordre WAVE. La profondeur d'origine (16, 20 ou 24 bits) n'est pas exposée.
- **Paquet abîmé** : silence jusqu'à la synchronisation majeure suivante ; la durée de la piste est conservée.
- **Changement de disposition ou de fréquence en cours de piste** : silence.
- **Déplacement** : reprise 128 unités avant la cible.
- **Non pris en charge** : fichiers `.thd` et `.mlp` seuls, objets Atmos, MLP dont les deux groupes de canaux ont des fréquences différentes.

## Validation

La table de bruit, que la description publique ne donne pas, a été relevée en mesurant la sortie de FFmpeg. Les tests comparent le décodage au signal d'origine et aux empreintes de FFmpeg sur des flux synthétiques qui couvrent toutes les options du format.
