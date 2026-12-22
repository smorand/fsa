---
Id: BL-0164
Title: Standalone images follow the same path as documents (converter, metadata, vectors)
Nature: FEAT
Source: owner request of 2026-12-14, after asking why `extract.ocr` exists next to the document converter
Created: 2026-12-14
Status: done, SPEC-0141, v0.51.0 and v0.51.1
Decision: owner validated this entry; doco is not modified from this repository
---

## What
An image written alone in a project (png, jpg, webp, tiff) is handled like a document:
1. when a converter is active it converts the image and fsa keeps the same metadata as for an image inside a document (OCR text, caption, page);
2. when an image embedding model is active the image is vectorized by itself, with no manual step;
3. its text enters the keyword search and the chunks, and follows its source (move, copy, trash, restore) like the other metadata;
4. the section `extract.ocr` (endpoint, model, key variable, `docs/ocr.rs`) goes away, one mechanism only.

## Why
Two mechanisms exist today. `extract.ocr` (port of the C# code, off by default) only serves `fs.extract_text` on a standalone image. The converter (SPEC-0106, manifest version 2 of SPEC-0103) serves the images inside documents. A standalone image therefore gets no metadata, no vector and no search entry.

## Evidence
- doco 0.27.0 converts PDF, DOCX, PPTX and audio only (its README: `unsupported format ... (doco converts PDF, DOCX, PPTX and audio)`); standalone images are its own backlog entry BL-0003 (`~/projects/perso/doco/sdlc/backlog/BL-0003-office-formats-and-image-inputs.md`), not done.
- `crates/core/src/docs/extract.rs` routes `IMAGE_EXTS` to the `OcrProvider`; `docs/ocr.rs` is the only user of `extract.ocr`.

## Notes
- Blocked on doco accepting images (its BL-0003). Check with a real call before the spec starts.
- Open question for its spec: what a project does with `extract.ocr` already set (migrate to a converter, or refuse at start).
- Related: BL-0163 (SharePoint) is unrelated; SPEC-0103 and SPEC-0105 are the model for the metadata and its move with the source.
