# SPEC-0140: Search takes its models from Models

Status: landed
Nature: FEAT (with one bug fix)
Target version: v0.50.0

Approved by the owner after an inventory (auto mode, one part).

## Requirements
- **R1 (bug).** Semantic search (`search.query` rag and both) and a change of index mode to a vector mode decide on the model
  registry first (project profile, then the server default of Models, then the file fallback `search.embedding`). The boot no
  longer refuses a `rag` or `both` search mode for lack of `search.embedding.endpoint`. The refusals say to set a default model in
  Models.
- **R2.** The Settings Search panel no longer shows or posts `embedding.*` and the dead `reranking.enabled`, `.endpoint`,
  `.model`, `.api_key_env`; the stored values stay and stay valid. `reranking.top_n` stays. The section is never "partial" for
  lack of a reranker.
- **R3.** The Search panel shows the default text embedding, image embedding and reranker models read only, with a link to Models
  and a sentence when one is missing.
- **R4.** (Found while inventorying) a 4xx from the embedding gateway reads "embedding service refused the request (HTTP n)".
- **R5.** The project page says whether its vectors are current, shows the last recalculation and points at the existing Recalculate
  vectors button (which was already there, next to the search mode).

## Tests
`e2e_0140_r1_001`, `r1_002` (rag feature), `r2_001`, `r2_002`, `r3_001`, `r5_001`, the failure reason unit test.
