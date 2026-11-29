# Corpus public de reconnaissance audio

Sélection acquise le 26 octobre 2026 : **204 fixtures, 190 contenus distincts, 35 860 421 octets** (environ 34,2 Mio), et 29 fichiers de référence. Certains projets partagent des fixtures identiques ; elles restent identifiées par leur provenance. Le manifeste conserve les versions Git, URL, tailles, empreintes SHA-256, attentes et limites connues. Les données sont utilisées pour tester notre code, sans intégrer de bibliothèque audio tierce dans le lecteur.

| Source | Fixtures | Utilité |
| --- | ---: | --- |
| [Mutagen](https://github.com/quodlibet/mutagen/tree/main/tests/data) | 73 | ID3, MPEG, AIFF, Ogg, MPEG-4, DSF/DFF, dont une description DST |
| [TagLib](https://github.com/taglib/taglib/tree/master/tests/data) | 89 | Régressions, métadonnées atypiques, fichiers incomplets et conteneurs variés |
| [FLAC testbench](https://github.com/ietf-wg-cellar/flac-test-files) | 38 | Sélection des groupes subset, uncommon et faulty, dont une grosse pochette |
| [FFmpeg FATE](https://fate-suite.ffmpeg.org/) | 5 | MP3 avec pochette, conformité MPEG et probes de codec en WAVE |

Les tests et notices amont nécessaires à la revue sont conservés localement sous `references/`. Les attentes FATE proviennent de `tests/fate/probe.mak`, lui aussi figé à un commit dans le manifeste. Les tailles et en-têtes ont été examinés lorsque les fixtures sont des fragments. Les fichiers ne sont pas tous des morceaux complets ni des exemples valides à décoder.

## Récupérer ou vérifier les données

Depuis la racine du projet, avec PowerShell 7 :

```powershell
./tests/audio-corpus/fetch.ps1
```

Les fichiers déjà présents avec la bonne empreinte sont réutilisés. Les autres sont téléchargés depuis les URL figées et doivent correspondre aux tailles et empreintes du manifeste. La limite par fichier est de 20 Mio. Aucun fichier téléchargé n'est exécuté et aucune archive n'est extraite. `-RecordHashes` sert à l'acquisition initiale, pas au test courant.

Les binaires et références téléchargés sont ignorés par Git. Les fixtures du FLAC testbench sont explicitement sous CC0. Pour les autres, les notices du projet sont conservées mais les droits de redistribution des échantillons doivent être examinés avant de les embarquer dans une distribution. L'accès public n'est pas une licence uniforme sur toutes les données.

## Exécuter les tests hors réseau

```powershell
cargo test --release --features compare-symphonia public_audio_corpus_conformance -- --ignored --nocapture
```

La fonctionnalité de comparaison n'est pas nécessaire au lecteur du corpus ; elle permet aussi de compiler les autres vérifications du projet. Les fichiers ne sont jamais téléchargés par Rust. Un fichier absent ou modifié fait échouer le test. Le test n'appelle aucun décodeur natif ni Symphonia sur les fixtures malformées.

Les rapports JSON UTF-8 sont écrits sous `logs/audio-corpus-*.log`. Ils indiquent format, confiance, codec, erreurs et octets réellement lus par l'analyseur. Les lectures nécessaires au calcul des empreintes sont séparées et ne participent pas au compteur du lecteur. Un plafond de 128 Kio lus par analyse est contrôlé sur cette sélection, indépendamment de la taille des données, y compris pour la grosse pochette FLAC. Une panique est toujours un échec.

Pour produire seulement un inventaire des observations, sans vérifier les attentes :

```powershell
cargo test --release public_audio_corpus_inventory -- --ignored --nocapture
```

Les deux tests de corpus sont explicites car les données sont téléchargées séparément. Un test de la suite normale vérifie en permanence le manifeste et ses attentes, sans données binaires ni réseau.

La stabilité séquentiel/deux/quatre fichiers simultanés peut aussi être vérifiée sur cette sélection :

```powershell
cargo run --release --features compare-symphonia -- --compare-parallel ./tests/audio-corpus/files
```

Les performances de ces petites fixtures locales ne représentent pas celles de la bibliothèque sur `S:`.

## Lire les résultats

Le champ `scope` rend la couverture explicite :

| Scope | Nombre | Sens |
| --- | ---: | --- |
| `supported` | 164 | Reconnaissance attendue selon les en-têtes et tests amont |
| `malformed-later` | 16 | En-tête exploitable, anomalie volontaire située plus loin ; aucune validation complète revendiquée |
| `malformed-or-fragment` | 21 | Rejet contrôlé ou résultat inconnu/candidat attendu, selon la structure présente |
| `negative-control` | 4 | Aucun format actuellement pris en charge à annoncer |
| `coverage-gap` | 0 | Fonctionnalité encore absente ou partielle ; format/codec souhaité conservé séparément |

Les lacunes couvrent notamment ASF/WMA, E-AC-3, FLAC sans en-tête natif et certains codecs MP4. Elles ne sont pas présentées comme des formats pris en charge. Une évolution de ces capacités demande une revue explicite des attentes : le test ne les adapte jamais automatiquement aux observations.

Le DFF annonçant DST de Mutagen est une fixture de description dont le test amont annonce une durée nulle. Elle vérifie l'identification du codec, pas le décodage de trames DST.

## Résultat de cette première extension

Avant les corrections : 133 codecs connus et 171 formats reconnus, candidats compris. Après : **160 codecs connus et 175 formats reconnus**, candidats compris. Les 29 observations modifiées comprennent 27 identifications de codec supplémentaires et deux rejets contrôlés de fichiers malformés. Ces nombres ne mesurent ni la validité complète des fichiers ni la qualité d'un décodage.

Les améliorations apportées sont :

- Saut ID3v2.2 et de tags initiaux consécutifs, limité à seize tags, sans chargement de leurs contenus.
- Reconnaissance candidate de marques ISO 3GPP/3GPP2, dont `kddi` et `3g2a`, sans déduction du codec depuis l'extension.
- Identification Vorbis, Opus et FLAC dans les premières pages BOS Ogg, avec budget de lecture.
- Identification PCM via COMM dans AIFF/AIFC, avec parcours et contrôles de tailles bornés.

Les anciennes mesures de performance sur la bibliothèque restent historiques. Les modes séquentiel/parallèle utilisent le lecteur courant et peuvent être relancés sur la bibliothèque après ces changements. Les références v1/v2 de performance ne constituent pas un oracle de justesse pour les nouvelles capacités.

## Évolution du 27 novembre 2026

Trois lacunes sont comblées et leurs attentes revues explicitement : `alaw.wav` et `alaw.aifc` (G.711 loi A, codec `G711Alaw`) et `rf64.wav` (WAVE 64 bits reconnu comme `Wave`, codec `Pcm`). Leur décodage est identique à Symphonia et à FFmpeg (RF64 : FFmpeg seul, Symphonia ne le lit pas).

L'AAC brut est ensuite pris en charge : `empty.aac`, `empty1s.aac` (ADTS) et `adif.aac` (ADIF) deviennent `RawAac` / `Aac`. ADTS est identique ou équivalent à Symphonia et FFmpeg ; l'ADIF n'est lu ni par Symphonia ni par FFmpeg.

Enfin, FLAC dans MPEG-4 (`flac.m4a`, `flac96.m4a`, codec `Flac`) et les trames FLAC sans en-tête natif (`RawFlac`) sont pris en charge. Trois fixtures défectueuses du groupe `malformed-or-fragment` (STREAMINFO invalide, absent ou mal placé) sont désormais lues comme `RawFlac` : leurs trames sont valides (CRC), FFmpeg et Symphonia les refusent, et pour la fixture 07 notre sortie a le MD5 du STREAMINFO présent plus loin.
