# karbon-audio-lgpl

The parts of [karbon-audio](https://crates.io/crates/karbon-audio) that are derived from FFmpeg, kept apart under the **LGPL 2.1 or later** so that karbon-audio itself can stay under `MIT OR Apache-2.0`.

- `wma`: WMA v1/v2, Pro, Lossless and Voice decoders. WMA has no public specification, and these decoders reproduce FFmpeg's behaviour closely, so the whole code is treated as derived from it.
- `dts`: DTS tables that ETSI TS 102 114 does not publish (core VQ codebooks, DTS Express tables, fixed-point synthesis windows, XLL band recombination).
- `aac-ps34`: AAC Parametric Stereo tables beyond baseline PS (IPD/OPD codes, 34-band hybrid filter).

This crate is not meant to be used directly: karbon-audio pulls it in through its `wma`, `dts` and `aac-ps34` features, which are enabled by default. Turn them off (`default-features = false`) to build karbon-audio without any LGPL code.

## License

LGPL-2.1-or-later, see [LICENSE](LICENSE). Rust links crates statically: if you ship a binary that includes this crate, the LGPL requires that users can relink it with a modified version of this crate, for example by providing your source code or object files.
