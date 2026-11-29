# Codec Speex

[Index](../README.md) · [Structure du fichier Ogg](../formats/ogg.md)

Speex est un codec de parole avec perte, de la famille CELP (prédiction linéaire excitée par dictionnaire), publié par la fondation Xiph.org et remplacé depuis par Opus. Le décodeur du moteur est un portage de **libspeex 1.2.1**, la bibliothèque de référence en virgule flottante (licence BSD, mention reproduite dans [`NOTICE`](../../NOTICE)).

## Modes

| Mode | Fréquence | Trame | Construction |
| --- | --- | --- | --- |
| Bande étroite | 8 kHz | 160 échantillons (20 ms) | CELP, LPC d'ordre 10, 4 sous-trames de 40 |
| Large bande | 16 kHz | 320 | bande étroite + bande haute LPC d'ordre 8, réunies par un filtre QMF de 64 coefficients |
| Ultra-large bande | 32 kHz | 640 | large bande + une seconde bande haute, toujours repliée |

Chaque trame commence par son numéro de sous-mode. La bande étroite en compte 8, de 2,15 à 24,6 kbit/s. Le sous-mode 0 désigne une trame vide (silence de la détection d'activité). La bande haute en compte 4, plus le 0 (bande haute absente). Un débit variable (VBR, ABR) change simplement de sous-mode d'une trame à l'autre.

## Décodage d'une trame de bande étroite

1. **Requêtes intégrées** avant le sous-mode : stéréo (équilibre et rapport d'énergie), changement de mode demandé à l'encodeur, données de l'application. Seule la stéréo est interprétée, les autres sont sautées.
2. **LSP** (paires de raies spectrales) :
   - 18 ou 30 bits, en trois ou cinq dictionnaires ajoutés à une répartition linéaire ;
   - interpolés par sous-trame entre la trame précédente et la courante, avec un écart minimal ;
   - convertis en coefficients de prédiction.
3. **Gain global** sur 5 bits, et selon le sous-mode une hauteur globale (7 bits) et un gain de hauteur imposé.
4. **Par sous-trame** :
   - **prédiction à long terme** : hauteur (17 à 144) et trois coefficients pris dans un dictionnaire de gains, appliqués à l'excitation passée ;
   - **innovation** : sous-vecteurs pris dans un dictionnaire de formes (ou bruit pour le sous-mode 1), multipliés par le gain, éventuellement deux fois ;
   - sous-mode 1 : excitation « vocodeur » d'impulsions à la hauteur, mêlées au bruit.
5. **Amélioration perceptuelle**, active par défaut comme dans libspeex et FFmpeg : filtre en peigne sur l'excitation, à la hauteur affinée au quart d'échantillon. Elle décale la sortie d'une sous-trame (40 échantillons).
6. **Synthèse** par le filtre LPC de chaque sous-trame, puis passe-haut de sortie.

Bande haute (modes larges) :
- LSP d'ordre 8 sur 12 bits ;
- innovation propre, mise à l'échelle selon l'énergie de la bande basse et le rapport des deux filtres à 4 kHz ;
- ou **repli** : l'innovation de la bande basse, de signe alterné, avec un seul gain par sous-trame ;
- la synthèse QMF réunit les deux bandes.

**Stéréo d'intensité** : le flux reste mono, et chaque trame transmet un équilibre et un rapport d'énergie. Le décodeur répartit l'échantillon 16 bits entre la gauche et la droite, avec un lissage par échantillon.

## Retard et durée

Les positions granulaires du flux Ogg sont diminuées du **délai de l'encodeur**. Le premier paquet est donc daté avant zéro, de 40 échantillons en bande étroite, 143 en large et 349 en ultra-large pour libspeex. Le décodeur ajoute **son propre délai**, que les positions ignorent : 40, 80 ou 160 échantillons.

Par défaut, en mode sans blanc, les deux délais sont retirés en tête, comme le fait speexdec, l'outil de référence. La fin s'arrête à la dernière position granulaire, moins le délai du décodeur. La sortie est alors alignée sur le signal encodé (vérifié par corrélation, à moins d'un échantillon près). Sans ce mode, tous les échantillons décodés sont rendus, comme le fait FFmpeg.

## Dans le moteur

Notre enum expose `AudioCodec::Speex`. L'en-tête de 80 octets est lu par [`source/codec/speex/`](../../src/source/codec/speex/). [`decoder/speex/`](../../src/decoder/speex/) contient :

| Fichier | Rôle |
| --- | --- |
| `speex_tables.rs` | 17 dictionnaires, convertis automatiquement depuis la source de libspeex |
| `speex_bits.rs` | Lecture du flux, débordement définitif comme dans libspeex |
| `speex_dsp.rs` | Filtres, générateur pseudo-aléatoire, filtre en peigne, QMF |
| `speex_lsp.rs` | LSP : dictionnaires, interpolation, conversion |
| `speex_modes.rs` | Sous-modes, prédiction à long terme, innovation |
| `speex_narrowband.rs` | Trame de bande étroite |
| `speex_wideband.rs` | Bandes hautes, large et ultra-large |
| `speex_stereo.rs` | Stéréo d'intensité |
| `speex_decoder.rs` | Paquets, arrondi 16 bits |

Le flux Ogg est lu par [`decoder/ogg/`](../../src/decoder/ogg/). Les en-têtes de commentaires et les en-têtes supplémentaires sont sautés, et le décodage reprend à la page suivante.

Le calcul suit libspeex opération par opération :
- simple précision, sauf là où le C passe par la double précision (`exp`, `sqrt`, littéraux sans suffixe), conversions comprises ;
- le produit scalaire suit l'ordre de sa version SSE, celle des bibliothèques compilées pour x86 ;
- les constantes reprennent les littéraux de libspeex chiffre pour chiffre.

Comportement :
- **Sortie** : `Int` 16 bits, arrondie comme `speex_decode_int`.
- **Trame illisible** : fin du paquet ; erreur si c'est la première trame.
- **Déplacement** : la position est exacte à l'échantillon.
  - 48 000 échantillons sont décodés avant la cible : 6 s en bande étroite, 1,5 s en ultra-large, soit quelques millisecondes de calcul. Les filtres et l'historique de l'excitation ont ainsi le temps de converger, car la prédiction à long terme propage longtemps l'écart d'un départ à froid.
  - La suite est alors le plus souvent identique au décodage linéaire. Sinon, elle n'en diffère qu'au bit de poids faible : 35 déplacements exacts sur 39 et un pire de 102 dB sur 27 minutes de parole réelle ; au pire 86 dB sur un signal synthétique très périodique.
  - Le bruit de confort des trames de silence peut différer, car le générateur pseudo-aléatoire n'est pas rejoué depuis le début.
- Le masquage des paquets perdus de libspeex n'est pas repris.

## Validation

La référence est libspeex, appelée par FFmpeg (`-c:a libspeex`). Le décodeur natif de FFmpeg en est un portage approché.

| Source | Résultat |
| --- | --- |
| 22 fichiers encodés par libspeex au travers de FFmpeg : bande étroite (qualités 0 à 10, soit les 8 sous-modes), large et ultra-large, mono et stéréo, CBR, VBR, ABR, détection d'activité et transmission discontinue, 1 à 3 trames par paquet | tous identiques au bit près, mêmes durées |
| `talk109-q5.spx` de samples.ffmpeg.org (speexenc 1.0.4, ultra-large bande, 27 minutes) | identique au bit près |

Vitesse : 1,3 à 1,7 fois celle de FFmpeg avec libspeex (temps processeur, un thread).
