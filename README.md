# Karbon Audio

Pure Rust hi-fi audio engine: format probing, decoding, tag reading and writing, bit-perfect playback and streaming transcoding, with **zero codec dependencies**. Part of the Karbon ecosystem.

> Status: pre-release. The API is being stabilised before the first publication on crates.io.

## Formats

| Family | Decoded |
|---|---|
| Lossless | FLAC (native, raw, Ogg, MP4, CAF, Matroska), ALAC (MP4, CAF, Matroska), APE (Monkey's Audio), WavPack (lossless and hybrid, native and Matroska), TTA (native and Matroska), WMA Lossless, **Dolby TrueHD** and MLP (Matroska), WAV/RF64/Wave64/AIFF/AIFC/AU PCM, G.711 A-law/µ-law |
| Lossy | MP1/MP2/MP3, Musepack SV7/SV8, AAC-LC, HE-AAC v1/v2 (SBR, PS), raw ADTS/ADIF, Vorbis/Opus/AAC/AC-3/DTS/MP3 in Matroska/WebM, AAC/AC-3/MP3 in CAF, Vorbis, Opus (SILK, CELT, hybrid, FEC), Speex (narrowband to ultra-wideband, intensity stereo), AMR-NB and AMR-WB (.amr, .awb, 3GP), WMA v1/v2/Pro/Voice, IMA and Microsoft ADPCM in WAV (bit-exact with the Windows codecs) |
| Surround | AC-3, E-AC-3 (also SPDIF in WAV and MP4), DTS Core, XCh, XXCh, X96, XBR, **DTS-HD Master Audio (XLL, bit-exact)**, DTS:X core layers, DTS Express (LBR), DTS-CD hidden in WAV |
| DSD | DSF, DFF, **DST** (compressed DFF), **SACD ISO** (stereo and multichannel areas), WavPack DSD |

Every decoder is validated against Symphonia and/or FFmpeg (used as test references only, never linked): lossless formats are bit-identical, lossy formats are equivalent (SNR ≥ 90 dB, usually above 120 dB).

## Tags and metadata

| Tag format | Files |
|---|---|
| ID3v2.2/2.3/2.4, ID3v1, APEv2 | MP3, AAC, APE, WavPack, TTA, Musepack, DTS, AC-3; ID3v2 also in WAV, AIFF, DSF, DFF and in front of FLAC |
| Vorbis comments, FLAC pictures | FLAC, Ogg Vorbis, Opus, Speex, Ogg FLAC |
| iTunes `ilst` | M4A, M4B, MP4, 3GP |
| ASF attributes | WMA |
| RIFF `INFO`, AIFF text chunks, DFF `DIIN`, CAF `info` | WAV, RF64, AIFF, DFF, CAF |
| Matroska tags and attachments | MKA, MKV, WebM |
| Scarlet Book text | SACD ISO (album and per-track titles) |

Fields share one model (`TagKey`: title, artists, album, numbers, dates, MusicBrainz ids, ReplayGain…); anything else keeps its native name. Pictures are not loaded until asked for. Only metadata areas are read, in 64 KiB windows, which keeps scanning fast on network shares. Validated against ffprobe on a real library (thousands of files, all fields identical).

Writing covers the same formats (SACD images are read-only). It replaces the fields the model understands and copies back everything else untouched (ratings, private frames, chapters, binary atoms, unknown chunks). On an MP3, a trailing APEv2 block (mp3gain) keeps its own fields: only the items it already holds are updated, it never gets new fields or a cover, and a damaged block is left as is. Picture MIME types are cleaned up (`image/jpg` → `image/jpeg`) and guessed from the image bytes when missing. Tags are rewritten in place when they fit in the old space and its padding; otherwise the file is rewritten atomically (temporary file, then rename, retried for 600 ms when an indexer or antivirus holds the file, permissions kept) with 4 KiB of padding; read-only files are refused unless `write_read_only` is set, so the next edit is in place. Audio bytes are never re-encoded: decoded audio is checked identical before and after on copies of the same library.

## Playback and transcoding

- **Output:** WASAPI exclusive/shared (Windows), ALSA loaded at runtime (Linux, works in headless Docker), CoreAudio (macOS: exclusive through hog mode and a device IOProc, with the nominal rate set and verified and an integer physical format of at least 24 bits; shared through an AudioQueue). Bit-perfect when the device accepts the native format, automatic fallback otherwise. Exclusive mode tries every container (16-bit, 24-bit packed, 24-in-32, 32-bit, float) and, on Windows, the format descriptions USB DAC drivers actually accept (alternate or null channel mask, plain `WAVEFORMATEX`).
- **AirPlay:** AirPlay 1 (RAOP) output to AirPort Express, AirPlay speakers and receivers: Bonjour discovery, RTSP session, uncompressed ALAC 16-bit 44.1 kHz, AES-128 with the AirPort RSA key exchange, retransmission of lost packets, title, artwork and progress on the device, and the device's own volume read and set. Written from scratch with no crypto dependency. Pause empties the device at once and resumes from what was actually heard (about 2 s of network buffer); one session carries over from track to track.
- **DSD:** native DoP output (WASAPI and ALSA, carried in 24-bit packed, 24-in-32 or 32-bit; CoreAudio in exclusive mode, carried in exact 32-bit float to an integer physical format of at least 24 bits), or automatic DSD → PCM conversion when the DAC does not accept the DoP carrier rate (and always in macOS shared mode).
- **Player:** play, pause, resume, seek (inside the open track, never re-reading the file; far MP3 seeks jump through the Xing table or the bitrate), a queue with stable ids (SACD tracks and CUE sheet tracks included, DSD kept native), repeat modes, gapless transitions. DoP never drops out: an empty buffer (sleeping disk, iCloud download, slow next track), a skip or a seek feeds DSD silence instead of stopping the stream, with a 20 s reserve in DSD, and a stall heard for 300 ms or more is reported (`BufferUnderrun`). After a stop or the end of the queue the output stays open for a while (5 s exclusive or DSD, 30 s shared; DoP keeps receiving DSD silence), so playing again starts at once without reopening the DAC; `release_output()` hands it back immediately. An output lost mid-play (unplugged DAC) is reopened, or replaced by the default one, and playback resumes where it was heard (`OutputLost` event). A transient read error (NAS dropping out) reopens the file up to three times and resumes at the exact sample. Mono on a stereo-only card and stereo on an 8-channel HDMI output are padded bit-exact; a shared-mode output stays open across rates and depths. `device_capabilities` reports what a device accepts (exclusive rates and depths, DoP rates, mixer format); `list_output_details` adds maker, adapter, bus (USB, HDMI, Bluetooth…), channels and the device to open for direct access. On Linux it lists the PulseAudio or PipeWire sinks (libpulse loaded at run time), so a given sink such as a Bluetooth headset can be chosen. Multichannel DSD (SACD multichannel area) on a stereo DAC is either converted to PCM and folded down to stereo (default), or folded down and re-encoded to stereo DSD at the same rate by a 5th-order sigma-delta modulator (`multichannel_dsd: StereoDsd`), so the DAC stays in DSD. `dsd_output: Pcm` always converts DSD to PCM without trying DoP, for a DAC that would play DoP as noise. The status describes the processing chain (codec, decoded format, DSD → PCM, downmix, DSD re-encoding, resampling, ReplayGain). A saved output that is missing (unplugged, renamed) falls back to the default one, with a note in the hardware format; outputs are found by id, name, number, part of the name or a CPAL-style "Name (Maker)". A lock-free ring buffer (10 s by default) sits between a decoding thread and the output thread; the next queued track is opened ahead and read fully into memory (512 MiB budget), so a slow NAS never interrupts playback. Optional ReplayGain (track, album, smart; a missing gain falls back to the other one, every gain bounded to −40/+12 dB), instant software volume with ramp, and our own resampler (three qualities, up to ≈ 150 dB) when the card refuses a rate in exclusive mode. Quality profiles (`High`, `Medium`, `Low`, `Minimal`, or detected from the machine) set the resampler, buffers and preload in one choice for modest hardware. Neutral settings stay bit-perfect; otherwise TPDF dither.
- **No gaps, no pops:**
  - DoP never stops: a 100 ms DSD-silence preroll lets the DAC lock, pause sends DSD silence with continuous markers, and consecutive DSD tracks share one stream;
  - PCM pause, seek and stop use 5 ms micro-fades;
  - optional equal-power crossfade (5 s, skipped within an album, PCM only).
- **Parametric equalizer:** double-precision biquads (Audio EQ Cookbook) with peak, shelf, pass, notch and all-pass bands, per-channel bands, automatic anti-clipping preamp, 10-band graphic presets, and Equalizer APO / AutoEQ import and export. It is applied at the output, so changes are heard at once, with a 20 ms crossfade between settings. Neutral settings stay bit-perfect, and DSD is never equalized. HTTP streams can be equalized too.
- **Playback speed:** 0.5× to 3× without changing the pitch (WSOLA time stretching, tuned for speech), applied at the output and heard at once. 1.0 stays bit-perfect, DSD is never stretched, and the position follows the track.
- **A-B loop:** `set_loop` repeats a passage of a queue entry (or an intro followed by an endless loop), sample-exact and without a gap: frame B-1 is followed by frame A, resampler and time stretcher included, in PCM, DoP and native DSD. The loop can be set, moved or removed while playing, and each return is reported when it is heard (`Looped` event).
- **Live and progressive sources:** web radio and files still downloading play through a `SourceProvider` (MP3, ADTS AAC, Ogg, FLAC; other formats when progressive). Small reads, the end of the file is never read ahead, and a stream joined midway locks onto the next frame. Chained Ogg radio (a new logical stream per song) plays through and announces each song's title and artist when it is heard (`TagsChanged` event); progressive files get their tags from the first 256 KiB.
- **Integration:** `AudioPlayer` is a `Clone + Send + Sync` handle. Events come through subscriptions that can be read without waiting, with a timeout or with `.await`, under any async runtime. `serde` support is optional.
- **Library:** a parallel, cancellable `LibraryScanner` skips unchanged files and yields one `LibraryTrack` per track, with the usual library-cache columns (title, artists, album, numbers, year, genre, duration, bitrate, format, MIME type, size, extra tags, cover). SACD images are expanded per track.
- **HTTP streaming:** `open_stream` serves browser-friendly files as they are, with `Content-Length` and range support, and transcodes everything else (DSD, SACD, APE, WavPack, ALAC…) to FLAC on the fly. Rate and depth limits are optional. `StreamFormat::Aac` serves a lossy stream at a chosen bitrate instead, for mobile networks. `open_stream_for` does the same for a client that declares what it decodes (`ClientFormats::parse("flac, alac, dsd")`, or a UPnP renderer's MIME list): the file goes as is when the client plays it, otherwise FLAC, then WAVE, then AAC. A client can also cap the channel count (`stereo`, `channels=2`, or a MIME `channels=` parameter): a multichannel file (5.1 FLAC, DTS, SACD multichannel area…) is then never sent as is but folded down to stereo (ITU-R BS.775) in whatever format it is transcoded to. Browsers have no cap and get multichannel as is.
- **Transcoder:** a `Read` stream (ready for HTTP) to FLAC, WAV or AAC, with an in-house FLAC encoder, polyphase resampler, DSD → PCM and TPDF dither. Same-format transcoding is bit-perfect.
- **AAC encoder:** in-house AAC-LC in ADTS frames, playable by browsers, iOS and Android: psychoacoustic model (tonality, Schroeder spreading, absolute threshold), block switching on attacks against pre-echo, per-band mid/side stereo, average bitrate held with a bit reservoir. Multichannel sources are folded down to stereo (ITU-R BS.775). About 90× real time on one core.

## Cargo features

Probing, decoding, tags, metadata, the library scanner and the equalizer (`dsp`) are always compiled. The rest is optional; everything except `serde` is enabled by default:

| Feature | Provides |
|---|---|
| `transcode` | `transcoder`, `encoder` (FLAC, WAV, AAC), `resampler`, DSD → PCM, `streaming` (HTTP) |
| `output` | `output`: WASAPI, ALSA, CoreAudio, DoP (the only external dependency, `windows-sys`, is Windows-only) |
| `player` | `player`: queue, gapless, seek, crossfade (enables `output` and `transcode`) |
| `airplay` | `output::airplay`: AirPlay 1 discovery and output, AirPlay 2 (experimental, off by default) (enables `output`; no new dependency) |
| `serde` (off by default) | `Serialize`/`Deserialize` on public data types: player status, events and queue, tags, metadata, library records |
| `wma` | WMA v1/v2, Pro, Lossless and Voice decoding (from `karbon-audio-lgpl`, LGPL) |
| `dts` | DTS decoding: Core, DTS-HD and DTS Express (tables from `karbon-audio-lgpl`, LGPL) |
| `aac-ps34` | AAC Parametric Stereo beyond baseline: IPD/OPD and 34 bands (tables from `karbon-audio-lgpl`, LGPL) |

A headless server can skip the sound card code:

```toml
karbon-audio = { version = "0.3", default-features = false, features = ["transcode", "wma", "dts", "aac-ps34"] }
```

Without `wma`, `dts` and `aac-ps34`, the build contains no LGPL code at all (see [License](#license)): WMA and DTS files are still probed and their tags read, but decoding them returns `Unsupported`, and HE-AAC v2 streams that use IPD/OPD or 34 bands are rendered with baseline Parametric Stereo.

## Example

```rust
use karbon_audio::decoder::{DecoderOptions, open_audio_decoder};

fn main() -> std::io::Result<()> {
    let mut decoder = open_audio_decoder("track.flac", DecoderOptions::default())?;
    let spec = decoder.spec();
    println!("{} Hz, {} channels, {:?}", spec.sample_rate, spec.channels, spec.format);
    while let Some(block) = decoder.next_block()? {
        // Planar buffers, one per channel: `int_plane`, `float_plane` or `dsd_plane`.
        let left = block.int_plane(0);
        let _ = (block.frames, left);
    }
    Ok(())
}
```

Files holding several tracks (SACD images: stereo and multichannel areas) are listed with `list_audio_tracks` and opened track by track with `open_audio_track`; an ordinary file has a single track, `TrackId::WHOLE`. A track of a CUE sheet is a `TrackRange` (1/75 s CUE frames) of its file: `open_audio_range`, or `TrackRef::with_range` for the player and HTTP streams. It starts at the exact sample, neighbouring tracks join gapless, and DSD stays DSD (DoP).

```rust
use karbon_audio::decoder::{DecoderOptions, list_audio_tracks, open_audio_track};

for track in list_audio_tracks("disc.iso")? {
    // `track.id` prints as "stereo/3" or "multichannel/3" and parses back.
    let decoder = open_audio_track("disc.iso", track.id, DecoderOptions::default())?;
    println!("{} : {} channels, {:?} frames", track.id, track.channels, decoder.total_frames());
}
```

Tags and audio properties in one read:

```rust
use karbon_audio::metadata::read_metadata;
use karbon_audio::tags::load_picture;

let metadata = read_metadata("track.m4a")?;
let tags = &metadata.tags;
println!("{:?} — {:?} ({:?})", tags.artist(), tags.title(), metadata.properties.duration());
if let Some(cover) = tags.front_cover() {
    let jpeg = load_picture(&mut std::fs::File::open("track.m4a")?, cover)?;
}
// SACD tracks: read_track_metadata("disc.iso", "stereo/3".parse()?)

// Writing: read, edit, write.
use karbon_audio::tags::{TagKey, WriteOptions, read_tags, write_tags};
let mut tags = read_tags("track.flac")?;
tags.set(TagKey::Title, "New title");
write_tags("track.flac", &tags, &WriteOptions::default())?;
```

## Integration

`use karbon_audio::prelude::*;` brings in everything below. The full guide is in [docs/integration.md](docs/integration.md) (in French), and a runnable example lives in [examples/integration.rs](examples/integration.rs).

```rust
use karbon_audio::prelude::*;

// Library: records arrive on the caller's thread, ready for batched inserts.
let scanner = LibraryScanner::new().skip_unchanged(|stamp| db_knows(stamp.path, stamp.size, stamp.modified));
let summary = scanner.scan("/music", |event, progress| {
    if let ScanEvent::Track(track) = event {
        insert(&track);
    }
});

// HTTP: as-is when the browser can play it, FLAC otherwise.
let stream = open_stream(&track, &StreamOptions::default())?;   // Read + Send
let (mime, length) = (stream.mime_type(), stream.content_length());

// Player: one shared handle, a queue with ids, events by subscription.
let player = AudioPlayer::with_options(PlayerOptions::default())?;
let ids = player.play_all(&album, 0)?;              // paths, &LibraryTrack or TrackRef
player.set_equalizer(Some(EqualizerSettings::preset(EqPreset::Rock)))?;
let mut events = player.subscribe();
while let Some(event) = events.next().await {
    println!("{event:?}");
}
```

## Command-line tool

```sh
cargo run --release -- --list-devices
cargo run --release -- --play track.dsf --exclusive
cargo run --release -- --play track.flac --eq ParametricEQ.txt    # or a preset: --eq rock
cargo run --release -- --transcode track.dsf track.flac --rate 88200 --bits 24
cargo run --release -- --transcode track.flac track.aac --bitrate 160000
cargo run --release -- --inspect track.mp3
```

Development benches (Symphonia comparison, FFmpeg comparison) are behind the `compare-symphonia` feature; see [docs/decodage.md](docs/decodage.md).

## Platforms

Tested on Windows (x86_64), Linux x86_64 and Linux ARM64 (Docker). macOS compiles but has not been run yet.

## Tests

```sh
cargo test --release
cargo test --release --features compare-symphonia
# Public corpus: download it first (tests/audio-corpus/fetch.ps1), then
cargo test --release public_ -- --include-ignored
```

## Documentation

Detailed documentation (in French) lives in [docs/](docs/README.md): formats, codecs, implementation notes, results and table provenance.

## License

Licensed under either of [MIT](LICENSE-MIT) or [Apache License 2.0](LICENSE-APACHE), at your option.

The parts derived from FFmpeg live in a separate crate, [karbon-audio-lgpl](crates/karbon-audio-lgpl), under the **LGPL 2.1 or later**: the WMA decoders (WMA has no public specification and they follow FFmpeg's decoder closely), and the DTS and AAC Parametric Stereo tables that the standards do not publish. The `wma`, `dts` and `aac-ps34` features pull it in and are enabled by default; turn them off for a build with no LGPL code. Since Rust links statically, shipping a binary that includes them means users must be able to relink it with a modified karbon-audio-lgpl (for example, by providing your source code or object files).

The Musepack and Speex decoders are ports of libmpcdec and libspeex (BSD licenses), the AMR decoders a port of opencore-amr (Apache License 2.0); their notices are in [NOTICE](NOTICE). Table provenance is listed in [docs/decodage.md](docs/decodage.md#provenance-des-tables-numériques).

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this project by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
