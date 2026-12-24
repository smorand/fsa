# US-0410: outbound client_credentials for doco converters and model providers

Spec: SPEC-0146
Nature: FEAT
Priority: P1

Add additive nullable `oauth_token_url`, `oauth_client_id`, `oauth_scope`, and `oauth_resource` columns to `converter` and `provider` tables (reusing encrypted `secret_enc` for `client_secret`), wire REST/UI/validation, and use `scm_auth::TokenProvider<FsaHttpTransport>` with single 401 refresh retry in `DocoClient`, `search::embedding`, `search::rerank`, and `settings::probe`.
