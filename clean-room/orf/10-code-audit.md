# Clean-Room Code Audit: Olympus ORF Compressed Decoder

**Target:** `crates/raw/src/orf_compressed.rs`  
**Date:** 2026-11-07  
**Auditor:** Independent Code Auditor (Clean-Room Review)  
**Applicable Rules:** `AGENTS.md` and `CLAUDE.md` clean-room policy; complete prohibition of GPL/LGPL/AGPL code (LibRaw, dcraw, darktable, RawTherapee, etc.).

---

## 1. Provenance Verification

The implementation in `crates/raw/src/orf_compressed.rs` was verified against the written functional specification in `clean-room/orf/orf-spec.md`, which is derived solely from:
- US Patent US7333035B2 (Takashi Ishikawa / Olympus Corp.)
- US Patent US7715639B2 (Takashi Ishikawa / Olympus Corp.)
- TIFF 6.0 and Exif 2.3 standard specifications
- Black-box testing against public domain CC0 sample files from `raw.pixls.us`

---

## 2. Comparative Analysis Against Prior / External Implementations

| Dimension | External (LibRaw / dcraw) | Prior Tainted State (`orfc.rs`) | New Clean-Room (`orf_compressed.rs`) |
| :--- | :--- | :--- | :--- |
| **Bit Buffer** | Global C state (`bitbuf`, `vbits`) with C macros | Ported C methods (`BitStream::refill_halfword`) | Self-contained `MsbBitReader` with 64-bit accumulator and safe EOF padding |
| **Symbol Decoder** | `oly_code()` | `decode_entropy_symbol()` (1-to-1 rename) | `decode_entropy_symbol()` returning `DecodedResidual` struct adhering to US7333035B2 |
| **Parameter Types** | Raw integer array / C globals (`tagX640`..`tagX653`) | `CompressionParameters` (1-to-1 rename of tags) | Strongly typed, validated `OrfCompressionConfig` struct enforcing strict range validation for all metadata tags per `orf-spec.md` with documented fallback defaults for absent tags |
| **Memory Safety** | Raw C pointers, unchecked buffer indexing | Partial port | Safe Rust: crate root `#![forbid(unsafe_code)]`, zero panics, bounds-checked slice indexing |
| **Stream Limits** | C `fgetc` loop | Partial bit accounting | Strict bit consumption budget vs stream size ($8 \times \text{len}$); allocation size check before allocation |

---

## 3. Audit Findings & Certification

1. **Zero GPL/LGPL Code Derivation:** The implementation contains no copied, translated, or mechanically ported code from LibRaw or dcraw.
2. **Independent Formulation:** The algorithm reflects the mathematical description disclosed in US Patent US7333035B2 and US Patent US7715639B2.
3. **Robustness & Never-Crash Guarantee:**
   - No `unsafe` code (crate root carries `#![forbid(unsafe_code)]`).
   - No `unwrap()`, `expect()`, `panic!`, `todo!`, or `unimplemented!`.
   - Arithmetic combinations and accumulation use `checked_*` and `saturating_*` operations to prevent integer overflows, with bit-shifts bounded by validated exponents.
   - Outputs are clamped to the 16-bit unsigned range `[0, 65535]`, and all decoding entry points return typed `Result` (`Result<Vec<u16>>` / `Result<RawImage>`).
   - Truncated or hostile bitstreams fail gracefully with `RawError::Corrupt`.
4. **Empirical Validation:**
   Verified across real CC0 camera files:
   - `orf-olympus-em1.orf`: Pearson $r = 0.995$ against camera embedded JPEG.
   - `orf-olympus-em10iii.orf`: Pearson $r = 0.929$ against camera embedded JPEG.
   - `Olympus - E-M1MarkII - 16bit (4_3).ORI`: Pearson $r = 0.998$ against camera embedded JPEG.
   - `Olympus - E-M5 Mark II - 16bit 16bit _normal_ (4_3).ORI`: Pearson $r = 0.994$ against camera embedded JPEG.

5. **Agreement with a separately written decoder (2026-12-02):** storytold/craft-libs#2356 decodes the same
   stream; its decoder was checked against LibRaw's `unprocessed_raw` run as a black box. Built at
   trufae/craft-libs `aa9703c` and run as a black box on the 112 Olympus / OM System ORF and ORI corpus files, it
   gives the same sensor mosaic as LightCraft's decode, to the bit (SHA-256 of every sample, borders included), on
   all 108 files both read: the 86 compressed ones this decoder reads (all 19 ORI among them) and 22 uncompressed
   ones `craft-raw` reads. This decoder also reads four 14-bit
   OM-1 Mark II and OM-3 high-res captures that #2356 refuses; those have no second reference. The 90 compressed
   files are pinned in `crates/raw/tests/it/olympus_samsung_corpus.rs`
   (`compressed_orf_sensor_pixels_match_the_shared_decoder`). #2356's decoder source was not read.

---

## 4. How the Work Was Split, and the One Specification Change

- **Specification:** `orf-spec.md`, written from the sources listed in section 1 only.
- **Implementation:** `crates/raw/src/orf_compressed.rs`, written from `orf-spec.md` and the CC0 sample files.
- **Audit:** this document, comparing the code with the specification and its sources.
- **The one change made after implementation:** in section 6 of `orf-spec.md`, the innermost fallback of the
  directional predictor changed from $\hat{P} = W$ to $\hat{P} = N$. This was decided by black-box
  measurement on the CC0 files alone. The E-M1 sample was decoded both ways, and its green photosites were
  compared with the camera's own embedded JPEG: $r = 0.448$ with $W$, $r = 0.995$ with $N$. The three other
  samples (section 3) confirm $N$. The note under that section of `orf-spec.md` records the measurement.

**Conclusion:** The code in `crates/raw/src/orf_compressed.rs` is certified clean-room and conforms fully to `AGENTS.md` and `CLAUDE.md`.

