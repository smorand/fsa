# US-0392: Restore, opt in round trip and docs

> Spec: SPEC-0136 (sdlc/specs/SPEC-0136-backup-to-minio/)
> Nature: FEAT
> Priority: P1
> Depends on: US-0391
> Closes spec: yes

## Requirements covered
R5 (10 tests, DEC-010, 011) and the Docs section

## Independent Test
`cargo test -p fsa-core --lib -- e2e_0136_r5`
