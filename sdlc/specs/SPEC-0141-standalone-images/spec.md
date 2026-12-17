# SPEC-0141: Standalone images through the converter (BL-0164)

Status: landed
Nature: FEAT
Target version: v0.51.0

Approved at C1 and C2 (auto mode, one part). A3: images already in a project are not reconverted on their own.

## Requirements
- **R1** `DOC_SERVICE_EXTS` holds `.png .jpg .jpeg .gif .bmp .webp .tif .tiff`; a custom `doc_service.extensions` is respected.
- **R2** A picture is converted like a document (`fs.documentize`, `trigger_documentation_service`): the source is unchanged, the text
  lives in the metadata, no companion `.md`, failures leave the file and no metadata, `fs.extract_text` answers from the conversion.
- **R3** doco writes `images/<id>.json` beside each picture with `enrichment.image_caption` and `image_ocr` (status ok, no_text,
  failed) and the PDF `page`; fsa reads it when the manifest says nothing of the picture (a manifest that does wins). Failed and
  too long texts are reported lines, never hidden.
- **R4** The metadata follows the file (copy, move) without a new conversion (SPEC-0105 unchanged).
- **R5** The vectors are those of every picture: image model of the profile, else the server default; a `jpg` goes as `image/jpeg`
  and every image as an `image_url` part; no model means no vector and no error; a 4xx reads "refused the request".
- **R7** The multimodal OCR provider and `extract.ocr` have no effect: the provider is always the no-op one, the keys stay in files
  and databases, the screen no longer shows them (an empty `extract` panel is not drawn), the start warns when one is set.

## Tests
`e2e_0141_*`: R1 4, R2 4, R3 7, R4 2, R5 3 (rag), R7 2; unit tests of the media type and the failure reason.
