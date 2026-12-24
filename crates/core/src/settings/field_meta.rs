//! Single source of truth for `/app/settings` form fields and `(i)` helpers (SPEC-0125).
//!
//! Every leaf key serialized by `ServerConfig::default()` across all 16 sections MUST have
//! an entry here with a non empty `(i)` helper explaining what it controls and what a wrong
//! value costs; `e2e_0125_ut001_every_config_leaf_has_metadata_and_helper` fails on any drift.

use super::server_settings::SECTIONS;
use crate::errors::{Result, ToolError};
use serde_json::{Map, Value};
#[cfg(test)]
use std::collections::BTreeSet;
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionState {
    Enabled,
    Partial,
    Disabled,
}

impl SectionState {
    pub fn dot_class(self) -> &'static str {
        match self {
            Self::Enabled => "dot",
            Self::Partial => "dot warn",
            Self::Disabled => "dot off",
        }
    }

    /// The CSS class that tints the section icon: green, orange or grey.
    pub fn icon_class(self) -> &'static str {
        match self {
            Self::Enabled => "st-on",
            Self::Partial => "st-part",
            Self::Disabled => "st-off",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Enabled => "Enabled",
            Self::Partial => "Partially enabled",
            Self::Disabled => "Disabled",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SectionMeta {
    pub section: &'static str,
    pub title: &'static str,
    /// The icon of the section (an id of the sprite), tinted by its state.
    pub icon: &'static str,
    pub summary: &'static str,
    pub testable: bool,
}

pub const SECTIONS_META: &[SectionMeta] = &[
    SectionMeta {
        section: "safety",
        title: "Safety",
        icon: "shield-check",
        summary: "Session write limits, trash folder, read before edit guard, hard delete policy, auto purge schedule and diff size caps.",
        testable: false,
    },
    SectionMeta {
        section: "api",
        title: "REST API",
        icon: "globe",
        summary: "Enable or disable the /api/fs REST data plane, OpenAPI spec and browser file explorer backend.",
        testable: false,
    },
    SectionMeta {
        section: "doc",
        title: "Pandoc",
        icon: "file-text",
        summary: "Enable optional DOCX/PPTX generation tools and configure the Pandoc executable path and timeout.",
        testable: false,
    },
    SectionMeta {
        section: "sqlite",
        title: "SQLite",
        icon: "database",
        summary: "Enable optional read only SQL query tools over SQLite files inside projects, row caps and timeouts.",
        testable: false,
    },
    SectionMeta {
        section: "db",
        title: "Tabular data",
        icon: "table",
        summary: "Enable optional SQL query tools over CSV, Parquet and JSON files, row limits and max file size.",
        testable: false,
    },
    SectionMeta {
        section: "doc_service",
        title: "Doc service",
        icon: "layers",
        summary: "Fallback CLI or HTTP converter used only when no Document converter is configured in /app/converters.",
        testable: true,
    },
    SectionMeta {
        section: "search",
        title: "Search",
        icon: "search",
        summary: "Enable BM25/RAG search, default mode, embeddings fallback, Cohere/Jina reranking toggle, settle delay and chunking defaults.",
        testable: true,
    },
    SectionMeta {
        section: "git",
        title: "Git",
        icon: "git-branch",
        summary: "Enable Git over HTTP and git.* MCP tools, pack size limits, OAuth clients and declared Git remote hosts.",
        testable: false,
    },
    SectionMeta {
        section: "web",
        title: "Web",
        icon: "network",
        summary: "Enable web search and fetch tools, safe search level, timeouts and SSRF allow/block host lists.",
        testable: false,
    },
    SectionMeta {
        section: "context7",
        title: "Context7",
        icon: "book",
        summary: "Enable Context7 library documentation lookup tools, API base URL and request timeout.",
        testable: true,
    },
    SectionMeta {
        section: "server",
        title: "Server",
        icon: "server",
        summary: "Bind host, listen port, MCP mount path and public base URL used for cookies and export links.",
        testable: false,
    },
    SectionMeta {
        section: "auth",
        title: "Access",
        icon: "key",
        summary: "Static administrators, mandatory MFA policy, self service project creation toggle and external JWT verification keys.",
        testable: false,
    },
    SectionMeta {
        section: "infra",
        title: "Storage",
        icon: "cloud",
        summary: "Metadata, blob (local/S3/MinIO), Git index and OAuth store backends, connection pools and encrypted DSNs.",
        testable: false,
    },
    SectionMeta {
        section: "backup",
        title: "Backup",
        icon: "cloud",
        summary: "Scheduled backup of the stores and files to an S3 or MinIO bucket, with retention and write only keys.",
        testable: false,
    },
    SectionMeta {
        section: "drive",
        title: "Google Drive",
        icon: "cloud",
        summary: "Link a Google Drive folder to a project, read only: OAuth client, schedule and size limit.",
        testable: false,
    },
    SectionMeta {
        section: "sharepoint",
        title: "Microsoft SharePoint",
        icon: "cloud",
        summary: "Link a SharePoint folder to a project, read only: public client, tenant and size limit.",
        testable: false,
    },
];

pub fn section_meta(section: &str) -> SectionMeta {
    SECTIONS_META.iter().copied().find(|m| m.section == section).unwrap_or(SectionMeta {
        section: "",
        title: "Settings",
        icon: "settings",
        summary: "Server configuration section.",
        testable: false,
    })
}

/// Computes whether a section's options are fully enabled, partially enabled or disabled.
pub fn section_state(
    section: &str,
    v: &Value,
    secrets: Option<&Map<String, Value>>,
    has_default_embed: bool,
    has_default_rerank: bool,
) -> SectionState {
    let b = |p: &str| get_path(v, p).and_then(Value::as_bool).unwrap_or(false);
    let s = |p: &str| get_path(v, p).and_then(Value::as_str).unwrap_or("").trim();
    let non_empty_list =
        |p: &str| get_path(v, p).and_then(Value::as_array).is_some_and(|a| !a.is_empty());
    let secret_set = |p: &str| {
        secrets
            .and_then(|m| m.get(p))
            .and_then(|o| o.get("has_value"))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    match section {
        "api" | "doc" | "sqlite" | "db" | "web" | "context7" | "backup" | "drive"
        | "sharepoint" => {
            if b("enabled") {
                SectionState::Enabled
            } else {
                SectionState::Disabled
            }
        }
        "doc_service" => {
            if !b("enabled") {
                SectionState::Disabled
            } else if (s("mode") == "cli" && non_empty_list("cli.command"))
                || (s("mode") == "api" && !s("api.url").is_empty())
            {
                SectionState::Enabled
            } else {
                SectionState::Partial
            }
        }
        "search" => {
            if !b("enabled") {
                SectionState::Disabled
            } else {
                let mode = s("mode");
                let embed_ready = !s("embedding.endpoint").is_empty() || has_default_embed;
                // Reranking is on when a default reranker model exists (Models), so a search
                // section is never partial for lack of one.
                let _ = has_default_rerank;
                if mode == "bm25" || embed_ready {
                    SectionState::Enabled
                } else {
                    SectionState::Partial
                }
            }
        }
        "git" => {
            if !b("enabled") {
                SectionState::Disabled
            } else {
                let has_hosts =
                    get_path(v, "hosts").and_then(Value::as_object).is_some_and(|m| !m.is_empty());
                if has_hosts
                    || !s("github_client_id").is_empty()
                    || !s("gitlab_client_id").is_empty()
                {
                    SectionState::Enabled
                } else {
                    SectionState::Partial
                }
            }
        }
        "safety" => {
            if b("read_guard") && !b("allow_hard_delete") {
                SectionState::Enabled
            } else {
                SectionState::Partial
            }
        }
        "server" => {
            if !s("public_base_url").is_empty() {
                SectionState::Enabled
            } else {
                SectionState::Partial
            }
        }
        "auth" => {
            if b("require_mfa") || b("oidc.enabled") {
                SectionState::Enabled
            } else {
                SectionState::Partial
            }
        }
        "infra" => {
            let need_meta_dsn = s("meta.backend") == "postgres" && !secret_set("meta.dsn");
            let need_git_dsn = s("git.backend") == "postgres" && !secret_set("git.dsn");
            let need_oauth_dsn = s("oauth.backend") == "postgres" && !secret_set("oauth.dsn");
            let need_s3 = matches!(s("blob.backend"), "s3" | "minio")
                && (s("blob.endpoint").is_empty()
                    || !secret_set("blob.access_key")
                    || !secret_set("blob.secret_key"));
            if need_meta_dsn || need_git_dsn || need_oauth_dsn || need_s3 {
                SectionState::Partial
            } else {
                SectionState::Enabled
            }
        }
        _ => SectionState::Partial,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKind {
    Bool,
    Int,
    OptInt,
    Text,
    OptText,
    Choice(&'static [&'static str]),
    TextList,
    /// Multi line PEM blocks separated by blank lines (e.g. `auth.jwt.public_keys`).
    PemList,
    FreeMap,
    Secret,
}

#[derive(Clone, Copy, Debug)]
pub struct FieldSpec {
    pub section: &'static str,
    pub path: &'static str,
    pub label: &'static str,
    pub kind: FieldKind,
    pub unit: Option<&'static str>,
    /// `(i)` helper text: what the setting does and what a bad value costs.
    pub helper: &'static str,
}

pub const FIELDS: &[FieldSpec] = &[
    // ── safety ────────────────────────────────────────────────────────────────
    FieldSpec {
        section: "safety",
        path: "write_quota_bytes",
        label: "Session write quota",
        kind: FieldKind::Int,
        unit: Some("bytes"),
        helper: "Maximum total bytes one session may write before edits are refused. Too low blocks uploads; too high lets a runaway client fill disk.",
    },
    FieldSpec {
        section: "safety",
        path: "trash_dir",
        label: "Trash directory",
        kind: FieldKind::Text,
        unit: None,
        helper: "Hidden folder name storing soft deleted files in each project. Changing it hides previously trashed files from the trash screen.",
    },
    FieldSpec {
        section: "safety",
        path: "read_guard",
        label: "Require read before edit",
        kind: FieldKind::Bool,
        unit: None,
        helper: "Refuses in place edits unless the session read the file first. Turning it off lets agents overwrite unseen content blindly.",
    },
    FieldSpec {
        section: "safety",
        path: "allow_hard_delete",
        label: "Allow permanent hard delete",
        kind: FieldKind::Bool,
        unit: None,
        helper: "Permits callers to bypass the trash and delete files permanently. Enabling it makes accidental deletes unrecoverable.",
    },
    FieldSpec {
        section: "safety",
        path: "max_read_lines",
        label: "Max read lines",
        kind: FieldKind::Int,
        unit: Some("lines"),
        helper: "Maximum lines returned by a single file read call. Too large bloats LLM context windows; too small forces extra round trips.",
    },
    FieldSpec {
        section: "safety",
        path: "purge_interval_secs",
        label: "Auto purge interval",
        kind: FieldKind::Int,
        unit: Some("seconds"),
        helper: "How often the background sweep checks expired files, deleted projects and orphan blobs. Zero or too small wastes disk I/O.",
    },
    FieldSpec {
        section: "safety",
        path: "project_purge_grace_days",
        label: "Deleted project grace period",
        kind: FieldKind::Int,
        unit: Some("days"),
        helper: "Days a soft deleted project stays recoverable before permanent removal. Too low risks irreversible data loss after an accidental delete.",
    },
    FieldSpec {
        section: "safety",
        path: "max_diff_file_bytes",
        label: "Max diff file size",
        kind: FieldKind::OptInt,
        unit: Some("bytes"),
        helper: "Maximum size of each file accepted by fs.diff_files (empty disables the cap). Too high can exhaust memory on giant files.",
    },
    FieldSpec {
        section: "safety",
        path: "activity_retention_days",
        label: "Activity log retention",
        kind: FieldKind::Int,
        unit: Some("days"),
        helper: "Days the change log keeps file and project activity before the daily purge deletes it. Zero keeps every row and lets the table grow.",
    },
    // ── api ───────────────────────────────────────────────────────────────────
    FieldSpec {
        section: "api",
        path: "enabled",
        label: "Enable REST data plane",
        kind: FieldKind::Bool,
        unit: None,
        helper: "Mounts /api/fs, Swagger UI and the browser file explorer endpoints. Turning it off breaks browser file browsing and REST clients.",
    },
    // ── doc ───────────────────────────────────────────────────────────────────
    FieldSpec {
        section: "doc",
        path: "enabled",
        label: "Enable document generation tools",
        kind: FieldKind::Bool,
        unit: None,
        helper: "Exposes optional doc.* conversion and editor tools. Leave off if pandoc is unavailable or document generation is unneeded.",
    },
    FieldSpec {
        section: "doc",
        path: "pandoc_bin",
        label: "Pandoc binary path",
        kind: FieldKind::Text,
        unit: None,
        helper: "Path to the pandoc executable (empty searches PATH). A wrong path disables DOCX and PPTX export tools.",
    },
    FieldSpec {
        section: "doc",
        path: "pandoc_timeout_secs",
        label: "Pandoc timeout",
        kind: FieldKind::Int,
        unit: Some("seconds"),
        helper: "Maximum runtime allowed per pandoc invocation. Too short kills valid large conversions; too long ties up worker threads.",
    },
    // ── sqlite ────────────────────────────────────────────────────────────────
    FieldSpec {
        section: "sqlite",
        path: "enabled",
        label: "Enable SQLite inspection tools",
        kind: FieldKind::Bool,
        unit: None,
        helper: "Exposes optional sqlite.* read only query tools over SQLite files inside projects. Enable only when users need ad hoc SQL.",
    },
    FieldSpec {
        section: "sqlite",
        path: "max_result_rows",
        label: "Max SQLite rows",
        kind: FieldKind::Int,
        unit: Some("rows"),
        helper: "Maximum rows returned by a single sqlite query. Too large can blow memory and response sizes.",
    },
    FieldSpec {
        section: "sqlite",
        path: "statement_timeout_secs",
        label: "SQLite query timeout",
        kind: FieldKind::Int,
        unit: Some("seconds"),
        helper: "Maximum execution time per SQLite query. Too high lets expensive cross joins stall server threads.",
    },
    // ── db ────────────────────────────────────────────────────────────────────
    FieldSpec {
        section: "db",
        path: "enabled",
        label: "Enable tabular file query tools",
        kind: FieldKind::Bool,
        unit: None,
        helper: "Exposes optional db.* SQL tools over CSV, Parquet and JSON files. Enable when agents query structured data files.",
    },
    FieldSpec {
        section: "db",
        path: "max_result_rows",
        label: "Max tabular result rows",
        kind: FieldKind::Int,
        unit: Some("rows"),
        helper: "Row cap per db.* query response. Setting it too high sends huge payloads into client contexts.",
    },
    FieldSpec {
        section: "db",
        path: "max_file_bytes",
        label: "Max tabular file size",
        kind: FieldKind::Int,
        unit: Some("bytes"),
        helper: "Largest data file accepted by db.* queries. Too high risks high memory usage during scans.",
    },
    // ── doc_service ───────────────────────────────────────────────────────────
    FieldSpec {
        section: "doc_service",
        path: "enabled",
        label: "Enable legacy document service",
        kind: FieldKind::Bool,
        unit: None,
        helper: "Enables the fallback file configured converter when no project or platform converter is set in /app/converters.",
    },
    FieldSpec {
        section: "doc_service",
        path: "mode",
        label: "Converter mode",
        kind: FieldKind::Choice(&["cli", "api"]),
        unit: None,
        helper: "Runs a local CLI command or calls an HTTP conversion endpoint. Mismatching mode and endpoint/command breaks conversions.",
    },
    FieldSpec {
        section: "doc_service",
        path: "extensions",
        label: "Allowed file extensions",
        kind: FieldKind::TextList,
        unit: None,
        helper: "One extension per line (empty uses the built in Office/PDF/media list). Restricting too tightly skips documents you want converted.",
    },
    FieldSpec {
        section: "doc_service",
        path: "max_input_bytes",
        label: "Max input and output size",
        kind: FieldKind::Int,
        unit: Some("bytes"),
        helper: "Upper byte bound on files sent to and received from the converter. Too high risks memory exhaustion; too low rejects large PDFs.",
    },
    FieldSpec {
        section: "doc_service",
        path: "cli.command",
        label: "CLI command arguments",
        kind: FieldKind::TextList,
        unit: None,
        helper: "Executable and arguments (one token per line, with {document} and optional {outdir}). A missing placeholder breaks CLI runs.",
    },
    FieldSpec {
        section: "doc_service",
        path: "cli.timeout_secs",
        label: "CLI conversion timeout",
        kind: FieldKind::Int,
        unit: Some("seconds"),
        helper: "Maximum duration for one CLI conversion before the process is killed. Too short cuts long PDFs; too long holds slots.",
    },
    FieldSpec {
        section: "doc_service",
        path: "api.url",
        label: "Converter API URL",
        kind: FieldKind::Text,
        unit: None,
        helper: "HTTP endpoint receiving multipart document uploads. An invalid URL fails every API mode conversion.",
    },
    FieldSpec {
        section: "doc_service",
        path: "api.auth_header",
        label: "API auth header name",
        kind: FieldKind::Text,
        unit: None,
        helper: "Header carrying the converter secret (default Authorization). Wrong header name causes 401 from the converter.",
    },
    FieldSpec {
        section: "doc_service",
        path: "api.auth_token",
        label: "API auth token",
        kind: FieldKind::Secret,
        unit: None,
        helper: "Write only secret encrypted under the key file and sent to the converter API. Leave blank to keep the existing token.",
    },
    FieldSpec {
        section: "doc_service",
        path: "api.file_field",
        label: "Multipart file field",
        kind: FieldKind::Text,
        unit: None,
        helper: "Form field name carrying the uploaded file (default file). Must match what the converter HTTP API expects.",
    },
    FieldSpec {
        section: "doc_service",
        path: "api.response_field",
        label: "JSON response field",
        kind: FieldKind::Text,
        unit: None,
        helper: "Optional JSON field holding Markdown when the converter does not return the standard bundle shape.",
    },
    FieldSpec {
        section: "doc_service",
        path: "api.timeout_secs",
        label: "API conversion timeout",
        kind: FieldKind::Int,
        unit: Some("seconds"),
        helper: "HTTP timeout per conversion request. Too short aborts OCR heavy documents; too long stalls callers.",
    },
    // ── search ────────────────────────────────────────────────────────────────
    FieldSpec {
        section: "search",
        path: "enabled",
        label: "Enable search indexing",
        kind: FieldKind::Bool,
        unit: None,
        helper: "Enables BM25/RAG search tools and indexed search in the file explorer. Requires restart to initialize the search backend.",
    },
    FieldSpec {
        section: "search",
        path: "default_index_mode",
        label: "Index mode of new projects",
        kind: FieldKind::Choice(&["", "none", "bm25", "rag", "both"]),
        unit: None,
        helper: "Index mode preselected when a project is created: none (nothing indexed), bm25 (keywords), rag (vectors) or both (hybrid, recommended). Empty means none. Rag and both need an embedding model in Models.",
    },
    FieldSpec {
        section: "search",
        path: "mode",
        label: "Default search mode",
        kind: FieldKind::Choice(&["bm25", "rag", "both"]),
        unit: None,
        helper: "Chooses keyword (bm25), vector (rag) or hybrid (both) search. Choosing rag or both without an embedding model fails queries.",
    },
    FieldSpec {
        section: "search",
        path: "tantivy_dir",
        label: "Tantivy index directory",
        kind: FieldKind::Text,
        unit: None,
        helper: "Filesystem folder storing local BM25 index files. Pointing to a read only path prevents indexing.",
    },
    FieldSpec {
        section: "search",
        path: "embedding.endpoint",
        label: "Embedding endpoint URL",
        kind: FieldKind::Text,
        unit: None,
        helper: "Fallback OpenAI compatible embeddings URL when no model registry default is set. Wrong URL breaks vector indexing.",
    },
    FieldSpec {
        section: "search",
        path: "embedding.model",
        label: "Embedding model name",
        kind: FieldKind::Text,
        unit: None,
        helper: "Fallback embedding model identifier. Mismatching model and dimensions rejects generated vectors.",
    },
    FieldSpec {
        section: "search",
        path: "embedding.api_key_env",
        label: "Embedding API key env var",
        kind: FieldKind::Text,
        unit: None,
        helper: "Optional FSA_SECRET_EMBEDDING_* variable name. Prefer configuring providers in /app/models instead.",
    },
    FieldSpec {
        section: "search",
        path: "embedding.dimensions",
        label: "Platform vector dimensions",
        kind: FieldKind::Int,
        unit: Some("dims"),
        helper: "Vector width of the default platform vector table (for example 1536). Changing it without recalculating invalidates existing vectors.",
    },
    FieldSpec {
        section: "search",
        path: "reranking.top_n",
        label: "Reranking top N",
        kind: FieldKind::Int,
        unit: Some("results"),
        helper: "Number of top hits kept after the /rerank call re scores candidates. Too low drops useful context; too high slows responses.",
    },
    FieldSpec {
        section: "search",
        path: "settle_delay_seconds",
        label: "Index settle delay",
        kind: FieldKind::Text,
        unit: Some("seconds"),
        helper: "Quiet window before rebuilding a changed file's index (empty uses 30s, 0 indexes immediately). Zero increases CPU on rapid edits.",
    },
    FieldSpec {
        section: "search",
        path: "chunking.fixed_size_tokens",
        label: "Fixed chunk size",
        kind: FieldKind::Text,
        unit: Some("tokens"),
        helper: "Target token length for fixed size chunking (empty uses built in default). Too large dilutes search relevance.",
    },
    FieldSpec {
        section: "search",
        path: "chunking.fixed_overlap_tokens",
        label: "Fixed chunk overlap",
        kind: FieldKind::Text,
        unit: Some("tokens"),
        helper: "Overlapping tokens kept between consecutive fixed chunks. Must be smaller than fixed chunk size.",
    },
    FieldSpec {
        section: "search",
        path: "chunking.heading_cut_depth",
        label: "Heading split depth",
        kind: FieldKind::Text,
        unit: Some("level"),
        helper: "Markdown heading depth (1 to 6) used when splitting documents by section. Too shallow creates oversized chunks.",
    },
    FieldSpec {
        section: "search",
        path: "chunking.max_tokens",
        label: "Max tokens per chunk",
        kind: FieldKind::Text,
        unit: Some("tokens"),
        helper: "Hard upper token bound for any generated chunk. Setting above your embedding model's context truncates vectors.",
    },
    FieldSpec {
        section: "search",
        path: "chunking.list_max_items",
        label: "Max list items per chunk",
        kind: FieldKind::Text,
        unit: Some("items"),
        helper: "Maximum bullet items grouped before splitting a long list. Too high creates noisy chunks.",
    },
    // ── git ───────────────────────────────────────────────────────────────────
    FieldSpec {
        section: "git",
        path: "enabled",
        label: "Enable Git server and tools",
        kind: FieldKind::Bool,
        unit: None,
        helper: "Mounts /git/{mount_id}/, /app/tokens and the 54 git.* MCP tools. Restart required to attach or detach routes.",
    },
    FieldSpec {
        section: "git",
        path: "object_format",
        label: "Git object hash format",
        kind: FieldKind::Choice(&["sha1", "sha256"]),
        unit: None,
        helper: "Hash algorithm label (bundled libgit2 uses sha1). Keep sha1 unless compatibility testing.",
    },
    FieldSpec {
        section: "git",
        path: "anonymous_read",
        label: "Allow anonymous Git clone/fetch",
        kind: FieldKind::Bool,
        unit: None,
        helper: "Allows unauthenticated HTTP reads on /git/{mount_id}/. Enabling it exposes every initialized project repository publicly.",
    },
    FieldSpec {
        section: "git",
        path: "max_pack_size_mb",
        label: "Max Git push pack size",
        kind: FieldKind::Int,
        unit: Some("MiB"),
        helper: "Largest packfile accepted on git push. Too low rejects valid binary commits; too high risks disk/memory abuse.",
    },
    FieldSpec {
        section: "git",
        path: "github_client_id",
        label: "GitHub OAuth client ID",
        kind: FieldKind::Text,
        unit: None,
        helper: "OAuth App client ID for GitHub device flow sign in. Empty disables GitHub OAuth device flow.",
    },
    FieldSpec {
        section: "git",
        path: "github_client_secret_env",
        label: "GitHub secret env var",
        kind: FieldKind::OptText,
        unit: None,
        helper: "Optional FSA_SECRET_GIT_* variable holding a GitHub OAuth secret. Never point to a server master key.",
    },
    FieldSpec {
        section: "git",
        path: "gitlab_client_id",
        label: "GitLab OAuth client ID",
        kind: FieldKind::Text,
        unit: None,
        helper: "OAuth application ID for GitLab device flow. Leave empty if only PAT tokens or GitHub are used.",
    },
    FieldSpec {
        section: "git",
        path: "gitlab_client_secret_env",
        label: "GitLab secret env var",
        kind: FieldKind::Text,
        unit: None,
        helper: "Environment variable name carrying the GitLab OAuth client secret.",
    },
    FieldSpec {
        section: "git",
        path: "gitlab_instance_url",
        label: "GitLab instance URL",
        kind: FieldKind::Text,
        unit: None,
        helper: "Base URL of the default GitLab host (default https://gitlab.com). Wrong URL sends OAuth requests to the wrong server.",
    },
    FieldSpec {
        section: "git",
        path: "hosts",
        label: "Declared Git hosts (JSON map)",
        kind: FieldKind::FreeMap,
        unit: None,
        helper: "JSON object mapping hostnames to provider config for remote push, fetch and pull requests. Invalid JSON or duplicate hosts are refused.",
    },
    FieldSpec {
        section: "git",
        path: "remote_timeout_secs",
        label: "Git remote timeout",
        kind: FieldKind::Int,
        unit: Some("seconds"),
        helper: "Deadline for remote clone, fetch, pull and push operations. Too low interrupts slow clones; too high holds repo locks.",
    },
    FieldSpec {
        section: "git",
        path: "max_stash_entries",
        label: "Max stash entries per repo",
        kind: FieldKind::Int,
        unit: Some("entries"),
        helper: "Caps simultaneous git stashes per project because each stash pins a full snapshot.",
    },
    FieldSpec {
        section: "git",
        path: "max_rebase_todo",
        label: "Max rebase todo entries",
        kind: FieldKind::Int,
        unit: Some("commits"),
        helper: "Caps commits in a single interactive rebase to bound work under the project write lock.",
    },
    FieldSpec {
        section: "git",
        path: "github_scope",
        label: "GitHub OAuth scopes",
        kind: FieldKind::Text,
        unit: None,
        helper: "Space separated scopes requested during GitHub OAuth (default repo). Narrowing it can break pull request tools.",
    },
    FieldSpec {
        section: "git",
        path: "gitlab_scope",
        label: "GitLab OAuth scopes",
        kind: FieldKind::Text,
        unit: None,
        helper: "Space separated scopes requested during GitLab OAuth (default api read_repository write_repository). Dropping api breaks MR tools.",
    },
    FieldSpec {
        section: "git",
        path: "provider_api_timeout_secs",
        label: "Provider REST API timeout",
        kind: FieldKind::Int,
        unit: Some("seconds"),
        helper: "Timeout for GitHub/GitLab pull request REST calls. Too high stalls tool calls when a provider hangs.",
    },
    FieldSpec {
        section: "git",
        path: "max_pr_diff_mb",
        label: "Max PR diff size",
        kind: FieldKind::Int,
        unit: Some("MiB"),
        helper: "Upper size returned by git.pr_diff before truncation. Too high floods LLM contexts on huge PRs.",
    },
    // ── web ───────────────────────────────────────────────────────────────────
    FieldSpec {
        section: "web",
        path: "enabled",
        label: "Enable web tools",
        kind: FieldKind::Bool,
        unit: None,
        helper: "Exposes optional web.search, web.fetch and web.download tools. Keep off in air gapped environments.",
    },
    FieldSpec {
        section: "web",
        path: "max_results",
        label: "Max web search results",
        kind: FieldKind::Int,
        unit: Some("results"),
        helper: "Maximum hits returned per web.search call. Too large bloats tool output.",
    },
    FieldSpec {
        section: "web",
        path: "request_timeout_secs",
        label: "Web request timeout",
        kind: FieldKind::Int,
        unit: Some("seconds"),
        helper: "Timeout for outbound web.fetch and web.download requests. Too low fails slow sites; too high stalls callers.",
    },
    FieldSpec {
        section: "web",
        path: "safe_search",
        label: "Safe search filter",
        kind: FieldKind::Choice(&["off", "moderate", "strict"]),
        unit: None,
        helper: "Content filter passed to web search queries. Invalid values are refused by config validation.",
    },
    FieldSpec {
        section: "web",
        path: "black_list_url",
        label: "Blocked hosts or CIDRs",
        kind: FieldKind::TextList,
        unit: None,
        helper: "One hostname, *.domain or IP/CIDR per line denied to web.fetch and web.download. Use to block internal networks (SSRF).",
    },
    FieldSpec {
        section: "web",
        path: "white_list_url",
        label: "Allowed hosts or CIDRs",
        kind: FieldKind::TextList,
        unit: None,
        helper: "When non empty, ONLY listed hosts or CIDRs are reachable by web tools. Misspelling a host blocks all legitimate fetches.",
    },
    // ── context7 ──────────────────────────────────────────────────────────────
    FieldSpec {
        section: "context7",
        path: "enabled",
        label: "Enable Context7 docs tools",
        kind: FieldKind::Bool,
        unit: None,
        helper: "Exposes optional context7.* library documentation lookup tools.",
    },
    FieldSpec {
        section: "context7",
        path: "api_url",
        label: "Context7 API URL",
        kind: FieldKind::Text,
        unit: None,
        helper: "Base URL of the Context7 API (default https://context7.com/api). A wrong URL breaks doc lookups.",
    },
    FieldSpec {
        section: "context7",
        path: "request_timeout_secs",
        label: "Context7 timeout",
        kind: FieldKind::Int,
        unit: Some("seconds"),
        helper: "Timeout per Context7 HTTP request. Too low aborts slower lookups.",
    },
    // ── server ────────────────────────────────────────────────────────────────
    FieldSpec {
        section: "server",
        path: "host",
        label: "Bind host address",
        kind: FieldKind::Text,
        unit: None,
        helper: "Network interface to bind on next start (127.0.0.1 for local only, 0.0.0.0 for all interfaces). Binding 0.0.0.0 without TLS exposes traffic.",
    },
    FieldSpec {
        section: "server",
        path: "port",
        label: "Listen port",
        kind: FieldKind::Int,
        unit: Some("TCP port"),
        helper: "TCP port listened to on next start (1 to 65535). Choosing an occupied port prevents restart.",
    },
    FieldSpec {
        section: "server",
        path: "mcp_path",
        label: "MCP endpoint path",
        kind: FieldKind::Text,
        unit: None,
        helper: "HTTP path mounting the streamable HTTP MCP server (default /mcp). Cannot collide with built in /api, /app or /git routes.",
    },
    FieldSpec {
        section: "server",
        path: "public_base_url",
        label: "Public base URL",
        kind: FieldKind::Text,
        unit: None,
        helper: "External origin (for example https://fsa.example.com) used for Secure cookies, Origin checks and export links. A wrong origin breaks browser POSTs.",
    },
    // ── auth ──────────────────────────────────────────────────────────────────
    FieldSpec {
        section: "auth",
        path: "admins",
        label: "Static platform administrators",
        kind: FieldKind::TextList,
        unit: None,
        helper: "Optional emails (one per line) always granted platform admin rights alongside local DB admins. Empty allows first run setup.",
    },
    FieldSpec {
        section: "auth",
        path: "require_mfa",
        label: "Require MFA for local accounts",
        kind: FieldKind::Bool,
        unit: None,
        helper: "Forces every password signed in user to enroll an authenticator app before accessing /mcp, /api/fs or screens. Applies on next start.",
    },
    FieldSpec {
        section: "auth",
        path: "allow_project_creation",
        label: "Allow users to create projects",
        kind: FieldKind::Bool,
        unit: None,
        helper: "Lets any signed in user create a project and become its owner. Turn off to restrict project creation to platform administrators only.",
    },
    FieldSpec {
        section: "auth",
        path: "oidc.enabled",
        label: "OAuth 2.1 / OIDC authentication",
        kind: FieldKind::Bool,
        unit: None,
        helper: "Enables generic OIDC browser SSO (/auth/oidc/start), inbound OAuth 2.1 Bearer JWT verification (EdDSA and RS256), and RFC 9728 Protected Resource Metadata. Applies on next start.",
    },
    FieldSpec {
        section: "auth",
        path: "oidc.issuer_url",
        label: "OIDC issuer URL",
        kind: FieldKind::Text,
        unit: None,
        helper: "Base issuer URL of the identity provider (for example https://auth.scm-platform.org/auth/v1). Discovery fetches /.well-known/openid-configuration lazily.",
    },
    FieldSpec {
        section: "auth",
        path: "oidc.audience",
        label: "Expected OAuth2 audience",
        kind: FieldKind::Text,
        unit: None,
        helper: "Expected aud claim for inbound Bearer JWTs (for example https://fsa.scm-platform.org). Also used as fallback resource identifier for RFC 9728.",
    },
    FieldSpec {
        section: "auth",
        path: "oidc.client_id",
        label: "OIDC browser client id",
        kind: FieldKind::Text,
        unit: None,
        helper: "Registered OIDC client id for browser SSO (for example fsa-web). Its redirect URI must be the public base URL followed by /auth/oidc/callback.",
    },
    FieldSpec {
        section: "auth",
        path: "oidc.client_secret",
        label: "OIDC client secret",
        kind: FieldKind::Secret,
        unit: None,
        helper: "Optional write only client secret encrypted under FSA_TOKEN_KEY for confidential browser clients. Leave blank for public PKCE clients or to preserve the stored secret.",
    },
    FieldSpec {
        section: "auth",
        path: "oidc.required_scopes",
        label: "Required OAuth2 scopes",
        kind: FieldKind::TextList,
        unit: None,
        helper: "Optional list of OAuth2 scopes (one per line, for example fsa:read) required on every inbound OIDC Bearer access token.",
    },
    FieldSpec {
        section: "auth",
        path: "oidc.username_claim",
        label: "Identity claim name",
        kind: FieldKind::Choice(&["email", "preferred_username", "sub"]),
        unit: None,
        helper: "JWT claim used to resolve the caller identity: email (default, rejects email_verified=false), preferred_username, or sub.",
    },
    FieldSpec {
        section: "auth",
        path: "oidc.allowed_domains",
        label: "Allowed email domains",
        kind: FieldKind::TextList,
        unit: None,
        helper: "Optional email domain allowlist (one per line). Leave both domain and email lists empty to allow any account issued by the trusted OIDC provider.",
    },
    FieldSpec {
        section: "auth",
        path: "oidc.allowed_emails",
        label: "Allowed emails",
        kind: FieldKind::TextList,
        unit: None,
        helper: "Optional individual email allowlist (one per line) accepted whatever their domain when domain filtering is active.",
    },
    FieldSpec {
        section: "auth",
        path: "oidc.extra_audiences",
        label: "Extra API bearer audiences",
        kind: FieldKind::TextList,
        unit: None,
        helper: "Additional aud values (one per line, for example a mobile client or alternate resource URI) accepted for API bearer tokens only, never for browser sign in.",
    },
    FieldSpec {
        section: "auth",
        path: "jwt.public_key_path",
        label: "JWT public key file path",
        kind: FieldKind::Text,
        unit: None,
        helper: "PEM file verifying external gateway RS256 JWTs. Changing to an unreadable path rejects gateway tokens on restart.",
    },
    FieldSpec {
        section: "auth",
        path: "jwt.public_keys",
        label: "Inline JWT public keys (PEM)",
        kind: FieldKind::PemList,
        unit: None,
        helper: "Additional PEM public keys (one PEM block per entry, separated by a blank line) checked before the file key for seamless key rotation. Malformed PEM blocks are refused.",
    },
    FieldSpec {
        section: "auth",
        path: "jwt.header",
        label: "Forwarded JWT header",
        kind: FieldKind::Text,
        unit: None,
        helper: "Header checked before Authorization for gateway signed JWTs (default X-Forwarded-Authorization).",
    },
    FieldSpec {
        section: "auth",
        path: "jwt.algorithms",
        label: "Accepted JWT algorithms",
        kind: FieldKind::TextList,
        unit: None,
        helper: "Allowed signature algorithms (one per line, default RS256). Weak or unsupported algorithms are rejected.",
    },
    FieldSpec {
        section: "auth",
        path: "jwt.audience",
        label: "Expected JWT audience (aud)",
        kind: FieldKind::OptText,
        unit: None,
        helper: "Optional aud claim required on external JWTs. Setting it rejects gateway tokens missing a matching aud.",
    },
    FieldSpec {
        section: "auth",
        path: "jwt.issuer",
        label: "Expected JWT issuer (iss)",
        kind: FieldKind::OptText,
        unit: None,
        helper: "Optional iss claim required on external JWTs. Mismatching issuer rejects all external tokens.",
    },
    FieldSpec {
        section: "auth",
        path: "jwt.username_claim",
        label: "JWT identity claim name",
        kind: FieldKind::Text,
        unit: None,
        helper: "Claim holding the caller's email identity (default email). Changing it mismatches existing project ACL rows.",
    },
    // ── infra ─────────────────────────────────────────────────────────────────
    FieldSpec {
        section: "infra",
        path: "meta.backend",
        label: "Metadata store backend",
        kind: FieldKind::Choice(&["sqlite", "postgres"]),
        unit: None,
        helper: "Relational backend storing project file trees (sqlite or postgres). Switching requires migrating data first with fsa migrate.",
    },
    FieldSpec {
        section: "infra",
        path: "meta.dir",
        label: "Metadata SQLite directory",
        kind: FieldKind::Text,
        unit: None,
        helper: "Folder holding per project SQLite metadata files. Moving without copying existing files fails the pre save check.",
    },
    FieldSpec {
        section: "infra",
        path: "meta.dsn",
        label: "Metadata PostgreSQL DSN",
        kind: FieldKind::Secret,
        unit: None,
        helper: "Write only PostgreSQL connection string for metadata store. Probed before save; leave blank to keep existing DSN.",
    },
    FieldSpec {
        section: "infra",
        path: "meta.schema",
        label: "Metadata PostgreSQL schema",
        kind: FieldKind::Text,
        unit: None,
        helper: "Schema name used in PostgreSQL (default public). Wrong schema hides existing project tables.",
    },
    FieldSpec {
        section: "infra",
        path: "meta.pool.max_connections",
        label: "Metadata pool max connections",
        kind: FieldKind::Int,
        unit: Some("connections"),
        helper: "Max pooled connections to the metadata database. Too high can exhaust PostgreSQL connection slots.",
    },
    FieldSpec {
        section: "infra",
        path: "meta.pool.acquire_timeout_secs",
        label: "Metadata pool acquire timeout",
        kind: FieldKind::Int,
        unit: Some("seconds"),
        helper: "Wait limit for a free metadata database connection before failing the request.",
    },
    FieldSpec {
        section: "infra",
        path: "blob.backend",
        label: "Blob store backend",
        kind: FieldKind::Choice(&["local", "s3", "minio"]),
        unit: None,
        helper: "Storage engine for file content blobs (local disk, s3 or minio). Moving requires copying all content addresses first.",
    },
    FieldSpec {
        section: "infra",
        path: "blob.dir",
        label: "Local blob directory",
        kind: FieldKind::Text,
        unit: None,
        helper: "Folder holding content addressed blob files when backend is local. Changing without copying loses access to stored blobs.",
    },
    FieldSpec {
        section: "infra",
        path: "blob.endpoint",
        label: "S3/MinIO endpoint URL",
        kind: FieldKind::Text,
        unit: None,
        helper: "Custom S3 or MinIO endpoint URL. Probed with a HEAD request before saving.",
    },
    FieldSpec {
        section: "infra",
        path: "blob.access_key",
        label: "S3/MinIO access key",
        kind: FieldKind::Secret,
        unit: None,
        helper: "Write only access key encrypted under the key file. Leave blank to keep existing key.",
    },
    FieldSpec {
        section: "infra",
        path: "blob.secret_key",
        label: "S3/MinIO secret key",
        kind: FieldKind::Secret,
        unit: None,
        helper: "Write only secret key encrypted under the key file. Leave blank to keep existing secret.",
    },
    FieldSpec {
        section: "infra",
        path: "blob.bucket_prefix",
        label: "S3 bucket prefix",
        kind: FieldKind::Text,
        unit: None,
        helper: "Prefix prepended to per project S3 bucket names. Changing it points away from existing buckets.",
    },
    FieldSpec {
        section: "infra",
        path: "blob.region",
        label: "S3 region",
        kind: FieldKind::Text,
        unit: None,
        helper: "AWS or S3 compatible region name (default us-east-1). Wrong region breaks request signing.",
    },
    FieldSpec {
        section: "infra",
        path: "git.backend",
        label: "Git index store backend",
        kind: FieldKind::Choice(&["sqlite", "postgres"]),
        unit: None,
        helper: "Relational store for Git refs and pack indexes (sqlite or postgres). Must hold migrated rows before switching.",
    },
    FieldSpec {
        section: "infra",
        path: "git.dsn",
        label: "Git PostgreSQL DSN",
        kind: FieldKind::Secret,
        unit: None,
        helper: "Write only PostgreSQL DSN for the Git index store. Leave blank to keep existing DSN.",
    },
    FieldSpec {
        section: "infra",
        path: "git.schema",
        label: "Git PostgreSQL schema",
        kind: FieldKind::Text,
        unit: None,
        helper: "PostgreSQL schema name for Git index tables (default public).",
    },
    FieldSpec {
        section: "infra",
        path: "git.pool.max_connections",
        label: "Git pool max connections",
        kind: FieldKind::Int,
        unit: Some("connections"),
        helper: "Maximum connections in the Git store pool.",
    },
    FieldSpec {
        section: "infra",
        path: "git.pool.acquire_timeout_secs",
        label: "Git pool acquire timeout",
        kind: FieldKind::Int,
        unit: Some("seconds"),
        helper: "Wait limit for a Git store database connection.",
    },
    FieldSpec {
        section: "infra",
        path: "oauth.backend",
        label: "OAuth token store backend",
        kind: FieldKind::Choice(&["sqlite", "postgres"]),
        unit: None,
        helper: "Relational store for encrypted Git remote OAuth tokens (sqlite or postgres).",
    },
    FieldSpec {
        section: "infra",
        path: "oauth.dsn",
        label: "OAuth PostgreSQL DSN",
        kind: FieldKind::Secret,
        unit: None,
        helper: "Write only PostgreSQL DSN for the OAuth token store. Leave blank to keep existing DSN.",
    },
    FieldSpec {
        section: "infra",
        path: "oauth.schema",
        label: "OAuth PostgreSQL schema",
        kind: FieldKind::Text,
        unit: None,
        helper: "PostgreSQL schema name for OAuth token tables (default public).",
    },
    FieldSpec {
        section: "infra",
        path: "oauth.pool.max_connections",
        label: "OAuth pool max connections",
        kind: FieldKind::Int,
        unit: Some("connections"),
        helper: "Maximum connections in the OAuth store pool.",
    },
    FieldSpec {
        section: "infra",
        path: "oauth.pool.acquire_timeout_secs",
        label: "OAuth pool acquire timeout",
        kind: FieldKind::Int,
        unit: Some("seconds"),
        helper: "Wait limit for an OAuth store database connection.",
    },
    FieldSpec {
        section: "backup",
        path: "enabled",
        label: "Enable scheduled backup",
        kind: FieldKind::Bool,
        unit: None,
        helper: "Starts backups on schedule. It needs an endpoint, a bucket and both keys, otherwise the change is refused.",
    },
    FieldSpec {
        section: "backup",
        path: "interval_hours",
        label: "Backup interval",
        kind: FieldKind::Int,
        unit: Some("hours"),
        helper: "Hours between the start of two backups, 1 to 8760. A long interval means more work lost after a failure.",
    },
    FieldSpec {
        section: "backup",
        path: "keep",
        label: "Snapshots kept",
        kind: FieldKind::Int,
        unit: Some("snapshots"),
        helper: "Newest snapshots kept after a successful backup, 1 to 365. Older ones are deleted for good.",
    },
    FieldSpec {
        section: "backup",
        path: "include_files",
        label: "Include files",
        kind: FieldKind::Bool,
        unit: None,
        helper: "Copies the file contents too. Without it a restore brings back the records but no file content.",
    },
    FieldSpec {
        section: "backup",
        path: "endpoint",
        label: "S3 or MinIO endpoint",
        kind: FieldKind::Text,
        unit: None,
        helper: "URL of the object store. A MinIO on the same host does not protect from losing that host.",
    },
    FieldSpec {
        section: "backup",
        path: "region",
        label: "S3 region",
        kind: FieldKind::Text,
        unit: None,
        helper: "Region sent to the object store. A wrong one makes a hosted S3 refuse every request.",
    },
    FieldSpec {
        section: "backup",
        path: "bucket",
        label: "Bucket",
        kind: FieldKind::Text,
        unit: None,
        helper: "Existing bucket that receives the backups. A missing bucket makes every backup fail.",
    },
    FieldSpec {
        section: "backup",
        path: "folder",
        label: "Folder",
        kind: FieldKind::Text,
        unit: None,
        helper: "Prefix inside the bucket. Two servers sharing one folder delete the snapshots of each other.",
    },
    FieldSpec {
        section: "backup",
        path: "access_key",
        label: "Backup access key",
        kind: FieldKind::Secret,
        unit: None,
        helper: "Write only access key encrypted under the key file. Leave blank to keep the existing key.",
    },
    FieldSpec {
        section: "backup",
        path: "secret_key",
        label: "Backup secret key",
        kind: FieldKind::Secret,
        unit: None,
        helper: "Write only secret key encrypted under the key file. Leave blank to keep the existing secret.",
    },
    FieldSpec {
        section: "drive",
        path: "enabled",
        label: "Enable Google Drive",
        kind: FieldKind::Bool,
        unit: None,
        helper: "Shows the connect button and allows linked folders. It needs a client id and a client secret, otherwise the change is refused.",
    },
    FieldSpec {
        section: "drive",
        path: "client_id",
        label: "Google client id",
        kind: FieldKind::Text,
        unit: None,
        helper: "OAuth client id from Google Cloud Console (type Web application, Drive API enabled). Add the redirect URL shown on the Google Drive screen, ending in /app/drive/callback.",
    },
    FieldSpec {
        section: "drive",
        path: "client_secret",
        label: "Google client secret",
        kind: FieldKind::Secret,
        unit: None,
        helper: "Write only secret of the OAuth client, encrypted under the key file. Leave blank to keep the existing secret.",
    },
    FieldSpec {
        section: "drive",
        path: "interval_hours",
        label: "Automatic sync interval",
        kind: FieldKind::Int,
        unit: Some("hours"),
        helper: "Hours between two automatic syncs of each linked folder, 0 to 8760. 0 means manual only.",
    },
    FieldSpec {
        section: "drive",
        path: "max_file_mb",
        label: "Largest file copied",
        kind: FieldKind::Int,
        unit: Some("MB"),
        helper: "Files above this size are skipped and listed in the sync summary, 1 to 2048. Large files use memory and project quota.",
    },
    FieldSpec {
        section: "sharepoint",
        path: "enabled",
        label: "Enable SharePoint",
        kind: FieldKind::Bool,
        unit: None,
        helper: "Shows the connect button and allows linked SharePoint folders.",
    },
    FieldSpec {
        section: "sharepoint",
        path: "client_id",
        label: "Application (client) id",
        kind: FieldKind::Text,
        unit: None,
        helper: "A public client, no secret. Empty uses the Microsoft Office client (d3590ed6-52b3-4102-aeff-aad2292ab01c), the one mcp-sharepoint and outlook-tool use: people sign in with a code on microsoft.com/devicelogin. A locked down tenant may refuse it; then register your own public client with Allow public client flows.",
    },
    FieldSpec {
        section: "sharepoint",
        path: "tenant",
        label: "Tenant",
        kind: FieldKind::Text,
        unit: None,
        helper: "Directory (tenant) id or domain that signs people in. Empty means common: any work or school account. A wrong tenant makes every sign in fail.",
    },
    FieldSpec {
        section: "sharepoint",
        path: "max_file_mb",
        label: "Largest file copied",
        kind: FieldKind::Int,
        unit: Some("MB"),
        helper: "Files above this size are skipped and listed in the sync summary, 1 to 2048. Large files use memory and project quota.",
    },
];

/// Fields kept for files and databases written before the model registry (SPEC-0102): still read
/// and still valid, but no longer shown or sent by the screen. The text embedding fallback of
/// `search`; the models themselves live in Models (SPEC-0140).
const LEGACY: &[(&str, &str)] = &[
    ("search", "embedding.endpoint"),
    ("search", "embedding.model"),
    ("search", "embedding.api_key_env"),
    ("search", "embedding.dimensions"),
];

/// A field that only matters for some values of a choice of its section: `(section, path
/// prefix, the choice, the values that show it)`. The window shows it only then.
const WHEN: &[(&str, &str, &str, &[&str])] = &[
    ("doc_service", "cli.", "mode", &["cli"]),
    ("doc_service", "api.", "mode", &["api"]),
    ("infra", "meta.dir", "meta.backend", &["sqlite"]),
    ("infra", "meta.dsn", "meta.backend", &["postgres"]),
    ("infra", "meta.schema", "meta.backend", &["postgres"]),
    ("infra", "meta.pool.", "meta.backend", &["postgres"]),
    ("infra", "git.dsn", "git.backend", &["postgres"]),
    ("infra", "git.schema", "git.backend", &["postgres"]),
    ("infra", "git.pool.", "git.backend", &["postgres"]),
    ("infra", "oauth.dsn", "oauth.backend", &["postgres"]),
    ("infra", "oauth.schema", "oauth.backend", &["postgres"]),
    ("infra", "oauth.pool.", "oauth.backend", &["postgres"]),
    ("infra", "blob.dir", "blob.backend", &["local"]),
    ("infra", "blob.endpoint", "blob.backend", &["s3", "minio"]),
    ("infra", "blob.access_key", "blob.backend", &["s3", "minio"]),
    ("infra", "blob.secret_key", "blob.backend", &["s3", "minio"]),
    ("infra", "blob.bucket_prefix", "blob.backend", &["s3", "minio"]),
    ("infra", "blob.region", "blob.backend", &["s3", "minio"]),
];

/// The choice that decides whether `spec` is shown, and the values that show it.
pub fn visible_when(spec: &FieldSpec) -> Option<(&'static str, &'static [&'static str])> {
    WHEN.iter()
        .find(|(s, prefix, _, _)| *s == spec.section && spec.path.starts_with(prefix))
        .map(|(_, _, choice, values)| (*choice, *values))
}

/// Whether `spec` matters for the choice stored in `value` (a field with no condition always does).
pub fn applies(spec: &FieldSpec, value: &Value) -> bool {
    match visible_when(spec) {
        Some((choice, values)) => {
            get_path(value, choice).and_then(Value::as_str).is_some_and(|c| values.contains(&c))
        }
        None => true,
    }
}

pub fn is_legacy(spec: &FieldSpec) -> bool {
    LEGACY.iter().any(|(s, p)| *s == spec.section && *p == spec.path)
}

/// The fields the screen shows and posts: every field of the section but the legacy ones.
pub fn shown_in_section(section: &str) -> Vec<&'static FieldSpec> {
    for_section(section).into_iter().filter(|f| !is_legacy(f)).collect()
}

pub fn for_section(section: &str) -> Vec<&'static FieldSpec> {
    FIELDS.iter().filter(|f| f.section == section).collect()
}

/// Inserts a JSON value at a dotted path (creating intermediate JSON objects as needed).
fn insert_path(root: &mut Map<String, Value>, path: &str, val: Value) {
    let parts: Vec<&str> = path.split('.').collect();
    let mut cur = root;
    for seg in &parts[..parts.len() - 1] {
        let entry = cur.entry((*seg).to_string()).or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        cur = entry.as_object_mut().expect("object");
    }
    cur.insert(parts[parts.len() - 1].to_string(), val);
}

/// Reads a JSON value at a dotted path.
pub fn get_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = root;
    for seg in path.split('.') {
        cur = cur.get(seg)?;
    }
    Some(cur)
}

/// Converts submitted HTML form fields (`f.<path>`, `s.<path>`, `c.<path>`) into a JSON patch
/// object for `tools::settings::set_setting`.
pub fn build_patch_from_form(section: &str, form: &HashMap<String, String>) -> Result<Value> {
    if !SECTIONS.contains(&section) {
        return Err(ToolError::invalid_argument(format!("unknown setting section '{section}'")));
    }
    let mut out = Map::new();
    for spec in shown_in_section(section) {
        let fk = format!("f.{}", spec.path);
        match spec.kind {
            FieldKind::Bool => {
                // Hidden input sends "0" and checkbox sends "1" (or "on"/"true"); if present,
                // parse cleanly. When omitted from a partial form, treat as false only when
                // the form carries the sentinel or any typed field.
                let checked = form
                    .get(&fk)
                    .map(|v| matches!(v.as_str(), "1" | "true" | "on"))
                    .unwrap_or(false);
                insert_path(&mut out, spec.path, Value::Bool(checked));
            }
            FieldKind::Int => {
                let raw = form.get(&fk).map(|s| s.trim()).unwrap_or("");
                let n: i64 = raw.parse().map_err(|_| {
                    ToolError::invalid_argument(format!(
                        "{} ({}) must be a whole number",
                        spec.label, spec.path
                    ))
                })?;
                insert_path(&mut out, spec.path, Value::Number(n.into()));
            }
            FieldKind::OptInt => {
                let raw = form.get(&fk).map(|s| s.trim()).unwrap_or("");
                if raw.is_empty() {
                    insert_path(&mut out, spec.path, Value::Null);
                } else {
                    let n: i64 = raw.parse().map_err(|_| {
                        ToolError::invalid_argument(format!(
                            "{} ({}) must be a whole number or empty",
                            spec.label, spec.path
                        ))
                    })?;
                    insert_path(&mut out, spec.path, Value::Number(n.into()));
                }
            }
            FieldKind::Text | FieldKind::Choice(_) => {
                let raw = form.get(&fk).cloned().unwrap_or_default();
                insert_path(&mut out, spec.path, Value::String(raw));
            }
            FieldKind::OptText => {
                let raw = form.get(&fk).map(|s| s.trim()).unwrap_or("");
                if raw.is_empty() {
                    insert_path(&mut out, spec.path, Value::Null);
                } else {
                    insert_path(&mut out, spec.path, Value::String(raw.to_string()));
                }
            }
            FieldKind::TextList => {
                let raw = form.get(&fk).map(String::as_str).unwrap_or("");
                let items: Vec<Value> = raw
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(|l| Value::String(l.to_string()))
                    .collect();
                insert_path(&mut out, spec.path, Value::Array(items));
            }
            FieldKind::PemList => {
                let raw = form.get(&fk).map(String::as_str).unwrap_or("");
                let items: Vec<Value> =
                    split_pem_blocks(raw).into_iter().map(Value::String).collect();
                insert_path(&mut out, spec.path, Value::Array(items));
            }
            FieldKind::FreeMap => {
                let raw = form.get(&fk).map(|s| s.trim()).unwrap_or("");
                let text = if raw.is_empty() { "{}" } else { raw };
                let parsed: Value = serde_json::from_str(text).map_err(|e| {
                    ToolError::invalid_argument(format!(
                        "{} ({}) must be a valid JSON object: {e}",
                        spec.label, spec.path
                    ))
                })?;
                if !parsed.is_object() {
                    return Err(ToolError::invalid_argument(format!(
                        "{} ({}) must be a JSON object",
                        spec.label, spec.path
                    )));
                }
                insert_path(&mut out, spec.path, parsed);
            }
            FieldKind::Secret => {
                let sk = format!("s.{}", spec.path);
                let ck = format!("c.{}", spec.path);
                let clear = form
                    .get(&ck)
                    .map(|v| matches!(v.as_str(), "1" | "true" | "on"))
                    .unwrap_or(false);
                let typed = form.get(&sk).map(|s| s.trim()).unwrap_or("");
                if !typed.is_empty() {
                    insert_path(&mut out, spec.path, Value::String(typed.to_string()));
                } else if clear {
                    insert_path(&mut out, spec.path, Value::String(String::new()));
                }
                // Blank without clear checkbox: omit key so existing stored secret is preserved!
            }
        }
    }
    Ok(Value::Object(out))
}

/// Splits a textarea into multi line PEM blocks (or non empty blank line separated entries),
/// preserving internal newlines of each `-----BEGIN ...-----` block.
pub fn split_pem_blocks(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut blocks = Vec::new();
    let mut cur = Vec::new();
    for line in raw.lines() {
        let l = line.trim_end_matches('\r');
        if l.trim().is_empty() {
            if !cur.is_empty() {
                blocks.push(cur.join("\n"));
                cur.clear();
            }
            continue;
        }
        cur.push(l);
        if l.trim().starts_with("-----END ") && l.trim().ends_with("-----") {
            blocks.push(cur.join("\n"));
            cur.clear();
        }
    }
    if !cur.is_empty() {
        blocks.push(cur.join("\n"));
    }
    blocks
}

/// Builds a minimal patch containing ONLY the fields whose value differs from `current`
/// (plus any explicitly submitted or cleared secret), so saving one setting never trips
/// validation rules on untouched keys or pollutes the `setting_change` audit log.
pub fn build_diff_patch_from_form(
    section: &str,
    form: &HashMap<String, String>,
    current: &Value,
) -> Result<Value> {
    let full = build_patch_from_form(section, form)?;
    let mut diff = Map::new();
    for spec in for_section(section) {
        if let Some(new_v) = get_path(&full, spec.path)
            && (spec.kind == FieldKind::Secret || get_path(current, spec.path) != Some(new_v))
        {
            insert_path(&mut diff, spec.path, new_v.clone());
        }
    }
    Ok(Value::Object(diff))
}

/// Collects every leaf dotted path from a serialized section value (treating `git.hosts` as one
/// `FreeMap` leaf). Used by the exhaustive drift guard test.
#[cfg(test)]
pub(crate) fn collect_leaf_paths(section: &str, v: &Value) -> BTreeSet<String> {
    fn walk(section: &str, prefix: &str, v: &Value, out: &mut BTreeSet<String>) {
        if section == "git" && prefix == "hosts" {
            out.insert(prefix.to_string());
            return;
        }
        match v {
            Value::Object(map) => {
                for (k, child) in map {
                    let next = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                    walk(section, &next, child, out);
                }
            }
            _ => {
                if !prefix.is_empty() {
                    out.insert(prefix.to_string());
                }
            }
        }
    }
    let mut out = BTreeSet::new();
    walk(section, "", v, &mut out);
    out
}

#[cfg(test)]
mod when_tests {
    use super::*;

    /// Every condition names a real field of its section and a real choice of that section.
    #[test]
    fn e2e_0143_w_001_every_condition_points_at_a_real_choice_and_real_values() {
        for (section, prefix, choice, values) in WHEN {
            assert!(
                FIELDS.iter().any(|f| f.section == *section && f.path.starts_with(prefix)),
                "{section} {prefix}: no such field"
            );
            let selector = FIELDS
                .iter()
                .find(|f| f.section == *section && f.path == *choice)
                .unwrap_or_else(|| panic!("{section}: no choice {choice}"));
            let FieldKind::Choice(options) = selector.kind else {
                panic!("{section}.{choice} is not a choice")
            };
            for v in *values {
                assert!(options.contains(v), "{section}.{choice} has no value {v}");
            }
        }
    }

    #[test]
    fn e2e_0143_w_002_a_field_with_no_condition_always_applies() {
        let spec = FIELDS.iter().find(|f| f.section == "doc_service" && f.path == "mode").unwrap();
        assert!(applies(spec, &serde_json::json!({})));
    }
}
