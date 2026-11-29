# État de notre analyseur et suite du travail

[Index](README.md) · [Code concerné](../src/analyser/audio_analyser.rs)

Photographie du code au **28 octobre 2026**. Mettre cette fiche à jour lorsque le comportement change.

Le [corpus public reproductible](../tests/audio-corpus/README.md) complète la bibliothèque privée : 204 fixtures, attentes documentées et empreintes figées. Les lacunes encore ouvertes y sont comptées explicitement.

## Organisation du code

Les connaissances des fichiers et des codecs sont regroupées sous `src/source/` :

```text
audio/
├── source/
│   ├── format/
│   │   ├── mod.rs          # AudioFileFormat et AudioFormatResult
│   │   ├── audio_format_detector.rs  # Choix du détecteur selon le préfixe
│   │   ├── audio_format_extension.rs # Indice fourni par l'extension
│   │   ├── wave/           # wave_format_detector.rs, wave_codec_detector.rs et tests
│   │   ├── ogg/
│   │   └── …
│   └── codec/
│       ├── mod.rs          # AudioCodec
│       ├── audio_codec_detector.rs  # Identification à partir d'un en-tête initial
│       ├── mpeg_audio/     # MP1, MP2 et MP3, confirmation des trames
│       ├── ac3/
│       ├── dts/
│       ├── vorbis/         # Paquet d'identification
│       ├── opus/
│       └── …
├── analyser/
│   ├── audio_analyser.rs   # AudioAnalysis et coordination des lectures bornées
│   ├── directory.rs        # Parcours des dossiers et bilan
│   ├── parallel_audio_scan.rs
│   ├── diagnostics/        # Inspection ponctuelle, sans modifier la détection
│   ├── comparison/         # Mesures, Symphonia et références historiques
│   └── tests/              # Tests de coordination et corpus public
├── decoder/                # Futur décodage des échantillons
├── metadata/               # read_metadata : tags et propriétés audio en une lecture
├── resampler/
└── tags/                   # Modèle Tags/TagKey et lecture par format (voir tags.md)
    ├── tag_reader.rs       # read_tags : sonde, ID3v2 de tête, aiguillage, tags d'extrémités
    ├── id3/, ape/          # ID3v2, ID3v1, APEv2
    ├── vorbis/             # Commentaires Vorbis : FLAC et Ogg
    ├── mp4/, asf/, matroska/
    ├── chunks/             # WAV, AIFF, DSF, DFF, CAF
    └── sacd/               # Textes du Scarlet Book
```

Chaque dossier de format contient sa reconnaissance initiale. Son fichier `<format>_codec_detector.rs`, lorsqu'il existe, lit la structure du conteneur pour identifier le codec : le parcours des chunks WAVE reste donc dans `source/format/wave`, et non dans le module PCM. Ogg lit les pages et délègue l'interprétation des paquets d'identification à `source/codec/{vorbis,opus,flac}`. Les flux bruts AC-3 et DTS sont reconnus à partir de leurs en-têtes de codec. Les fichiers sont préfixés par leur format ou codec (`wave_format_detector.rs`, `wave_codec_detector_tests.rs`, `ac3_detector.rs`, `opus_identification.rs`) ; seuls les fichiers de déclaration de modules gardent le nom `mod.rs`.

Les tests spécifiques accompagnent leur lecteur. Les outils de comparaison restent conditionnés par `compare-symphonia`, et leurs anciennes versions sont conservées dans `analyser/comparison/optimization_baseline*`. Le rangement du 28 octobre ne change ni leurs algorithmes de référence, ni les budgets de lecture, ni les attentes du corpus. Les réexportations dans `analyser/mod.rs` préservent les points d'entrée existants.

## Ce que fait le code

`read_audio_file` ouvre le fichier et lit initialement **au maximum 16 octets** avec `take(16).read_to_end`. Si ces octets commencent par `ID3`, il vérifie l'en-tête ID3v2.2/2.3/2.4, calcule la position après le tag, vérifie qu'elle ne dépasse pas le fichier, puis effectue un `seek` direct et lit **au maximum 16 octets supplémentaires**. Le contenu du tag n'est pas chargé. Les recherches MPEG/AC-3 ou les parcours WAVE/MPEG-4 décrits ci-dessous peuvent ensuite prolonger la lecture. Ces plafonds ne promettent pas un seul appel au système : la lecture peut nécessiter plusieurs opérations internes. Un fichier plus court produit un tampon plus court.

`detect_audio_format` examine uniquement la tranche fournie et renvoie :

| Résultat | Sens dans notre code |
| --- | --- |
| `Detected(format)` | Les vérifications initiales de cette branche ont réussi |
| `Candidate(format)` | Format plausible à confirmer : MPEG Audio, AC-3, version APE inconnue ou famille ISO/MPEG-4 ambiguë |
| `NeedMoreData { minimum_len }` | La tranche est trop courte pour poursuivre cette vérification |
| `Unknown` | Aucun format reconnu par les règles actuelles |

`Detected` n'est pas une validation complète du fichier. `Unknown` peut correspondre à un format valide encore non pris en charge.

Si la reconnaissance initiale renvoie `Unknown`, le lecteur prolonge le tampon jusqu'à **64 Kio au maximum**, en comptant les octets déjà lus. Pour un `Candidate(MpegAudio)` à débit indexé, il utilise une fenêtre de **8 Kio au maximum**. Ces fenêtres commencent à la position de l'en-tête analysé (après le tag si ID3 est présent), sans revenir en arrière. Le lecteur recherche trois en-têtes MPEG aux distances annoncées, avec la même version, le même layer et la même fréquence, et renvoie `Detected(MpegAudio)` si cette suite existe. Le débit et le padding peuvent varier. Une signature isolée est insuffisante. Sans suite cohérente, le résultat initial reste `Unknown` ou `Candidate`. Les formats déjà reconnus suivent leur chemin dédié ; seuls les candidats MPEG Audio et AC-3 reçoivent une confirmation de trames. Le free format MPEG reste candidat sans lecture supplémentaire, car cette recherche ne calcule pas ses longueurs. Les en-têtes sont vérifiés, sans valider le contenu audio ni les CRC.

APE est identifié par `source/format/ape/ape_format_detector.rs` dans les 16 octets initiaux : signature `MAC `, version et champs propres au layout. Les versions 3800–3990 sont reconnues ; une version inconnue reste candidate. Le codec est `Ape`, avec le même niveau de confiance. Les tailles annoncées du descripteur et de l'en-tête ne sont pas encore confrontées au fichier complet ; il s'agit du même type de reconnaissance initiale que FLAC.

DTS Core brut est identifié par `source/codec/dts/dts_detector.rs`. Il normalise sur la pile un préfixe de 12 octets, depuis les représentations 16 bits ou 14 bits utiles par mot, big/little-endian. Il contrôle synchronisation, déficit, blocs PCM, taille minimale, modes/fréquences Core gérés, bit réservé et LFE. Ces champs tiennent dans la lecture initiale de 16 octets. Le résultat est `Detected(Dts)` avec codec `Dts`, sans lecture des trames suivantes, des CRC ni des extensions HD.

AC-3 brut est identifié par `source/codec/ac3/ac3_detector.rs`. Un préfixe `0B 77` (ou `77 0B` en mots inversés) avec fréquence, taille et `bsid` cohérents produit `Candidate(Ac3)` et codec provisoire `Ac3`. Le lecteur prolonge le tampon jusqu'à 8 Kio au total et exige trois en-têtes complets aux positions annoncées, avec même fréquence effective, même `bsid` et même ordre d'octets ; le débit et le padding peuvent varier. Une suite donne `Detected(Ac3)` ; sinon le candidat est conservé. Aucune recherche MPEG de secours n'est lancée dans un candidat AC-3. E-AC-3 n'est pas interprété comme AC-3. Voir les fiches [APE](formats/ape.md), [DTS](formats/dts.md) et [AC-3](formats/ac3.md) pour les layouts et limites.

Pour la recherche MPEG Audio, avec ID3, le maximum lu est de 16 octets initiaux plus 64 Kio après le saut ; sans ID3, il est de 64 Kio au total. Pour le codec MPEG-4, le parcours de boxes possède son propre budget de 64 Kio lus, en plus de l'en-tête initial (et des 16 octets après ID3 éventuel). Ce budget inclut les relectures d'en-têtes de boxes. Les erreurs de lecture supplémentaires remontent à l'appelant.

Après une recherche MPEG infructueuse, un candidat commençant par `FF FE` peut être reclassé `Unknown` avec codec `Unknown` si son contenu ressemble à du texte UTF-16LE : au moins six unités, Unicode valide, pas de contrôles hors tabulation/retours à la ligne, et au moins trois quarts des unités dans le bloc Latin-1. L'examen porte sur les 256 premières unités au maximum, sans lecture supplémentaire. Il s'agit d'une heuristique conservatrice visant les logs/CUE/textes observés ; tous les textes Unicode ne sont pas identifiés. Une suite de trois en-têtes MPEG cohérents a toujours priorité. `FF FE` seul n'est jamais une raison de rejet et le détecteur pur peut encore renvoyer `Candidate` sur les seuls premiers octets.

Pour WAVE, `source/format/wave/wave_codec_detector.rs` parcourt au plus 4096 chunks afin d'identifier le codec annoncé par `fmt `, en sautant les autres contenus avec `seek`. Les tailles RIFF et de chunks sont contrôlées, le padding impair est respecté et les octets après la fin RIFF sont ignorés. Seuls les 16 ou 40 premiers octets de `fmt ` sont nécessaires pour PCM classique ou extensible. Un WAVE simple avec `fmt ` en premier lit 40 octets au total. La borne est de 4096 × 8 + 40 octets supplémentaires, plus la lecture initiale et le saut ID3 éventuel. Le lecteur ne vérifie pas les échantillons ni la présence de `data` après le premier `fmt ` exploitable. Une taille RIFF dépassant le fichier renvoie `UnexpectedEof`, les tailles de chunks ou paramètres PCM incohérents renvoient `InvalidData`. Un codec inconnu, un `fmt ` absent ou une limite atteinte conserve le format WAVE avec codec `Unknown`.

Si la lecture de l'en-tête à identifier a fourni moins de 16 octets et que le détecteur en réclame davantage, `read_audio_file` renvoie `UnexpectedEof`. Un en-tête ID3 incomplet ou une taille dépassant le fichier produit également `UnexpectedEof` ; des champs incohérents produisent `InvalidData` et une version ID3 autre que 2.2/2.3/2.4 produit `Unsupported`. Le footer optionnel de v2.4 est compté dans le saut, sans validation de son contenu. Au plus seize tags initiaux consécutifs sont sautés ; une chaîne plus longue est rejetée sans charger les contenus.

## Couverture actuelle

| Branche | Vérification effectuée | Ce qui reste à lire |
| --- | --- | --- |
| FLAC | `fLaC`, type STREAMINFO, longueur 34 ; codec FLAC natif identifié | Contenu complet, autres blocs, trames |
| Ogg | `OggS`, version 0, drapeaux connus ; premier paquet BOS complet pour Vorbis/Opus/FLAC avec budget de 64 Kio | Assemblage général des paquets, autres codecs, CRC et configuration complète |
| DSF | `DSD `, taille initiale 28 ; description `fmt ` et limites physiques contrôlées, codec DSD identifié en 80 octets | Données, tags, exposition des paramètres |
| WAVE | `RIFF` + `WAVE`, puis parcours borné des chunks et `fmt ` pour PCM entier/flottant/extensible | Données audio, autres codecs, RF64/BW64/RIFX/Wave64 |
| AIFF | `FORM` + `AIFF`/`AIFC`, puis parcours borné des chunks COMM pour PCM entier/flottant | Autres compressions, exposition des paramètres et validation des données |
| DFF | `FRM8` + `DSD ` ; parcours borné des propriétés `PROP/SND `/`CMPR`, distinction DSD/DST | Autres propriétés, paramètres et données |
| ASF | GUID initial complet | Objets et description des flux |
| MPEG-4 | Taille `ftyp` et marques principales ; candidat si marque ISO générique ou taille étendue. Codec AAC/ALAC de la première piste audio via un parcours ciblé de boxes | Marques compatibles, boxes précédant `ftyp`, autres codecs, sélection de piste par défaut |
| MPEG Audio | En-tête initial plausible : candidat, confirmé par trois en-têtes cohérents dans 8 Kio pour un débit indexé. Si la reconnaissance initiale est inconnue : recherche dans 64 Kio. Au plus seize tags initiaux ID3v2.2/2.3/2.4 sont sautés. Layer identifié : MP1/MP2/MP3 | Free format, autres versions ID3, validation du contenu, exposition des paramètres |
| APE | `MAC `, version 3800–3990, tailles modernes ou paramètres legacy dans les 16 octets ; version inconnue candidate ; codec APE | Descripteur/en-tête complets, limites physiques, tables, métadonnées et trames |
| DTS brut | Signature 16/14 bits BE/LE, normalisation du préfixe et contrôles de champs Core ; codec DTS | Trames suivantes, CRC, extensions et profils HD, encapsulations |
| AC-3 brut | Préfixe plausible puis trois en-têtes successifs dans 8 Kio ; codec AC-3 provisoire ou confirmé | CRC, contenu, E-AC-3, encapsulations |

Nous identifions les codecs MPEG Audio (`Mp1`, `Mp2`, `Mp3`), FLAC natif, PCM en WAVE/AIFF, Vorbis/Opus/FLAC en Ogg, AAC/ALAC en MPEG-4, APE natif, DTS Core brut, AC-3 brut, DSD en DSF et DSD/DST en DFF. Les autres codecs restent `Unknown`, y compris pour les formats déjà reconnus. Le premier codec Vorbis/Opus/FLAC reconnu dans les pages BOS Ogg est maintenant identifié ; l'assemblage général des paquets reste à réaliser. `ID3` ne détermine pas le format : l'en-tête trouvé après le saut est soumis à `detect_audio_format`.

`source/format/dsf/dsf_codec_detector.rs` réutilise les 16 octets initiaux et complète la description jusqu'à 80 octets, sans lire `data`. `source/format/dff/dff_codec_detector.rs` saute les contenus et lit le premier `CMPR` dans `PROP` de type `SND `, avec un budget commun de 4096 en-têtes pour les deux niveaux. Les limites du fichier et des chunks sont contrôlées ; versions ou compressions non gérées gardent un codec `Unknown`. Les détails et les limites sont décrits dans les fiches [DSF](formats/dsf.md) et [DFF](formats/dff.md). Les paramètres ne sont pas encore exposés et aucun échantillon n'est décodé.

### Résultat exploitable : format et codec

`analyse_audio_file(path)` ouvre le fichier et appelle `read_audio_analysis_from`, qui renvoie :

```rust
AudioAnalysis {
    format: AudioFormatResult::Detected(AudioFileFormat::MpegAudio),
    codec: AudioCodec::Mp3,
}
```

Le champ `format` conserve le niveau de confiance (`Detected`, `Candidate`, etc.). Le codec partage ce niveau de confiance : un codec `Mp3` associé à `Candidate(MpegAudio)` est une identification provisoire à partir d'un en-tête plausible ; cela s'applique aussi aux candidats APE et AC-3. Lire le layer ne transforme pas un candidat MPEG en format confirmé. Les paramètres audio et le décodage ne sont pas encore exposés.

La fonction `detect_audio_codec(header)` travaille sur des octets déjà en mémoire, positionnés à l'en-tête audio. Pour MPEG Audio, elle appelle `detect_mpeg_codec`, qui vérifie l'en-tête puis extrait deux bits du deuxième octet :

```rust
match (header[1] & 0x06) >> 1 {
    0b11 => AudioCodec::Mp1,
    0b10 => AudioCodec::Mp2,
    0b01 => AudioCodec::Mp3,
    _ => AudioCodec::Unknown,
}
```

`0x06` vaut `00000110` en binaire : le masque conserve les bits 2 et 1, puis `>> 1` les place à droite. Pour `FB` (`11111011`), on obtient `00000010`, puis `00000001` : Layer III, donc `Mp3`. Le layer est lisible également en free format, même si notre recherche ne peut pas calculer la longueur de ces trames.

Pour FLAC natif, `detect_audio_codec` renvoie `Flac` dès que les contrôles initiaux de `detect_audio_format` ont réussi. Ce format transporte le codec FLAC : aucune lecture supplémentaire n'est nécessaire pour lui donner son nom. Cela ne valide pas les 34 octets complets de STREAMINFO ni les trames audio.

Pour MPEG-4, les 16 octets initiaux ne contiennent généralement pas le codec. `read_audio_analysis_from` délègue donc à `source/format/mpeg4/mpeg4_codec_detector.rs`. Le module suit `moov / trak / mdia`, vérifie le handler `soun`, puis suit `minf / stbl / stsd`. Il utilise la première piste audio dans l'ordre du fichier, sans interpréter les préférences de piste ; ce choix peut différer de la piste par défaut de Symphonia sur un fichier multipiste. Les tailles ordinaires, étendues et nulles sont contrôlées par rapport au parent et au fichier ; les autres contenus, dont `mdat` et les pochettes, sont sautés avec `seek`.

Dans `stsd`, les AudioSampleEntry versions 0 et 1 sont prises en charge. Une entrée `alac` avec une box de configuration `alac` d'au moins 28 octets (FullBox et configuration de 24 octets) identifie ALAC. Une entrée `mp4a` demande un `esds`, directement ou dans une box `wave` : son DecoderConfigDescriptor doit annoncer un flux audio et un type MPEG-2 AAC, ou du MPEG-4 Audio avec un AudioSpecificConfig dont le type d'objet appartient aux familles AAC reconnues. `mp4a` seul, CELP et ALS ne deviennent pas AAC. Les champs de fréquence, canaux et paramètres de profil ne sont pas encore validés ou exposés ; il s'agit d'une identification, pas d'une configuration de décodeur. Sources : [descripteurs MPEG-4, FFmpeg](https://github.com/FFmpeg/FFmpeg/blob/master/libavformat/isom.c), [configuration ALAC, Apple](https://github.com/macosforge/alac/blob/master/ALACMagicCookieDescription.txt).

Le parcours MPEG-4 est limité à 64 Kio de lectures de métadonnées et un `esds` à 4 Kio d'allocation. Une limite atteinte, une configuration absente, une version non gérée ou des descriptions de codecs différentes renvoient `Unknown` pour le codec en conservant le résultat initial de format. Une taille structurelle incohérente renvoie `InvalidData` ; les erreurs d'accès et de lecture remontent également. Il n'y a pas de recherche arbitraire des textes `mp4a` ou `alac` dans les données audio, ni de chargement complet de `moov`.

Après resynchronisation, `find_mpeg_frame_sequence` donne les positions de la suite cohérente. Le codec est extrait à partir de `positions[0]`, et non à partir d'un candidat isolé précédent. Le cas reconstitué de `Sofa` vérifie cette distinction entre le faux candidat Layer I et les en-têtes Layer III retenus.

`read_audio_file` et `read_audio_format_from` gardent leur résultat historique limité au format, obtenu depuis la même lecture commune. La comparaison Symphonia utilise désormais `read_audio_analysis_from` pour conserver aussi le codec. L'analyse du dossier et le diagnostic d'un fichier affichent `AudioAnalysis`, avec format et codec. Aucune lecture supplémentaire n'est nécessaire pour identifier le layer ; la fenêtre de 8 Kio sert à confirmer les en-têtes successifs.

`analyse_audio_directory(directory)` collecte récursivement les fichiers ordinaires, sans suivre les liens symboliques. Il analyse tous les fichiers, même sans extension connue, compte les extensions sans distinguer les majuscules et conserve les résultats pour les afficher après la mesure. Le bilan distingue les formats détectés, les candidats, les inconnus et les erreurs de lecture. Une erreur sur un fichier n'arrête pas les suivants ; une erreur de parcours de dossier remonte à l'appelant et interrompt l'analyse.

La durée affichée inclut le parcours, le comptage et la détection, mais exclut l'affichage. Les chemins et résultats sont conservés en mémoire : leur volume augmente avec le nombre de fichiers. Modifier la variable `directory` dans `main` pour choisir le dossier à analyser.

`expect_audio_format` et `initial_probe_len` existent encore, mais `read_audio_file` ne les utilise plus. Les profils historiques de 4 octets ne suffisent plus aux contrôles FLAC (8), Ogg (6) et DSF (12).

## Progression proposée

La phase actuelle couvre la reconnaissance des familles déjà présentes dans l'enum et une première identification de codec pour MPEG Audio, FLAC natif, PCM en WAVE/AIFF, Vorbis/Opus/FLAC en Ogg, AAC/ALAC en MPEG-4, APE natif, DTS Core brut, AC-3 brut, DSD en DSF et DSD/DST en DFF. L'en-tête de 16 octets oriente le traitement spécialisé ; le saut ID3, les confirmations MPEG/AC-3 et les parcours des descriptions de conteneurs complètent cette lecture selon le format. Les paramètres et le décodage demandent des étapes dédiées ; E-AC-3, DTS-HD seul, ADTS et les autres formats supplémentaires ne sont pas encore implémentés.

1. **FLAC** : lire les 42 premiers octets nécessaires à STREAMINFO et extraire les paramètres. Distinguer un fichier tronqué d'un format inconnu.
2. **Métadonnées FLAC** : parcourir les en-têtes de blocs, contrôler les limites, puis lire les tags et pochettes souhaités.
3. **WAVE et AIFF** : exposer les paramètres et étendre les codecs WAVE ; étendre le parcours AIFF. Les parcours WAVE et AIFF pour PCM sont implémentés.
4. **Ogg, MPEG-4 et ASF** : étendre les descriptions de flux Ogg et accéder à celles d'ASF ; étendre le parcours MPEG-4 AAC/ALAC aux autres codecs et à la sélection de piste.
5. **MPEG Audio et ADTS** : étendre les tags initiaux et gérer le free format ; la confirmation MPEG à débit indexé est déjà implémentée. ADTS reste à implémenter.
6. **DSF et DFF** : exposer fréquence, canaux et ordre des bits, puis valider les données. L'identification DSD/DST depuis les descriptions est implémentée.
7. **Lecture audio** : étudier le décodage et la sortie audio dans des étapes distinctes.

Cette progression est une proposition de travail, pas une liste de fonctions déjà réalisées. Nous pouvons avancer fiche par fiche et garder la lecture initiale de 16 octets pour orienter le traitement spécialisé.

## Vérifier avant d'optimiser

Pour chaque lecteur, préparer des exemples valides et des cas tronqués, des tailles incohérentes, des extensions trompeuses et des blocs inconnus. Contrôler les additions de tailles, les limites et la progression du curseur avant allocation ou lecture.

La performance se mesurera ensuite sur le même corpus et avec le même objectif : simple reconnaissance, extraction des paramètres ou ouverture complète. Mesurer temps, octets effectivement lus, allocations et erreurs de classification. Nous n'avons actuellement aucun benchmark permettant d'affirmer une supériorité sur Symphonia.

## Comparaison temporaire avec Symphonia

### Optimisation v3 : mesurer 1, 2 et 4 fichiers simultanés

Le rapport v2 sur les 13 342 fichiers de `S:\Musique HD` conserve zéro régression et passe de 55 089 à 21 406 lectures, avec les mêmes octets. Les médianes de 51,788 s et 51,853 s ne démontrent aucun gain global. Le passage de profilage APRÈS attribue environ 49,96 s à l'ouverture des fichiers, soit environ 99 % de ce passage détaillé. La v3 examine donc le chevauchement des ouvertures, sans modifier le lecteur v2.

Pour comparer le scan séquentiel et les limites de deux et quatre fichiers simultanés :

```powershell
cargo run --release --features compare-symphonia -- --compare-parallel "S:\Musique HD"
```

Un chemin de dossier peut être ajouté après le drapeau. Sans chemin, le corpus est `S:\Musique HD`. Le scan habituel et les modes v1/v2 gardent leur comportement ; aucune limite parallèle n'est choisie automatiquement pour le scan habituel avant mesure sur la bibliothèque.

`parallel_audio_scan.rs` fournit un exécuteur borné, sans dépendance supplémentaire. Un travailleur utilise une boucle séquentielle directe. Deux ou quatre travailleurs sont créés avec les [threads à portée de vie bornée de Rust](https://doc.rust-lang.org/std/thread/fn.scope.html) ; ils empruntent la même liste de chemins. Un index atomique distribue chaque fichier une seule fois. Le lecteur ouvre un fichier, l'analyse et le ferme avant de transmettre le résultat. La file de résultats possède une [capacité bornée](https://doc.rust-lang.org/std/sync/mpsc/fn.sync_channel.html) égale au nombre de travailleurs. Les résultats sont rangés par index d'entrée : terminer dans un ordre différent ne change pas leur association aux chemins. Le nombre effectif de travailleurs est limité au nombre de fichiers disponibles et n'excède jamais quatre.

Tous les travailleurs sont rejoints avant le retour. Une erreur de création de thread, une panique dans un travailleur, un doublon ou un résultat manquant produit une erreur d'exécution. Une panique déclenche l'arrêt de la distribution de nouveaux fichiers ; les opérations déjà en cours se terminent et les travailleurs sont rejoints. Une erreur d'analyse d'un fichier reste son résultat et n'arrête pas les autres fichiers. Les tests vérifient la borne de concurrence, les passages uniques, l'ordre des résultats, la conservation des erreurs et l'arrêt après panique, sans imposer un seuil de vitesse dépendant de la machine.

`parallel_comparison.rs` recense une seule liste triée sans filtre d'extension. Il établit une référence séquentielle et prépare chacun des trois modes, puis mesure six séries contenant toutes les permutations des modes : chaque mode apparaît deux fois en première, deuxième et troisième position. Les modes ne s'exécutent pas simultanément entre eux. Le cache système/réseau n'est pas vidé ; ce ne sont pas des mesures à froid.

Le gain est calculé sur le **temps mural du scan entier**. Il inclut création et jonction des threads, distribution des fichiers, ouverture, lecture, analyse, fermeture, collecte et progression légère. Le recensement initial, les statistiques, la validation et l'écriture du rapport sont exclus. Les durées par fichier cumulées sont affichées séparément : elles se chevauchent en parallèle et ne servent jamais à calculer le gain. Le rapport donne médiane, minimum, maximum, gain signé face au séquentiel et fichiers traités par seconde. La progression, gérée par le contrôleur, reste affichée environ chaque seconde ; en parallèle, elle peut aussi être rafraîchie pendant l'attente d'un résultat.

Un nouveau `logs/audio-parallel-<horodatage>-<pid>.log` conserve le bilan de référence, les mesures de chaque passage, les contrôles et tous les résultats de référence et du premier passage mesuré des trois modes. Il est créé après le recensement, avant les mesures ; une erreur d'exécution est consignée dans ce fichier et son chemin est affiché. Les anciens rapports sont préservés.

Chaque résultat, en préparation comme en mesure, est comparé au même fichier de la référence : format, confiance, codec, erreur (type/code/message), octets lus et appels de lecture/déplacement/position doivent rester identiques. Tout changement ou instabilité fait échouer la validation et le programme renvoie une erreur après sauvegarde du rapport. Les erreurs déjà présentes restent dans la référence. Ce contrôle vérifie les observations sur le corpus ; il ne constitue pas une empreinte des contenus ni une garantie sur tous les fichiers possibles. Le nombre de fichiers simultanés le plus efficace reste à mesurer sur le stockage réel.

### Optimisation v2 : regrouper les lectures et mesurer leurs coûts

Le rapport v1 sur `S:\Musique HD` a confirmé zéro régression sur 13 342 fichiers, avec 54,693 s avant et 54,716 s après : aucun gain global démontré malgré le gain CPU isolé. Il a relevé 55 089 appels de lecture, dont 39 772 sur les inconnus. Ces compteurs sont des appels au lecteur, pas du trafic physique.

La v2 conserve les critères, les octets examinés et les fenêtres maximales de 8/64 Kio. Dans `audio_analyser.rs`, `extend_probe` prépare directement la place nécessaire dans le tampon puis le remplit, au lieu de laisser le tampon s'agrandir progressivement pendant `read_to_end`. La lecture initiale de 16 octets et le saut ID3 restent inchangés. Une fenêtre inconnue pleine de 64 Kio demande deux lectures sur une source fournissant toute la quantité demandée : 16 octets puis 65 520 octets, contre quinze appels dans la référence instrumentée actuelle. Les lectures partielles sont poursuivies, `Interrupted` est réessayé et les autres erreurs sont propagées. EOF raccourcit le tampon à la quantité réellement lue ; aucune demande ne dépasse la fenêtre. Le tampon est initialisé jusqu'à sa limite, y compris pour un fichier court : ce coût est inclus dans la mesure et reste à confronter aux économies d'appels.

`optimization_io_baseline.rs` conserve le lecteur après optimisation CPU et avant regroupement des lectures. Les modules MPEG/AC-3 et les autres lecteurs ne changent pas en v2. L'ancienne comparaison v1 utilise désormais cette copie comme côté APRÈS, ce qui maintient une comparaison des calculs à lectures identiques.

Pour comparer la v1 aux lectures regroupées :

```powershell
cargo run --release --features compare-symphonia -- --compare-io "S:\Musique HD"
```

Un chemin de dossier peut être ajouté ; sans chemin, le corpus reste `S:\Musique HD`. Le rapport `logs/audio-optimization-<horodatage>-<pid>.log` précise la version comparée. Les temps globaux restent mesurés sur six passages avec préparation du cache et alternance de l'ordre. La v2 autorise la variation du nombre d'appels de lecture, qui est précisément son objectif ; les résultats complets, erreurs, octets lus, déplacements et demandes de position doivent rester identiques. Le rapport sépare les variations d'accès observées des accès inattendus. Les contrôles de stabilité restent appliqués séparément à chaque version entre les passages. Tout écart non autorisé fait échouer la validation après sauvegarde du rapport.

Un **passage de profilage supplémentaire** mesure les phases séparément pour chaque version : ouverture, appels de lecture, `seek`, demandes de position, reste de l'analyse et fermeture. Il ne participe pas aux médianes ni au gain global : les chronométrages autour de chaque appel ont un coût. Ce passage est soumis aux mêmes contrôles de résultats et d'accès que les autres. Le reste de l'analyse inclut calculs, allocations et instrumentation ; ce n'est pas du CPU pur. Le temps hors phases expose le résidu entre la somme des phases et le total mesuré. Les durées des appels ne mesurent pas les accès physiques du disque ni le trafic réseau. Ces phases sont affichées au total et par catégorie de résultat.

Les tests v2 vérifient les limites à 8/64 Kio et autour d'EOF, les préfixes ID3, les candidats MPEG/AC-3, les lectures fragmentées, une interruption, une erreur injectée à une position fixe, les sources commençant à une position non nulle et les contrôles de régression du rapport. Le gain de temps sur la bibliothèque reste à mesurer avec cette commande.

### Optimisation v1 : comparaison maison AVANT/APRÈS

La première optimisation concerne uniquement les calculs MPEG/AC-3 : filtrage des positions sans synchronisation avant une recherche MPEG, vérification MPEG dédiée aux tranches de quatre octets et réutilisation des en-têtes déjà analysés lors des confirmations de trois en-têtes. Le comportement historique de `frame_hint` sur les tranches plus longues est conservé. Les seuils de confiance, fenêtres de 8/64 Kio, allocations et lectures de production restent inchangés dans cette étape.

La référence du 20 octobre 2026 est isolée dans `analyser/comparison/optimization_baseline.rs` et son sous-dossier. Elle conserve l'ancien lecteur, l'ancienne recherche MPEG et l'ancienne confirmation AC-3. Les détecteurs initiaux, tags et autres lecteurs restent partagés, car ils ne changent pas dans cette étape. Ne pas mettre à jour la référence lors d'une optimisation : une nouvelle étape devra définir explicitement sa propre référence.

Pour mesurer directement les deux versions sur le même corpus :

```powershell
cargo run --release --features compare-symphonia -- --compare-optimizations "S:\Musique HD"
```

Un chemin de dossier peut être ajouté après `--compare-optimizations`. Sans ce chemin, ce mode utilise `S:\Musique HD`. Le mode sans argument conserve la comparaison habituelle avec Symphonia ; un argument de fichier conserve son diagnostic. Ce mode AVANT/APRÈS ne lance pas Symphonia.

Le parcours recense tous les fichiers, sans filtre d'extension, prépare le cache avec les deux versions, puis mesure six passages. Chaque version ouvre elle-même le fichier ; l'ordre alterne par fichier et par passage. Ouverture, lecture, analyse et fermeture sont mesurées avec la même instrumentation. Les regroupements et affichages sont exclus des temps. Le cache système/réseau n'est pas vidé : ce ne sont pas des mesures à froid.

`optimization_comparison.rs` produit un nouveau rapport `logs/audio-optimization-<horodatage>-<pid>.log`, sans écraser les précédents. Il affiche les temps médians et leurs minimum/maximum, le gain signé et les temps par catégorie de résultat, avec nombre de fichiers, octets retournés, appels de lecture, appels `seek` et demandes `stream_position`. Les appels incluent EOF/erreurs ; ils ne sont pas une mesure des opérations physiques du disque. Les médianes par catégorie sont calculées indépendamment et ne s'additionnent pas nécessairement à la médiane totale. Les compteurs par catégorie décrivent le premier passage ; les compteurs globaux de chaque passage et tous les résultats du premier passage sont conservés dans le log.

Le contrôle porte sur chaque paire, préparation et profilage détaillé compris : format, confiance, codec, erreurs (type, code système, message), octets et nombres d'appels doivent rester identiques. Il vérifie aussi la stabilité de chaque version entre les passages et la préparation. Toute différence fait échouer la validation et renvoie une erreur après enregistrement du rapport. Les erreurs déjà présentes, notamment sur les fichiers vides, restent des résultats de référence ; elles ne sont pas masquées. Cette vérification concerne les observations sur le corpus analysé, sans garantir tous les fichiers possibles ni détecter un changement de contenu qui conserverait les mêmes résultats et accès.

Les tests différentiels examinent notamment les 2 097 152 combinaisons des trois octets suivant `FF` avec synchronisation MPEG possible, des fenêtres bruitées, faux candidats, VBR, limites de tampon, padding et ordre d'octets AC-3. Le test CPU dédié est exclu de la suite automatique pour éviter une mesure en debug ; il se lance ainsi :

```powershell
cargo test --release --features compare-symphonia cpu_before_after -- --ignored --nocapture
```

Il compare six séries alternées sur les mêmes octets en mémoire, avec `black_box` sur les entrées et sorties ; disque et allocations des fixtures sont exclus. Il affiche les ralentissements éventuels et n'impose pas de seuil de gain qui rendrait les tests instables. Les gains CPU de ce test ne prédisent pas le gain du scan de la bibliothèque.

### Comparaison avec le lecteur natif

**Outil `karbon-audio` :** `--scan <dossier>` lance `analyse_audio_directory` ; avec la fonctionnalité `compare-symphonia`, `--compare-detection <dossier>` lance `compare_audio_detection`.

Le fichier `symphonia_comparison.rs` est isolé derrière la fonctionnalité Cargo `compare-symphonia`. Pour lancer la comparaison sur un dossier :

```powershell
cargo run --release --features compare-symphonia -- --compare-detection "S:\Musique HD"
```

Le dossier est parcouru une fois, puis la liste des fichiers est triée. Tous les fichiers sont testés, sans filtre ni indice d'extension. Chaque moteur ouvre lui-même chaque fichier : la mesure inclut l'ouverture, les lectures, son analyse et la fermeture. Le parcours commun, le stockage des résultats et l'affichage sont exclus des temps des moteurs. Les temps incluent l'instrumentation légère qui compte les octets retournés par `Read` et `read_vectored`, y compris les relectures ; ce compteur ne mesure pas le trafic physique du disque ni du réseau.

Le test initialise une fois le registre Symphonia, puis effectue un passage de préparation avec les deux moteurs. Six passages sont ensuite mesurés. Pour chaque fichier, l'ordre des moteurs alterne selon l'index du fichier et le numéro du passage. Cela réduit l'avantage du second accès sans prétendre rendre le cache identique : le cache système ou réseau n'est pas vidé et cette mesure n'est pas une mesure à froid. Le bilan donne la médiane, les temps minimum et maximum, le nombre d'octets lus par passage et les classifications du premier passage mesuré. Il n'y a plus de répétitions par milliers sur des en-têtes en mémoire.

La console indique la phase en cours. Pendant le recensement, le total est encore inconnu : elle affiche le nombre de fichiers trouvés. La préparation du cache et chaque passage mesuré affichent le nombre de fichiers traités par les deux moteurs, le total, le pourcentage et le temps écoulé de cette phase. La progression est publiée environ une fois par seconde, entre les fichiers, ainsi qu'au début et à la fin de chaque passage. Elle peut rester immobile pendant un accès ou un traitement de fichier particulièrement long. Les affichages de progression sont exclus des temps des moteurs ; le temps de recensement inclut ses propres messages.

**Limite essentielle : même contexte d'accès, mais travail différent.** Le moteur maison utilise exactement le lecteur de production : 16 octets initiaux, un éventuel saut ID3 avec relecture de 16 octets, puis une recherche MPEG sur 8 Kio maximum pour confirmer un candidat à débit indexé ou sur 64 Kio maximum si le format reste inconnu. AC-3 possède sa confirmation dédiée sur 8 Kio ; APE et DTS Core gardent la lecture initiale. WAVE et MPEG-4 utilisent leurs parcours de chunks/boxes avec les budgets décrits plus haut. Le moteur Symphonia appelle réellement `get_probe().probe(...)` sur un fichier seekable complet, avec les options natives par défaut. Il ouvre un lecteur de conteneur et peut analyser des métadonnées. Aucun décodeur audio n'est créé et le test n'appelle pas `next_packet`. Les marqueurs et les scores ne sont plus réimplémentés ; `score_format` a été supprimée. La recherche interne seule est privée, donc ce test ne peut pas mesurer deux détecteurs internes strictement équivalents avec l'API publique actuelle. Source : [API Probe](https://docs.rs/symphonia-core/0.6.1/symphonia_core/formats/probe/struct.Probe.html).

Le codec Symphonia vient des paramètres de sa piste audio par défaut (`default_track(TrackType::Audio)`), sans le déduire du nom du format. L'adaptation traduit MP1, MP2, MP3, FLAC, AAC, ALAC, Vorbis, Opus, APE, DTS, AC-3 et les identifiants PCM bruts ; les identifiants non traduits ou les paramètres absents donnent `Unknown`. Le bilan des codecs compte séparément ceux associés à un format détecté, ceux encore provisoires sur un candidat et ceux non identifiés sur un format reconnu. Les fichiers inconnus ou en erreur n'entrent pas dans ces totaux de codecs. Côté maison, les codecs MPEG Audio, FLAC natif, PCM en WAVE/AIFF, Vorbis/Opus/FLAC en Ogg, AAC/ALAC en MPEG-4, APE natif, DTS Core brut et AC-3 brut sont identifiés.

Le compteur d'écarts de format compare le format **et son niveau de confiance**, indépendamment du codec. Un second compteur compare les codecs uniquement lorsque les deux moteurs reconnaissent la même famille, même si leurs niveaux de confiance diffèrent. `Unknown` face à un codec connu compte alors comme un écart de codec. Ces deux compteurs peuvent concerner le même fichier ; ils ne s'additionnent pas pour obtenir un total de fichiers différents.

Symphonia active FLAC, MPEG Audio, WAVE, AIFF, Ogg, MPEG-4 et les lecteurs de métadonnées `all-meta`. ASF, DSF, DFF, APE natif, DTS brut et AC-3 brut n'ont pas de lecteur activé dans ce test. L'adaptation sait traduire les identifiants de codec APE/DTS/AC-3 s'ils sont annoncés par une piste d'un conteneur pris en charge ; elle ne crée pas de lecteurs supplémentaires. Un lecteur ouvert devient `Detected(format)` dans le bilan ; cela signifie davantage de contrôles que le même nom de résultat côté maison. Les erreurs natives sont conservées : format non reconnu ou non pris en charge, fin de fichier, erreur d'accès, rejet par le lecteur. Les différences par fichier sont affichées pour le premier passage ; `Unknown` maison et `Unsupported` Symphonia sont regroupés comme absence de reconnaissance, avec leurs diagnostics distincts conservés au bilan. Une différence ou un accord ne détermine pas à lui seul la validité complète du fichier. Des écarts peuvent donc persister ou augmenter lorsqu'un nouveau format maison est reconnu alors que Symphonia le refuse ou accroche une signature interne d'une autre famille. Les résultats de performance ne prouvent pas la supériorité générale d'un détecteur.

Pour supprimer ce test : retirer le fichier `symphonia_comparison.rs`, ses déclarations dans `analyser/comparison/mod.rs` et le module conditionnel dans `analyser/mod.rs`, la fonctionnalité et la dépendance optionnelle dans `Cargo.toml`, puis remettre l'import et l'appel simples à `analyse_audio_directory` dans `main`. Sans `--features compare-symphonia`, le programme continue d'utiliser l'analyse habituelle et ne compile pas Symphonia.

### Rapport de diagnostic

Après les mesures, un nouveau fichier UTF-8 `logs/audio-comparison-<horodatage>-<pid>.log` est créé à la racine du projet. Son chemin exact apparaît dans la console. Les anciens rapports sont conservés et ces fichiers générés sont ignorés par Git. Les écarts détaillés sont écrits dans ce rapport pour éviter des milliers de lignes dans la console.

Le rapport conserve les temps médians, minimum et maximum, les octets lus et les totaux des deux moteurs, avec les répartitions de formats et de codecs. Il contient ensuite tous les fichiers inconnus ou en erreur côté maison, les candidats à confirmer et les fichiers détectés dont le format ou le codec diffère de Symphonia. Chaque entrée indique le motif, le chemin, l'extension, les deux résultats de format, les deux codecs et les écarts séparés. Les 16 premiers octets sont relus après les mesures et affichés en hexadécimal et en ASCII ; une erreur de relecture est conservée dans l'entrée. Le fichier peut avoir changé entre le passage mesuré et cette relecture. Le préfixe `ID3` de cet en-tête initial est signalé comme indice sans en déduire le format audio. Aucune relecture de rapport n'entre dans les temps mesurés. `Candidate(MpegAudio)` et `Detected(MpegAudio)` restent des résultats différents dans le compteur d'écarts de format, même lorsque la famille est identique.

Le bilan final du rapport compte les entrées par motif et par extension, ainsi que les préfixes `ID3` observés. Les inconnus communs aux deux moteurs (images, playlists, formats absents, etc.) sont distingués des fichiers reconnus seulement par Symphonia. Les candidats maison ont leur propre catégorie : ils ne sont pas présentés comme des formats entièrement inconnus. Une progression accompagne l'écriture du rapport. Un dossier vide ne produit pas de rapport.

### Examiner un seul fichier

Fournir un chemin en argument pour lancer le diagnostic sans relancer le dossier entier :

```powershell
cargo run --release --features compare-symphonia -- --inspect "S:\Mp3 - 320 kbits\Caravan Palace\Caravan Palace - 2008 - Caravan Palace\11 - Sofa.mp3"
```

Sans argument, le fonctionnement sur le dossier reste identique. Si le format après ID3 est inconnu, le diagnostic examine une fenêtre d'au maximum 64 Kio, débutant jusqu'à 16 octets avant la position annoncée. Il affiche les octets proches, la position du premier octet non nul après cette position, un éventuel préfixe ID3 et le premier en-tête MPEG plausible selon nos règles. Sans ID3, cette recherche commence à zéro. Une signature isolée n'est pas une confirmation de trames MPEG ; aucune recherche au-delà de cette fenêtre n'est effectuée par notre diagnostic. La recherche native Symphonia, si activée, conserve son comportement et ses lectures propres. Cette fenêtre est réservée au diagnostic et ne change pas le lecteur de production.

`inspect_audio_file(path)` affiche les octets à la position zéro, le résultat du détecteur sur ces seuls octets et le résultat du lecteur maison avec saut ID3. Avec la fonctionnalité `compare-symphonia`, il affiche aussi le résultat natif de Symphonia et son nombre d'octets lus, sans lancer les passages sur le dossier.

Pour un FLAC reconnu, ce diagnostic utilise maintenant `analyser/diagnostics/flac.rs` plutôt que la recherche MPEG. Il lit la signature et au plus 4096 en-têtes de blocs de quatre octets, saute leurs contenus, puis affiche au plus 16 octets au début annoncé des trames. Il signale un en-tête incomplet, une taille dépassant le fichier, un STREAMINFO mal placé, le type interdit 127, l'absence d'audio après les métadonnées ou la limite atteinte. Il ne lit pas le contenu de STREAMINFO, des tags ou des images et ne valide pas les trames. Des limites correctes ne suffisent donc pas à expliquer ou écarter toute erreur du lecteur natif. Ce diagnostic ne change pas la reconnaissance FLAC en production.

Le module temporaire `analyser/diagnostics/mpeg_audio.rs` affiche ensuite les longueurs annoncées et les suites d'en-têtes. Les calculs et la recherche sont partagés avec le lecteur de production dans `source/codec/mpeg_audio/mpeg_audio_detector.rs`. Le diagnostic utilise sa propre fenêtre de 64 Kio incluant jusqu'à 16 octets avant la position attendue ; la recherche de production commence à cette position. Aucun octet supplémentaire n'est lu pour les calculs sur la fenêtre. Une suite trouvée renforce l'hypothèse d'un flux MPEG, sans valider le contenu, le CRC ni garantir la première trame du fichier. Le free format n'est pas confirmé par cette recherche ; les règles initiales du détecteur restent applicables, avec leurs limites. Les calculs peuvent être comparés à la [lecture des en-têtes MPEG de Symphonia 0.6.1](https://github.com/pdeljanov/Symphonia/blob/v0.6.1/symphonia-bundle-mp3/src/header.rs).

Si le fichier commence par `ID3`, le diagnostic utilise la même vérification d'en-tête que le lecteur de production. Il affiche la taille synchsafe, la position annoncée après le tag et les 16 octets trouvés à cette position. Le footer optionnel de la version 2.4 est compté. Une taille annoncée qui dépasse la longueur du fichier est rejetée. Le contenu du tag et du footer n'est pas validé. Le saut est intégré à la reconnaissance générale ; jusqu'à seize tags successifs sont parcourus et le diagnostic affiche la position réellement examinée. Sources : [ID3v2.3, en-tête et taille](https://id3.org/id3v2.3.0), [ID3v2.4, structure et footer](https://id3.org/id3v2.4.0-structure).
