# Décodage, lecture et transcodage

[Index](README.md) · [État de la détection](implementation.md)

Photographie du **27 novembre 2026**. Cette fiche décrit le moteur maison qui suit la sonde : décodeurs, sortie carte son, transcodage, et la façon dont nous le vérifions face à Symphonia. Aucune bibliothèque audio tierce n'est utilisée en production ; Symphonia ne sert que de référence, derrière la fonctionnalité Cargo `compare-symphonia`.

## Vue d'ensemble

```text
fichier ─► sonde (format + codec) ─► open_audio_decoder ─► AudioDecoder ─┬─► AudioPlayer ─► AudioOutput (WASAPI / ALSA / CoreAudio)
                                                                         └─► Transcoder (Read) ─► FLAC ou WAVE (fichier, flux HTTP)
```

- `src/decoder/audio_decoder.rs` : le contrat commun. Un décodeur rend des **blocs planaires** (un tampon par canal) **à la demande** (`next_block`) ; le bloc emprunte les tampons internes : aucune allocation par bloc.
- `SampleFormat::Int { bits }` : entiers alignés à droite dans un `i32` (24 bits → −8 388 608 à 8 388 607). Les codecs sans perte restent dans ce domaine : **bit-perfect**.
- `SampleFormat::Float` : flottants normalisés (codecs avec perte, PCM flottant).
- `SampleFormat::Dsd` : octets DSD MSB-first, `sample_rate` = fréquence en bits (2 822 400 pour DSD64).
- `seek(frame)` place le prochain bloc exactement sur l'échantillon demandé (DSD : à l'octet, soit 8 échantillons).
- `open_audio_decoder(path)` / `open_audio_decoder_from(source)` choisissent le décodeur d'après la sonde, jamais d'après l'extension. La seconde forme accepte toute source `Read + Seek` (fichier, partage réseau, mémoire).
- **Pistes** :
  - `list_audio_tracks(path)` décrit les pistes d'un fichier sans les décoder : identifiant, fréquence, canaux, format et durée ;
  - `open_audio_track(path, id, options)` ouvre un décodeur borné à une piste : durée, positions et fin propres, et deux pistes voisines s'enchaînent sans blanc ;
  - un fichier ordinaire a une seule piste, `TrackId::WHOLE`, écrite `1` ;
  - une image SACD en a une par piste de chaque zone, écrites `stereo/3` ou `multichannel/3` ;
  - l'identifiant se convertit en texte et inversement (`to_string`, `parse`) : le serveur le conserve avec le chemin du fichier ;
  - une plage, `TrackRange` en trames CUE de 1/75 s, borne un décodeur à une piste de feuille CUE : `open_audio_range(path, range, options)` ou `RangeDecoder::new(décodeur, range)`. Début à l'échantillon près, DSD coupé à l'octet, deux plages voisines bout à bout identiques au fichier (`range_decoder_tests.rs` : FLAC, DSF, AAC, et MP3, Vorbis, APE et Opus du corpus ; l'Opus rejoint le décodage linéaire à plus de 40 dB près après son préroulage).

## Formats décodés

| Format / codec | Lecteur de conteneur | Décodeur | Sortie |
| --- | --- | --- | --- |
| FLAC natif | `source/format/flac/flac_metadata_reader.rs` | `decoder/flac/` | Int, bit-perfect |
| FLAC sans en-tête natif (trames seules, ou après des octets parasites) | `source/format/flac/raw_flac_detector.rs` | `decoder/flac/` | Int, bit-perfect |
| WAVE et RF64/BW64 PCM (entier 8–32, flottant 32/64, extensible) | `source/format/wave/wave_reader.rs` | `decoder/pcm/` | Int ou Float |
| WAVE / AIFC G.711 loi A et loi µ | `source/format/wave/`, `source/format/aiff/` | `decoder/pcm/` | Int 16 bits |
| AIFF / AIFC (`NONE`, `twos`, `sowt`, `fl32`, `fl64`) | `source/format/aiff/aiff_reader.rs` | `decoder/pcm/` | Int ou Float |
| MPEG Audio : MP1, MP2, MP3 (MPEG-1/2/2.5, débit libre, Xing/LAME/VBRI) | `source/format/mpeg_audio/mpeg_audio_reader.rs` | `decoder/mpeg_audio/` | Float |
| MPEG-4 : ALAC | `source/format/mpeg4/mpeg4_reader.rs` | `decoder/alac/` via `decoder/mpeg4/` | Int, bit-perfect |
| MPEG-4 : AAC-LC et HE-AAC v1/v2 (SBR, PS ; multicanal, PCE, trames de 960) | `source/format/mpeg4/mpeg4_reader.rs` | `decoder/aac/` via `decoder/mpeg4/` | Float |
| MPEG-4 : FLAC (`fLaC` / `dfLa`) | `source/format/mpeg4/mpeg4_reader.rs` | `decoder/flac/` (trames) via `decoder/mpeg4/` | Int, bit-perfect |
| AAC brut : ADTS (trames indexées à l'ouverture) et ADIF | `source/format/raw_aac/` | `decoder/aac/raw_aac_decoder.rs` | Float |
| Ogg : Vorbis | `source/format/ogg/` | `decoder/vorbis/` via `decoder/ogg/` | Float |
| Ogg : FLAC | `source/format/ogg/` | `decoder/flac/` (trames) via `decoder/ogg/` | Int, bit-perfect |
| Ogg : Speex (`.spx`), bande étroite, large et ultra-large, mono et stéréo d'intensité, CBR, VBR, ABR, transmission discontinue | `source/format/ogg/`, `source/codec/speex/` | `decoder/speex/` (portage de libspeex, BSD) via `decoder/ogg/` | Int 16 bits, identique à libspeex |
| Opus (SILK, CELT, hybride ; Ogg Opus et MPEG-4 `Opus`/`dOps`) | `source/format/ogg/`, `source/format/mpeg4/` | `decoder/opus/` | Float 48 kHz, jusqu'à 8 canaux |
| DSF (Sony) | `source/format/dsf/dsf_reader.rs` | `decoder/dsd/` | Dsd |
| DSDIFF / DFF non compressé | `source/format/dff/dff_reader.rs` | `decoder/dsd/` | Dsd |
| DSDIFF / DFF compressé DST | `source/format/dff/dff_dst_reader.rs` | `decoder/dst/` | Dsd, bit-perfect |
| Image disque SACD (`.iso`) : zone stéréo ou multicanal, DST ou DSD brut | `source/format/sacd/` | `decoder/sacd/` (trames DST via `decoder/dst/`) | Dsd, bit-perfect |
| Monkey's Audio (APE 3.80 à 3.99, tous niveaux, 8 à 32 bits) | `decoder/ape/ape_header.rs` | `decoder/ape/` | Int, bit-perfect (CRC de trame, MD5) |
| WavPack 4 et 5 (`.wv`, Matroska `A_WAVPACK4`) : sans perte et hybride, 8 à 32 bits, flottant, mono à multicanal, DSD (modes brut, fast, high) | `source/format/wavpack/` | `decoder/wavpack/` | Int bit-perfect, Float, Dsd (somme de contrôle de chaque bloc) |
| TTA 1 (`.tta`, Matroska `A_TTA1`) : 8, 16 et 24 bits, mono à multicanal | `source/format/tta/` | `decoder/tta/` | Int, bit-perfect (CRC-32 de trame) |
| Dolby TrueHD et MLP (Matroska `A_TRUEHD`, `A_MLP`) : mono au 7.1, 44,1 à 192 kHz ; objets Atmos ignorés | `source/format/matroska/` | `decoder/truehd/` | Int 24 bits, bit-perfect (CRC, parité) ; mixage stéréo du flux au choix (`select_stereo`) |
| AMR-NB et AMR-WB (`.amr`, `.awb`, MPEG-4 / 3GP `samr`, `sawb`) : tous les débits, bruit de confort, trames de réinitialisation | `source/format/amr/`, `source/format/mpeg4/` | `decoder/amr/` (portage d'opencore-amr, Apache 2.0) | Int 16 bits, identique à opencore |
| Musepack SV7 et SV8 (`.mpc`), mono et stéréo, sans blanc | `source/format/musepack/` | `decoder/musepack/` (portage de libmpcdec, BSD) | Float |
| AC-3 et E-AC-3 bruts, en WAVE (0x2000, rafales SPDIF) et en MPEG-4 (`ac-3`/`ec-3`) | `decoder/ac3/ac3_stream_reader.rs`, `ac3_wave.rs` | `decoder/ac3/` | Float, jusqu'au 7.1 |
| ASF : WMA v1, v2, Pro, Lossless et Voice | `source/format/asf/` | `decoder/wma/` | Float ; Int bit-perfect pour Lossless |
| DTS Coherent Acoustics Core + XCh, XXCh, X96, XBR, **DTS-HD Master Audio (XLL, sans perte)** et **DTS Express (LBR)** via le sous-flux d'extension : `.dts` 14/16 bits, `.dtshd`, DTS:X 7.1 (couche XLL), **DTS-CD caché dans un WAVE « PCM »** | `source/codec/dts/dts_sync.rs`, `decoder/dts/dts_stream.rs`, `decoder/dts/dts_exss.rs` | `decoder/dts/` | XLL : Int 16/24, bit-exact ; avec perte : Float ; jusqu'au 7.1 |

Les conteneurs à plusieurs codecs (MPEG-4, Ogg) séparent la lecture des paquets (`source/format/…`) du décodage d'un paquet (`PacketDecoder`), pour que les décodeurs AAC, ALAC, MPEG Audio ou FLAC puissent servir dans d'autres conteneurs.

**Reconnus mais pas décodés** : aucun format de la sonde. Limites connues : DTS Express au-delà de 48 kHz, avec downmix multicanal ou limitation de bande refusé (comme FFmpeg)  ; CRC DTS du Core non vérifiés (la norme ne définit pas leur plage et aucun flux mesuré n'en porte) ; durée d'un flux DTS brut à débit variable estimée sur les 32 premiers paquets (exacte pour un `.dtshd` avec AUPR-HDR).

**CRC DTS** : dix contrôles sont appliqués (en-tête EXSS, en-tête commun, en-têtes d'ensemble et table NAVI de l'XLL, en-têtes XBR, X96 et XXCh, somme de contrôle LBR), tous mesurés sans un seul échec sur 3,45 millions de paquets valides (corpus et `S:\Musique HD\DTS`). Extension rejetée : la trame est rendue par la couche inférieure (XLL → Core, extension → Core sans elle). Paquet inutilisable (Core illisible, aucune couche décodable) : silence de même durée, seulement si sa place dans la ligne de temps est sûre ; sinon il est ignoré comme avant et comme FFmpeg. Sur les 358 fichiers valides, les sorties sont inchangées au bit près. Écartés : CRC du Core (plage non définie par la norme, « shall not be applied »), CRC des données de bande XLL (jamais présent).

**DTS-CD** : beaucoup de « DTS » sur CD sont des WAVE déclarés PCM 16 bits stéréo dont les données sont un flux DTS 14 bits. Lus comme du PCM (ce que font Symphonia et notre ancienne sonde), ils sortent en bruit blanc. La sonde examine donc les 4 premiers Kio du chunk `data` de tout PCM 16 bits stéréo (rafales SPDIF AC-3/E-AC-3, puis suite de trames DTS) avant de conclure au PCM. **HE-AAC** : SBR et PS sont décodés (pleine fréquence, stéréo paramétrique reconstruite), y compris en signalisation implicite décidée sur le premier paquet, comme FFmpeg ; Symphonia ne rend que le cœur LC à demi-fréquence.

### Points de comportement

- **Gapless** (`DecoderOptions::gapless`, actif par défaut) : MP3 retire le délai LAME + 529 et le remplissage, si le nombre de trames est annoncé (Xing/Info, VBRI) ; sans durée annoncée, la fin n'est jamais coupée. MPEG-4 applique la liste d'édition `elst`, sinon `iTunSMPB`. Symphonia 0.6.1 n'applique pas le gapless MP4 et estime la fin des MP3 sans en-tête Xing : en mode gapless, des « durées différentes » sont attendues ; la comparaison stricte se fait en `--raw`.
- **Ordre des canaux** : ordre WAVE (FL FR FC LFE BL BR…) pour tous les décodeurs, Vorbis compris (son ordre natif G, C, D… est réordonné pendant la synthèse, sans copie).
- **Robustesse** : une trame ou un paquet corrompu est sauté (CRC FLAC, CRC des pages Ogg, resynchronisation MPEG) ; aucun fichier malformé ne fait paniquer, y compris en compilation debug avec contrôle des débordements.
- **Déplacement** : exact à l'échantillon pour tous les codecs PCM (DSD : à l'octet). MP3, AAC et Vorbis décodent quelques paquets d'amorce avant la cible (réservoir de bits, recouvrement de l'IMDCT), sans les rendre.

## FLAC

Le décodeur suit la [RFC 9639](https://www.rfc-editor.org/rfc/rfc9639.html) :

1. **Métadonnées** : STREAMINFO obligatoire, SEEKTABLE chargée, le reste sauté. Si la suite des blocs est incohérente (taille fausse, bloc tronqué), le décodeur cherche la première trame valide après STREAMINFO : ses CRC la protègent des fausses synchronisations.
2. **Trame** : en-tête (CRC-8), sous-trames, CRC-16 de toute la trame. Une trame corrompue est sautée après resynchronisation, comme libFLAC.
3. **Sous-trames** : constante, verbatim, prédicteurs fixes d'ordre 0 à 4, LPC d'ordre 1 à 32, résidu Rice partitionné, bits « wasted ».
4. **Stéréo** : left/side, side/right, mid/side. En 32 bits, le canal side demande 33 bits : il passe par un tampon `i64`.

Ce qui rend le décodeur rapide :

- `BitReader::read_rice_signed` décode toute une partition Rice avec le cache de 64 bits en variables locales : un `leading_zeros` et deux décalages par échantillon dans le cas courant.
- Les boucles LPC sont spécialisées pour chaque ordre (1 à 32). Elles produisent **deux échantillons par tour** : la fenêtre est lue une fois pour les deux sommes, et le premier résultat passe au second par un registre. La chaîne de dépendance mémoire (écrire un échantillon puis le relire au tour suivant) n'est payée qu'une fois sur deux. Les variantes vectorisées et « fenêtre en registres » essayées étaient plus lentes : la lecture vectorielle d'un échantillon tout juste écrit fait échouer le transfert écriture → lecture du processeur.
- CRC-16 en *slicing-by-16* (seize tables, seize octets par tour).
- Tampon de lecture fixe de 2 Mio, lectures de 1 Mio (peu d'appels, adapté aux NAS), sans remise à zéro.

Le déplacement utilise le point SEEKTABLE le plus proche ; s'il est à plus d'une seconde, une dichotomie sur les positions (lectures de 64 Kio) le complète, puis un court décodage linéaire retire les échantillons superflus.

## PCM et DSD

Le PCM est lu par blocs de 16 384 trames. Pour chaque largeur d'échantillon connue à la compilation (1 à 4 octets, 4 ou 8 en flottant), une boucle dédiée désentrelace, avec un cas stéréo écrit en une passe. Les entiers sont rendus dans la taille de leur conteneur, sans décalage ni perte. La taille annoncée par `data`/`SSND` est bornée par la fin réelle du fichier ; une taille 0 ou 0xFFFFFFFF (enregistrement en flux) signifie « jusqu'à la fin ».

Le DSD est rendu brut. DSF range les canaux par blocs de 4096 octets et met le premier échantillon dans le bit de poids faible : les bits sont inversés (`u8::reverse_bits`) pour donner du MSB-first comme DFF. Le nombre d'échantillons annoncé fait foi pour le dernier bloc, complété par des zéros. DST (DSD compressé) n'est pas encore décodé.

## Lecture sur carte son

`src/output/` (trait `AudioOutput`) et `src/player/` (`AudioPlayer`) :

- **Windows, WASAPI** : mode exclusif quand le périphérique accepte le format natif (bit-perfect), sinon mode partagé en flottant avec conversion par Windows. Les interfaces COM sont déclarées à la main ; `unsafe` est confiné aux fichiers `*_ffi.rs`.
- **Linux, ALSA** : `libasound.so.2` est chargée à l'exécution (`dlopen`). Un conteneur Docker sans son démarre et signale simplement l'absence de sortie locale. `hw:` est bit-perfect, `plughw:`/`default` convertissent.
- **Linux, serveur son** : `libpulse.so.0` est chargée à l'exécution de la même façon (PulseAudio, ou PipeWire par pipewire-pulse) pour lister ses sorties et jouer vers l'une d'elles (`sink:…`, casque Bluetooth compris). Sans elle ou sans serveur, rien ne change. En exclusif ou en DSD, une sortie du serveur son ouvre la carte `hw:` qui est derrière.
- **macOS, CoreAudio** (AudioQueue) : compile, jamais bit-perfect pour l'instant.
- **DSD** : DoP (DSD over PCM) quand la sortie accepte la fréquence correspondante ; sinon conversion automatique en PCM 176,4 kHz par `DsdPcmDecoder`. DSD multicanal sur un DAC stéréo : PCM réduit en stéréo, ou avec `multichannel_dsd: StereoDsd` réduit puis recodé en DSD stéréo (`DsdStereoRemodulator`, sigma-delta d'ordre 5, non bit-perfect).
- **Lecteur** : lecture, pause, reprise, déplacement en secondes, arrêt, file d'attente avec identifiants (pistes de SACD comprises), répétition ; enchaînement sans blanc d'un fichier de même format sans rouvrir le périphérique ; fondu enchaîné en option. Poignée partagée entre threads, événements par abonnement : voir [intégrer Karbon Audio](integration.md).

### Architecture du lecteur

```text
thread de décodage (producteur)                        thread de sortie (consommateur)
file → pré-ouverture → décodeur → DSD→PCM,      ┌──────────────────────┐
rééchantillonnage, ReplayGain → blocs de 50 ms ─►│ file SPSC sans verrou │─► égaliseur → volume → carte son
                         ◄── blocs rendus ───────└──────────────────────┘   horloge, événements
```

- **Tampon** : 10 s d'audio décodé d'avance par défaut (`PlayerOptions::buffer_seconds`), dans deux files circulaires sans verrou à un producteur et un consommateur (`spsc_queue.rs` : indices atomiques, publication `Release` / `Acquire`) : l'une porte les blocs pleins, l'autre rend les blocs joués, recyclés sans réallocation. Le thread de sortie n'attend jamais le disque, le réseau ni un décodage lent tant que le tampon n'est pas vide.
- **File continue** : le décodage enchaîne la piste suivante dès la fin de la précédente, dans le même tampon ; deux pistes de même format s'enchaînent sans blanc. Dès qu'une piste commence, la suivante est **ouverte d'avance** dans un thread à part et, si elle tient dans le budget (`preload_bytes`, 512 Mio par défaut), **lue entièrement en mémoire** : un NAS lent ou un disque en veille ne touche plus l'enchaînement.
- **Générations** : lecture, déplacement, arrêt et changement de ReplayGain incrémentent un compteur ; les blocs d'une génération passée sont jetés par la sortie, qui vide aussi la carte : le déplacement reste immédiat malgré 10 s de tampon. La piste entendue est reprise par le décodage à la position voulue ; les pistes déjà commencées après elle retournent en tête de file.
- **Renégociation** : en exclusif (`OutputOptions::strict_exclusive`), une fréquence refusée par la carte est cherchée parmi les fréquences voisines (multiples de la même famille d'abord : 44,1 → 88,2, 176,4…, puis l'autre famille) ; la piste est reprise **rééchantillonnée par nous** vers la fréquence acceptée, toujours en exclusif. Un DSD refusé en natif comme en DoP est repris converti en PCM. Le mode partagé du système ne sert qu'en dernier recours.
- **Rééchantillonnage** : trois qualités (`ResamplerQuality`). Rapide : 64 coefficients, ≈ 100 dB de rapport signal / erreur, repliement à −103 dB. Haute (défaut du lecteur) : 160 coefficients, ≈ 137 dB, repliement à −135 dB. Très haute : 320 coefficients en double précision, ≈ 149 dB (limite des `f32` d'entrée et de sortie), repliement à −153 dB. Fréquence de sortie fixe possible (`output_rate`).
- **ReplayGain** (désactivé par défaut) : piste, album, ou « intelligent » (album si la piste précédente vient du même album), préampli, gain par défaut pour les fichiers sans ReplayGain, anti-écrêtage d'après la crête annoncée. Appliqué au décodage ; un changement de réglage reprend la piste là où on l'entend.
- **Volume logiciel** : appliqué par la sortie, au moment de l'écriture, pour être entendu aussitôt ; rampe de 10 ms (pas de clic).
- **Égaliseur paramétrique** (désactivé par défaut ; `src/dsp/`) : biquads du « Audio EQ Cookbook » en double précision, bandes par canal, préampli automatique anti-écrêtage, préréglages graphiques 10 bandes, import et export Equalizer APO / AutoEQ. Appliqué par la sortie avant le volume ; un changement de réglage passe par un fondu de 20 ms entre l'ancienne et la nouvelle chaîne. Détails : [intégrer Karbon Audio](integration.md#égaliseur-paramétrique).
- **Bit-perfect préservé** : volume à 1, sans ReplayGain, rééchantillonnage ni égaliseur actif, les entiers d'un FLAC passent intacts jusqu'à la carte. Sinon le traitement se fait en flottant et la sortie applique un **dither TPDF** (±1 LSB) en revenant aux entiers de 24 bits ou moins.
- **DSD** : jamais modifié (ni volume, ni ReplayGain, ni égaliseur sur un flux DoP ou natif) ; converti en PCM seulement si la sortie le refuse ou si une fréquence fixe est imposée.
- **Anti-claquement** (`anti_pop`, actif par défaut). Une pause, un déplacement ou un arrêt ne coupent pas le son net : la sortie passe par un état de mise au repos.
  - En PCM, c'est un fondu de 5 ms, avec une rampe évaluée au milieu de chaque trame : aucun échantillon n'est perdu, la reprise repart d'un fondu d'entrée.
  - En DoP, le flux n'est jamais interrompu. Une amorce de silence DSD (`dop_preroll_ms`, 100 ms) précède la musique, le temps que le DAC verrouille le mode DSD, et la pause écrit du silence DSD (`0x69`) avec des marqueurs DoP continus. Tampon vide, saut ou déplacement : silence DSD aussi, sans vider la carte ; réserve de 20 s en DSD (`dsd_buffer_seconds`) ; un silence dû à la lecture est signalé (`BufferUnderrun`).
  - Après l'arrêt ou la fin de la file, la sortie reste ouverte (`keep_output_after_stop` : 5 s en exclusif et DSD, 30 s en partagé), en DoP avec du silence DSD : une nouvelle lecture repart sans rouvrir le DAC. `release_output()` la rend tout de suite.
  - Ces silences sont notés dans la chronologie de la sortie, qui les retire de la position affichée.
- **Fondu enchaîné** (désactivé par défaut ; `CrossfadeSettings`, 5 s, jamais entre deux pistes du même album).
  - La piste suivante est ouverte une seconde avant le début du fondu, puis mélangée à puissance constante (cos/sin) à partir de la trame exacte où il commence.
  - Le reste de la suivante devient son premier bloc : la position et les événements restent justes.
  - Toutes les pistes PCM passent alors en flottant à une fréquence commune. Le DSD n'est jamais fondu.
- **Boucle A-B** (`loop_decoder.rs`) : un décodeur placé sous toutes les conversions coupe le bloc à B, se replace à A et note le saut ; les filtres reçoivent un flux continu.
  - Chaque bloc porte son rang depuis le départ et ses retours à A ; la sortie en fait des segments de sa chronologie, la position revient donc à l'instant où on l'entend.
  - Boucle changée pendant la lecture : la sortie calcule le rang où l'ancien et le nouveau chemin se séparent, jette ce qui suit, et le décodage y revient (filtres amorcés 100 ms avant), même s'il était passé à la piste suivante. Si la suite est déjà dans la carte, la lecture est reprise là où on l'entend, sous un fondu de 5 ms.
  - Un retour à A plus lent que 200 ms fait préparer les suivants par un second décodeur ; les deux se relaient.
- **File et identifiants** : la file est partagée entre la poignée (qui la modifie et rend aussitôt les identifiants), la sortie (navigation) et le décodage (piste suivante).
  - Chaque modification fait avancer une époque : les blocs décodés d'avance pour une suite qui n'existe plus sont jetés, sauf ceux de la piste qu'on entend.
  - `QueueItem` porte le chemin, la piste (`TrackId`) et la plage (`TrackRange`) : une piste d'image SACD ou de feuille CUE se joue seule, bornée à sa plage, et s'enchaîne sans blanc avec la suivante du disque.

Tests (`audio_player_tests.rs`, sortie simulée qui garde les échantillons et, en DoP, les octets réellement envoyés). Chacun vérifie un comportement :

- enchaînement : deux pistes sans blanc et identiques au bit près, sortie ouverte une seule fois ;
- poignée : partagée entre threads ;
- fréquence refusée : rééchantillonnée vers 48 kHz ;
- volume et ReplayGain : −6,02 dB appliqués ;
- déplacement : en cours de lecture et juste après `play`, au bit près ;
- pause PCM : fondu de sortie et d'entrée sans perdre un échantillon ;
- file : navigation, puis modifications pendant la lecture ;
- fondu enchaîné : entre deux albums, pas à l'intérieur d'un album ;
- DoP : marqueurs continus d'une piste à l'autre et pendant la pause, amorce de 100 ms, musique intacte ;
- SACD : deux pistes d'une image enchaînées dans l'ordre demandé ;
- feuille CUE : trois pistes d'un WAV bout à bout identiques au fichier, deux pistes d'un DSF restées en DoP, marqueurs continus ;
- sortie gardée après l'arrêt : rendue à l'échéance, réutilisée par une nouvelle lecture, DoP ni vidé ni rouvert, rendue par `release_output()`, rouverte pour un autre format ;
- tampon vide en DoP : disque qui cale, piste suivante lente, saut et déplacement sans vidage ; marqueurs continus, musique intacte, un seul `BufferUnderrun` ; en PCM, signalé sans rien ajouter ; pause, déplacement et départ jamais signalés ; réserve DSD ;
- DSD refusé : converti en PCM ;
- préchargement : la piste reste lisible même si le fichier disparaît du disque ;
- événements : reçus par un abonné asynchrone ;
- boucle A-B (`audio_player_loop_tests.rs`, chaque trame porte son numéro) : tours exacts, pose, déplacement et retrait pendant la lecture, au hasard aussi, piste CUE, DoP, DSD converti, rééchantillonnage, vitesse, appareil en retard, pause, erreur de lecture, sortie perdue ;
- égaliseur : même calcul que l'égaliseur seul, réglages neutres au bit près, DoP intact ;
- égaliseur changé en cours de lecture : entendu aussitôt, sans saut (le test échoue si l'on retire le fondu de 20 ms), retour au bit-perfect.

Tests de `src/dsp/` : forme de chaque filtre, réponse mesurée sur des sinusoïdes égale à la courbe calculée (à 0,02 dB, jusqu'à 384 kHz), préampli automatique sur les treize préréglages, bandes par canal, import Equalizer APO (chaque forme de filtre, `Channel`, lignes ignorées) et export relu à l'identique.

```powershell
cargo run --release -- --list-devices
cargo run --release -- --play "S:\Musique HD\...\piste.flac" --device 4 --exclusive --seek 60
cargo run --release -- --play a.flac --then b.flac --buffer 10 --preload-mb 512 --volume 0.8 `
    --replaygain smart --preamp 0 --resample veryhigh --rate 96000
cargo run --release -- --play a.flac --eq rock                 # ou --eq ParametricEQ.txt (AutoEQ)
```

Essais sur la machine de développement (horloge matérielle à 1,0000 ± 0,0004 du temps réel dans tous les cas) :

- sortie numérique Realtek : FLAC 16/44,1, 24/96 et 24/192 en exclusif **bit-perfect** ;
- DAC USB Fosi Audio K7 : FLAC 24/192 en exclusif bit-perfect ; **DSD en DoP bit-perfect** : DSF DSD64 (DoP à 176,4 kHz), DFF DSD128 (352,8 kHz) et DFF compressé DST décodé à la volée ;
- sorties qui n'acceptent pas le DoP : DSD converti automatiquement en PCM 176,4 kHz.

- **un fichier par groupe format/codec de la sonde** (28 groupes, plus WMA Pro/Lossless/Voice, DTS-CD, DSD64 réel, FLAC 5.1, DTS-HD MA 7.1 et DTS:X), 2 s chacun en exclusif sur la sortie Realtek : 36 lectures sans erreur ; bit-perfect quand la carte accepte le format, sinon repli automatique en partagé (multicanal, 11 kHz mono…), horloge à 1,0000.

**Linux** (conteneur Docker `rust:1.100-bookworm`, Debian 12, noyau WSL2, x86_64) : les trois suites de tests passent (537, 508, corpus public 5/5), le transcodage de chaque groupe format/codec aussi (28 groupes, 304 transcodages, 0 échec) et le décodage comparé à Symphonia donne les mêmes verdicts que sous Windows. La sortie ALSA a été essayée sans carte son, avec un périphérique ALSA « fichier » (`type file`, esclave `null`) qui enregistre les octets reçus : sur 38 fichiers (un par groupe format/codec, plus FLAC 8 bits et 5.1, WMA Lossless/Pro/Voice, DTS-HD MA 5.1 et 7.1, DTS:X, DTS Express), **toutes les sources entières arrivent bit-perfect** (S16LE, S24_3LE) et toutes les sources flottantes à ±1,5 LSB 24 bits du transcodage (le dither de celui-ci) ; le DSD est converti en PCM 176,4 kHz faute d'accès `hw:`. Les flottants au-delà de 0 dBFS (crêtes des codecs avec perte, jusqu'à 1,51) sont transmis sans écrêtage, comme le fait FFmpeg. Non essayé faute de matériel : l'accès direct `hw:` à une vraie carte et le DoP sous Linux.

**Linux ARM64** (NAS, Raspberry Pi : même conteneur en `--platform linux/arm64`, émulé par Docker Desktop) : mêmes résultats en tout point — tests 537 / 508 / 5, 28 groupes et 304 transcodages sans échec, verdicts face à Symphonia identiques à x86_64 sur les 24 groupes, 38 lectures ALSA bit-perfect ou équivalentes. Les 76 FLAC produits sont **identiques octet pour octet** entre x86_64 et aarch64.

**Déterminisme entre systèmes** : les sources sans perte donnent les mêmes octets sous Windows et sous Linux. Pour les codecs avec perte, les fonctions mathématiques de la bibliothèque C (MSVC contre glibc : `sin`, `cos`, `exp`…) arrondissent différemment : au plus 1 LSB 24 bits sur quelques échantillons (MP3, AAC, WMA), aucun sur AC-3/E-AC-3 ; l'encodeur FLAC peut alors choisir d'autres coefficients LPC (fenêtre en cosinus) pour les mêmes échantillons, d'où des fichiers de tailles légèrement différentes mais au contenu identique.

**macOS** (CoreAudio) : vérifié par compilation croisée seulement (aucun Mac disponible).

## Transcodage

`src/transcoder/Transcoder` implémente `Read` : on peut le copier dans un fichier ou l'envoyer tel quel dans une réponse HTTP (`mime_type()` donne `audio/flac` ou `audio/wav`).

```text
décodeur ─► [DSD → PCM 352,8 kHz] ─► [rééchantillonnage] ─► profondeur visée ─► FLAC ou WAVE
```

- **Sans changement de fréquence ni réduction de profondeur**, les entiers passent tels quels : FLAC → FLAC ou FLAC → WAV est **bit-perfect**. Élargir (16 → 24 bits) est un simple décalage.
- **Réduire la profondeur** ou partir de flottants : dither TPDF (±1 LSB triangulaire) avant l'arrondi.
- **Rééchantillonneur** (`src/resampler/`) : polyphase, sinus cardinal fenêtré par Kaiser. Rapport exact L/M (44,1 → 48 kHz = 160/147). En descente, la coupure suit la nouvelle fréquence de Nyquist et le filtre s'allonge. Gain unitaire, retard nul. Le transcodeur utilise la qualité rapide (β = 9, 64 coefficients : SNR > 85 dB sur des sinus dans la bande pour 7 conversions usuelles, réjection > 80 dB d'un 30 kHz en 96 → 44,1 kHz) ; le lecteur la qualité haute par défaut (voir l'architecture du lecteur).
- **DSD → PCM** : FIR passe-bas (≈ 100 kHz) appliqué octet par octet par tables précalculées, décimation vers 352,8 kHz, puis rééchantillonneur. Par défaut 88,2 kHz / 24 bits. Gain unitaire : une modulation de 50 % (0 dB SACD) donne −6 dBFS, sans écrêtage.
- **Encodeur FLAC** (`src/encoder/flac/`) : blocs de 4096, choix stéréo par estimation des résidus, prédicteurs fixes et LPC (fenêtre de Tukey, Levinson-Durbin, quantification avec report d'erreur, ordre choisi par estimation du coût), partitions Rice optimales, MD5 et STREAMINFO définitifs réécrits à la fin pour un fichier.
- **WAVE** : en-tête classique ou WAVE_FORMAT_EXTENSIBLE (au-delà de 2 canaux ou 16 bits). Pour un flux réseau, les tailles valent 0xFFFFFFFF.

```powershell
cargo run --release -- --transcode entree.dsf sortie.flac --rate 88200 --bits 24
```

**Tous les formats de la sonde** : test ignoré `transcodes_every_detected_format` (`transcoder_corpus_tests.rs`), qui transcode jusqu'à N fichiers par groupe format/codec en FLAC, WAVE, FLAC 16 bits et FLAC 48 kHz, puis relit la sortie avec nos décodeurs en parallèle du décodage direct de la source : identique au bit près pour une source entière, écart ≤ 1,5 LSB (dither) pour le flottant, le DSD et la réduction à 16 bits, durée conservée à ±2 trames au rééchantillonnage.

```powershell
$env:TRANSCODE_CORPUS_DIRS = "testsudio-corpusiles;S:\Musique HD"; $env:TRANSCODE_PER_GROUP = 3
cargo test --release transcodes_every_detected_format -- --ignored --nocapture
```

Résultats : corpus public et échantillons (28 groupes, 304 transcodages), toutes les variantes WMA (68), bibliothèque `S:\Musique HD` (11 groupes, 88) : **0 échec** ; seul `mac-390-hdr.ape` (en-tête seul, refusé aussi par FFmpeg) est écarté comme source illisible. Les 76 FLAC produits sont relus **à l'identique par FFmpeg**.

Essais sur un FLAC 16/44,1 de 3 min 49 s (28,9 Mo) : ré-encodé en 0,64 s (≈ 360× le temps réel) en **27,2 Mo, 6 % de moins que l'original**, relu à l'identique par Symphonia et MD5 juste ; WAV en 0,18 s ; 48 kHz / 24 bits en 1,1 s ; un DSF DSD64 de 3 min 50 s converti en FLAC 88,2/24 en 5 s (lecture réseau comprise).

## Vérifier face à Symphonia et à FFmpeg

Symphonia sert de référence pour les codecs qu'il décode. Pour les autres (et en recoupement), FFmpeg est utilisé comme **outil externe de test**, jamais comme dépendance : `--compare-ffmpeg <dossier> [--codec x] [--per-group N]`, avec la variable `RUSTMUSIC_FFMPEG` (ou `--ffmpeg`) pointant vers l'exécutable. Les échantillons de FFmpeg arrivent par un tube (`-f s32le` ou `f32le`) et sont comparés bloc par bloc ; sa vitesse est le temps processeur rapporté par `-benchmark -threads 1`. Rapport : `logs/audio-ffmpeg-*.log`. FFmpeg et Symphonia ne traitent pas l'amorce et le gapless de la même façon (MP3, AAC, Vorbis) : pour ces codecs, Symphonia reste la référence de durée.


```powershell
cargo run --release --features compare-symphonia -- --compare-decoding <dossier> [--codec flac] [--per-group N] [--raw]
```

Chaque fichier est chargé en mémoire **hors chronomètre**, puis décodé par les deux moteurs depuis la même copie, bloc par bloc et en parallèle, sans tout garder en mémoire. Le temps mesure donc le décodage seul : lire le fichier en premier ne donne pas d'avantage de cache au second moteur. Au-delà de 1,5 Gio, chacun relit le fichier.

Verdicts :

- **identique** : mêmes échantillons, au bit près. Exigé pour les codecs sans perte, comparés en entiers alignés à gauche sur 32 bits.
- **équivalent** : codec avec perte, rapport signal / écart ≥ 90 dB. Deux décodeurs flottants n'arrondissent pas leurs calculs à l'identique.
- **différent de Symphonia, MD5 maison juste** : l'empreinte écrite par l'encodeur dans STREAMINFO tranche en notre faveur.
- **erreur maison / erreur Symphonia / durées différentes** : à examiner.

Le rapport complet est écrit dans `logs/audio-decoding-*.log` : bilan par format/codec, vitesses, puis chaque écart.

### Résultats au 27 novembre 2026

« Identique » : au bit près. « Équivalent » : codec avec perte, SNR ≥ 90 dB face à Symphonia. Vitesses mesurées sur machine chargée (autres compilations en parallèle) : seuls les rapports d'un même passage sont comparables.

| Format / codec | Jeu | Résultat | Maison / Symphonia |
| --- | --- | --- | --- |
| FLAC | corpus public, 49 | 36 identiques ; 2 différents mais **MD5 maison juste** ; 11 refusés par Symphonia, décodés chez nous | ≈ 1,5× |
| FLAC | **bibliothèque complète, 9 147** | 9 051 identiques ; 95 où Symphonia perd la fin (2 000 à 3 000 échantillons) alors que notre sortie est complète, **MD5 juste** ; 1 fichier sans aucune donnée audio (Symphonia échoue, nous rendons un flux vide) ; 0 erreur maison ; 8 551 MD5 vérifiés, 0 faux | 1,51× (1 023 s contre 1 549 s) |
| WAVE / AIFF PCM | corpus 20 + bibliothèque 304 | tous identiques | 6 à 12× |
| Matroska / WebM | 24 générés par FFmpeg (extraits stéréo et 5.1 réels) + 6 variantes à laçage Xiph, EBML ou fixe et à en-tête retiré | PCM, FLAC, ALAC identiques ; AAC, AC-3, E-AC-3, DTS, MP2, MP3, Vorbis équivalents (≥ 119,9 dB) ; Opus identique à l'Ogg des mêmes paquets (écart de codec face à FFmpeg, voir la fiche) | ≈ 1 à 1,5× (FFmpeg) |
| CAF | 16 : extraits stéréo et 5.1 réels en PCM, lois A et µ, ALAC, FLAC, AC-3, MP3 (FFmpeg) et AAC (reconditionné depuis l'ADTS) | PCM, G.711, FLAC et ALAC identiques ; AAC, AC-3 et MP3 équivalents (≥ 121,9 dB) ; ALAC 5.1 : FFmpeg perd 1 792 échantillons valides | ≈ 1 à 2× (FFmpeg) |
| Wave64, AU (PCM, G.711) | 18 générés par FFmpeg depuis un extrait 5.1 réel et du bruit (entiers 8 à 32 bits, flottants 32/64 bits, lois A et µ, mono à 5.1, jusqu'à 96 kHz) | tous identiques à FFmpeg | 2 à 7× (FFmpeg) |
| ALAC | bibliothèque 30 + corpus 2 | tous identiques, gapless et brut | ≈ 1,85× |
| AAC | bibliothèque 51 + corpus 13 | tous identiques ou équivalents (pire SNR 130 dB) ; 6 fichiers du corpus refusés par Symphonia, décodés chez nous | 1,3 à 1,8× |
| MP3 | bibliothèques (≈ 790 fichiers), corpus 39, conformité ISO | tous équivalents en brut (pire SNR 125 dB), à moins d'1 LSB des PCM de référence ISO | 1,2 à 1,4× |
| MP1 / MP2 | fichiers réels + 36 flux synthétiques | identiques | ≈ 1,3× |
| Vorbis | corpus 7, `S:\Ipod` 16, 32 fichiers libvorbis (1 à 8 canaux, 8 à 96 kHz) | tous identiques | 1,2 à 2,7× |
| Ogg FLAC | corpus 1, 12 fichiers générés dont 4 issus de vrais FLAC | tous identiques, MD5 justes | 1,2 à 4× |
| DSF / DFF | corpus 8, bibliothèque | décodés, joués (conversion PCM ou DoP), transcodés ; Symphonia ne lit pas le DSD | – |

| G.711 loi A / loi µ (WAVE, AIFC) | corpus 2 + 4 générés | tous identiques à Symphonia et FFmpeg | 2 à 4× (Symphonia) |
| RF64 (24 bits, flottant) | corpus 1 + 2 générés | identiques à FFmpeg ; Symphonia ne lit pas RF64 | – |
| AAC brut ADTS / ADIF | corpus 3 + 5 générés (mono à 5.1, 8 à 48 kHz) | identiques ou équivalents à Symphonia (pire SNR 136 dB face à FFmpeg) ; ADIF lu par nous seuls ; 5.1 refusé par Symphonia | ≈ 1× (Symphonia), 1,3× (FFmpeg) |
| FLAC dans MP4 | corpus 2 + 2 générés (24/96, 5.1) | identiques à Symphonia et FFmpeg | 1,2× |
| FLAC sans en-tête | corpus 2 + 3 fichiers défectueux | identiques à FFmpeg ; défectueux (STREAMINFO absent, invalide ou mal placé) refusés par FFmpeg et Symphonia, décodés chez nous, MD5 juste quand il existe | – |

| DST | FATE 1 + 8 extraits réels ré-encodés en DST (DSD64/128, stéréo et 5 canaux, 7 variantes de codage) | identiques à FFmpeg au bit près (comparaison au travers de sa conversion DSD→PCM) | 1,7× (FFmpeg, temps processeur) |
| SACD ISO | 1 disque réel (stéréo et 6 canaux, DST), images synthétiques (DSD brut, DST, tables abîmées) | identique au bit près aux mêmes trames réempaquetées en DSDIFF, elles-mêmes décodées à l'identique par FFmpeg ; disque entier sans erreur | 26× temps réel |
| APE | FATE, samples.ffmpeg.org, tickets FFmpeg, album réel (17 pistes insane), 40 fichiers de test | identiques ; 3.88/3.89 tronqués : FFmpeg invente la fin ; une piste insane où FFmpeg viole les CRC et nous non | ≈ 1× (FFmpeg) |
| WavPack | 26 FATE (encodeur de référence : sans perte, hybride, flottant, DSD, jusqu'au 7.1), 15 encodés par FFmpeg (niveaux 0 à 8, 8 à 32 bits, 5.1/96k), 4 MKA, 5 fichiers de test | tous identiques au bit près ; FFmpeg rend muet un bloc mono sans passe de décorrélation, pas nous | 1 à 1,2× (FFmpeg) |
| TTA | 2 FATE (dont un tronqué), 6 encodés par FFmpeg (8 à 24 bits, mono à 5.1/96k), 2 MKA, 5 fichiers de test | tous identiques au bit près ; le FATE chiffré est refusé (mot de passe) | 1 à 1,3× (FFmpeg) |
| Musepack | 2 FATE (SV7, SV8) avec leurs PCM de référence, 5 SV7 de samples.ffmpeg.org | à 1 LSB 16 bits des références FATE ; équivalents à FFmpeg (virgule fixe 16 bits, comparé en mode brut, écrêtage identique) | 2 à 2,6× (FFmpeg) |
| AMR-NB / AMR-WB | 19 AMR-NB (11 encodés par opencore via FFmpeg, 8 FATE), 12 AMR-WB encodés par vo-amrwbenc, 10 séquences de test 3GPP AMR-WB de FATE en 3GP, 3 fichiers 3GP ; tous les débits et la transmission discontinue | tous identiques au bit près à opencore (`-c:a libopencore_amrnb` / `amrwb`) | 1,6 à 3× (FFmpeg) |
| Speex | 22 encodés par libspeex via FFmpeg (8 sous-modes de bande étroite, large et ultra-large, mono et stéréo, CBR, VBR, ABR, transmission discontinue, 1 à 3 trames par paquet), `talk109-q5.spx` de samples.ffmpeg.org (speexenc 1.0.4, 27 min) | tous identiques au bit près à libspeex (`-c:a libspeex`), mêmes durées | 1,3 à 1,7× (FFmpeg) |
| AC-3 / E-AC-3 | 16 AC-3 5.1 réels, 8 FATE (dont 7.1), 188 générés (14 dispositions, WAVE, SPDIF, MP4) | tous équivalents (≥ 135 dB, DRC désactivé des deux côtés) | ≈ 1× (FFmpeg) |

| DTS (Core) | `S:\Musique HD\DTS` : 280 DTS-CD + 15 `.dts` | 294 sur 295 équivalents (≥ 136 dB, face à FFmpeg) ; Santana : nous récupérons 6 trames que FFmpeg perd aux raccords du montage | 1,25× (DTS-CD) à 1,55× (`.dts`) face à FFmpeg, temps processeur |
| DTS-HD (XLL, XXCh, X96, XBR, XCh) | 22 FATE ; 20 échantillons samples.ffmpeg.org (410 Mo) | FATE : 11 XLL **identiques au bit près**, 11 avec perte équivalents (≥ 135,1 dB), mêmes durées ; samples : 4 identiques, 12 équivalents (≥ 133,5 dB), 4 fichiers coupés en plein paquet où FFmpeg change de format sur le dernier paquet tronqué ; transcodage FLAC de `master_audio_7.1_24bit.dts` identique octet pour octet au décodage FFmpeg ; fuzz sans panique ; déplacement exact | 1,16× (FATE) ; MA 7.1/24 : 1,3× ; 96/24 X96 : ≈ 1,4× (banc à 64 bandes vectorisé, sorties identiques au bit près à la version précédente) |
| DTS Express (LBR) | 2 flux réels (Blu-ray, samples.ffmpeg.org, muets) ; 17 flux fabriqués (8 à 48 kHz, mono à 5.0, LFE 16/24 bits, tonal seul, LFE seul, downmix stéréo, chunks aléatoires) | tous équivalents (≥ 137,1 dB), mêmes durées ; fuzz sans panique ; disposition multicanale validée sur flux fabriqués seulement (aucun flux public 5.1 avec signal) | 0,9× à 2× ; 1,2 à 1,6× plus lent sur contenus tonals très denses |

| HE-AAC v1/v2 (SBR, PS) | 105 flux de conformité ISO/IEC 14496-26, 5 FATE, 15 CT DecoderCheck (MP4, 3GP, ADTS), 3 captures radio | tous équivalents à FFmpeg (pire SNR 104 dB), mêmes durées ; AAC-LC inchangé face à Symphonia | 0,5 à 1× (FFmpeg, AVX) |
| Opus | 96 générés (6 à 510 kbit/s, voip/audio/lowdelay, 2,5 à 60 ms, mono à 7.1), 27 flux opus_demo (transitions SILK/CELT/hybride, DTX, FEC), 12 vecteurs RFC 8251, corpus | 127 sur 129 identiques ou équivalents à libopus (pire SNR 110 dB) ; les 2 autres : FFmpeg ne les ouvre pas ; vecteurs RFC 8251 conformes ; MP4 : nous appliquons la fin de la liste d'éditions, FFmpeg non | 1,1× (libopus, temps processeur) |
| WMA | 15 réels v2 (`S:\`), 116 générés v1/v2, corpus 8, FATE 9 (Pro stéréo/5.1, Lossless, Voice) | équivalents (≥ 95 dB) ou identiques (Lossless bit-perfect) ; WMA Voice 7K/11K/19K : 131,7 / 127,9 / 122,3 dB. Le post-filtre de WMA Voice prend des décisions à seuil sur un spectre de LPC inclinées : nous reproduisons la FFT flottante de FFmpeg dans sa variante FMA3 (celle de la machine de référence). FFmpeg lui-même diffère de lui-même selon le processeur (chemins C, AVX, FMA3 : accord à 71,5 dB seulement) ; notre décodeur reste déterministe partout | 0,9× (réels) à 1,5× (générés) face à FFmpeg |

Pour AC-3 et E-AC-3, deux défauts de FFmpeg ont été identifiés (recouvrement écrasé au passage blocs longs/courts, première ligne de la table AHT hebap 4 manquante) : notre décodeur suit la norme ; l'option de banc `--ac3-ffmpeg-compat` les reproduit pour comparer, sinon 4 fichiers FATE sortent entre 37 et 45 dB. La compression dynamique (dynrng) est ignorée par défaut (pleine dynamique) ; `Ac3Decoder::set_dynamic_range_scale` l'applique comme `-drc_scale`.

Pour `sbr_edit_end.mp4` (FATE), FFmpeg 9.1 démarre 128 échantillons plus tôt : il compte le saut de la liste d'éditions à l'horloge du cœur AAC sans le remettre à la fréquence de sortie SBR (corrigé dans FFmpeg master) ; nous suivons ISO/IEC 14496-12 et le décodage est à 129 dB de FFmpeg une fois aligné.

**Opus et pertes de paquets** : une page Ogg absente ou corrompue, un trou de positions granulaires ou un paquet MP4 illisible sont comblés par la FEC (trames LBRR du paquet suivant, comme libopus avec `decode_fec`), sinon par masquage. Sur 24 fichiers encodés avec FEC et 10 % de pertes : +4 à +5 dB sur les trames reconstruites et un retour au signal deux fois meilleur sur la trame suivante, face au masquage seul. FFmpeg ne peut pas servir de référence ici (il appelle libopus sans FEC). L'API `decode_with_fec` est prête pour un futur flux réseau.

Pour Opus, la référence est libopus (`--ffmpeg-args "-c:a libopus -request_sample_fmt flt"`) : le décodeur Opus natif de FFmpeg s'en écarte de 14 à 48 dB.

Les écarts restants sont tous en faveur du moteur maison et documentés dans les rapports :

- **FLAC 32 bits stéréo** : Symphonia ne gère pas le canal side sur 33 bits.
- **FLAC `wrong max blocksize`** : Symphonia s'arrête à 3 695 échantillons sur 101 999.
- **MP3 à blocs mixtes** (`si_block.bit` de la conformité ISO) : Symphonia ne décode que deux sous-bandes et sort jusqu'à ±240 d'écart ; nous restons à moins d'1 LSB de la référence.
- **MP3 en débit libre, une trame isolée, flux qui passent de stéréo à mono** : Symphonia refuse ou s'arrête.
- **Trames corrompues** : Symphonia s'arrête (« unexpected end of bitstream ») là où nous sautons la trame.
- **MP4 et FLAC à métadonnées incohérentes** (CUESHEET, boîtes tronquées) : refusés par Symphonia, décodés chez nous.

Mesures isolées sur un fichier en mémoire (`flac_decode_speed`, test ignoré) : 16/44,1 → 72 ms contre 110 ms ; 24/96 → 264 ms contre 382 ms.

Les écarts du corpus public sont tous en notre faveur :

- **32 bits stéréo** : Symphonia ne gère pas le canal side sur 33 bits. Nous le gérons, et le MD5 le confirme.
- **`01 - wrong max blocksize`** : Symphonia s'arrête à 3 695 échantillons ; nous décodons les 101 999, MD5 juste.
- **Fichiers refusés par Symphonia** (CUESHEET non conforme CD-DA, blocs de métadonnées tronqués…) : nous les décodons tous.

## Provenance des tables numériques

Les tables normatives sont régénérées par script depuis les normes publiques (RFC 6716/8251, ETSI TS 102 366, ETSI TS 102 114, ISO MPEG via le logiciel de référence dist10, 3GPP TS 26.410) ; la provenance figure en tête de chaque fichier. Les codebooks Huffman d'AAC (`aac_huffman_tables.rs`) sont identiques, entrée par entrée, à ceux de l'encodeur de référence 3GPP TS 26.410 (`aac_rom.c`), et la table k → i du PS à 20 bandes découle de ses `groupBorders` et `bins2groupMap`.

**Crate `karbon-audio-lgpl`** (`crates/karbon-audio-lgpl/`, LGPL 2.1 ou ultérieure). Tout ce qui vient de FFmpeg y est isolé, pour que karbon-audio reste sous MIT OR Apache-2.0. Les features `wma`, `dts` et `aac-ps34` (actives par défaut) le tirent :

- WMA (`wma`) : les décodeurs entiers (v1/v2, Pro, Lossless, Voice) et leurs tables. Sans spécification publique, ils reproduisent le décodeur de FFmpeg : le code est traité comme dérivé. Le lien avec le conteneur ASF reste dans karbon-audio (`src/decoder/wma/`) ;
- DTS (`dts`) : dictionnaires VQ du Core (D.10, déclarés normatifs mais non publiés), tables de DTS Express (16 tables de Huffman, emballage des résidus, banc hybride, filtre LFE, stéréo partielle ; enveloppe, corrections, niveaux des résidus et ADPCM LFE recoupés avec la clause 9), fenêtres entières des bancs de synthèse et `JOINT_SCALE_Q17` (la norme D.3 n'a que 6 chiffres, un test vérifie l'écart), et les 20 coefficients de recombinaison des deux bandes XLL à 192 kHz. Le décodeur DTS lui-même, écrit d'après la norme, reste dans karbon-audio ; les fenêtres X96 (D.9), tables de mixage (D.11) et la table de réflexion XLL (8.5.4) sont régénérées depuis ETSI TS 102 114 V1.6.1. Les constantes de la DCT entière (`dts_qmf_fixed.rs`) viennent des formules en cosinus ; 21 d'entre elles (> 1,0 en Q23) ont été ajustées d'une ou deux unités sur la sortie de `ffmpeg -flags bitexact` : bit-exact sur les 11 XLL FATE et 600 064 échantillons de `master_audio`, sans preuve générale ;
- AAC (`aac-ps34`) : tables de la stéréo paramétrique hors PS de base (codes IPD/OPD, prototypes du filtre hybride à 34 bandes, correspondance k → i et fréquences centrales à 34 bandes).

Sans ces features, le dépôt ne contient aucun code LGPL : WMA et DTS sont sondés (durée, tags) mais leur décodage renvoie `Unsupported`, et un flux HE-AAC v2 avec IPD/OPD ou 34 bandes est rendu par le PS de base (phases ignorées, paramètres ramenés à 20 bandes, comme le prévoit la norme), loin de la référence (11 et 28 dB sur deux flux de conformité, au lieu de plus de 70 dB).

Le décodeur **Musepack** est un portage de libmpcdec, bibliothèque de référence sous licence BSD (Musepack Development Team) : ses 53 tables (`musepack_tables.rs`) sont converties par script depuis la source, et la mention de licence est reproduite en tête de ce fichier et dans [`NOTICE`](../NOTICE). Une licence BSD est compatible avec MIT OR Apache-2.0.

Le décodeur **Speex** est de même un portage de libspeex 1.2.1, bibliothèque de référence sous licence BSD (Xiph.org Foundation, Jean-Marc Valin et autres) : ses 17 dictionnaires (`speex_tables.rs`) sont convertis par script depuis la source, avec la mention de licence en tête du fichier et dans [`NOTICE`](../NOTICE).

Les décodeurs **AMR-NB et AMR-WB** sont un portage d'opencore-amr, le décodeur d'Android, sous licence Apache 2.0 (PacketVideo). Certaines de ses parties viennent du code de référence 3GPP (TS 26.073, TS 26.173), redistribué avec l'autorisation du 3GPP. Les tables (`amr_nb_tables.rs`, `amr_wb_tables.rs`) sont converties par script. Les mentions sont dans [`NOTICE`](../NOTICE) et le texte de la licence dans [`LICENSE-APACHE`](../LICENSE-APACHE). Ces fichiers restent sous Apache 2.0 même pour qui choisit la licence MIT du dépôt.
