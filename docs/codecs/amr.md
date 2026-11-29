# Codec AMR (AMR-NB, AMR-WB)

[Index](../README.md) · [Structure du fichier AMR](../formats/amr.md) · [MPEG-4 / 3GP](../formats/mpeg4.md)

AMR (Adaptive Multi-Rate) est le codec de parole de la téléphonie mobile, normalisé par le 3GPP. Il existe en deux variantes :
- **AMR-NB**, bande étroite (3GPP TS 26.071 à 26.104) ;
- **AMR-WB**, large bande (TS 26.171 à 26.204, aussi UIT-T G.722.2).

Les deux sont des codecs CELP en virgule fixe, normalisés au bit près : la norme fournit le code C de référence et ses vecteurs de test.

Les décodeurs du moteur sont un portage d'**opencore-amr 0.1.6**, le décodeur d'Android, sous licence Apache 2.0. Ses parties issues du code de référence 3GPP sont redistribuées avec l'autorisation du 3GPP. Les mentions sont dans [`NOTICE`](../../NOTICE), le texte de la licence dans [`licenses/Apache-2.0.txt`](../../licenses/Apache-2.0.txt).

## Les deux variantes

| | AMR-NB | AMR-WB |
| --- | --- | --- |
| Fréquence | 8 kHz | 16 kHz (cœur à 12,8 kHz) |
| Trame | 160 échantillons (20 ms), 4 sous-trames de 40 | 320 échantillons (20 ms), 4 sous-trames de 64 à 12,8 kHz |
| Débits | 4,75 à 12,2 kbit/s (8 modes) | 6,6 à 23,85 kbit/s (9 modes) |
| Spectre | LPC d'ordre 10, LSF quantifiées par sous-vecteurs | LPC d'ordre 16, ISF en deux étages |
| Hauteur | au tiers d'échantillon, au sixième à 12,2 kbit/s | au quart d'échantillon |
| Innovation | 2 à 10 impulsions | 2 à 24 impulsions sur 4 pistes |
| Bande haute | — | 6,4 à 7 kHz : bruit mis en forme par la LPC, gain transmis à 23,85 kbit/s |
| Silence | SID (35 bits) et bruit de confort | SID (35 bits) et bruit de confort |
| Sortie | 13 bits utiles | 14 bits utiles |

## Décodage d'une trame

1. **Bits** : la trame transmet ses bits par ordre d'importance. Ils sont remis dans l'ordre des paramètres d'après une table propre à chaque débit.
2. **Spectre** :
   - LSF (NB) ou ISF (WB) déquantifiées avec une prédiction des trames précédentes ;
   - interpolées pour chacune des 4 sous-trames ;
   - converties en coefficients de prédiction.
3. **Par sous-trame** :
   - excitation passée retardée à la hauteur, interpolée en fraction d'échantillon ;
   - innovation : quelques impulsions de ±1 sur des positions codées ;
   - gains de hauteur et d'innovation ; celui de l'innovation est prédit d'après l'énergie des sous-trames précédentes ;
   - aux bas débits, dispersion de phase de l'innovation, lissage du gain dans le bruit de fond, contrôle de l'énergie de l'excitation.
4. **Synthèse** :
   - NB : filtre LPC, puis post-filtre formantique, contrôle de gain et passe-haut ;
   - WB : filtre LPC en double précision, désaccentuation, passe-haut, suréchantillonnage 12,8 → 16 kHz, et ajout de la bande haute.
5. **Silence** (transmission discontinue) : l'encodeur n'envoie qu'une trame SID de temps en temps. Le décodeur synthétise un bruit de confort dont il interpole le spectre et l'énergie.
6. **Réinitialisation** (AMR-WB) : une trame « homing » prévue par la norme remet le décodeur à zéro. Le motif de réinitialisation est alors rendu.

## Dans le moteur

Notre enum expose `AudioCodec::AmrNb` et `AudioCodec::AmrWb`. [`decoder/amr/`](../../src/decoder/amr/) contient :

| Fichier | Rôle |
| --- | --- |
| `amr_ops.rs`, `amr_wb_ops.rs` | Opérateurs saturés de chaque variante, avec les particularités d'opencore |
| `amr_nb_tables.rs`, `amr_wb_tables.rs` | Tables, converties automatiquement depuis la source d'opencore-amr |
| `amr_nb_decoder.rs` | AMR-NB : bits, paramètres, boucle des sous-trames |
| `amr_nb_lsf.rs`, `amr_nb_codebook.rs`, `amr_nb_gain.rs` | LSF, dictionnaires, gains |
| `amr_nb_filters.rs`, `amr_nb_enhance.rs`, `amr_nb_dtx.rs` | Filtres et post-filtre, traitements du décodeur, bruit de confort |
| `amr_wb_decoder.rs` | AMR-WB : bits, trames de réinitialisation, boucle des sous-trames |
| `amr_wb_lpc.rs`, `amr_wb_excitation.rs`, `amr_wb_synthesis.rs`, `amr_wb_dtx.rs` | ISF et filtres, excitation et gains, synthèse et bande haute, bruit de confort |
| `amr_decoder.rs` | Fichiers `.amr` et `.awb`, paquets des pistes MPEG-4 / 3GP |

L'arithmétique suit opencore opération par opération : saturations, décalages masqués, sommes modulaires des boucles internes. Elle reprend aussi ses écarts au code de référence, car c'est opencore que FFmpeg et Android utilisent. Quelques exemples :
- `norm_s(-1)` vaut 14 ;
- `L_mac` rend la saturation pour −1 × −1 quel que soit l'accumulateur ;
- dans le décodage des gains d'AMR-WB, la mémoire des gains ne se décale que d'une case.

Comportement :
- **Sortie** : `Int` 16 bits, comme opencore. Les bits ramenés à zéro (13 et 14 bits utiles) le sont aussi.
- **Trames** :
  - les trames SID et « pas de données » produisent le bruit de confort ;
  - les autres types réservés valent une trame absente ;
  - l'indicateur de qualité de l'en-tête est ignoré, comme dans l'interface d'opencore utilisée par FFmpeg.
- **Déplacement** : la position est exacte à l'échantillon. Le décodage reprend 100 trames (2 s) avant la cible pour que les prédicteurs et les historiques convergent. Le décodeur est stateful : au-delà de 2 s du début, la suite peut différer légèrement du décodage linéaire.
- Le masquage des trames abîmées signalées par un transport (RTP) est porté, mais le format de stockage ne les produit pas.

## Validation

La référence est opencore-amr, appelé par FFmpeg (`-c:a libopencore_amrnb` ou `libopencore_amrwb`).

| Source | Résultat |
| --- | --- |
| 11 AMR-NB encodés par opencore via FFmpeg (8 débits, transmission discontinue à 4,75, 7,95 et 12,2 kbit/s) | identiques au bit près |
| 8 AMR-NB de la suite FATE (un par débit, autre encodeur, vraie parole) | identiques au bit près |
| 12 AMR-WB encodés par vo-amrwbenc via FFmpeg (9 débits, transmission discontinue à 6,6, 12,65 et 23,85 kbit/s) | identiques au bit près |
| 10 séquences de test 3GPP AMR-WB de FATE (3GP) et 3 fichiers 3GP de FFmpeg | identiques au bit près |

Vitesse : 1,6 à 3 fois celle de FFmpeg avec opencore (temps processeur, un thread).
