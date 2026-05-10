# Bindery

A Rust CLI that turns scanned-book PDFs into reflowable EPUB 3, with a
hybrid pipeline that prefers the PDF's embedded text layer when present
and falls back to Tesseract OCR for image-only pages.

The name "Bindery" is the workshop where loose pages are bound into
books — fitting, since the tool takes a physically-bound book that has
been mechanically disassembled into pages and binds it back together as
a logical document.

## Status

Phase 1 of the [design document](docs/design.md) is complete: a working
end-to-end pipeline from PDF to EPUB, with figures, front/back covers,
TOC-page filtering, garbage filtering, and an OCR-quality verifier.

The 324-page sample on which Bindery has been validated produces an EPUB
with **99.13 % token recall and 99.25 % precision** against the source
PDF's embedded text layer (where present).

Phases 2–5 (multi-column reading order, table extraction, dictionary-based
hyphenation, EpubCheck integration, GUI) are not yet implemented. See the
[roadmap](docs/design.md#13-開発ロードマップ).

## How it works

```
┌──────────┐    ┌────────────┐    ┌──────────────┐    ┌──────────┐
│   PDF    │───▶│  Stage 1   │───▶│   Stage 2    │───▶│ Stage 3  │───▶ EPUB
└──────────┘    │  Layout    │    │  Tagged OCR  │    │  EPUB    │
                │  Analysis  │    │  / PDF text  │    │  Builder │
                └────────────┘    └──────────────┘    └──────────┘
                      │                  │                  │
                      ▼                  ▼                  ▼
                 layout.json       extracted.json       output.epub
                  + pages/          + figures/
```

- **Stage 1 — `bindery-layout`**: rasterizes pages with `pdfium-render`,
  runs Tesseract in hOCR mode to discover text regions, enumerates
  embedded image objects to discover figures, and harvests PDF native
  text into each text region's bbox.
- **Stage 2 — `bindery-extract`**: for each region, prefers the harvested
  PDF native text; falls back to Tesseract subprocess OCR for image-only
  pages. Joins hyphenated line breaks and filters TOC-dominated pages.
- **Stage 3 — `bindery-epub`**: assembles a single-chapter EPUB 3 with
  inline `<figure>` elements, a `cover-image` front cover and a back
  cover, dropping residual short-fragment garbage.

Optional **Stage 2.5 — `bindery correct`**: post-processes the OCR output
through a local Ollama model (text-only LLM) to fix character-level OCR
errors. Useful only on PDFs that lack a text layer; can be skipped.

## Crate layout

```
crates/
├── bindery-ir/         # serde-friendly IR types shared between stages
├── bindery-layout/     # Stage 1
├── bindery-extract/    # Stage 2 + 2.5
├── bindery-epub/       # Stage 3
└── bindery-cli/        # `bindery` binary
```

## Setup

Bindery has two runtime dependencies that are not bundled:

### Tesseract OCR

Required for Stage 1 layout analysis (hOCR) and Stage 2 fallback OCR.

```powershell
# Windows: UB-Mannheim build
winget install -e --id UB-Mannheim.TesseractOCR
# or download from https://github.com/UB-Mannheim/tesseract/wiki

# macOS
brew install tesseract

# Debian / Ubuntu
sudo apt install tesseract-ocr
```

After install, `tesseract --version` should work. The `eng` traineddata
that ships with the standard packages is sufficient for English books.

### pdfium binary

Required for PDF rasterization and PDF text-layer harvesting.

```powershell
# Windows x64 — fetch the latest prebuild
mkdir vendor\pdfium
$url = (Invoke-RestMethod https://api.github.com/repos/bblanchon/pdfium-binaries/releases/latest).assets `
    | Where-Object name -eq 'pdfium-win-x64.tgz' | Select-Object -ExpandProperty browser_download_url
curl.exe -sSL -o $env:TEMP\pdfium-win-x64.tgz $url
tar -xzf $env:TEMP\pdfium-win-x64.tgz -C $env:TEMP\pdfium-extract
Copy-Item $env:TEMP\pdfium-extract\bin\pdfium.dll vendor\pdfium\
```

Then pass `--pdfium-dir vendor/pdfium` on every `bindery` invocation, or
drop `pdfium.dll` next to the `bindery` executable.

For Linux / macOS, grab the matching `pdfium-linux-x64.tgz` /
`pdfium-mac-x64.tgz` release asset and place `libpdfium.so` /
`libpdfium.dylib` similarly.

## Usage

```powershell
# End-to-end PDF → EPUB
bindery all input.pdf --out book.epub --pdfium-dir vendor/pdfium

# With a limit while iterating on a large book
bindery all input.pdf --out book.epub --pdfium-dir vendor/pdfium --max-pages 30 --dpi 200

# Stages individually (useful when iterating on Stage 2/3 without re-rasterizing)
bindery layout  input.pdf      --out work/layout      --pdfium-dir vendor/pdfium
bindery extract work/layout    --out work/extracted
bindery epub    work/extracted --out book.epub        --layout-dir work/layout

# Debug: render region overlays onto page images
bindery overlay work/layout --out work/overlay

# QA: compare extracted text against the PDF's text layer
bindery verify input.pdf work/extracted --pdfium-dir vendor/pdfium --per-page

# Optional: clean up OCR text via local Ollama (skip when PDF has a text layer)
bindery correct work/extracted --out work/corrected --model qwen2.5:7b
```

Run `bindery <command> --help` for the full flag list of any subcommand.

## Cover handling

By default, page 1 is used as the front cover and the last page as the
back cover, with the rasterized PNG embedded directly. The front cover
gets the EPUB 3 `properties="cover-image"` attribute so reading systems
display it as the book thumbnail.

```powershell
# Override which pages are used (1-indexed; 0 disables a cover)
bindery epub work/extracted --out book.epub --layout-dir work/layout `
    --front-cover-page 2 --back-cover-page 0
```

## Quality

Measured on a 324-page scanned book (PDF size 77 MB) with a partial text
layer (303 of 324 pages):

| Metric | Tesseract-only | Hybrid PDF + Tesseract |
|--------|----------------|------------------------|
| Micro recall    | 94.48 % | **99.13 %** |
| Micro precision | 95.23 % | **99.25 %** |
| Stage 2 wall time | ~6 min | ~12 s |

Run `bindery verify <pdf> <extracted-dir>` on your own input to measure
its recall against the embedded text layer. Pages without an embedded
text layer can only be evaluated by visual `bindery overlay` spot checks.

## Known limitations (Phase 2+ work)

- Multi-column reading order is naive (y-asc, x-asc); two-column books
  may interleave columns
- Tables are OCR'd as a single text block, garbling cells
- Map and illustration pages with text labels in the image plane are not
  recovered as text
- Heading detection on scanned-only pages relies on a font-size threshold
  and accepts decorative artifacts
- The English-only post-processing (hyphenation join, smart quotes) does
  not run for non-Latin scripts

## License

Dual-licensed under either of

- Apache License, Version 2.0
- MIT License

at your option.
