# SPEC-0140 design

- DEC-001 `tools::search_semantic::embedding_available` asks `RegistryTargets::target_for(project)`, which already walks profile,
  default, then the file fallback.
- DEC-002 `settings::field_meta::LEGACY` lists the hidden fields; `shown_in_section` is what the screen renders and posts, so a save
  never blanks a legacy value. `FIELDS` keeps every key (the drift guard e2e_0125_ut001 stays whole).
- DEC-003 The models card is rendered by `settings_screen::render_models_card` from `admin.get_default_models`.
