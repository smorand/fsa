# SPEC-0142: Drive and Settings changes open in windows

Status: implemented. Nature: FEAT (UI only, no route, no tool, no contract change).

Scope in: `/app/drive` (link, disconnect, unlink) and `/app/settings` (edit, JSON patch, reset, back up now).
Scope out: screens already in windows, `app.js`, `app.css`, `tokens.css`, server behaviour.

Scenarios: H1 link a folder from its window; H2 edit a section from its window; H3 back up now after confirming; H4 reset after confirming; E1 refused link reopens its window with the typed text and the reason; E2 refused change reopens the edit window with the typed values and the reason; E3 cancelled confirmation posts nothing; E4 a non administrator has no Edit and the POST is refused; E5 a forged CSRF token is refused.

Auto decisions: reuse `app_shell` windows (no new component); no new JS (the server writes the open state); fields shown per chosen value are not done in Settings (cut, every field of the section is shown).

Tests: `e2e_0142_s_001` to `s_012` (settings/modals_e2e.rs), `e2e_0142_d_001` to `d_006` (drive/e2e_screen.rs), `make test-mobile` with `/app/drive` added.
