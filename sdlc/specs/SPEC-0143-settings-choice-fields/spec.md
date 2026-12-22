# SPEC-0143: Settings fields follow their choice

Status: implemented. Nature: FEAT (UI only). Follows SPEC-0142 (cut part).

In: the edit window of a section shows only the fields of the chosen value (`doc_service` mode cli or api; `infra` meta, blob, git, oauth backends). Out: `search` modes (no dependent fields), a rule engine (a table of 18 lines is enough).

Scenarios: H1 choosing `api` shows the HTTP fields and hides the program ones, live; H2 saving works with hidden fields; E1 a refusal reopens the window with the fields of the typed choice; E2 no JS: the server already hides what does not apply, a hidden field is not disabled so nothing is lost.

Auto decisions: hide, never disable (the diff builder refuses a missing number, found while testing); the read only view skips fields that do not apply; same script for every section.
