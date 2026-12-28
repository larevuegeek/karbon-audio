# Intégrer Karbon Audio dans une application

Ce guide s'adresse à une application qui veut une bibliothèque musicale, un lecteur local ou un serveur de streaming. Il montre comment brancher le moteur. Le fonctionnement interne est décrit dans [décodage, lecture et transcodage](decodage.md), les tags dans [tags et métadonnées](tags.md).

Un seul import suffit :

```rust
use karbon_audio::prelude::*;
```

Exemple complet, qui scanne un dossier, sert un flux puis joue une file si on le lui demande :

```powershell
cargo run --release --example integration -- D:\Musique          # scan et flux, sans son
cargo run --release --example integration -- D:\Musique --play   # joue les 3 premières pistes
```

## Fonctionnalités Cargo

| Besoin | Dépendance |
| --- | --- |
| Lecteur local, bibliothèque et streaming | `karbon-audio = "0.3"` (tout est actif par défaut) |
| Serveur sans carte son (scan et streaming) | `karbon-audio = { version = "0.3", default-features = false, features = ["transcode"] }` |
| Réponses JSON directes | ajouter `features = ["serde"]` |

Avec `serde`, ces types se sérialisent et se désérialisent :

- l'état du lecteur (`PlayerStatus`) et ses événements (`PlayerEvent`), en sérialisation seulement ;
- la file (`QueueSnapshot`) et les réglages (`PlayerOptions`), dont ceux de l'égaliseur (`EqualizerSettings`, `EqBand`, `EqPreset`), que les champs absents prennent par défaut ;
- les tags (`Tags`, `TagKey`, `Picture`), les métadonnées (`AudioMetadata`) et les fiches de bibliothèque (`LibraryTrack`) ;
- les formats (`AudioSpec`, `HardwareFormat`, `AudioFileFormat`, `AudioCodec`) et les pistes (`TrackId`).

Aucun runtime asynchrone n'est imposé : tokio, async-std et smol fonctionnent tous.

## Désigner une piste : `TrackRef`

Un fichier ordinaire contient une piste, une image SACD en contient plusieurs. Partout où l'on attend une piste (file du lecteur, flux HTTP), on accepte un `impl Into<TrackRef>`, c'est-à-dire :

- un chemin : `"a.flac"`, `PathBuf` ou `&Path` ;
- une fiche de bibliothèque : `&LibraryTrack` ;
- `TrackRef::new("disque.iso", "stereo/3".parse()?)` ;
- `TrackRef::with_range("album.flac", TrackRange::new(start, end))` pour une piste d'une feuille CUE.

En base, une piste se garde comme le couple chemin et `TrackId`. Le `TrackId` s'écrit `1` pour un fichier ordinaire, `stereo/3` ou `multichannel/3` pour une piste de SACD, et se relit avec `parse()`.

**Feuilles CUE.** Un album en un seul fichier se joue piste par piste avec une plage, `TrackRange`. Elle est exprimée en trames CUE de 1/75 s, comme dans `INDEX 01 mm:ss:ff`. L'application lit la feuille et donne au lecteur le vrai fichier :

```rust
// Piste 3 : de 8:12:40 à 12:01:05 ; la dernière piste n'a pas de fin (`None`).
let range = TrackRange::new((8 * 60 + 12) * 75 + 40, Some((12 * 60 + 1) * 75 + 5));
player.enqueue(TrackRef::with_range("album.flac", range))?;
```

- La piste commence à l'échantillon près (préroulage des formats avec perte compris) et finit au début de la suivante : deux pistes voisines s'enchaînent sans blanc et sans échantillon perdu ni doublé.
- Le DSD reste du DSD : un album DSF ou DFF avec sa feuille part en DoP, coupé à l'octet.
- Durée, position et déplacements sont ceux de la piste. Une plage n'est jamais préchargée en mémoire : le fichier porte tout l'album.
- Le statut et les événements donnent le chemin du fichier, le même pour toutes les pistes : on reconnaît la piste à son `QueueItemId`.
- Les tags sont ceux du fichier (album, ReplayGain d'album). Un `REM REPLAYGAIN_TRACK_GAIN` de la feuille reste à l'application.
- Le flux HTTP d'une plage est toujours transcodé : `Original` est refusé, comme pour une piste de SACD.
- En JSON, le champ `range` est absent quand il n'y a pas de plage : une piste enregistrée avant lui se relit sans changement.
- Sans lecteur : `open_audio_range(chemin, plage, options)`, ou `RangeDecoder::new(décodeur, plage)` sur une autre source.
- En ligne de commande : `karbon-audio --play album.dsf --cue 0:00:00,4:12:33,8:01:10` joue le fichier découpé en pistes qui commencent à ces positions.

## Bibliothèque : `LibraryScanner`

```rust
let scanner = LibraryScanner::new()                 // un travailleur par cœur, au plus 8
    .skip_unchanged(move |stamp| known.is_unchanged(stamp.path, stamp.size, stamp.modified));
let cancel = scanner.cancel_handle();              // à garder : cancel.cancel() depuis un autre thread
let summary = scanner.scan("/musique", |event, progress| match event {
    ScanEvent::Track(track) => batch.push(*track),  // insertion en base par lots
    ScanEvent::Unchanged(path) => seen.push(path),  // connu, rien à relire
    ScanEvent::Failed { path, error } => log::warn!("{}: {error}", path.display()),
});
```

**Parcours.** Les sous-dossiers sont parcourus ; un fichier est retenu sur son extension (formats reconnus seulement). Les fichiers cachés (`.xxx`, dont les `._xxx` de macOS) et les liens symboliques sont écartés par défaut (`include_hidden`, `follow_links`).

**Fil des événements.** Les événements arrivent sur le thread de l'appelant, dans l'ordre où les fichiers se terminent. La file entre travailleurs et appelant est bornée : une base lente ralentit le scan sans faire grossir la mémoire.

**Erreurs.** Un fichier illisible donne `Failed` sans arrêter le scan. Même un décodeur qui panique sur un fichier corrompu ne fait que produire `Failed`.

**Fichiers inchangés.** `skip_unchanged` reçoit la taille et la date de modification de chaque fichier. S'il répond vrai, le fichier n'est pas ouvert (`Unchanged`). Un fichier connu de la base mais absent des événements a disparu du disque.

**Liste de fichiers.** `scan_files(&[...])` lit une liste donnée (fichiers signalés par une surveillance du disque) ; `scan_file(chemin)` lit un seul fichier.

### La fiche `LibraryTrack`

| Champ | Contenu |
| --- | --- |
| `path`, `track` | fichier et piste (`TrackId::WHOLE`, ou piste d'image SACD) |
| `title`, `artist`, `album`, `album_artist`, `genre` | valeurs multiples jointes par `; ` (toutes dans `tags`) |
| `year`, `date` | année tirée de la date, et date telle qu'écrite |
| `track_number`, `track_total`, `disc_number`, `disc_total` | numéros (`3/12` est décomposé) |
| `duration_seconds`, `bitrate` | durée ; débit moyen en bit/s (`None` pour une piste de SACD) |
| `sample_rate`, `channels`, `bits_per_sample`, `sample_format` | forme du signal ; DSD : fréquence en bits (2 822 400 en DSD64), sans profondeur |
| `format`, `codec`, `audio_format`, `mime_type` | conteneur et codec ; libellé court (`FLAC`, `MP3`, `ALAC`, `DSF`, `SACD`) ; type MIME |
| `file_size`, `modified` | pour le prochain `skip_unchanged` |
| `replay_gain` | gains et crêtes, piste et album |
| `cover` | pochette avant (sinon la première), repérée sans être lue ; `load_cover()` en donne les octets |
| `extra_tags` | tous les autres champs, par nom (`COMPOSER`, `MUSICBRAINZ_ALBUMID`, noms natifs) |
| `tags` | les tags complets, sans les images |

**Images SACD.** Une image SACD donne une fiche par piste de la zone stéréo. La zone multicanal n'est retenue que si le disque n'a pas de stéréo ; `sacd_areas(SacdAreas::Both)` prend les deux zones, et chaque morceau apparaît alors deux fois.

**Débit.** Sur le corpus de test (200 fichiers de 24 formats), le scan prend 22 ms quand les fichiers sont déjà en cache. Seules les zones de tags et d'en-têtes sont lues, par fenêtres de 64 Kio : un partage réseau reste rapide.

## Streaming HTTP : `open_stream`

```rust
let options = StreamOptions { max_sample_rate: Some(192_000), ..StreamOptions::default() };
let mut stream = open_stream(&track, &options)?;   // AudioStream : Read + Send
stream.mime_type();       // Content-Type
stream.content_length();  // Some(taille) pour un fichier servi tel quel, None si transcodé
stream.seek_bytes(début)?; // requête Range, fichier servi tel quel seulement
```

En mode `StreamFormat::Auto` (défaut), le fichier est envoyé **tel quel** quand un navigateur sait le lire : FLAC et WAVE jusqu'à 24 bits, MP3, AAC en MP4, Vorbis et Opus en Ogg. Tout le reste est **transcodé en FLAC** au fil de l'eau : DSD, SACD, APE, WavPack, ALAC, WMA, DTS, FLAC 32 bits…

**Limites.** `max_sample_rate` et `max_bits` imposent le transcodage au-delà des valeurs données. Le rééchantillonnage vise la plus haute fréquence de la même famille : 176,4 kHz donne 88,2 kHz sous une limite de 96 kHz.

**Reprise en cours de piste.** `start_seconds` fait partir le flux transcodé de cette position ; la durée annoncée dans l'en-tête FLAC est alors celle qui reste. C'est ce qu'il faut pour le saut temporel DLNA d'un flux converti (taille inconnue, pas de saut à l'octet) : annoncer `DLNA.ORG_OP=10`, lire l'en-tête de requête `TimeSeekRange.dlna.org: npt=<début>-`, ouvrir le flux avec `start_seconds = début` et répondre `TimeSeekRange.dlna.org: npt=<début>-<fin>/<durée>`.

**Formes imposées.** `Original` envoie le fichier sans le regarder ; il est refusé pour une piste de SACD ou une plage de feuille CUE. `Flac` et `Wav` transcodent toujours.

**Ce que le client sait lire : `open_stream_for`.** `open_stream` suit la règle d'un navigateur. Une application ou un lecteur réseau qui annonce ses formats passe par `open_stream_for(track, &options, &ClientFormats)` : en `Auto`, le fichier part tel quel s'il le lit, sinon transcodé dans le meilleur format qu'il accepte, FLAC, puis WAVE, puis AAC. Aucun format commun : erreur `ErrorKind::Unsupported`.

```rust
let app = ClientFormats::parse("flac, alac, dsd");         // noms courts
let renderer = ClientFormats::from_words(["audio/x-flac", "audio/mpeg"]); // types MIME (UPnP)
let stream = open_stream_for(&track, &StreamOptions::default(), &app)?;  // un DSF part tel quel
```

Noms reconnus : `flac`, `wav`, `aiff`, `mp3`, `aac` (`m4a`), `alac`, `vorbis` (`ogg`), `opus`, `dsd` (`dsf`, `dff`), `wavpack`, `ape`, `wma`, et leurs types MIME. `audio/L16` (PCM brut) n'est pas du WAVE. `*` ou `audio/*` : tout.

**Multicanal.** Sans limite annoncée, le multicanal passe tel quel ou transcodé avec tous ses canaux (seul l'AAC est toujours réduit en stéréo). C'est le cas d'un navigateur (`ClientFormats::browser()`) : il lit le FLAC 5.1 et le réduit lui-même pour des haut-parleurs stéréo. Un client qui n'accepte que la stéréo le dit : `stereo`, `mono` ou `channels=N` dans la liste d'une application, paramètre `channels=N` d'un type MIME UPnP (`audio/L16;rate=44100;channels=2`, la limite la plus large l'emporte), ou `with_max_channels(Some(2))`. Un fichier qui a plus de canaux n'est alors **jamais servi tel quel** en `Auto` : il est transcodé et réduit en stéréo selon ITU-R BS.775 (LFE écarté, centre et ambiances à −3 dB, normalisé sans écrêtage ; 6.1 et 7.1 compris), ou en mono pour une limite d'un canal. La limite vaut aussi pour `Flac`, `Wav` et `Aac` imposés ; `Original` envoie toujours le fichier tel quel. Un DSD multicanal (zone multicanal d'un SACD) est converti en PCM avant la réduction. La réduction existe aussi en décodeur : `dsp::DownmixedDecoder`.

```rust
// Lecteur réseau dont on ne sait rien des canaux : un flux converti reste en stéréo.
let renderer = ClientFormats::any().with_max_channels(Some(2));
let options = StreamOptions { format: StreamFormat::Flac, ..StreamOptions::default() };
let stream = open_stream_for(&track, &options, &renderer)?;   // 5.1 → FLAC stéréo
```

**Égaliseur.** `equalizer: Some(réglages)` égalise le flux (voir plus bas) ; des réglages actifs imposent le transcodage en `Auto`. Ici, un DSD est converti en PCM avant d'être égalisé, puisqu'il est de toute façon transcodé.

**Contenu du transcodage.** Un DSD64 sort en FLAC 88,2 kHz 24 bits, un DSD128 ou plus en 176,4 kHz. Sans changement de fréquence ni de profondeur, les échantillons entiers passent intacts : le transcodage est bit-perfect.

Avec axum, la lecture (bloquante) se fait dans un thread de `spawn_blocking` qui pousse des morceaux vers le corps de la réponse :

```rust
use axum::{body::Body, http::header, response::Response};
use karbon_audio::prelude::*;
use std::io::Read;
use tokio_stream::wrappers::ReceiverStream;

async fn stream_track(track: TrackRef) -> Result<Response, AppError> {
    let options = StreamOptions::default();
    let mut stream = tokio::task::spawn_blocking(move || open_stream(track, &options)).await??;
    let mut response = Response::builder().header(header::CONTENT_TYPE, stream.mime_type());
    if let Some(length) = stream.content_length() {
        response = response.header(header::CONTENT_LENGTH, length).header(header::ACCEPT_RANGES, "bytes");
    }
    let (sender, receiver) = tokio::sync::mpsc::channel::<std::io::Result<Vec<u8>>>(8);
    tokio::task::spawn_blocking(move || {
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let chunk = match stream.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => Ok(buffer[..count].to_vec()),
                Err(error) => Err(error),
            };
            let failed = chunk.is_err();
            // Client parti : l'envoi échoue, le transcodage s'arrête.
            if sender.blocking_send(chunk).is_err() || failed {
                break;
            }
        }
    });
    Ok(response.body(Body::from_stream(ReceiverStream::new(receiver)))?)
}
```

Pour une requête `Range` sur un fichier servi tel quel, il suffit d'appeler `stream.seek_bytes(début)` puis de lire `(&mut stream).take(longueur)`.

## Lecteur local : `AudioPlayer`

```rust
let player = AudioPlayer::with_options(PlayerOptions {
    output: OutputOptions { exclusive: true, strict_exclusive: true, ..OutputOptions::default() },
    crossfade: None,                                   // Some(CrossfadeSettings::default()) : 5 s
    ..PlayerOptions::default()
})?;
let ids = player.play_all(&album_tracks, 0)?;          // Vec<QueueItemId>
player.enqueue(&other_track)?;
player.set_repeat(RepeatMode::All)?;
```

**Sortie.** `OutputOptions::device_id` accepte l'identifiant donné par `list_output_devices()`, le nom exact (sans casse), le numéro dans la liste, un morceau de nom qui ne désigne qu'une sortie, ou un nom enregistré sous la forme « Nom (Fabricant) » (celle de CPAL). Une sortie introuvable (débranchée, renommée) n'arrête pas la lecture : la sortie par défaut prend le relais, et `HardwareFormat::note` le signale (« sortie « … » introuvable, sortie par défaut »). `find_output_device` fait la même recherche sur une liste, pour l'interface.

**Sortie perdue.** Une sortie qui cesse de répondre en pleine lecture (DAC débranché, casque éteint) est refermée, l'événement `OutputLost` est émis, et la lecture reprend là où on l'entendait : sur la même sortie si elle est revenue, sinon sur celle par défaut. En pause, la reprise attend `resume()`. Après trois pannes en 30 s, l'erreur remonte (`Error`) et la lecture s'arrête.

**Raison d'un repli.** Quand la sortie demandée n'est pas obtenue, `status().chain.fallback` en donne la raison sous forme de code (`OutputFallback`, `#[non_exhaustive]`, sérialisé en `snake_case`), pour l'afficher dans la langue de l'interface. `HardwareFormat::note` le dit en clair pour un journal.

| Valeur | Cas |
| --- | --- |
| `DeviceMissing` | sortie désignée introuvable : sortie par défaut |
| `DeviceBusy` | une autre application tient la sortie en exclusif : partagé, ou DSD converti en PCM |
| `FormatRefused` | format refusé en exclusif : partagé, ou rééchantillonné par le lecteur |
| `NoDirectAccess` | Linux : pas d'accès `hw:` pour cette sortie |
| `DopRefused` | ni DSD natif ni DoP : DSD converti en PCM |
| `Unavailable` | autre échec de l'exclusif |

La raison donnée par la sortie ouverte l'emporte sur celle de la conversion qu'elle a imposée : un DSD converti parce que le DAC est occupé donne `DeviceBusy`, pas `DopRefused`. Une piste jouée telle qu'elle a été demandée a `fallback: None`.

**Canaux.** Une carte qui refuse le mono le reçoit sur ses deux premières voies ; une sortie HDMI qui n'ouvre en exclusif que 6 ou 8 canaux reçoit la stéréo sur ses deux premières voies, les autres en silence. Les échantillons restent intacts (bit-perfect), et `status().chain.expanded_to` donne le nombre de canaux ouverts. Ces formats plus larges ne sont essayés que si la carte refuse le format d'origine.

**Mode partagé.** En partagé (mélangeur du système, en flottant), la sortie reste ouverte d'une piste à l'autre : un changement de profondeur ne la rouvre pas, et une piste à une autre fréquence est rééchantillonnée vers celle de la sortie ouverte, sans coupure. En exclusif, chaque format natif rouvre la carte, pour rester bit-perfect.

**Capacités d'une sortie.** `device_capabilities(device_id)` interroge une sortie sans la garder ouverte : fréquences et profondeurs acceptées en exclusif, flottant, fréquences DoP (DSD64 à DSD256) et format du mélangeur partagé ; sous macOS, aussi les tailles de tampon que le pilote accepte (`buffer_frames`). Sous Linux, seuls les périphériques `hw:` sont interrogés ; les autres rendent des capacités vides. Une carte USB tenue par le serveur son est lue dans `/proc/asound/cardN/stream0` au lieu d'une erreur. Une sortie du serveur son (`sink:…`) donne les capacités de sa carte et le format de son mélangeur. `karbon-audio --list-devices` les affiche.

**Fiche d'une sortie.** `list_output_details()` rend une `OutputDeviceDetails` (`#[non_exhaustive]`) par sortie :

| Champ | Contenu |
|---|---|
| `id`, `name`, `is_default` | Comme `OutputDevice` (`device()` la redonne). |
| `manufacturer` | Fabricant : macOS, et serveur son sous Linux. |
| `adapter` | Matériel derrière la sortie : interface Windows, carte ALSA. |
| `bus` | `DeviceBus` : `Internal`, `Usb`, `Hdmi`, `DisplayPort`, `Bluetooth`, `Thunderbolt`, `FireWire`, `Network`, `Virtual` (sérialisé en `snake_case`). |
| `max_channels` | Canaux de la sortie. |
| `direct_id` | Ce qui s'ouvre en exclusif ou en DoP. Windows et macOS : l'identifiant lui-même. Linux : la carte `hw:` derrière une sortie du serveur son. `None` : pas d'accès direct (Bluetooth). |

Sous Windows et macOS, la liste suit `list_output_devices()`. Sous Linux, elle donne d'abord les sorties du serveur son (PulseAudio, ou PipeWire par pipewire-pulse), avec des identifiants `sink:<nom>` et le sink par défaut marqué, puis les cartes `hw:` ; `default` n'y figure que sans serveur son. `list_output_devices()` ne change pas : un identifiant `sink:…` s'ouvre quand même, et une sortie du serveur son ouverte en exclusif ou en DSD passe par sa carte `hw:` (repli partagé vers le sink si la carte est occupée). Un sink débranché pendant la lecture est signalé (`OutputLost`) au lieu d'être remplacé en silence ; introuvable à l'ouverture, il laisse place à la sortie par défaut (`DeviceMissing`).

**Erreurs de lecture.** Une erreur de lecture passagère (partage réseau qui décroche) rouvre le fichier jusqu'à trois fois, après 0,5, 1 puis 2 s, et reprend à l'échantillon où la lecture s'était arrêtée, sans nouvel événement `TrackStarted`. Un fichier corrompu, un flux en direct ou une piste déjà chargée en mémoire ne sont pas réessayés. Au-delà, l'erreur remonte et la piste suivante est jouée.

**ReplayGain.** `replay_gain.mode` choisit le gain de la piste, de l'album, ou `Smart` : l'album quand la piste précédente vient du même album, choix gardé après un déplacement. Un gain absent est remplacé par l'autre (album ↔ piste). Un fichier sans aucun gain reçoit `fallback_db` seul, sans préampli. Tout gain est borné entre −40 et +12 dB ; les valeurs écrites avec une virgule (« -6,5 dB ») sont lues, et une crête nulle ou négative est ignorée.

**Déplacement.** `seek` se fait dans la piste déjà ouverte, sans relire le fichier, y compris dans la piste entendue quand le décodage est déjà passé à la suivante. Un MP3 se déplace à l'échantillon près autour de ce qui a déjà été lu ; loin au-delà (plus de 50 s environ), il saute à la position estimée par la table Xing ou le débit, comme le déplacement approximatif de Symphonia. La position annoncée est alors estimée : à quelques dixièmes de seconde près avec une table Xing ou un débit constant, moins précise pour un débit variable sans table.

**Poignée partagée.** `AudioPlayer` est `Clone + Send + Sync` : chaque clone pilote le même lecteur. On le range dans l'état partagé du serveur (`State<AudioPlayer>`) sans `Mutex`. Les threads s'arrêtent quand le dernier clone disparaît.

**File d'attente.** Chaque entrée reçoit un `QueueItemId` stable, rendu aussitôt :

- édition : `enqueue`, `enqueue_all`, `enqueue_next`, `remove`, `move_item`, `clear_queue` ;
- navigation : `jump(id)`, `next`, `previous` (début de la piste en cours après 3 s) ;
- répétition : `set_repeat` (`Off`, `One`, `All`), et boucle A-B d'une entrée avec `set_loop` (voir plus bas) ;
- lecture de l'état : `queue()` donne un `QueueSnapshot` avec les entrées, celle qu'on entend et le mode de répétition.

Modifier la file pendant la lecture ne coupe pas la piste entendue. Les pistes décodées d'avance qui n'ont plus leur place sont jetées, puis la suite est recalculée.

**État.** `status()` renvoie un `PlayerStatus` :

- état, entrée et chemin en cours ;
- position et durée en secondes (durée estimée quand le fichier ne l'annonce pas : MP3 sans en-tête Xing) ;
- format joué (`source`) et format matériel (`hardware`, avec sa note : repli, conversion) ;
- `chain` : ce que le lecteur fait du son, pour un écran « chaîne audio » — codec, format décodé, DSD converti en PCM, réduction stéréo, fréquence d'origine si rééchantillonné, gain ReplayGain appliqué, et `fallback`, la raison d'un repli (voir plus bas) ;
- `loop_range` : boucle A-B de la piste entendue ;
- `stream_tags` : tags portés par le flux entendu (radio Ogg chaînée), `None` pour un fichier ;
- secondes en tampon, volume et dernière erreur.

La position suit l'horloge de la carte, latence comprise.

**Événements.** `subscribe()` ouvre un abonnement indépendant, autant qu'on veut : interface, journal, WebSocket… Les événements possibles sont `TrackStarted` (avec le format matériel et l'indicateur `gapless`), `TrackEnded`, `QueueFinished`, `Error`, `OutputLost`, `TagsChanged` (radio Ogg chaînée, voir plus bas), `Looped` (retour au début d'une boucle A-B) et `BufferUnderrun` (silence dû à une lecture trop lente, voir DoP). `PlayerEvent`, `PlayerStatus` et `PlaybackChain` sont `#[non_exhaustive]` : un `match` garde un cas `_`, et de nouveaux champs ou événements pourront s'ajouter sans casser l'intégration. Les événements se lisent de trois façons :

```rust
let mut events = player.subscribe();
events.try_next();                              // sans attendre
events.next_timeout(Duration::from_secs(1));    // en bloquant au plus 1 s
while let Some(event) = events.next().await {   // dans une tâche asynchrone (tokio ou autre)
    socket.send(serde_json::to_string(&event)?).await?;
}
```

Un abonné qui ne lit plus garde au plus 1 024 événements ; au-delà, les plus anciens sont oubliés. Supprimer l'abonnement le retire.

### Profils de qualité

Un seul choix règle le compromis entre qualité et robustesse, pour une machine modeste (machine virtuelle, petit serveur ARM) :

```rust
let profile = QualityProfile::detect();                 // ou "low".parse()?
let player = AudioPlayer::with_options(PlayerOptions {
    output: OutputOptions { exclusive: true, ..OutputOptions::default() },
    ..PlayerOptions::for_profile(profile)
})?;
```

| Profil | Rééchantillonnage | Décodé d'avance | Préchargement | Tampon de la carte |
| --- | --- | --- | --- | --- |
| `High` | `VeryHigh` (≈ 150 dB) | 10 s | 512 Mio | celui du système |
| `Medium` (défaut) | `High` (≈ 135 dB) | 10 s | 512 Mio | celui du système |
| `Low` | `Fast` (≈ 100 dB) | 15 s | 256 Mio | 100 ms |
| `Minimal` | `Fast` | 20 s | 256 Mio | 200 ms |

- **Rééchantillonnage.** Il ne sert que si la carte refuse la fréquence, ou pour convertir le DSD en PCM : un fichier lu à sa fréquence reste bit-perfect quel que soit le profil.
- **Tampon de la carte.** Plus long, il résiste mieux aux à-coups du système, mais pause et volume s'entendent d'autant plus tard.
- **Détection.** `QualityProfile::detect()` choisit `Minimal` pour une machine virtuelle de moins de 4 cœurs, `Medium` pour une machine virtuelle ou un processeur de moins de 4 cœurs, `High` sinon. La virtualisation n'est reconnue que sous Linux (drapeau `hypervisor` du processeur) : sous Windows, cet indice apparaît aussi sur une machine réelle quand Hyper-V est actif.
- `profile.apply(&mut options)` applique un profil à des options existantes ; `name()` et `FromStr` donnent un identifiant stable (`high`, `medium`, `low`, `minimal`).

### Enchaînements sans blanc ni claquement

**Sans blanc.** Deux pistes de même format s'enchaînent dans le même flux, sans rouvrir la carte ni insérer de silence. C'est le cas d'un album en DSD, en DoP comme en natif.

**DoP.** Le flux DoP n'est jamais interrompu : la suite des marqueurs `0x05`/`0xFA` reste continue entre deux pistes, pendant une pause, pendant un saut ou un déplacement, et quand la lecture prend du retard.

- Une amorce de silence DSD (`dop_preroll_ms`, 100 ms) précède le premier morceau, le temps que le DAC verrouille le mode DSD sans laisser passer de bruit.
- La pause envoie du silence DSD (`0x69`) au lieu d'arrêter le flux. Le DAC ne bascule donc pas en PCM, ce qui évite le « pop » à la reprise.
- Tampon vide (disque en veille, iCloud qui télécharge, piste suivante longue à ouvrir) : la carte reçoit du silence DSD au lieu de rien. Sans lui, WASAPI rejouerait sa dernière période ou des zéros PCM, et ALSA s'arrêterait : le DAC décrocherait du DSD. La musique reprend là où elle s'était arrêtée.
- Un saut ou un déplacement joue du silence jusqu'à ce que la carte l'entende, puis continue le même flux pendant l'ouverture du fichier, sans le vider : pas de nouvelle amorce, pas de décrochage.
- Réserve plus longue en DSD : `dsd_buffer_seconds` (20 s) au lieu de `buffer_seconds`. Le DSD garde ses octets bruts : 14 Mo en DSD64, 28 Mo en DSD128, 56 Mo en DSD256, 113 Mo en DSD512.
- Ce silence n'est pas compté dans la position.

**Retard de lecture.** Quand le tampon s'est vidé en pleine lecture et que le silence s'est entendu au moins 300 ms, `PlayerEvent::BufferUnderrun { item, path, position_seconds, silence_seconds }` est émis au retour de la musique : de quoi l'écrire dans un journal (« 2,4 s de silence à 3:12 : le fichier n'arrive pas assez vite »). Il vaut pour tous les formats ; une pause, un déplacement, un départ ou un arrêt n'en émettent pas. La fin d'une piste part toujours avant l'ouverture de la suivante : une suivante lente fait un silence entre les deux, jamais avant la fin du morceau.

**PCM.** Pause, déplacement et arrêt se font par un micro-fondu de 5 ms (sortie, puis entrée à la reprise) ; un changement de volume suit une rampe de 10 ms. `anti_pop: false` désactive ces protections.

**Pause prolongée.** Par défaut, la sortie reste ouverte pendant toute la pause : la reprise est instantanée, mais la carte n'est pas rendue (en exclusif, aucune autre application ne peut s'en servir ; le DAC ne se met pas en veille). Avec `release_after_pause: Some(Duration::from_secs(15))`, une pause plus longue que ce délai rend la sortie. La position entendue est gardée, comme un déplacement pendant la pause ; la reprise rouvre la sortie (quelques centaines de millisecondes, jusqu'à 1,6 s sur certains DAC USB) et repart de là, avec le fondu d'entrée. Un flux en direct repart du direct.

**DSD en PCM.** Un DAC qui ne connaît pas le DoP accepte quand même le flux, qui n'est pour lui que du PCM 24 bits, et le joue comme un souffle à plein niveau : le DoP ne se détecte pas. Avec `dsd_output: DsdOutput::Pcm`, le DSD est toujours converti en PCM (176,4 kHz, 192 kHz pour la famille 48 kHz), sans essai de DoP ; la sortie suit alors `exclusive` (partagée, le son des autres applications n'est pas coupé). La chaîne le dit par `dsd_to_pcm` (et `dsd_filter_taps`, la longueur du passe-bas), sans `fallback` : c'est une conversion demandée, pas un repli. Par défaut (`Native`), le DSD part en natif ou en DoP, en exclusif même si la sortie est réglée en partagé.

**DSD multicanal sur un DAC stéréo.** La zone multicanal d'un SACD (ou un DSF 5.1) sur un DAC qui refuse plus de deux canaux suit `multichannel_dsd` :

- `MultichannelDsd::Pcm` (par défaut) : converti en PCM 176,4 kHz (192 kHz pour la famille 48 kHz), puis réduit en stéréo selon ITU-R BS.775.
- `MultichannelDsd::StereoDsd` : réduit en stéréo de la même façon, puis recodé en DSD au même débit par un modulateur sigma-delta d'ordre 5. Le DAC reste en DSD (DoP ou natif) ; une zone stéréo qui suit s'enchaîne sans rouvrir la carte. Ce n'est plus le flux d'origine : la chaîne le dit (`dsd_remodulated` et `downmixed`), la pastille bit-perfect aussi. Si le DAC refuse aussi le DSD stéréo, la piste passe en PCM réduit depuis la source, comme avec `Pcm`. Le recodage tient 12 fois le temps réel en DSD64 et 4 fois en DSD256, sur un seul cœur. Il existe aussi en décodeur : `transcoder::DsdStereoRemodulator`.

**Après l'arrêt.** `stop()` et la fin de la file gardent la sortie ouverte le temps de `keep_output_after_stop` : 5 s en exclusif (DoP et DSD natif compris), 30 s en partagé. Une lecture relancée dans ce délai repart aussitôt sur la même sortie, sans la rouvrir (1,5 à 2,5 s sur un DAC USB). En DoP, la carte reçoit du silence DSD pendant le délai : le DAC reste en DSD et la reprise se fait sans amorce. Les événements `TrackEnded` et `QueueFinished` partent quand la fin est entendue. À l'échéance, la sortie est rendue au système ; un autre format à jouer la ferme et la rouvre comme d'habitude. `KeepOutput::NEVER` ferme dès l'arrêt, comme avant. `release_output()` rend la sortie tout de suite (sortie gardée, ou ouverte pendant une pause) : avant de changer de réglage de sortie, ou quand une autre application doit prendre la carte. La fermeture du lecteur la rend aussi.

**Fondu enchaîné.** Il est désactivé par défaut. Avec `crossfade: Some(CrossfadeSettings { duration_ms: 5000, skip_same_album: true })`, les deux pistes sont mélangées à puissance constante (cos/sin) pendant `duration_ms`.

- Le fondu n'est jamais appliqué entre deux pistes du même album, pour garder les enchaînements voulus (live, opéra, album concept). `skip_same_album: false` l'applique partout.
- Il porte sur le PCM seulement : le DSD reste bit-perfect et s'enchaîne sans fondu.
- Quand il est actif, le traitement passe en flottant à une fréquence commune, et la lecture n'est plus bit-perfect.
- `set_crossfade` le change en cours de lecture.

### Égaliseur paramétrique

```rust
use karbon_audio::prelude::*;

// Bandes au choix, préampli automatique (jamais d'écrêtage dû à l'égaliseur).
let settings = EqualizerSettings::new(vec![
    EqBand::low_shelf(105.0, 4.0, 0.7),
    EqBand::peak(2_900.0, -3.0, 1.9),
    EqBand::peak(6_000.0, 2.0, 3.0).on_channels(&[1]),   // canal droit seul
]);
player.set_equalizer(Some(settings.clone()))?;            // entendu aussitôt
player.set_equalizer(Some(EqualizerSettings::preset(EqPreset::Rock)))?;
player.set_equalizer(None)?;                              // retour au bit-perfect

// Correction de casque AutoEQ ou réglage Equalizer APO.
let import = parse_equalizer_apo(&std::fs::read_to_string("ParametricEQ.txt")?);
for (line, text, reason) in &import.ignored { /* à signaler à l'utilisateur */ }
player.set_equalizer(Some(import.settings))?;

// Courbe à tracer dans l'interface.
let curve = Equalizer::new(&settings, 48_000, 2);
let points: Vec<f64> = frequencies.iter().map(|&f| curve.response_db(f, 0)).collect();
```

- **Où il agit.** Dans le thread de sortie, avant le volume : un réglage s'entend tout de suite malgré les 10 s de tampon, et s'applique aussi au mélange d'un fondu enchaîné.
- **Sans clic.** Un nouveau réglage fait jouer l'ancienne et la nouvelle chaîne ensemble pendant 20 ms, en fondu de l'une vers l'autre : un curseur déplacé en continu reste propre.
- **Filtres.** Biquads du « Audio EQ Cookbook » (R. Bristow-Johnson) calculés en double précision, stables même à 384 kHz : `Peak`, `LowShelf`, `HighShelf`, `LowPass`, `HighPass`, `BandPass`, `Notch`, `AllPass`, et `Gain` (gain plat, pour un canal seul). Chaque bande a une fréquence, un gain en dB, un Q, des canaux visés (vide : tous) et un interrupteur `enabled`.
- **Préampli automatique** (`auto_preamp`, actif par défaut) : le maximum de la courbe, tous canaux, est mesuré, et ce qui dépasse 0 dB (préampli manuel compris) est retiré, du même gain sur tous les canaux pour garder la balance. Un fichier AutoEQ arrive avec son propre préampli : l'import désactive l'automatique.
- **Préréglages.** `EqualizerSettings::graphic([f32; 10])` construit un égaliseur graphique 10 bandes (31 Hz à 16 kHz, une octave chacune) ; `EqPreset` en donne treize (`flat`, `bass_boost`, `rock`, `vocal`, `loudness`…), avec un identifiant stable (`name()`, `FromStr`).
- **Equalizer APO / AutoEQ.** `parse_equalizer_apo` lit `Preamp`, `Channel` et les filtres `PK`, `LSC`/`HSC` (avec Q ou pente), `LP`, `HP`, `BP`, `NO`, `AP`, en Q ou en largeur `BW Oct`. Les lignes non prises en charge (IIR, `LS 6dB`, `Delay`, `Convolution`…) sont rendues à part avec leur numéro. `to_equalizer_apo` écrit le format inverse.
- **Bit-perfect.** Des réglages neutres (aucune bande active, tous les gains à 0) ne touchent pas au signal. Le DSD n'est jamais égalisé : DoP et DSD natif restent intacts, et `status().equalizer_active` vaut alors `false`.
- **État.** `status().equalizer` rend les réglages en cours, `status().equalizer_active` dit s'ils agissent sur ce qu'on entend. Les réglages sont vérifiés à l'envoi (fréquences et Q positifs, gains de ±40 dB au plus) ; un réglage invalide renvoie `InvalidInput`.

### Boucle A-B

```rust
let item = player.play(&track)?;
player.set_loop(item, Some(LoopRange::new(12.480, Some(95.250))))?;   // de A à B, sans fin
player.set_loop(item, Some(LoopRange::new(12.480, None)))?;           // introduction, puis de A à la fin
player.set_loop(item, None)?;                                         // la lecture continue après B
```

- **Exacte.** Les bornes sont des secondes depuis le début de la piste (celui de la plage pour une piste CUE), ramenées à la trame la plus proche : la trame qui suit B − 1 est A. Ni blanc, ni fondu, ni répétition. Le raccord se fait sous le rééchantillonneur, la conversion DSD et l'étirement, qui ne le voient pas ; en DoP et en DSD natif, il tombe sur 16 bits et les marqueurs continuent.
- **Prioritaire.** Une boucle passe avant la piste suivante, le mode de répétition et le fondu enchaîné. Elle appartient à l'entrée de la file (`QueueItemId`) : elle vaut dès que l'entrée est jouée et disparaît avec elle. `set_loop` rend `false` si l'entrée n'est pas dans la file, et `InvalidInput` pour des bornes impossibles (moins de 0,1 s entre les deux).
- **À tout moment.** Posée, déplacée ou retirée pendant la lecture, elle vaut aussitôt : le son déjà décodé au-delà est redécodé sans que rien ne s'entende. Une fin posée là où l'on vient de passer (une seconde au plus : le bouton « B = maintenant ») fait revenir à A tout de suite.
- **Après B.** Un déplacement au-delà de B joue la piste jusqu'à sa fin, puis reprend à A.
- **État.** `status().loop_range` donne la boucle de la piste entendue. La position revient à A quand le retour s'entend, latence de la carte ou de l'appareil comprise, avec `PlayerEvent::Looped { item, path, position_seconds }`, émis aussi quand la pose fait revenir à A tout de suite. Ni `TrackEnded`, ni `TrackStarted`.
- **Limites.** Sans effet sur un flux en direct. Les blocs d'un fichier Matroska ou WebM sont datés à la milliseconde : le retour y tombe à quelques millisecondes près. Dans un MP3, une position lue après un déplacement lointain est estimée (voir Déplacement) : une boucle posée d'oreille à ce moment-là peut tomber à côté de quelques dixièmes de seconde ; une fois la boucle en place, les déplacements sont exacts.

### Vitesse de lecture

```rust
player.set_speed(1.5)?;      // de 0,5 à 3, sans changer la hauteur
player.set_speed(1.0)?;      // retour au signal intact
```

- **Étirement WSOLA.** Des fenêtres de son de 42 ms qui se chevauchent, recollées plus serrées ou plus espacées, chacune calée sur la précédente : pensé pour la voix (podcasts, livres audio), propre aussi sur la musique aux vitesses modérées.
- **Où il agit.** Dans le thread de sortie, après l'égaliseur : un changement s'entend tout de suite. Passer d'une vitesse étirée à une autre est continu ; basculer avec ou sans étirement se fait sous un micro-fondu (`anti_pop`).
- **Position.** `status().position_seconds` suit la piste : à 2×, elle avance deux fois plus vite que l'horloge. Un changement de vitesse n'émet ni `TrackEnded` ni `TrackStarted`.
- **Bit-perfect.** À 1,0, rien n'est traité. Le DSD n'est jamais étiré. `status().speed` rend la vitesse en cours ; `PlayerOptions::speed` donne celle du départ.

### Radio et fichiers en cours d'arrivée

Une application qui lit des flux (webradio, morceau d'un serveur encore en téléchargement) les fournit au lecteur par un `SourceProvider` : pour un chemin donné, il rend la source à lire, ou `None` pour un fichier ordinaire.

```rust
let sources: SourceProvider = Arc::new(|path: &Path| {
    let url = path.to_str()?.strip_prefix("radio://")?;
    Some(open_radio(url).map(|(reader, mime)| StreamInput {
        reader,                                         // Read + Seek, bloquant jusqu'à l'arrivée des octets
        kind: StreamKind::Live,                         // ou Progressive { len: Some(taille) }
        format: InputFormat::from_mime(&mime),         // None : reconnu sur les premiers octets
    }))
});
let player = AudioPlayer::with_sources(PlayerOptions::default(), sources)?;
player.play(Path::new("radio://exemple.org/flux"))?;
```

- **Formats.** MP3, AAC en trames ADTS, Ogg (Vorbis, Opus, FLAC) et FLAC ; un fichier progressif d'un autre format (MP4, WAV…) passe par le choix habituel.
- **Lecture.** Petites lectures de 4 Kio, jamais la fin du fichier lue d'avance (tags de fin, index, durée d'un Ogg). Un flux MP3 ou ADTS pris en cours de route se cale sur la trame suivante ; il faut alors annoncer son format.
- **Direct.** `StreamKind::Live` : pas de durée, un déplacement est ignoré. La source doit permettre de revenir sur ce qu'elle vient de rendre (lecture des en-têtes) ; un saut en avant qu'elle refuse est fait en lisant.
- **Progressif.** `StreamKind::Progressive { len }` : la longueur annoncée tient lieu de taille du fichier, la durée et le déplacement fonctionnent comme sur un fichier. Sans longueur, un déplacement en Ogg ou en FLAC parcourt le fichier depuis le début au lieu d'attendre sa fin.
- **Ogg chaîné.** Une radio Ogg qui ouvre un nouveau flux à chaque morceau (Icecast) est lue d'un maillon à l'autre, tant que la fréquence et les canaux ne changent pas ; un changement de format termine le flux. Un fichier Ogg chaîné s'arrête au premier maillon, comme avec Symphonia.
- **Morceau en cours.** Sur une radio Ogg en direct, les commentaires Vorbis, Opus ou FLAC de chaque maillon (titre, artiste…) sont annoncés par `PlayerEvent::TagsChanged { item, path, tags }` au moment où le morceau s'entend, latence de la carte comprise, et gardés dans `status().stream_tags`. Le premier morceau est annoncé aussi. Hors du lecteur, `AudioDecoder::take_stream_tags` les rend avec le premier bloc qu'ils concernent.
- **Tags.** Ceux d'un fichier progressif sont lus dans ses 256 premiers Kio (ReplayGain compris), qui sont ensuite relus de la mémoire. Ceux d'un flux en direct ne sont pas lus : l'application les connaît par ailleurs.

### Sortie fournie par l'application

`AudioPlayer::with_output(options, opener, sources)` remplace l'ouverture de la carte son. `opener` est appelé pour chaque format de piste et rend un `Box<dyn AudioOutput>` :

- une sortie à soi (diffusion réseau, enregistrement) qui reçoit les blocs comme une carte ;
- ou une enveloppe de `system_opener()` : réserver le périphérique avant de l'ouvrir, écarter un format.

Une enveloppe transmet `AudioOutput::fallback()` de la sortie enveloppée, pour que la raison d'un repli reste visible. Une sortie à soi renvoie `None` par défaut.

Un refus `ErrorKind::Unsupported` est rattrapé par le lecteur : le DSD est converti en PCM, le multicanal réduit en stéréo (ou recodé en DSD stéréo, voir plus bas), et une fréquence refusée fait essayer les autres (la plus proche de la même famille d'abord), puis rééchantillonner. Une sortie qui n'accepte que le 44,1 kHz stéréo refuse donc simplement le reste. Seul le mode exclusif strict se replie ensuite en partagé ; sinon l'erreur remonte.

Une sortie réseau qui garde plusieurs secondes de son d'avance le signale par `AudioOutput::deep_buffer()` : la pause vide alors l'appareil tout de suite, sans fondu ni attente, et la reprise repart de ce qui a été entendu.

### AirPlay

Fonctionnalité `airplay` (active par défaut) : AirPlay 1, celui des AirPort Express, enceintes et amplis AirPlay. Le son part en ALAC 16 bits 44,1 kHz ; le lecteur convertit le reste.

```rust
let devices = discover_airplay_devices(Duration::from_secs(2))?;   // Bonjour, toutes les interfaces
let target = AirplayTarget::new(devices[0].clone());
let player = AudioPlayer::with_output(PlayerOptions::default(), target.opener(), None)?;
player.play("album/01.flac")?;

// Infos affichées par l'appareil (si `device.display` les annonce).
target.set_now_playing(NowPlaying { title: "Titre".into(), artist: Some("Artiste".into()), duration_seconds: Some(215.0), ..NowPlaying::default() }, 0.0);
target.set_position(status.position_seconds);   // après un déplacement ou une reprise

target.close();   // changement de sortie : fin de session tout de suite
```

- **Découverte.** `discover_airplay_devices_on(attente, &[ip])` interroge des interfaces précises (plusieurs cartes réseau, VPN). Les appareils protégés par mot de passe, ou qui ne prennent pas l'ALAC sur UDP, sont écartés.
- **Session.** Les clones d'un `AirplayTarget` partagent la même session : elle reste ouverte d'une piste à l'autre (silence entre deux pistes) et se ferme seule après 30 s sans lecture.
- **Volume.** `target.volume()` et `target.set_volume(0.0..=1.0)` lisent et règlent le volume de l'appareil lui-même ; le son part intact. À l'ouverture, l'appareil garde le sien : rien ne se met à fond. `None` tant que rien n'a joué, ou si l'appareil ne le donne pas : reste `player.set_volume()`, le volume logiciel.
- **Latence.** Environ 2 s entre l'écriture et l'écoute : `played_frames` suit ce que l'appareil joue, la position du lecteur aussi.
- **Coupure.** Un appareil perdu fait échouer l'écriture (`ConnectionAborted`, avec son nom) dès la requête suivante (pause, affichage, ou maintien de connexion toutes les 10 s) : le lecteur s'arrête et émet `PlayerEvent::Error` avec ce message.
- **Cause.** `target.failure()` dit pourquoi l'appareil ne joue pas, de quoi afficher un message traduit : `Unreachable`, `Busy` (pris par un autre émetteur), `PasswordRequired`, `Refused` ou `Lost` (coupé pendant la lecture).
- **Bit-perfect.** Une source 16 bits stéréo à 44,1 kHz arrive telle quelle ; le reste est converti avec dither si le lecteur l'active.

#### AirPlay 2 (à l'essai, éteint par défaut)

Essayé sur une Apple TV (AppleTV14,1). Même son (ALAC 16 bits 44,1 kHz) et même sortie qu'AirPlay 1, pour les appareils qui n'acceptent plus que la nouvelle version, comme l'Apple TV.

```rust
let mut options = AirplayOptions { airplay2: true, sender_name: "Mon application".into(), ..AirplayOptions::default() };
let endpoints = discover_airplay_endpoints(Duration::from_secs(3), &[], &options)?;   // chaque appareil une seule fois
let target = AirplayTarget::with_options(&endpoints[0], &options);

// `target.failure()` vaut `PairingRequired` : l'appareil veut un code, une seule fois.
let pairing = AirplayPairing::start(device2)?;                 // le code s'affiche sur l'appareil
let credentials = pairing.finish(&code_saisi, "Mon application")?;
garder(credentials.export());                                  // comme un mot de passe
options.credentials = AirplayCredentials::import(&texte_garde);
```

- **Repli.** Un appareil présent dans les deux annonces passe en AirPlay 1 s'il refuse la session ou l'horloge AirPlay 2 ; `target.is_airplay2()` dit ce qui joue.
- **Horloge.** NTP seulement. `ClockRefused` : l'appareil n'accepte que PTP (Shairport Sync, Samsung, Sonos Era), ou le pare-feu bloque ses questions d'horloge (UDP entrant, port choisi à chaque session).
- **Diagnostic.** `target.airplay2_report()` donne l'étape atteinte et le déroulé, sans clé ni code. `cargo run --release --example airplay2_test` fait tout le parcours.
- **Absent.** Plusieurs pièces, flux « buffered », haute résolution, mot de passe.

## Récapitulatif des valeurs par défaut

| Réglage | Défaut |
| --- | --- |
| `buffer_seconds` | 10 s décodées d'avance |
| `dsd_buffer_seconds` | 20 s pendant une piste jouée en DSD (natif ou DoP) |
| `preload_bytes` | 512 Mio : la piste suivante est lue en mémoire si elle tient dedans |
| `load_network_files` | faux ; vrai : un fichier de partage réseau passe en mémoire pendant qu'il joue, puis est lâché (sous Windows, ses tags peuvent alors être réécrits) |
| `resampler_quality` | `High` (≈ 137 dB), seulement si la carte refuse la fréquence ; vaut aussi pour la conversion DSD → PCM |
| `replay_gain` | désactivé |
| `volume` | 1,0 (bit-perfect) |
| `crossfade` | désactivé ; 5 s, sauf même album, quand on l'active |
| `anti_pop` | activé |
| `dop_preroll_ms` | 100 ms |
| `equalizer` | désactivé ; préampli automatique quand on l'active |
| `speed` | 1,0 (aucun traitement) |
| `release_after_pause` | désactivé (sortie gardée pendant la pause) |
| `keep_output_after_stop` | 5 s en exclusif et DSD, 30 s en partagé |
| `multichannel_dsd` | `Pcm` : DSD multicanal converti en PCM puis réduit en stéréo |
| `dsd_output` | `Native` : DSD natif ou DoP, PCM seulement si la sortie le refuse |
