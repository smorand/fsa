# US-0407: scm-auth dependency, FsaHttpTransport and auth.oidc configuration

Spec: SPEC-0146
Nature: FEAT
Priority: P1

Add `scm-auth` (`v0.1.1`, `default-features = false, features = ["axum"]`, dev `testutil`), allow its git source in `deny.toml`, implement `FsaHttpTransport` and `TokenProviderPool` over `reqwest 0.12`, replace `auth.google` with `auth.oidc` in `config.rs`, `settings/server_settings*.rs`, `settings/change_rules.rs`, and `settings/field_meta.rs` with legacy `google` DB/YAML retirement.
