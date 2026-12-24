//! Additive, not-yet-routed rmcp server: one `#[tool]` method per `fs.*` tool.
//!
//! This is step one of SPEC-0013 (US-0003): every method below calls the exact
//! same `core::fs_ops` function, in the exact same order (authorize, normalize,
//! call the engine), that the equivalent handler in `crate::tools::{read,write,
//! edit,search,listing,metadata,lifecycle,document}` registers today through the
//! old hand-rolled `ToolRegistry`. No operation logic is reimplemented here: this
//! module only owns the rmcp dispatch wrapper (`#[tool_router]` / `#[tool]`).
//!
//! Nothing in this file is wired into any route yet (that is US-0008); it is
//! dead code until then, hence the module-level allow.

#![allow(dead_code)]

use std::sync::Arc;

use futures::future::BoxFuture;
use rmcp::ErrorData;
use rmcp::handler::server::router::tool::{ToolRoute, ToolRouter};
use rmcp::handler::server::tool::ToolCallContext;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResponse, CallToolResult, ContentBlock};
use rmcp::{tool, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::core::fs_ops;
use crate::errors::ToolError;
use crate::search::indexer;
use crate::state::AppState;
use crate::storage::VolumeClient;
use crate::storage::admin::validate_project_id;
use crate::tools::registry_support::{Args, ToolCtx, ToolRegistry};

/// Server name advertised by `initialize`, matching the old hand-rolled transport.
const SERVER_NAME: &str = "fsa";
use crate::util::normalize_identity;

/// Turn a tool's `Result<Value, ToolError>` into the two MCP outcomes, with the
/// exact same error text the old SSE transport renders
/// (`An error occurred invoking '<tool>': <CODE>: <message>`).
fn to_call_result(
    tool: &str,
    result: Result<Value, ToolError>,
) -> Result<CallToolResult, ErrorData> {
    match result {
        Ok(v) => Ok(CallToolResult::success(vec![ContentBlock::text(
            serde_json::to_string(&v).expect("tool result must serialize"),
        )])),
        Err(e) => {
            // The one place a refused tool call is logged (INFO for a 4xx, ERROR for a
            // 5xx); the line carries the error's display only, never the arguments.
            crate::logging::log_tool_failure(tool, &e);
            Ok(CallToolResult::error(vec![ContentBlock::text(format!(
                "An error occurred invoking '{tool}': {e}"
            ))]))
        }
    }
}

/// SPEC-0027 DEC-003: route every tool of each enabled optional family
/// through that family's own production `register()`, so the served schema is
/// byte for byte the one `/api/swagger.json` reads from `catalog()`, and a
/// call runs the family's handler (which authorizes `mount_id` itself).
/// A disabled family adds no route, so its calls answer `tool not found`.
fn add_optional_families(router: &mut ToolRouter<McpServer>, config: &crate::config::ServerConfig) {
    let mut registry = ToolRegistry::new();
    if config.web.enabled {
        crate::tools::web::register(&mut registry, &config.web);
    }
    if config.context7.enabled {
        crate::tools::context7::register(&mut registry, &config.context7);
    }
    if config.sqlite.enabled {
        crate::tools::sqlite::register(&mut registry, &config.sqlite);
    }
    if config.db.enabled {
        crate::tools::db::register(&mut registry, &config.db);
    }
    if config.doc.enabled {
        crate::tools::doc::register(&mut registry, &config.doc);
    }
    // One registry per server, shared by every route it backs.
    let registry = Arc::new(registry);
    for name in registry.names() {
        // `add_route` replaces a route of the same name silently, so a family
        // tool must never reuse a contract tool's name (guarded by a test too).
        debug_assert!(
            !router.has_route(name),
            "optional tool '{name}' would shadow a contract tool"
        );
        let schema = &registry.resolve(name).expect("listed name resolves").schema;
        // The rmcp `Tool` is deserialized from the family's own `tools/list`
        // entry, so name, description, input schema and annotations cannot drift.
        let tool: rmcp::model::Tool = serde_json::from_value(schema.to_list_entry())
            .expect("a ToolSchema list entry is a valid MCP tool");
        let registry = registry.clone();
        router.add_route(ToolRoute::new_dyn(tool, move |ctx: ToolCallContext<'_, McpServer>| {
            let registry = registry.clone();
            let name = ctx.name.to_string();
            let server = ctx.service;
            let tool_ctx = ToolCtx { person: server.person.clone(), state: server.state.clone() };
            let args = Args::new(ctx.arguments.map(Value::Object).unwrap_or(Value::Null));
            let call: BoxFuture<'_, Result<CallToolResponse, ErrorData>> = Box::pin(async move {
                let result = registry
                    .call(&name, tool_ctx, args)
                    .await
                    .ok_or_else(|| ErrorData::invalid_params("tool not found", None))?;
                to_call_result(&name, result).map(Into::into)
            });
            call
        }));
    }
}

const SECONDS_PER_DAY: f64 = 86_400.0;

/// Parses `project.deleted_at` (RFC 3339, the format [`crate::util::now_iso`]
/// writes) into fractional Unix seconds, for `admin.list_deleted_projects`'s
/// countdown.
fn parse_deleted_at(iso: &str) -> Result<f64, ToolError> {
    chrono::DateTime::parse_from_rfc3339(iso)
        .map(|dt| dt.timestamp_micros() as f64 / 1_000_000.0)
        .map_err(|e| ToolError::internal(format!("invalid deleted_at timestamp '{iso}': {e}")))
}

/// Per-connection MCP server: the identity (`person`) is fixed for the lifetime
/// of this instance, exactly like `ToolCtx` is fixed for the lifetime of one
/// tool call today.
#[derive(Clone)]
pub struct McpServer {
    state: Arc<AppState>,
    person: String,
    tool_router: ToolRouter<Self>,
}

impl McpServer {
    pub fn new(state: Arc<AppState>, person: String) -> Self {
        let mut tool_router = Self::tool_router();
        // SPEC-0027 DEC-001: a disabled subsystem is not served at all, so
        // `tools/list` omits it and `tools/call` answers `tool not found`
        // before any handler runs. Membership alone never gated git (CWE-284).
        // The static `tool_router()` stays the full catalog (DEC-002).
        let disabled: Vec<&str> = [
            (!state.config.git.enabled).then_some("git."),
            (!state.config.search.enabled).then_some("search."),
        ]
        .into_iter()
        .flatten()
        .collect();
        let unserved: Vec<String> = tool_router
            .list_all()
            .into_iter()
            .map(|t| t.name.to_string())
            .filter(|n| disabled.iter().any(|p| n.starts_with(p)))
            .collect();
        for name in &unserved {
            tool_router.remove_route(name);
        }
        add_optional_families(&mut tool_router, &state.config);
        // Test-only (US-0008, DT-004): the extra router lives in its own
        // `#[cfg(test)]`-gated `impl` block below, so the whole item (macro
        // expansion included) is absent from a non-test build, not merely
        // the generated tool call branch.
        #[cfg(test)]
        {
            tool_router += Self::test_tool_router();
        }
        Self { state, person, tool_router }
    }

    /// Per-call `git.*` context: the `(person, state)` pair handed directly to
    /// the extracted `crate::tools::git`/`git_auth`/`git_pr` functions (US-0011).
    fn git_ctx(&self) -> ToolCtx {
        ToolCtx { person: self.person.clone(), state: self.state.clone() }
    }

    /// Port of `crate::tools::volume`: authorize, then open the volume.
    async fn volume(&self, mount_id: &str) -> Result<Arc<VolumeClient>, ToolError> {
        self.state.authorize(mount_id, &self.person).await?;
        self.state.stores.client(mount_id).await
    }

    /// Port of `crate::tools::authorize_only`.
    async fn authorize_only(&self, mount_id: &str) -> Result<(), ToolError> {
        self.state.authorize(mount_id, &self.person).await
    }

    /// Port of `crate::tools::norm`.
    fn norm(&self, raw: &str) -> Result<String, ToolError> {
        self.state.safety.normalize_path(raw)
    }
}

// ── parameter structs, one per tool, field order/defaults per TOOL_CONTRACT.txt ──

fn def_true() -> bool {
    true
}
fn def_false() -> bool {
    false
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReadArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path within the volume, e.g. /src/app.py.
    pub path: String,
    /// 0-based line offset to start reading from.
    #[serde(default)]
    pub offset_lines: i64,
    /// Maximum number of lines to return.
    #[serde(default = "def_limit_lines")]
    pub limit_lines: i64,
    /// Prefix each line with its 1-based line number.
    #[serde(default = "def_true")]
    pub line_numbered: bool,
}
fn def_limit_lines() -> i64 {
    2000
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReadBytesArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path within the volume.
    pub path: String,
    /// 0-based byte offset to start reading from.
    #[serde(default)]
    pub offset_bytes: i64,
    /// Maximum number of bytes to return.
    #[serde(default = "def_length_bytes")]
    pub length_bytes: i64,
}
fn def_length_bytes() -> i64 {
    65536
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReadLinesArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path within the volume.
    pub path: String,
    /// First 1-based line to return (inclusive).
    pub start_line: i64,
    /// Last 1-based line to return (inclusive).
    pub end_line: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReadSectionArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path within the volume.
    pub path: String,
    /// 1-based line whose indentation block is returned.
    pub anchor_line: i64,
    /// Maximum number of lines to return for the block.
    #[serde(default = "def_max_lines_200")]
    pub max_lines: i64,
}
fn def_max_lines_200() -> i64 {
    200
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReadManyArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX paths to read, one entry per file.
    pub paths: Vec<String>,
    /// Maximum number of lines returned per file.
    #[serde(default = "def_per_file_cap_lines")]
    pub per_file_cap_lines: i64,
}
fn def_per_file_cap_lines() -> i64 {
    500
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct HeadTailArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path within the volume.
    pub path: String,
    /// Number of lines to return.
    #[serde(default = "def_lines_20")]
    pub lines: i64,
}
fn def_lines_20() -> i64 {
    20
}
fn def_trash_list_limit() -> i64 {
    200
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct PathOnlyArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path within the volume.
    pub path: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct WriteArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path within the volume, e.g. /src/app.py.
    pub path: String,
    /// Full text content to write to the file.
    pub content: String,
    /// Allow overwriting an existing file (default no-clobber).
    #[serde(default)]
    pub overwrite: bool,
    /// Create missing parent directories.
    #[serde(default = "def_true")]
    pub create_parents: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AppendArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path within the volume.
    pub path: String,
    /// Text content to append at the end of the file.
    pub content: String,
    /// Create the file if it does not exist.
    #[serde(default)]
    pub create: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CreateEmptyArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path of the file to create.
    pub path: String,
    /// Succeed silently if the file already exists.
    #[serde(default)]
    pub exist_ok: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct WriteBytesArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path within the volume.
    pub path: String,
    /// File content, base64 encoded.
    pub base64: String,
    /// Allow overwriting an existing file (default no-clobber).
    #[serde(default)]
    pub overwrite: bool,
    /// Create missing parent directories.
    #[serde(default = "def_true")]
    pub create_parents: bool,
    /// Also convert the document through the configured document service and keep its text, images, tables and headings as metadata (no .md file is written).
    /// Supported for PowerPoint, Word, PDF, audio and video only.
    #[serde(default)]
    pub trigger_documentation_service: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct EditArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path within the volume.
    pub path: String,
    /// Exact text to find; must be unique unless replace_all is set.
    pub old_string: String,
    /// Replacement text substituted for old_string.
    pub new_string: String,
    /// Replace every occurrence instead of requiring a unique match.
    #[serde(default)]
    pub replace_all: bool,
    /// Return the diff without writing changes.
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct MultiEditArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path within the volume.
    pub path: String,
    /// Ordered edits (old_string, new_string, replace_all) applied atomically.
    #[schemars(schema_with = "multi_edit_edits_schema")]
    pub edits: Value,
    /// Return the diff without writing changes.
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchReplaceArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path within the volume.
    pub path: String,
    /// Multi-line block of text to locate.
    pub search_block: String,
    /// Multi-line block that replaces search_block.
    pub replace_block: String,
    /// Allow whitespace tolerant (fuzzy) matching of search_block.
    #[serde(default)]
    pub fuzzy: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct InsertAtLineArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path within the volume.
    pub path: String,
    /// 1-based line number to insert content before.
    pub line: i64,
    /// Text content to insert.
    pub content: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ApplyPatchArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Multi-file V4A patch text to apply within the volume.
    pub patch_text: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GlobArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Glob pattern to match file paths, e.g. **/*.cs.
    pub pattern: String,
    /// Absolute POSIX directory to search under.
    #[serde(default = "def_root")]
    pub root: String,
    /// Glob patterns whose matches are excluded from results.
    #[serde(default)]
    pub exclude_patterns: ExcludePatterns,
}
fn def_root() -> String {
    "/".to_string()
}

/// Hand-written to match the frozen contract exactly: an array of edit specs,
/// each with no `required` list, matching `inputSchema` round-tripped from a
/// JSON-typed `edits` field rather than a strongly-typed one.
/// A glob exclusion list whose frozen contract schema carries no `type` or
/// `items`, only `default: null`: the old hand-written contract never
/// constrained this field's shape, and the real default (empty, not null) is
/// deliberately NOT what the schema advertises. A custom `Serialize` that
/// always writes `null` is how `schemars`' struct-level default insertion is
/// made to reproduce exactly that, while `Deserialize` still defaults a
/// missing or null field to an empty list for real use.
#[derive(Debug, Default, Deserialize)]
pub struct ExcludePatterns(#[serde(deserialize_with = "deserialize_opt_vec")] pub Vec<String>);

fn deserialize_opt_vec<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<Vec<String>>::deserialize(deserializer)?.unwrap_or_default())
}

impl Serialize for ExcludePatterns {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_none()
    }
}

impl JsonSchema for ExcludePatterns {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "ExcludePatterns".into()
    }

    fn json_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::Schema::from(serde_json::Map::new())
    }
}

fn multi_edit_edits_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::Schema::try_from(serde_json::json!({
        "type": "array",
        "items": {
            "type": "object",
            "properties": {
                "old_string": {"type": "string"},
                "new_string": {"type": "string"},
                "replace_all": {"type": "boolean"}
            }
        }
    }))
    .expect("valid literal schema")
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GrepArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Search pattern; regex or literal depending on regex.
    pub pattern: String,
    /// Absolute POSIX directory to search under.
    #[serde(default = "def_root")]
    pub root: String,
    /// Glob limiting which files are searched.
    #[serde(default)]
    pub include_glob: Option<String>,
    /// Glob excluding files from the search.
    #[serde(default)]
    pub exclude_glob: Option<String>,
    /// Treat pattern as a regex when true, else a literal string.
    #[serde(default = "def_true")]
    pub regex: bool,
    /// Match case sensitively.
    #[serde(default = "def_true")]
    pub case_sensitive: bool,
    /// Output mode: files, content, or count.
    #[serde(default = "def_content")]
    pub output_mode: String,
    /// Lines of context around each match (content mode).
    #[serde(default)]
    pub context_lines: i64,
    /// Maximum number of matches to return.
    #[serde(default = "def_max_matches")]
    pub max_matches: i64,
}
fn def_content() -> String {
    "content".to_string()
}
fn def_max_matches() -> i64 {
    100
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FindDefinitionArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Symbol name to locate the definition of.
    pub name: String,
    /// Absolute POSIX directory to search under.
    #[serde(default = "def_root")]
    pub root: String,
    /// Optional symbol kind filter, e.g. function, class, method.
    #[serde(default)]
    pub kind: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct FindReferencesArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Identifier name to find references to.
    pub name: String,
    /// Absolute POSIX directory to search under.
    #[serde(default = "def_root")]
    pub root: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListDirArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX directory to list.
    #[serde(default = "def_root")]
    pub path: String,
    /// Include dotfiles (names starting with a period).
    #[serde(default)]
    pub include_hidden: bool,
    /// Sort order: name or size.
    #[serde(default = "def_name")]
    pub sort_by: String,
    /// Include size and mtime for each entry.
    #[serde(default)]
    pub with_sizes: bool,
}
fn def_name() -> String {
    "name".to_string()
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TreeArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX directory to walk from.
    #[serde(default = "def_root")]
    pub path: String,
    /// Maximum recursion depth to descend.
    #[serde(default = "def_max_depth")]
    pub max_depth: i64,
    /// Glob patterns whose matches are pruned from the tree.
    #[serde(default)]
    pub exclude_patterns: ExcludePatterns,
    /// Include size for each file node.
    #[serde(default)]
    pub with_sizes: bool,
}
fn def_max_depth() -> i64 {
    3
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct HashArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path within the volume.
    pub path: String,
    /// Hash algorithm: md5, sha1, sha256, or sha512.
    #[serde(default = "def_sha256")]
    pub algo: String,
}
fn def_sha256() -> String {
    "sha256".to_string()
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DiffFilesArgs {
    /// Project/volume id of the old side.
    pub mount_id_a: String,
    /// Absolute POSIX path of the old side within its volume.
    pub path_a: String,
    /// Project/volume id of the new side.
    pub mount_id_b: String,
    /// Absolute POSIX path of the new side within its volume.
    pub path_b: String,
    /// Optional. Number of unchanged lines shown around each change, a whole number from 0 to 10000000. Default 3.
    #[serde(default)]
    pub context_lines: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct MkdirArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path of the directory to create.
    pub path: String,
    /// Create missing parent directories.
    #[serde(default = "def_true")]
    pub parents: bool,
    /// Succeed silently if the directory already exists.
    #[serde(default = "def_true")]
    pub exist_ok: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeleteArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path to delete.
    pub path: String,
    /// Required to delete a non-empty directory.
    #[serde(default)]
    pub recursive: bool,
    /// Move to trash instead of hard deleting.
    #[serde(default = "def_true")]
    pub trash: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct MoveArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX source path to move.
    pub source: String,
    /// Absolute POSIX destination path.
    pub destination: String,
    /// Allow overwriting an existing destination (default no-clobber).
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CopyArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX source path to copy.
    pub source: String,
    /// Absolute POSIX destination path.
    pub destination: String,
    /// Allow overwriting an existing destination (default no-clobber).
    #[serde(default)]
    pub overwrite: bool,
    /// Required to copy a directory tree.
    #[serde(default)]
    pub recursive: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct MountOnlyArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
}

// ── git.auth*/git.pr_* parameter structs ──────────────────────────────

fn def_pr_state() -> String {
    "open".to_string()
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitAuthArgs {
    /// OAuth provider, github or gitlab.
    pub provider: String,
    /// Host to authenticate against; defaults to the provider's public host.
    #[serde(default)]
    pub host: Option<String>,
    /// Base URL of a self-hosted GitLab instance.
    #[serde(default)]
    pub instance_url: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitAuthRevokeArgs {
    /// OAuth provider, github or gitlab.
    #[serde(default)]
    pub provider: Option<String>,
    /// Host to revoke the token for.
    #[serde(default)]
    pub host: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitAuthStatusArgs {
    /// OAuth provider, github or gitlab.
    #[serde(default)]
    pub provider: Option<String>,
    /// Host to check the status for.
    #[serde(default)]
    pub host: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitTokenSetArgs {
    /// Host the token belongs to, as declared in git.hosts.
    pub host: String,
    /// Personal access token value. Never echoed back.
    pub token: String,
    /// Expiry timestamp for the token, if known.
    #[serde(default)]
    pub expires_at: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitPrCreateArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Base branch the pull request merges into.
    pub base: String,
    /// Head branch carrying the change.
    pub head: String,
    /// Pull request title.
    pub title: String,
    /// Pull request body/description.
    #[serde(default)]
    pub body: Option<String>,
    /// Open the pull request as a draft.
    #[serde(default)]
    pub draft: bool,
    /// Name of the declared remote the pull request targets.
    #[serde(default = "def_origin")]
    pub remote: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitPrDiffArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Pull request number.
    pub pr_number: i64,
    /// Name of the declared remote the pull request belongs to.
    #[serde(default = "def_origin")]
    pub remote: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitPrGetArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Pull request number.
    pub pr_number: i64,
    /// Name of the declared remote the pull request belongs to.
    #[serde(default = "def_origin")]
    pub remote: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitPrListArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Filter: open, closed, merged, or all.
    #[serde(default = "def_pr_state")]
    pub state: String,
    /// Name of the declared remote to list pull requests for.
    #[serde(default = "def_origin")]
    pub remote: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitPrMergeArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Pull request number.
    pub pr_number: i64,
    /// Merge strategy: merge, squash, or rebase.
    pub strategy: String,
    /// Commit title for the merge, when the provider supports overriding it.
    #[serde(default)]
    pub commit_title: Option<String>,
    /// Commit message for the merge, when the provider supports overriding it.
    #[serde(default)]
    pub commit_message: Option<String>,
    /// Name of the declared remote the pull request belongs to.
    #[serde(default = "def_origin")]
    pub remote: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitPrReviewArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Pull request number.
    pub pr_number: i64,
    /// Review verdict: approve, request_changes, or comment.
    pub verdict: String,
    /// Review body; required for request_changes and comment.
    #[serde(default)]
    pub body: Option<String>,
    /// Name of the declared remote the pull request belongs to.
    #[serde(default = "def_origin")]
    pub remote: String,
}

// ── git.* parameter structs ──────────────────────────────────────────

fn def_origin() -> String {
    "origin".to_string()
}
fn def_mainline0() -> i64 {
    0
}
fn def_log_limit() -> i64 {
    20
}
fn def_depth0() -> i64 {
    0
}

/// One conflict resolution, round-tripped untouched into the old handler's
/// `resolutions` argument: `path` plus exactly one of `strategy` or `content`.
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct ResolutionArg {
    pub path: String,
    pub strategy: Option<String>,
    pub content: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct RebaseTodoItem {
    pub action: String,
    pub sha: String,
    pub message: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitBlameArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path of the file to blame.
    pub path: String,
    /// Ref or commit to blame from; defaults to HEAD.
    #[serde(default)]
    pub ref_name: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitBranchCreateArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Name of the branch to create, without the refs/heads/ prefix.
    pub name: String,
    /// Ref name, branch, tag or commit sha the new branch starts at; defaults to the currently
    /// checked-out commit.
    #[serde(default)]
    pub start_point: String,
    /// Check the new branch out, moving HEAD onto it and updating the volume's files to match;
    /// false leaves HEAD and every file untouched.
    #[serde(default)]
    pub checkout: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitTagCreateArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Name of the tag to create, without the refs/tags/ prefix.
    pub name: String,
    /// Branch, tag or commit id the tag points at; defaults to the currently checked out commit.
    #[serde(default)]
    pub target: String,
    /// Replace a tag of the same name; false refuses when it exists.
    #[serde(default)]
    pub overwrite: bool,
    /// Message of an annotated tag; empty creates a plain tag.
    #[serde(default)]
    pub message: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitTagDeleteArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Name of the local tag to delete, without the refs/tags/ prefix.
    pub name: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitBranchDeleteArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Name of the branch to delete, without the refs/heads/ prefix.
    pub name: String,
    /// Delete the branch even when it holds commits reachable from no other ref, leaving them
    /// unreachable.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitBranchResetArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Name of the branch to move, without the refs/heads/ prefix.
    pub name: String,
    /// Ref name, branch, tag or commit sha the branch is moved to.
    pub target_commit: String,
    /// Move the branch even when the move is not a fast-forward, leaving the commits only the
    /// old tip reached orphaned.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitBranchSwitchArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Name of the branch to switch to, without the refs/heads/ prefix.
    pub name: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitCheckoutFileArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Commit SHA to restore the file from.
    pub commit_sha: String,
    /// Absolute POSIX path of the file to restore into the volume.
    pub path: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitCherryPickArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Commit SHA to cherry-pick.
    pub commit_sha: String,
    /// For a merge commit, the parent its change is taken relative to.
    #[serde(default = "def_mainline0")]
    pub mainline: i64,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitResolutionsArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// One resolution per conflicting path.
    #[serde(default)]
    pub resolutions: Option<Vec<ResolutionArg>>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitCommitArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Commit message.
    pub message: String,
    /// Optional author name; defaults to the caller.
    #[serde(default)]
    pub author_name: Option<String>,
    /// Optional author email; defaults to the caller person id.
    #[serde(default)]
    pub author_email: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitDiffArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Base ref or commit to diff from.
    pub from_ref: String,
    /// Target ref or commit to diff to; omit to diff against the working tree.
    #[serde(default)]
    pub to_ref: Option<String>,
    /// Optional path filter limiting the diff.
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitLogArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Ref, branch, tag, or commit to start from; defaults to HEAD.
    #[serde(default)]
    pub ref_name: Option<String>,
    /// Maximum number of commits to return.
    #[serde(default = "def_log_limit")]
    pub limit: i64,
    /// Optional path filter; only commits touching it are returned.
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitMergeArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Branch, tag or commit to merge into the checked-out branch.
    pub source_ref: String,
    #[serde(default)]
    pub squash: bool,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitMergeResolveArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// One resolution per conflicting path.
    pub resolutions: Vec<ResolutionArg>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitRebaseArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Commit the checked-out branch's commits are replayed onto.
    pub onto: String,
    /// The explicit todo list, one entry per commit of the range.
    pub todo: Vec<RebaseTodoItem>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitRemoteAddArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Name of the remote, for example origin or upstream.
    pub name: String,
    /// HTTPS URL of the remote repository, without embedded credentials.
    pub url: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitRemoteCloneArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// HTTPS URL of the repository to clone.
    pub url: String,
    /// Branch to check out after cloning; defaults to the remote's default branch.
    #[serde(default)]
    pub branch: Option<String>,
    /// Shallow clone depth; 0 for a full clone.
    #[serde(default = "def_depth0")]
    pub depth: i64,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitRemoteFetchArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    #[serde(default = "def_origin")]
    pub remote: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitRemotePullArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Branch to pull; must be the one currently checked out.
    pub branch: String,
    #[serde(default = "def_origin")]
    pub remote: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitRemotePushArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Local branch to push.
    pub branch: String,
    #[serde(default = "def_origin")]
    pub remote: String,
    /// Name the branch is pushed as on the remote; defaults to `branch`.
    #[serde(default)]
    pub remote_branch: Option<String>,
    #[serde(default)]
    pub force: bool,
    /// Required with force: the remote sha believed to be overwritten.
    #[serde(default)]
    pub expected_remote_sha: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitRemotePushTagArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Name of the local tag to publish, without the refs/tags/ prefix.
    pub tag: String,
    /// Declared remote to publish to.
    #[serde(default = "def_origin")]
    pub remote: String,
    /// Replace a remote tag that differs from the local one; needs expected_remote_commit.
    #[serde(default)]
    pub overwrite: bool,
    /// Commit the remote tag points at now; at least 7 characters.
    #[serde(default)]
    pub expected_remote_commit: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitRemotePushTagsArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Declared remote to publish to; an empty name means origin.
    #[serde(default = "def_origin")]
    pub remote: String,
    /// Optional. Number of tags to publish, as the preview counted them; leave it out to preview without sending.
    #[serde(default)]
    pub confirm_count: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitRemoteDeleteTagArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Name of the tag to delete on the remote, without the refs/tags/ prefix.
    pub tag: String,
    /// Declared remote to delete the tag on.
    #[serde(default = "def_origin")]
    pub remote: String,
    /// Commit the remote tag points at now; at least 7 hexadecimal characters.
    #[serde(default)]
    pub expected_remote_commit: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitRemoteRemoveArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Name of the remote to delete; matched case-sensitively.
    pub name: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitResetArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Ref name, branch, tag or commit sha the current branch is moved to.
    pub target_ref: String,
    /// 'soft' to move the pointer only, or 'hard' to also rewrite the volume.
    pub mode: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitRevertArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Commit SHA to revert.
    pub commit_sha: String,
    /// For a merge commit, the parent the revert is computed against.
    #[serde(default = "def_mainline0")]
    pub mainline: i64,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitShowArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Commit SHA to show details and diff for.
    pub commit_sha: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitStashIdArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    pub stash_id: String,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct GitStashSaveArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AuditLogArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Only return entries at or after this Unix timestamp (seconds).
    #[serde(default)]
    pub since: Option<f64>,
    /// Maximum number of recent entries to return.
    #[serde(default = "def_lines_20")]
    pub limit: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TrashListArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Only return trashed entries whose original path starts with this prefix.
    #[serde(default)]
    pub path_prefix: String,
    /// Maximum number of entries to return.
    #[serde(default = "def_trash_list_limit")]
    pub limit: i64,
    /// Number of entries to skip before collecting `limit` results.
    #[serde(default)]
    pub offset: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListDerivedJobsArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// A file, or a folder for the files under it; empty lists the whole project.
    #[serde(default)]
    pub path: String,
    /// The marker of the previous answer, to read the next page.
    #[serde(default)]
    pub marker: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RecalculateArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path of the file to rebuild.
    pub path: String,
    /// What to rebuild: 'search_index' (the search entries), 'chunks' (one chunk set) or 'conversion' (the converted text, images and tables of a converted document).
    pub kind: String,
    /// For kind 'chunks': the set to rebuild; empty means the default set.
    #[serde(default)]
    pub set_id: String,
}

fn def_text() -> String {
    "text".to_string()
}
fn def_vectors_limit() -> i64 {
    20
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetVectorsArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path of the file.
    pub path: String,
    /// What the vectors stand for: 'text' (chunks of the default set, the default) or 'image'.
    #[serde(default = "def_text")]
    pub kind: String,
    /// Number of the last entry of the previous page; 0 reads from the start.
    #[serde(default)]
    pub after: i64,
    /// Entries per page, 1 to 100.
    #[serde(default = "def_vectors_limit")]
    pub limit: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListChunkSetsArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path of the file.
    pub path: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListChunksArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path of the file.
    pub path: String,
    /// Id of the chunk set, as fs.list_chunk_sets returns it.
    pub set_id: String,
    /// The marker of the previous answer, to read the next page.
    #[serde(default)]
    pub marker: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetChunkArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path of the file.
    pub path: String,
    /// Id of the chunk set, as fs.list_chunk_sets returns it.
    pub set_id: String,
    /// Number of the chunk in the set, from 1.
    pub number: i64,
    /// Chunks to add before it, 0 to 20.
    #[serde(default)]
    pub before: i64,
    /// Chunks to add after it, 0 to 20.
    #[serde(default)]
    pub after: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CreateChunkSetArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path of the file.
    pub path: String,
    /// Chunking strategy: 'fixed' or 'structural'.
    pub strategy: String,
    /// Settings of the strategy: fixed takes size_tokens and overlap_tokens, structural takes heading_cut_depth, max_tokens and list_max_items; omitted settings take the server defaults.
    #[serde(default)]
    #[schemars(schema_with = "chunk_settings_schema")]
    pub settings: serde_json::Map<String, Value>,
}

/// `{"type": "object", "default": {}}`, the frozen shape of `settings`.
fn chunk_settings_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({"type": "object", "default": {}})
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DeleteChunkSetArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path of the file.
    pub path: String,
    /// Id of the chunk set, as fs.list_chunk_sets returns it.
    pub set_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetImageArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path of the source document.
    pub path: String,
    /// Image id from fs.list_images, e.g. image-1.
    pub id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListImagesArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path of the source document.
    pub path: String,
    /// Continuation marker returned by the previous page; omit for the first page.
    #[serde(default)]
    pub marker: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetDocumentStructureArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path of the source document.
    pub path: String,
    /// Continuation marker returned by the previous page; omit for the first page.
    #[serde(default)]
    pub marker: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetTableArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path of the source document.
    pub path: String,
    /// Table id from fs.list_tables, e.g. table-1.
    pub id: String,
    /// markdown (default) or csv.
    #[serde(default)]
    pub format: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListTablesArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path of the source document.
    pub path: String,
    /// Continuation marker returned by the previous page; omit for the first page.
    #[serde(default)]
    pub marker: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DocumentViewArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path of the source document.
    pub path: String,
    /// Show each image's caption in its image line.
    #[serde(default = "def_true")]
    pub captions: bool,
    /// markdown (default), csv-reference or both.
    #[serde(default)]
    pub table_mode: Option<String>,
    /// standard (default), text (the converter text as is) or full (adds the OCR text lines and the structure).
    #[serde(default)]
    pub view: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct TrashRestoreArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// The trashed entry's current path (as returned by `fs.trash_list`).
    pub trash_path: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ExportZipArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX paths of files or directories to include; directories are walked recursively.
    pub paths: Vec<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ExtractArchiveArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path of the archive file to extract.
    pub path: String,
    /// Destination directory for the extracted entries.
    #[serde(default)]
    pub destination: Option<String>,
    /// Overwrite existing files at the destination.
    #[serde(default)]
    pub overwrite: bool,
    /// Password for an encrypted archive.
    #[serde(default)]
    pub password: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ExtractTextArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path of the source document.
    pub path: String,
    /// Maximum characters of Markdown to store.
    #[serde(default = "def_max_chars")]
    pub max_chars: i64,
    /// Number of leading characters returned as a preview.
    #[serde(default = "def_preview_chars")]
    pub preview_chars: i64,
    /// Force re-extraction even if the companion .md is up to date.
    #[serde(default)]
    pub refresh: bool,
}
fn def_max_chars() -> i64 {
    200_000
}
fn def_preview_chars() -> i64 {
    4_000
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct WriteDocxArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path of the .docx file to write.
    pub path: String,
    /// Markdown source rendered into the Word document.
    pub markdown: String,
    /// Optional document title.
    #[serde(default)]
    pub title: Option<String>,
    /// Allow overwriting an existing file (default no-clobber).
    #[serde(default)]
    pub overwrite: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DocumentizeArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path of the stored document to convert. PowerPoint, Word, PDF, audio and video only.
    pub path: String,
    /// Ignored, kept for compatibility: a conversion replaces the stored metadata and writes no file.
    #[serde(default)]
    pub overwrite: bool,
}

// ── admin.* parameter structs ────────────────────────────────────────────────

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CreateProjectArgs {
    /// New project id: 3 to 32 chars, lowercase letters, digits, hyphens, alphanumeric bounds.
    pub project_id: String,
    /// Person id who owns the new project.
    pub owner: String,
    /// Whether auto-purge is enabled for this project.
    #[serde(default)]
    pub autopurge_enabled: bool,
    /// Whether the internal purge driver is used, as opposed to an external one.
    #[serde(default)]
    pub use_internal_purge: bool,
    /// Days of inactivity before a file is purged. Must be > 0 when present; absent disables this axis.
    #[serde(default)]
    pub file_retention_days: Option<i64>,
    /// Days after soft-delete before a project is purged. Must be > 0 when present; absent disables this axis.
    #[serde(default)]
    pub project_retention_days: Option<i64>,
    /// Storage backend, by name or id; optional when the caller may use only one.
    #[serde(default)]
    pub backend: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ProjectIdArgs {
    /// Id of the project.
    pub project_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ProjectPersonArgs {
    /// Id of the project.
    pub project_id: String,
    /// Person id.
    pub person: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetIndexModeArgs {
    /// Id of the project whose search index mode is set.
    pub project_id: String,
    /// New index mode: none, bm25, rag, or both.
    pub mode: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetPurgeConfigArgs {
    /// Id of the project whose auto-purge configuration is set.
    pub project_id: String,
    /// Whether auto-purge is enabled for this project.
    pub autopurge_enabled: bool,
    /// Whether the internal purge driver is used, as opposed to an external one.
    pub use_internal_purge: bool,
    /// Days of inactivity before a file is purged. Must be > 0 when present; absent disables this axis.
    #[serde(default)]
    pub file_retention_days: Option<u32>,
    /// Days after soft-delete before a project is purged. Must be > 0 when present; absent disables this axis.
    #[serde(default)]
    pub project_retention_days: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetProjectQuotaArgs {
    /// Id of the project whose storage quota is set.
    pub project_id: String,
    /// Maximum storage size in megabytes. `None` clears the quota (unlimited).
    /// `Some(0)` is invalid.
    #[serde(default)]
    pub max_mb: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetProjectQuotaArgs {
    /// Id of the project whose storage quota and usage are read.
    pub project_id: String,
}

fn default_auth_scheme() -> String {
    "none".into()
}

// No `Debug` on the two provider inputs: they carry a secret, and a derived
// `Debug` would print it (SPEC-0102 DEC-005).
#[derive(Deserialize, JsonSchema)]
pub struct CreateProviderArgs {
    /// Name of the provider, 1 to 64 characters, unique without regard to case.
    pub name: String,
    /// Base address of the service, http or https, for example http://localhost:9010/v1.
    pub endpoint: String,
    /// Authentication scheme: 'none' or 'bearer'.
    #[serde(default = "default_auth_scheme")]
    pub auth_scheme: String,
    /// Secret sent as a bearer token; required for 'bearer', refused for 'none'. Never returned.
    #[serde(default)]
    pub secret: String,
}

#[derive(Deserialize, JsonSchema)]
pub struct UpdateProviderArgs {
    /// Id of the provider to change.
    pub provider_id: String,
    /// New name, 1 to 64 characters.
    #[serde(default)]
    pub name: Option<String>,
    /// New base address of the service.
    #[serde(default)]
    pub endpoint: Option<String>,
    /// New authentication scheme: 'none' or 'bearer'.
    #[serde(default)]
    pub auth_scheme: Option<String>,
    /// New secret; empty keeps the stored one. Never returned.
    #[serde(default)]
    pub secret: Option<String>,
    /// True removes the stored secret.
    #[serde(default)]
    pub clear_secret: bool,
}

// SPEC-0106 DEC-004: every input is an untyped value, so the rule module words
// a wrong type itself, and `null` equals omitted. No `Debug`: `secret` would print.
#[derive(Deserialize, JsonSchema)]
pub struct CreateConverterArgs {
    /// Name of the converter, 1 to 64 characters, unique without regard to case.
    #[serde(default)]
    pub name: Option<serde_json::Value>,
    /// Form of the converter: 'program', 'http' or 'doco'.
    #[serde(default)]
    pub form: Option<serde_json::Value>,
    /// Program form: the command as a list of text arguments, holding '{document}' exactly once and '{outdir}' at most once. Never run through a shell.
    #[serde(default)]
    pub command: Option<serde_json::Value>,
    /// Http form: the http or https address the document is sent to.
    #[serde(default)]
    pub url: Option<serde_json::Value>,
    /// Http form: the header carrying the secret. Default Authorization.
    #[serde(default)]
    pub auth_header: Option<serde_json::Value>,
    /// Http form: the value of the auth_header header, stored encrypted. Never returned.
    #[serde(default)]
    pub secret: Option<serde_json::Value>,
    /// Http form: the form field holding the document. Default file.
    #[serde(default)]
    pub file_field: Option<serde_json::Value>,
    /// Http form: the field of a JSON answer holding the Markdown; empty means the whole answer.
    #[serde(default)]
    pub response_field: Option<serde_json::Value>,
    /// Accepted extensions without a dot, up to 64 names of 1 to 16 letters or digits; empty means the built in document list.
    #[serde(default)]
    pub extensions: Option<serde_json::Value>,
    /// Largest document and answer in bytes, 1 to 4294967296. Default 536870912.
    #[serde(default)]
    pub max_input_bytes: Option<serde_json::Value>,
    /// Longest conversion in seconds, 1 to 86400. Default 900.
    #[serde(default)]
    pub timeout_seconds: Option<serde_json::Value>,
    /// Doco form: 'async' (default, the conversion is tracked and its result stored when doco is done) or 'sync' (the call waits for doco).
    #[serde(default)]
    pub mode: Option<serde_json::Value>,
    /// Doco form: seconds between two polls of doco, 1 to 3600. Default 5.
    #[serde(default)]
    pub poll_interval_seconds: Option<serde_json::Value>,
    /// Doco form: consecutive failed polls after which a job is marked failed, 1 to 1000. Default 20.
    #[serde(default)]
    pub max_poll_errors: Option<serde_json::Value>,
}

/// The creation fields but `form`, which an answer sent back may still carry;
/// the fields of an answer that are not input (`has_secret`, `created_at`,
/// `updated_at`) are ignored by the parser. No `Debug`: `secret` would print.
#[derive(Deserialize, JsonSchema)]
pub struct UpdateConverterArgs {
    /// Id of the converter to change.
    pub converter_id: String,
    /// New name, 1 to 64 characters, unique without regard to case.
    #[serde(default)]
    pub name: Option<serde_json::Value>,
    /// The form the converter has; it cannot be changed.
    #[serde(default)]
    pub form: Option<serde_json::Value>,
    /// Program form: the new command, a list of text arguments, holding '{document}' exactly once and '{outdir}' at most once.
    #[serde(default)]
    pub command: Option<serde_json::Value>,
    /// Http form: the new http or https address.
    #[serde(default)]
    pub url: Option<serde_json::Value>,
    /// Http form: the new header carrying the secret.
    #[serde(default)]
    pub auth_header: Option<serde_json::Value>,
    /// Http form: the new secret, stored encrypted; empty or not given keeps the stored one. Never returned.
    #[serde(default)]
    pub secret: Option<serde_json::Value>,
    /// Http form: the new form field holding the document.
    #[serde(default)]
    pub file_field: Option<serde_json::Value>,
    /// Http form: the new field of a JSON answer holding the Markdown.
    #[serde(default)]
    pub response_field: Option<serde_json::Value>,
    /// New accepted extensions without a dot, up to 64 names of 1 to 16 letters or digits.
    #[serde(default)]
    pub extensions: Option<serde_json::Value>,
    /// New largest document and answer in bytes, 1 to 4294967296.
    #[serde(default)]
    pub max_input_bytes: Option<serde_json::Value>,
    /// New longest conversion in seconds, 1 to 86400.
    #[serde(default)]
    pub timeout_seconds: Option<serde_json::Value>,
    /// Doco form: the new mode, 'async' or 'sync'.
    #[serde(default)]
    pub mode: Option<serde_json::Value>,
    /// Doco form: the new seconds between two polls, 1 to 3600.
    #[serde(default)]
    pub poll_interval_seconds: Option<serde_json::Value>,
    /// Doco form: the new count of consecutive failed polls that fails a job, 1 to 1000.
    #[serde(default)]
    pub max_poll_errors: Option<serde_json::Value>,
    /// True removes the stored secret of an http converter. Default false.
    #[serde(default)]
    pub clear_secret: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListConvertersArgs {
    /// The marker of the previous answer, to read the next page.
    #[serde(default)]
    pub marker: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetDefaultConverterArgs {
    /// Id of the converter.
    pub converter_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RecalculateStartArgs {
    /// Id of the project.
    pub project_id: String,
    /// Absolute POSIX path of one file to recalculate; empty recalculates every file of the project.
    #[serde(default)]
    pub path: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SectionArgs {
    /// Section name: safety, api, extract, doc, sqlite, db, doc_service, search, git, web, context7, server, auth, infra, backup or drive.
    pub section: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetSettingArgs {
    /// Section name: safety, api, extract, doc, sqlite, db, doc_service, search, git, web, context7, server, auth, infra, backup or drive.
    pub section: String,
    /// Object of the keys to change, named as in the YAML configuration, for example {"max_read_lines": 500}; nested keys are nested objects; a key not given keeps its value.
    #[serde(default)]
    pub value: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetIndexingProfileArgs {
    /// Id of the project.
    pub project_id: String,
    /// Default chunk strategy of the project: 'fixed' or 'structural'; an empty text clears it and its settings.
    #[serde(default)]
    pub chunk_strategy: Option<serde_json::Value>,
    /// Settings of the strategy as in fs.create_chunk_set, an object; omitted settings take the server defaults; an empty object clears them. Needs a chunk strategy.
    #[serde(default)]
    pub chunk_settings: Option<serde_json::Value>,
    /// Id of a text_embedding model of the registry; an empty text clears it, the project then uses the server default.
    #[serde(default)]
    pub text_model_id: Option<serde_json::Value>,
    /// Id of an image_embedding model of the registry; an empty text clears it.
    #[serde(default)]
    pub image_model_id: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetProjectConverterArgs {
    /// Id of the project.
    pub project_id: String,
    /// Id of the converter.
    pub converter_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CreateUserArgs {
    /// Email of the new user, the sign in name; case does not matter.
    pub email: String,
    /// Whether the new user is a platform administrator.
    #[serde(default)]
    pub is_admin: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetUserDisabledArgs {
    /// Email of the user.
    pub email: String,
    /// True to disable the user, false to enable.
    pub disabled: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetUserAdminArgs {
    /// Email of the user.
    pub email: String,
    /// True to make the user an administrator, false to remove it.
    pub is_admin: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetRequireMfaArgs {
    /// True to require the second factor.
    pub require_mfa: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct UserEmailArgs {
    /// Email of the user.
    pub email: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CreateStorageBackendArgs {
    /// Name of the backend, unique without regard to case.
    pub name: String,
    /// local, s3 (minio is accepted as s3) or gdrive.
    pub kind: String,
    /// Local kind: folder that holds the files.
    #[serde(default)]
    pub dir: String,
    /// S3 kind: http or https address of the store.
    #[serde(default)]
    pub endpoint: String,
    /// S3 kind: region; empty means us-east-1.
    #[serde(default)]
    pub region: String,
    /// Prefix of the bucket of each project; empty keeps the default prefix.
    #[serde(default)]
    pub bucket_prefix: String,
    /// S3 kind: access key, write only.
    #[serde(default)]
    pub access_key: String,
    /// S3 kind: secret key, write only.
    #[serde(default)]
    pub secret_key: String,
    /// People allowed to use it: emails separated by commas, or * for everyone.
    #[serde(default)]
    pub access: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct UpdateStorageBackendArgs {
    /// Name or id of the backend.
    pub backend: String,
    /// New name; empty keeps it.
    #[serde(default)]
    pub name: String,
    /// Local kind: folder; empty keeps it.
    #[serde(default)]
    pub dir: String,
    /// S3 kind: address; empty keeps it.
    #[serde(default)]
    pub endpoint: String,
    /// S3 kind: region; empty keeps it.
    #[serde(default)]
    pub region: String,
    /// Bucket prefix; empty keeps it.
    #[serde(default)]
    pub bucket_prefix: String,
    /// S3 kind: new access key; empty keeps the stored one.
    #[serde(default)]
    pub access_key: String,
    /// S3 kind: new secret key; empty keeps the stored one.
    #[serde(default)]
    pub secret_key: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct StorageBackendArgs {
    /// Name or id of the backend.
    pub backend: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct StorageBackendAccessArgs {
    /// Name or id of the backend.
    pub backend: String,
    /// Emails separated by commas, or * for everyone; empty clears the list.
    pub access: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DriveLinkArgs {
    /// Id of the project.
    pub project_id: String,
    /// URL of the Google Drive folder, or its identifier.
    pub folder: String,
    /// Folder of the project that receives the copy; empty means /drive.
    #[serde(default)]
    pub target_dir: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListAccessTokensArgs {
    /// Optional owner email filter.
    #[serde(default)]
    pub owner: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RevokeAccessTokenArgs {
    /// Identifier of the personal access token to revoke.
    pub token_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ProviderIdArgs {
    /// Id of the provider to delete.
    pub provider_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CreateModelArgs {
    /// Id of the provider of the model.
    pub provider_id: String,
    /// Name of the model, 1 to 128 characters, unique within its provider without regard to case.
    pub name: String,
    /// Kind: text_embedding, image_embedding, reranker or chat.
    pub kind: String,
    /// Size of the vectors, 1 to 8192; optional for the two embedding kinds (measured on the provider when omitted), refused for the others.
    #[serde(default)]
    pub dimension: Option<i64>,
    /// Largest input in tokens, 1 to 1000000; absent means no limit.
    #[serde(default)]
    pub max_input_tokens: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct UpdateModelArgs {
    /// Id of the model to change.
    pub model_id: String,
    /// New name, 1 to 128 characters.
    #[serde(default)]
    pub name: Option<String>,
    /// New size of the vectors, 1 to 8192; embedding kinds only.
    #[serde(default)]
    pub dimension: Option<i64>,
    /// New largest input in tokens, 1 to 1000000; 0 removes the limit.
    #[serde(default)]
    pub max_input_tokens: Option<i64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ModelIdArgs {
    /// Id of the model to delete.
    pub model_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SetDefaultModelArgs {
    /// Kind of the default: text_embedding, image_embedding or reranker.
    pub kind: String,
    /// Id of the model, which must be of that kind.
    pub model_id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ClearDefaultModelArgs {
    /// Kind whose default is removed: text_embedding, image_embedding or reranker.
    pub kind: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ListModelsArgs {
    /// Only the models of this provider.
    #[serde(default)]
    pub provider_id: String,
    /// Only the models of this kind.
    #[serde(default)]
    pub kind: String,
    /// The marker of the previous answer, to read the next page.
    #[serde(default)]
    pub marker: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct MarkerArgs {
    /// The marker of the previous answer, to read the next page.
    #[serde(default)]
    pub marker: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetProjectDiskUsageArgs {
    /// Id of the project whose files are listed by size.
    pub project_id: String,
    /// Optional. Number of files listed, a whole number from 1 to 500. Default 100.
    #[serde(default)]
    pub limit: Option<f64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GetProjectFolderUsageArgs {
    /// Id of the project whose folder is read.
    pub project_id: String,
    /// Optional. Absolute path of the folder read, default /.
    #[serde(default)]
    pub folder: Option<String>,
    /// Optional. Number of items listed, a whole number from 1 to 500. Default 100.
    #[serde(default)]
    pub limit: Option<f64>,
}

// ── search.* parameter structs ───────────────────────────────────────────────

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchIndexArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path to index (file or directory).
    pub path: String,
    /// Recurse into subdirectories when path is a directory.
    #[serde(default)]
    pub recursive: bool,
    /// No longer accepted (SPEC-0101 DEC-011): kept only so a caller that
    /// still sends it is answered with the refusal, not a serde error.
    #[serde(default)]
    #[schemars(skip)]
    pub chunk_size: Option<Value>,
    /// No longer accepted, as `chunk_size`.
    #[serde(default)]
    #[schemars(skip)]
    pub chunk_overlap: Option<Value>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchQueryArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Search query text.
    pub query: String,
    /// Query mode: bm25, rag, or both. Defaults to server config.
    pub mode: Option<String>,
    /// Maximum number of results to return.
    #[serde(default = "def_top_k")]
    pub top_k: i64,
    /// Apply reranking when configured and available.
    #[serde(default = "def_true")]
    pub rerank: bool,
}
fn def_top_k() -> i64 {
    10
}

/// One input of `search.chunks` or `search.images`: exactly one field is set.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchInputArg {
    /// A text to search for, 1 to 8000 characters.
    pub text: Option<String>,
    /// The absolute path of an image file of the project (png, jpg, jpeg, gif, webp or bmp, at most 10 MiB).
    pub image: Option<String>,
}

fn def_context() -> i64 {
    0
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchChunksArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// One to 10 inputs, each with exactly one of text and image; labeled S1, S2 for texts and I1, I2 for images.
    pub inputs: Vec<SearchInputArg>,
    /// Lines per input, 1 to 50.
    #[serde(default = "def_top_k")]
    pub top_k: i64,
    /// Chunks before each line to add as context, 0 to 5.
    #[serde(default = "def_context")]
    pub context_before: i64,
    /// Chunks after each line to add as context, 0 to 5.
    #[serde(default = "def_context")]
    pub context_after: i64,
}

fn def_half() -> f64 {
    0.5
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchDocumentsArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// One to 10 inputs, each with exactly one of text and image; labeled S1, S2 for texts and I1, I2 for images.
    pub inputs: Vec<SearchInputArg>,
    /// Documents to answer, 1 to 50.
    #[serde(default = "def_top_k")]
    pub top_k: i64,
    /// Minimum similarity, 0 to 1, for a chunk other than the best of a document to lift its score.
    #[serde(default = "def_half")]
    pub floor: f64,
    /// Share, 0 to 1, of the gap between the best similarity and 1 that the other good chunks may fill; 0 scores a document by its best chunk alone.
    #[serde(default = "def_half")]
    pub boost: f64,
    /// One weight per input, in the order sent, 0 or more and not all 0; default 1 for each.
    pub weights: Option<Vec<f64>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchImagesArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// One to 10 inputs, each with exactly one of text and image; labeled S1, S2 for texts and I1, I2 for images.
    pub inputs: Vec<SearchInputArg>,
    /// Lines per input, 1 to 50.
    #[serde(default = "def_top_k")]
    pub top_k: i64,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchDeleteArgs {
    /// Project/volume id the operation targets.
    pub mount_id: String,
    /// Absolute POSIX path to remove from the index.
    pub path: String,
    /// Recurse into subdirectories when path is a directory.
    #[serde(default)]
    pub recursive: bool,
}

/// `fs.multi_edit`'s `edits` array as raw JSON, same shape the old handler reads.
fn edit_specs(v: &Value) -> Result<Vec<Value>, ToolError> {
    match v {
        Value::Array(a) => Ok(a.clone()),
        Value::Null => Err(ToolError::invalid_argument("missing required argument 'edits'")),
        _ => Err(ToolError::invalid_argument("argument 'edits' must be an array of objects")),
    }
}

const EXTRACT_DESC: &str = "Extract a document to Markdown and store it as a companion .md next to the source \
(report.pdf -> report.md), reusing it if already up to date. Returns md_path + a preview; \
read the .md with fs.read for the full content. Handles PDF, DOCX, PPTX, XLSX, HTML, CSV, \
images (read from their stored conversion by the document converter) and text; audio/video unsupported.";

// `vis = "pub"` (US-0013): the REST `/api/swagger.json` catalog (`api/openapi.rs`)
// needs the 94 contract tool schemas with no live session, and this static,
// side-effect-free accessor is the cheapest way to get them.
#[tool_router(router = tool_router, vis = "pub")]
impl McpServer {
    // ── read family ──────────────────────────────────────────────────────────

    #[tool(name = "fs.read", description = "Read a text file with line-numbered, paged output.")]
    pub(crate) async fn fs_read(
        &self,
        Parameters(a): Parameters<ReadArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            fs_ops::read_window(
                &client,
                &self.state.safety,
                &self.person,
                &a.mount_id,
                &path,
                a.offset_lines,
                a.limit_lines,
                a.line_numbered,
            )
            .await
        }
        .await;
        to_call_result("fs.read", out)
    }

    #[tool(name = "fs.read_bytes", description = "Read raw bytes (base64) with MIME type.")]
    pub(crate) async fn fs_read_bytes(
        &self,
        Parameters(a): Parameters<ReadBytesArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            fs_ops::read_bytes_b64(
                &client,
                &self.state.safety,
                &self.person,
                &a.mount_id,
                &path,
                a.offset_bytes,
                a.length_bytes,
            )
            .await
        }
        .await;
        to_call_result("fs.read_bytes", out)
    }

    #[tool(
        name = "fs.read_lines",
        description = "Read an inclusive line range [start_line, end_line]."
    )]
    async fn fs_read_lines(
        &self,
        Parameters(a): Parameters<ReadLinesArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            fs_ops::read_lines(
                &client,
                &self.state.safety,
                &self.person,
                &a.mount_id,
                &path,
                a.start_line,
                a.end_line,
            )
            .await
        }
        .await;
        to_call_result("fs.read_lines", out)
    }

    #[tool(
        name = "fs.read_section",
        description = "Read the indentation block around an anchor line."
    )]
    async fn fs_read_section(
        &self,
        Parameters(a): Parameters<ReadSectionArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            fs_ops::read_section(
                &client,
                &self.state.safety,
                &self.person,
                &a.mount_id,
                &path,
                a.anchor_line,
                a.max_lines,
            )
            .await
        }
        .await;
        to_call_result("fs.read_section", out)
    }

    #[tool(
        name = "fs.read_many",
        description = "Batch read several files with per-file error isolation."
    )]
    async fn fs_read_many(
        &self,
        Parameters(a): Parameters<ReadManyArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            fs_ops::read_many(
                &client,
                &self.state.safety,
                &self.person,
                &a.mount_id,
                &a.paths,
                a.per_file_cap_lines,
            )
            .await
        }
        .await;
        to_call_result("fs.read_many", out)
    }

    #[tool(name = "fs.head", description = "First N lines of a file.")]
    async fn fs_head(
        &self,
        Parameters(a): Parameters<HeadTailArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            fs_ops::head(&client, &self.state.safety, &self.person, &a.mount_id, &path, a.lines)
                .await
        }
        .await;
        to_call_result("fs.head", out)
    }

    #[tool(name = "fs.tail", description = "Last N lines of a file.")]
    async fn fs_tail(
        &self,
        Parameters(a): Parameters<HeadTailArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            fs_ops::tail(&client, &self.state.safety, &self.person, &a.mount_id, &path, a.lines)
                .await
        }
        .await;
        to_call_result("fs.tail", out)
    }

    #[tool(name = "fs.count_lines", description = "Count lines without returning content.")]
    async fn fs_count_lines(
        &self,
        Parameters(a): Parameters<PathOnlyArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            fs_ops::count_lines(&client, &path).await
        }
        .await;
        to_call_result("fs.count_lines", out)
    }

    // ── write family ─────────────────────────────────────────────────────────

    #[tool(
        name = "fs.write",
        description = "Create or overwrite a file (no-clobber by default, atomic)."
    )]
    pub(crate) async fn fs_write(
        &self,
        Parameters(a): Parameters<WriteArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            let res = fs_ops::write_text(
                &client,
                &self.state.safety,
                &self.person,
                &a.mount_id,
                &path,
                &a.content,
                a.overwrite,
                a.create_parents,
            )
            .await?;
            indexer::after_write(&self.state, &a.mount_id, &path, &a.content).await;
            Ok(res)
        }
        .await;
        to_call_result("fs.write", out)
    }

    #[tool(name = "fs.append", description = "Append content to a file (optionally create it).")]
    pub(crate) async fn fs_append(
        &self,
        Parameters(a): Parameters<AppendArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            let res = fs_ops::append_text(
                &client,
                &self.state.safety,
                &self.person,
                &a.mount_id,
                &path,
                &a.content,
                a.create,
            )
            .await?;
            indexer::after_write_reread(&self.state, &a.mount_id, &path, &client).await;
            Ok(res)
        }
        .await;
        to_call_result("fs.append", out)
    }

    #[tool(name = "fs.create_empty", description = "Create an empty file (touch).")]
    pub(crate) async fn fs_create_empty(
        &self,
        Parameters(a): Parameters<CreateEmptyArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            fs_ops::create_empty(
                &client,
                &self.state.safety,
                &self.person,
                &a.mount_id,
                &path,
                a.exist_ok,
            )
            .await
        }
        .await;
        to_call_result("fs.create_empty", out)
    }

    #[tool(name = "fs.write_bytes", description = "Write raw bytes (base64) to a file.")]
    pub(crate) async fn fs_write_bytes(
        &self,
        Parameters(a): Parameters<WriteBytesArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            use base64::Engine as _;
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            let data =
                base64::engine::general_purpose::STANDARD.decode(a.base64.trim()).map_err(|e| {
                    ToolError::invalid_argument(format!(
                        "argument 'base64' is not valid base64: {e}"
                    ))
                })?;
            let doc = if a.trigger_documentation_service {
                self.state.doc_service_for(&a.mount_id).await?
            } else {
                None
            };
            let res = fs_ops::write_bytes_documented(
                &client,
                &self.state.safety,
                doc.as_deref(),
                &self.person,
                &a.mount_id,
                &path,
                &data,
                a.overwrite,
                a.create_parents,
                a.trigger_documentation_service,
            )
            .await?;
            indexer::after_write_reread(&self.state, &a.mount_id, &path, &client).await;
            indexer::after_companion(&self.state, &a.mount_id, &res, &client).await;
            Ok(res)
        }
        .await;
        to_call_result("fs.write_bytes", out)
    }

    // ── edit family ──────────────────────────────────────────────────────────

    #[tool(name = "fs.edit", description = "Replace a unique string; dry_run returns the diff.")]
    pub(crate) async fn fs_edit(
        &self,
        Parameters(a): Parameters<EditArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            let res = fs_ops::edit_unique(
                &client,
                &self.state.safety,
                &self.person,
                &a.mount_id,
                &path,
                &a.old_string,
                &a.new_string,
                a.replace_all,
                a.dry_run,
            )
            .await?;
            if !a.dry_run {
                indexer::after_write_reread(&self.state, &a.mount_id, &path, &client).await;
            }
            Ok(res)
        }
        .await;
        to_call_result("fs.edit", out)
    }

    #[tool(
        name = "fs.multi_edit",
        description = "Apply several edits atomically (all or nothing)."
    )]
    pub(crate) async fn fs_multi_edit(
        &self,
        Parameters(a): Parameters<MultiEditArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            let edits = edit_specs(&a.edits)?;
            let res = fs_ops::multi_edit(
                &client,
                &self.state.safety,
                &self.person,
                &a.mount_id,
                &path,
                &edits,
                a.dry_run,
            )
            .await?;
            if !a.dry_run {
                indexer::after_write_reread(&self.state, &a.mount_id, &path, &client).await;
            }
            Ok(res)
        }
        .await;
        to_call_result("fs.multi_edit", out)
    }

    #[tool(
        name = "fs.search_replace",
        description = "Replace a multi-line block (optional fuzzy match)."
    )]
    pub(crate) async fn fs_search_replace(
        &self,
        Parameters(a): Parameters<SearchReplaceArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            let res = fs_ops::search_replace(
                &client,
                &self.state.safety,
                &self.person,
                &a.mount_id,
                &path,
                &a.search_block,
                &a.replace_block,
                a.fuzzy,
            )
            .await?;
            indexer::after_write_reread(&self.state, &a.mount_id, &path, &client).await;
            Ok(res)
        }
        .await;
        to_call_result("fs.search_replace", out)
    }

    #[tool(
        name = "fs.insert_at_line",
        description = "Insert content before a 1-based line number."
    )]
    pub(crate) async fn fs_insert_at_line(
        &self,
        Parameters(a): Parameters<InsertAtLineArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            let res = fs_ops::insert_at_line(
                &client,
                &self.state.safety,
                &self.person,
                &a.mount_id,
                &path,
                a.line,
                &a.content,
            )
            .await?;
            indexer::after_write_reread(&self.state, &a.mount_id, &path, &client).await;
            Ok(res)
        }
        .await;
        to_call_result("fs.insert_at_line", out)
    }

    #[tool(
        name = "fs.apply_patch",
        description = "Apply a multi-file V4A patch within one volume."
    )]
    pub(crate) async fn fs_apply_patch(
        &self,
        Parameters(a): Parameters<ApplyPatchArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let res = fs_ops::apply_patch(
                &client,
                &self.state.safety,
                &self.person,
                &a.mount_id,
                &a.patch_text,
            )
            .await?;
            indexer::after_patch(&self.state, &a.mount_id, &res, &client).await;
            Ok(res)
        }
        .await;
        to_call_result("fs.apply_patch", out)
    }

    // ── search family ────────────────────────────────────────────────────────

    #[tool(name = "fs.glob", description = "Find files by glob pattern, newest first (cap 100).")]
    pub(crate) async fn fs_glob(
        &self,
        Parameters(a): Parameters<GlobArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let root = self.norm(&a.root)?;
            fs_ops::glob_files(&client, &root, &a.pattern, &a.exclude_patterns.0).await
        }
        .await;
        to_call_result("fs.glob", out)
    }

    #[tool(name = "fs.grep", description = "Search file contents (files|content|count modes).")]
    pub(crate) async fn fs_grep(
        &self,
        Parameters(a): Parameters<GrepArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let root = self.norm(&a.root)?;
            fs_ops::grep_files(
                &client,
                &root,
                &a.pattern,
                a.include_glob.as_deref(),
                a.exclude_glob.as_deref(),
                a.regex,
                a.case_sensitive,
                &a.output_mode,
                a.context_lines,
                a.max_matches,
            )
            .await
        }
        .await;
        to_call_result("fs.grep", out)
    }

    #[tool(name = "fs.find_definition", description = "Find a symbol definition (language-aware).")]
    pub(crate) async fn fs_find_definition(
        &self,
        Parameters(a): Parameters<FindDefinitionArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let root = self.norm(&a.root)?;
            fs_ops::find_definitions(
                &client,
                self.state.safety.decode_places(),
                &root,
                &a.name,
                a.kind.as_deref(),
            )
            .await
        }
        .await;
        to_call_result("fs.find_definition", out)
    }

    #[tool(
        name = "fs.find_references",
        description = "Find identifier references (language-aware)."
    )]
    pub(crate) async fn fs_find_references(
        &self,
        Parameters(a): Parameters<FindReferencesArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let _root = self.norm(&a.root)?;
            fs_ops::find_references(&client, self.state.safety.decode_places(), &_root, &a.name)
                .await
        }
        .await;
        to_call_result("fs.find_references", out)
    }

    // ── listing family ───────────────────────────────────────────────────────

    #[tool(
        name = "fs.list_dir",
        description = "Flat directory listing with kinds and optional sizes."
    )]
    pub(crate) async fn fs_list_dir(
        &self,
        Parameters(a): Parameters<ListDirArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            fs_ops::list_dir(
                &client,
                &path,
                a.include_hidden,
                &a.sort_by,
                a.with_sizes,
                Some(&self.state.safety.config().trash_dir),
            )
            .await
        }
        .await;
        to_call_result("fs.list_dir", out)
    }

    #[tool(name = "fs.tree", description = "Recursive JSON tree to a maximum depth.")]
    async fn fs_tree(
        &self,
        Parameters(a): Parameters<TreeArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            fs_ops::tree(
                &client,
                &path,
                a.max_depth,
                &a.exclude_patterns.0,
                a.with_sizes,
                Some(&self.state.safety.config().trash_dir),
            )
            .await
        }
        .await;
        to_call_result("fs.tree", out)
    }

    // ── metadata family ──────────────────────────────────────────────────────

    #[tool(name = "fs.stat", description = "POSIX metadata for a path.")]
    async fn fs_stat(
        &self,
        Parameters(a): Parameters<PathOnlyArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            fs_ops::stat_info(&client, &path).await
        }
        .await;
        to_call_result("fs.stat", out)
    }

    #[tool(name = "fs.exists", description = "Probe whether a path exists and its kind.")]
    async fn fs_exists(
        &self,
        Parameters(a): Parameters<PathOnlyArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            fs_ops::exists_info(&client, &path).await
        }
        .await;
        to_call_result("fs.exists", out)
    }

    #[tool(name = "fs.hash", description = "Content hash (md5|sha1|sha256|sha512).")]
    async fn fs_hash(
        &self,
        Parameters(a): Parameters<HashArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            fs_ops::hash_file(&client, &path, &a.algo).await
        }
        .await;
        to_call_result("fs.hash", out)
    }

    #[tool(
        name = "fs.diff_files",
        description = "Compare two text files (same or different project) and return a unified diff. Shows 3 lines of context by default; context_lines (0 to 10000000) chooses another number of unchanged lines around each change."
    )]
    pub(crate) async fn fs_diff_files(
        &self,
        Parameters(a): Parameters<DiffFilesArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        use crate::tools::diff_files::{Side, diff_files};
        let out = diff_files(
            &self.state,
            &self.person,
            Side { mount_id: &a.mount_id_a, path: &a.path_a },
            Side { mount_id: &a.mount_id_b, path: &a.path_b },
            a.context_lines.as_ref(),
        )
        .await;
        to_call_result("fs.diff_files", out)
    }

    // ── lifecycle family ─────────────────────────────────────────────────────

    #[tool(name = "fs.mkdir", description = "Create a directory (parents by default).")]
    pub(crate) async fn fs_mkdir(
        &self,
        Parameters(a): Parameters<MkdirArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            fs_ops::mkdir(
                &client,
                &self.state.safety,
                &self.person,
                &a.mount_id,
                &path,
                a.parents,
                a.exist_ok,
            )
            .await
        }
        .await;
        to_call_result("fs.mkdir", out)
    }

    #[tool(name = "fs.delete", description = "Delete a path (moves to trash by default).")]
    pub(crate) async fn fs_delete(
        &self,
        Parameters(a): Parameters<DeleteArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            let indexed = indexer::paths_under(&self.state, &a.mount_id, &path, &client).await;
            let res = fs_ops::delete_path(
                &client,
                &self.state.safety,
                &self.person,
                &a.mount_id,
                &path,
                a.recursive,
                a.trash,
            )
            .await?;
            indexer::after_delete_many(&self.state, &a.mount_id, &indexed).await;
            Ok(res)
        }
        .await;
        to_call_result("fs.delete", out)
    }

    #[tool(name = "fs.move", description = "Rename or relocate a path (no-clobber by default).")]
    pub(crate) async fn fs_move(
        &self,
        Parameters(a): Parameters<MoveArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let src = self.norm(&a.source)?;
            let dst = self.norm(&a.destination)?;
            let indexed =
                indexer::paths_displaced_by_move(&self.state, &a.mount_id, &src, &dst, &client)
                    .await;
            let res = fs_ops::move_path(
                &client,
                &self.state.safety,
                &self.person,
                &a.mount_id,
                &src,
                &dst,
                a.overwrite,
            )
            .await?;
            indexer::after_move(&self.state, &a.mount_id, &src, &indexed, &dst, &client).await;
            Ok(res)
        }
        .await;
        to_call_result("fs.move", out)
    }

    #[tool(name = "fs.copy", description = "Copy a file or tree (no-clobber by default).")]
    pub(crate) async fn fs_copy(
        &self,
        Parameters(a): Parameters<CopyArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let src = self.norm(&a.source)?;
            let dst = self.norm(&a.destination)?;
            let res = fs_ops::copy_path(
                &client,
                &self.state.safety,
                &self.person,
                &a.mount_id,
                &src,
                &dst,
                a.overwrite,
                a.recursive,
            )
            .await?;
            indexer::after_copy(&self.state, &a.mount_id, &dst, &client).await;
            Ok(res)
        }
        .await;
        to_call_result("fs.copy", out)
    }

    #[tool(
        name = "fs.list_allowed_roots",
        description = "List the volume roots the caller can access."
    )]
    async fn fs_list_allowed_roots(
        &self,
        Parameters(a): Parameters<MountOnlyArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.authorize_only(&a.mount_id).await?;
            let projects = self.state.admin.list_projects_for(&self.person).await?;
            let roots: Vec<Value> = projects
                .iter()
                .map(|p| serde_json::json!({"mount_id": p.id, "root": "/", "owner": p.owner}))
                .collect();
            Ok(serde_json::json!({"person": self.person, "roots": roots}))
        }
        .await;
        to_call_result("fs.list_allowed_roots", out)
    }

    #[tool(name = "fs.audit_log", description = "Recent mutations performed in this session.")]
    async fn fs_audit_log(
        &self,
        Parameters(a): Parameters<AuditLogArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.authorize_only(&a.mount_id).await?;
            let mut entries = self.state.safety.audit(&self.person, &a.mount_id);
            if let Some(since) = a.since {
                entries.retain(|e| e.timestamp >= since);
            }
            let skip = (entries.len() as i64 - a.limit).max(0) as usize;
            let recent: Vec<Value> = entries
                .iter()
                .skip(skip)
                .map(|e| {
                    serde_json::json!({
                        "timestamp": e.timestamp,
                        "op": e.op,
                        "path": e.path,
                        "detail": e.detail,
                    })
                })
                .collect();
            Ok(serde_json::json!({"entries": recent}))
        }
        .await;
        to_call_result("fs.audit_log", out)
    }

    #[tool(
        name = "fs.trash_list",
        description = "List trashed files, paginated and filterable by original path prefix."
    )]
    pub(crate) async fn fs_trash_list(
        &self,
        Parameters(a): Parameters<TrashListArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.authorize_only(&a.mount_id).await?;
            crate::tools::trash::trash_list(
                &self.state,
                &a.mount_id,
                &a.path_prefix,
                a.limit,
                a.offset,
            )
            .await
        }
        .await;
        to_call_result("fs.trash_list", out)
    }

    #[tool(
        name = "fs.list_derived_jobs",
        description = "List the rebuild jobs of derived data (search entries) of a project or of one file: waiting, running and the last finished one per file."
    )]
    pub(crate) async fn fs_list_derived_jobs(
        &self,
        Parameters(a): Parameters<ListDerivedJobsArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.authorize_only(&a.mount_id).await?;
            crate::tools::derived::list_derived_jobs(&self.state, &a.mount_id, &a.path, &a.marker)
                .await
        }
        .await;
        to_call_result("fs.list_derived_jobs", out)
    }

    #[tool(
        name = "fs.recalculate",
        description = "Rebuild derived data of one file now, without waiting for the settle delay: its search entries (kind 'search_index'), one chunk set (kind 'chunks') or its conversion to Markdown (kind 'conversion')."
    )]
    pub(crate) async fn fs_recalculate(
        &self,
        Parameters(a): Parameters<RecalculateArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        // The refusal order of FR-NEW-009 lives in the engine, membership first.
        let out = crate::tools::derived::recalculate(
            &self.state,
            &self.person,
            &a.mount_id,
            &a.path,
            &a.kind,
            &a.set_id,
        )
        .await;
        to_call_result("fs.recalculate", out)
    }

    #[tool(
        name = "fs.list_chunk_sets",
        description = "List the chunk sets of one file: id, strategy, settings, whether it is the default set, chunk and token counts, state (current or out_of_date) and build time."
    )]
    pub(crate) async fn fs_list_chunk_sets(
        &self,
        Parameters(a): Parameters<ListChunkSetsArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        // The refusal order of FR-NEW-017 lives in the engine, membership first.
        let out =
            crate::tools::chunks::list_chunk_sets(&self.state, &self.person, &a.mount_id, &a.path)
                .await;
        to_call_result("fs.list_chunk_sets", out)
    }

    #[tool(
        name = "fs.list_chunks",
        description = "List the chunks of one chunk set of a file by number, 100 per page, each with its unit, heading path, pages, token count, figures and a preview of its first 200 characters."
    )]
    pub(crate) async fn fs_list_chunks(
        &self,
        Parameters(a): Parameters<ListChunksArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::chunks::list_chunks(
            &self.state,
            &self.person,
            &a.mount_id,
            &a.path,
            &a.set_id,
            &a.marker,
        )
        .await;
        to_call_result("fs.list_chunks", out)
    }

    #[tool(
        name = "fs.get_vectors",
        description = "Read the vectors stored for a file, with the text each was computed from: its chunks (kind 'text') or the images of a converted document (kind 'image'), in number order, 20 per page by default."
    )]
    pub(crate) async fn fs_get_vectors(
        &self,
        Parameters(a): Parameters<GetVectorsArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::vectors::get_vectors(
            &self.state,
            &self.person,
            &a.mount_id,
            &a.path,
            &a.kind,
            a.after,
            a.limit,
        )
        .await;
        to_call_result("fs.get_vectors", out)
    }

    #[tool(
        name = "fs.get_chunk",
        description = "Read one chunk of a chunk set of a file in full, with up to 20 chunks before and after it, in order of number."
    )]
    pub(crate) async fn fs_get_chunk(
        &self,
        Parameters(a): Parameters<GetChunkArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::chunks::get_chunk(
            &self.state,
            &self.person,
            &a.mount_id,
            &a.path,
            &a.set_id,
            a.number,
            a.before,
            a.after,
        )
        .await;
        to_call_result("fs.get_chunk", out)
    }

    #[tool(
        name = "fs.create_chunk_set",
        description = "Create a chunk set of one file with the strategy fixed or structural and optional settings, or return the equal set the file already holds; a file holds at most 5 chunk sets."
    )]
    pub(crate) async fn fs_create_chunk_set(
        &self,
        Parameters(a): Parameters<CreateChunkSetArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::chunks::create_chunk_set(
            &self.state,
            &self.person,
            &a.mount_id,
            &a.path,
            &a.strategy,
            a.settings,
        )
        .await;
        to_call_result("fs.create_chunk_set", out)
    }

    #[tool(
        name = "fs.delete_chunk_set",
        description = "Delete one chunk set of a file and its chunks; the default chunk set cannot be deleted."
    )]
    pub(crate) async fn fs_delete_chunk_set(
        &self,
        Parameters(a): Parameters<DeleteChunkSetArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::chunks::delete_chunk_set(
            &self.state,
            &self.person,
            &a.mount_id,
            &a.path,
            &a.set_id,
        )
        .await;
        to_call_result("fs.delete_chunk_set", out)
    }

    #[tool(
        name = "fs.trash_restore",
        description = "Restore a trashed file or directory subtree back to its original path, renaming to `_restoredN` on collision."
    )]
    pub(crate) async fn fs_trash_restore(
        &self,
        Parameters(a): Parameters<TrashRestoreArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.authorize_only(&a.mount_id).await?;
            crate::tools::trash::trash_restore_by(
                &self.state,
                &self.person,
                &a.mount_id,
                &a.trash_path,
            )
            .await
        }
        .await;
        to_call_result("fs.trash_restore", out)
    }

    #[tool(
        name = "fs.trash_delete",
        description = "Permanently delete a trashed file or directory subtree (needs safety.allow_hard_delete)."
    )]
    pub(crate) async fn fs_trash_delete(
        &self,
        Parameters(a): Parameters<TrashRestoreArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.authorize_only(&a.mount_id).await?;
            crate::tools::trash::trash_delete(&self.state, &self.person, &a.mount_id, &a.trash_path)
                .await
        }
        .await;
        to_call_result("fs.trash_delete", out)
    }

    #[tool(
        name = "fs.export_zip",
        description = "Zip a selection of files and directories and return a single-use download URL valid for 5 minutes."
    )]
    pub(crate) async fn fs_export_zip(
        &self,
        Parameters(a): Parameters<ExportZipArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.authorize_only(&a.mount_id).await?;
            crate::tools::export::export_zip(&self.state, &a.mount_id, &a.paths).await
        }
        .await;
        to_call_result("fs.export_zip", out)
    }

    #[tool(
        name = "fs.extract_archive",
        description = "Extract an archive file in place inside the volume."
    )]
    pub(crate) async fn fs_extract_archive(
        &self,
        Parameters(a): Parameters<ExtractArchiveArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.authorize_only(&a.mount_id).await?;
            crate::tools::archive::extract_archive(
                &self.state,
                &a.mount_id,
                &self.person,
                &a.path,
                a.destination.as_deref(),
                a.overwrite,
                a.password.as_deref(),
            )
            .await
        }
        .await;
        to_call_result("fs.extract_archive", out)
    }

    // ── document family ──────────────────────────────────────────────────────

    #[tool(name = "fs.extract_text", description = EXTRACT_DESC)]
    pub(crate) async fn fs_extract_text(
        &self,
        Parameters(a): Parameters<ExtractTextArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            let res = fs_ops::extract_document(
                &client,
                &self.state.safety,
                &self.person,
                &a.mount_id,
                &path,
                a.max_chars.max(0) as usize,
                a.preview_chars.max(0) as usize,
                a.refresh,
            )
            .await?;
            indexer::after_companion(&self.state, &a.mount_id, &res, &client).await;
            Ok(res)
        }
        .await;
        to_call_result("fs.extract_text", out)
    }

    #[tool(
        name = "fs.list_images",
        description = "List the images kept from a document's last conversion, in reading order, 100 per page."
    )]
    #[tracing::instrument(skip(self, a), fields(mcp.tool = "fs.list_images"))]
    pub(crate) async fn fs_list_images(
        &self,
        Parameters(a): Parameters<ListImagesArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.authorize_only(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            crate::tools::artifacts::list_images(
                &self.state,
                &a.mount_id,
                &path,
                a.marker.as_deref(),
            )
            .await
        }
        .await;
        to_call_result("fs.list_images", out)
    }

    #[tool(
        name = "fs.get_document_structure",
        description = "Read the headings of a document's last conversion, in document order, 100 per page."
    )]
    #[tracing::instrument(skip(self, a), fields(mcp.tool = "fs.get_document_structure"))]
    pub(crate) async fn fs_get_document_structure(
        &self,
        Parameters(a): Parameters<GetDocumentStructureArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.authorize_only(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            crate::tools::artifacts::document_structure(
                &self.state,
                &a.mount_id,
                &path,
                a.marker.as_deref(),
            )
            .await
        }
        .await;
        to_call_result("fs.get_document_structure", out)
    }

    #[tool(
        name = "fs.get_image",
        description = "Get one image kept from a document's last conversion: its picture as base64, its format and its caption."
    )]
    #[tracing::instrument(skip(self, a), fields(mcp.tool = "fs.get_image"))]
    pub(crate) async fn fs_get_image(
        &self,
        Parameters(a): Parameters<GetImageArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.authorize_only(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            crate::tools::artifacts::get_image(&self.state, &a.mount_id, &path, &a.id).await
        }
        .await;
        to_call_result("fs.get_image", out)
    }

    #[tool(
        name = "fs.list_tables",
        description = "List the tables kept from a document's last conversion, in reading order, 100 per page."
    )]
    #[tracing::instrument(skip(self, a), fields(mcp.tool = "fs.list_tables"))]
    pub(crate) async fn fs_list_tables(
        &self,
        Parameters(a): Parameters<ListTablesArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.authorize_only(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            crate::tools::artifacts::list_tables(
                &self.state,
                &a.mount_id,
                &path,
                a.marker.as_deref(),
            )
            .await
        }
        .await;
        to_call_result("fs.list_tables", out)
    }

    #[tool(
        name = "fs.get_table",
        description = "Get one table kept from a document's last conversion, as Markdown or CSV."
    )]
    #[tracing::instrument(skip(self, a), fields(mcp.tool = "fs.get_table"))]
    pub(crate) async fn fs_get_table(
        &self,
        Parameters(a): Parameters<GetTableArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.authorize_only(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            crate::tools::artifacts::get_table(
                &self.state,
                &a.mount_id,
                &path,
                &a.id,
                a.format.as_deref(),
            )
            .await
        }
        .await;
        to_call_result("fs.get_table", out)
    }

    #[tool(
        name = "fs.get_document_view",
        description = "Get a converted document's whole text with an image line at each image and each table in the chosen table mode."
    )]
    #[tracing::instrument(skip(self, a), fields(mcp.tool = "fs.get_document_view"))]
    pub(crate) async fn fs_get_document_view(
        &self,
        Parameters(a): Parameters<DocumentViewArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.authorize_only(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            crate::tools::artifacts::document_view(
                &self.state,
                &a.mount_id,
                &path,
                a.captions,
                a.table_mode.as_deref(),
                a.view.as_deref(),
            )
            .await
        }
        .await;
        to_call_result("fs.get_document_view", out)
    }

    #[tool(
        name = "fs.write_docx",
        description = "Render Markdown into a .docx Word document and write it to the volume."
    )]
    pub(crate) async fn fs_write_docx(
        &self,
        Parameters(a): Parameters<WriteDocxArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            let res = fs_ops::write_docx(
                &client,
                &self.state.safety,
                &self.person,
                &a.mount_id,
                &path,
                &a.markdown,
                a.title.as_deref(),
                a.overwrite,
            )
            .await?;
            indexer::after_write_reread(&self.state, &a.mount_id, &path, &client).await;
            Ok(res)
        }
        .await;
        to_call_result("fs.write_docx", out)
    }

    #[tool(
        name = "fs.documentize",
        description = "Convert a stored document through the document service and keep its text, images, tables and headings as metadata, no file is written. Returns path and characters."
    )]
    pub(crate) async fn fs_documentize(
        &self,
        Parameters(a): Parameters<DocumentizeArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let client = self.volume(&a.mount_id).await?;
            let path = self.norm(&a.path)?;
            let doc = self.state.doc_service_for(&a.mount_id).await?;
            let res = fs_ops::documentize(
                &client,
                &self.state.safety,
                doc.as_deref(),
                &self.person,
                &a.mount_id,
                &path,
                a.overwrite,
            )
            .await?;
            indexer::after_companion(&self.state, &a.mount_id, &res, &client).await;
            Ok(res)
        }
        .await;
        to_call_result("fs.documentize", out)
    }

    // ── admin.* family ────────────────────────────────────────────────

    #[tool(
        name = "admin.create_project",
        description = "Create a project for a designated owner and provision its volume on a storage backend, given by name or id and optional when only one is available (platform admin only)."
    )]
    pub(crate) async fn admin_create_project(
        &self,
        Parameters(a): Parameters<CreateProjectArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.state.require_admin(&self.person)?;
            validate_project_id(&a.project_id)?;
            if a.owner.trim().is_empty() {
                return Err(ToolError::invalid_argument("owner is required"));
            }
            if a.file_retention_days == Some(0) || a.file_retention_days.is_some_and(|d| d < 0) {
                return Err(ToolError::invalid_argument("file_retention_days must be > 0"));
            }
            if a.project_retention_days == Some(0)
                || a.project_retention_days.is_some_and(|d| d < 0)
            {
                return Err(ToolError::invalid_argument("project_retention_days must be > 0"));
            }
            let config = crate::storage::traits::PurgeConfig {
                autopurge_enabled: a.autopurge_enabled,
                use_internal_purge: a.use_internal_purge,
                file_retention_days: a.file_retention_days,
                project_retention_days: a.project_retention_days,
            };
            let chosen = crate::tools::backends::choose_backend(
                &self.state,
                &self.person,
                a.backend.as_deref(),
            )
            .await?;
            let project = self
                .state
                .admin
                .create_project_with_purge_config(&a.project_id, &a.owner, config)
                .await?;
            if let (Some(id), Some(store)) = (&chosen, self.state.stores.relational().backends())
                && let Err(e) = store.set_project_backend(&a.project_id, id).await
            {
                let _ = self.state.admin.delete_project(&a.project_id).await;
                return Err(e);
            }
            if let Err(e) = self.state.stores.provision_volume(&a.project_id).await {
                let _ = self.state.admin.delete_project(&a.project_id).await;
                return Err(e);
            }
            crate::tools::admin::record_project_op(
                &self.state,
                &self.person,
                &project.id,
                "project.create",
                &format!("owner {}", project.owner),
            );
            Ok(serde_json::json!({
                "project_id": project.id,
                "owner": project.owner,
                "created_at": project.created_at,
            }))
        }
        .await;
        to_call_result("admin.create_project", out)
    }

    #[tool(
        name = "admin.delete_project",
        description = "Delete a project and recursively tear down its volume (owner or platform admin)."
    )]
    pub(crate) async fn admin_delete_project(
        &self,
        Parameters(a): Parameters<ProjectIdArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.state.require_owner_or_admin(&a.project_id, &self.person).await?;
            crate::purge::remove_project(
                &a.project_id,
                &self.state.stores,
                self.state.admin.as_ref(),
                &self.state.config,
                self.state.search.as_ref(),
            )
            .await?;
            crate::tools::admin::record_project_op(
                &self.state,
                &self.person,
                &a.project_id,
                "project.delete",
                "",
            );
            Ok(serde_json::json!({"project_id": a.project_id, "deleted": true}))
        }
        .await;
        to_call_result("admin.delete_project", out)
    }

    #[tool(name = "admin.list_projects", description = "List projects the caller can access.")]
    async fn admin_list_projects(&self) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let person = normalize_identity(&self.person);
            let projects = self.state.admin.list_projects_for(&self.person).await?;
            let entries: Vec<Value> = projects
                .into_iter()
                .map(|p| {
                    serde_json::json!({
                        "project_id": p.id,
                        "owner": p.owner,
                        "created_at": p.created_at,
                        "index_mode": p.index_mode,
                        "is_owner": normalize_identity(&p.owner) == person,
                    })
                })
                .collect();
            Ok(serde_json::json!({"projects": entries}))
        }
        .await;
        to_call_result("admin.list_projects", out)
    }

    #[tool(
        name = "admin.list_all_projects",
        description = "List every project (platform admin only)."
    )]
    async fn admin_list_all_projects(&self) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.state.require_admin(&self.person)?;
            let projects = self.state.admin.list_all_projects().await?;
            let entries: Vec<Value> = projects
                .into_iter()
                .map(|p| {
                    serde_json::json!({
                        "project_id": p.id,
                        "owner": p.owner,
                        "created_at": p.created_at,
                        "index_mode": p.index_mode,
                    })
                })
                .collect();
            Ok(serde_json::json!({"projects": entries}))
        }
        .await;
        to_call_result("admin.list_all_projects", out)
    }

    #[tool(
        name = "admin.list_deleted_projects",
        description = "List soft-deleted projects visible to the caller, with a countdown to \
                        permanent removal (membership-filtered, platform admin sees all)."
    )]
    async fn admin_list_deleted_projects(&self) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let person = normalize_identity(&self.person);
            let is_admin = self.state.is_admin(&self.person);
            let grace_days = self.state.config.safety.project_purge_grace_days;
            let now = crate::util::now_unix();
            let mut entries = Vec::new();
            for (project_id, deleted_at) in self.state.admin.list_soft_deleted_projects().await? {
                if !is_admin && !self.state.admin.is_member(&project_id, &person).await? {
                    continue;
                }
                let owner = self
                    .state
                    .admin
                    .get_project(&project_id)
                    .await?
                    .map(|p| p.owner)
                    .unwrap_or_default();
                let deleted_unix = parse_deleted_at(&deleted_at)?;
                let days_elapsed = ((now - deleted_unix) / SECONDS_PER_DAY).floor() as i64;
                let days_until_permanent_removal = grace_days - days_elapsed;
                entries.push(serde_json::json!({
                    "project_id": project_id,
                    "owner": owner,
                    "deleted_at": deleted_at,
                    "days_until_permanent_removal": days_until_permanent_removal,
                }));
            }
            Ok(serde_json::json!({"deleted_projects": entries}))
        }
        .await;
        to_call_result("admin.list_deleted_projects", out)
    }

    #[tool(
        name = "admin.undelete_project",
        description = "Clear a project's soft-delete flag, immediately restoring access (owner or platform admin)."
    )]
    pub(crate) async fn admin_undelete_project(
        &self,
        Parameters(a): Parameters<ProjectIdArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.state.require_owner_or_admin(&a.project_id, &self.person).await?;
            self.state.admin.undelete_project(&a.project_id).await?;
            crate::tools::admin::record_project_op(
                &self.state,
                &self.person,
                &a.project_id,
                "project.undelete",
                "",
            );
            Ok(serde_json::json!({"project_id": a.project_id, "undeleted": true}))
        }
        .await;
        to_call_result("admin.undelete_project", out)
    }

    #[tool(
        name = "admin.create_user",
        description = "Create a local user with a random one time password, returned once; the user must change it at the first sign in (platform admin only)."
    )]
    pub(crate) async fn admin_create_user(
        &self,
        Parameters(a): Parameters<CreateUserArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out =
            crate::tools::users::create_user(&self.state, &self.person, &a.email, a.is_admin).await;
        to_call_result("admin.create_user", out)
    }

    #[tool(
        name = "admin.list_users",
        description = "List the local users ordered by email: role, state, whether a password change is pending and the creation time, never a password (platform admin only)."
    )]
    pub(crate) async fn admin_list_users(&self) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::users::list_users(&self.state, &self.person).await;
        to_call_result("admin.list_users", out)
    }

    #[tool(
        name = "admin.set_user_disabled",
        description = "Disable or enable a local user; disabling ends every session of the user at once (platform admin only)."
    )]
    pub(crate) async fn admin_set_user_disabled(
        &self,
        Parameters(a): Parameters<SetUserDisabledArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out =
            crate::tools::users::set_user_disabled(&self.state, &self.person, &a.email, a.disabled)
                .await;
        to_call_result("admin.set_user_disabled", out)
    }

    #[tool(
        name = "admin.set_user_admin",
        description = "Give or take the administrator flag of a local user; the last active administrator cannot be demoted (platform admin only)."
    )]
    pub(crate) async fn admin_set_user_admin(
        &self,
        Parameters(a): Parameters<SetUserAdminArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out =
            crate::tools::users::set_user_admin(&self.state, &self.person, &a.email, a.is_admin)
                .await;
        to_call_result("admin.set_user_admin", out)
    }

    #[tool(
        name = "admin.reset_user_password",
        description = "Set a new random one time password for a local user, returned once, and end every session of the user (platform admin only)."
    )]
    pub(crate) async fn admin_reset_user_password(
        &self,
        Parameters(a): Parameters<UserEmailArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out =
            crate::tools::users::reset_user_password(&self.state, &self.person, &a.email).await;
        to_call_result("admin.reset_user_password", out)
    }

    #[tool(
        name = "admin.reset_user_mfa",
        description = "Turn the second factor of a local user off: secret, recovery codes and every session of the user go (platform admin only)."
    )]
    pub(crate) async fn admin_reset_user_mfa(
        &self,
        Parameters(a): Parameters<UserEmailArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::users::reset_user_mfa(&self.state, &self.person, &a.email).await;
        to_call_result("admin.reset_user_mfa", out)
    }

    #[tool(
        name = "admin.get_require_mfa",
        description = "Read auth.require_mfa: the running value and whether the stored value differs and waits for a restart (platform admin only)."
    )]
    pub(crate) async fn admin_get_require_mfa(&self) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::users::get_require_mfa(&self.state, &self.person).await;
        to_call_result("admin.get_require_mfa", out)
    }

    #[tool(
        name = "admin.set_require_mfa",
        description = "Set auth.require_mfa, applied at the next start (platform admin only)."
    )]
    pub(crate) async fn admin_set_require_mfa(
        &self,
        Parameters(a): Parameters<SetRequireMfaArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out =
            crate::tools::users::set_require_mfa(&self.state, &self.person, a.require_mfa).await;
        to_call_result("admin.set_require_mfa", out)
    }

    #[tool(
        name = "admin.create_storage_backend",
        description = "Create a storage backend, kind local (dir), s3 (endpoint, access_key, secret_key; MinIO is an s3 endpoint) or gdrive, test it with a throwaway object, and give access to the listed people or * for everyone; a gdrive backend answers with a Google URL to open in a browser and is saved when Google returns; secrets are stored encrypted and never returned (platform admin only)."
    )]
    pub(crate) async fn admin_create_storage_backend(
        &self,
        Parameters(a): Parameters<CreateStorageBackendArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let s = crate::tools::backends::settings_of(&[
            ("dir", &a.dir),
            ("endpoint", &a.endpoint),
            ("region", &a.region),
            ("bucket_prefix", &a.bucket_prefix),
            ("access_key", &a.access_key),
            ("secret_key", &a.secret_key),
        ]);
        let access = crate::tools::backends::split_access(&a.access);
        let out = crate::tools::backends::create_backend(
            &self.state,
            &self.person,
            &a.name,
            &a.kind,
            &s,
            &access,
        )
        .await;
        to_call_result("admin.create_storage_backend", out)
    }

    #[tool(
        name = "admin.list_storage_backends",
        description = "List the storage backends the caller may use; a platform admin also sees settings, secret state, access list and project count."
    )]
    pub(crate) async fn admin_list_storage_backends(&self) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::backends::list_backends(&self.state, &self.person).await;
        to_call_result("admin.list_storage_backends", out)
    }

    #[tool(
        name = "admin.update_storage_backend",
        description = "Change a storage backend by name or id: rename it or change its settings; a blank field keeps the stored value and the result is tested again (platform admin only)."
    )]
    pub(crate) async fn admin_update_storage_backend(
        &self,
        Parameters(a): Parameters<UpdateStorageBackendArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let s = crate::tools::backends::settings_of(&[
            ("dir", &a.dir),
            ("endpoint", &a.endpoint),
            ("region", &a.region),
            ("bucket_prefix", &a.bucket_prefix),
            ("access_key", &a.access_key),
            ("secret_key", &a.secret_key),
        ]);
        let name = Some(a.name.as_str()).filter(|n| !n.trim().is_empty());
        let out =
            crate::tools::backends::update_backend(&self.state, &self.person, &a.backend, name, &s)
                .await;
        to_call_result("admin.update_storage_backend", out)
    }

    #[tool(
        name = "admin.reconnect_storage_backend",
        description = "Start connecting a Google Drive storage backend again, after its token was revoked: returns the Google consent URL to open in a browser, valid ten minutes (platform admin only)."
    )]
    pub(crate) async fn admin_reconnect_storage_backend(
        &self,
        Parameters(a): Parameters<StorageBackendArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out =
            crate::tools::backends::reconnect_backend(&self.state, &self.person, &a.backend).await;
        to_call_result("admin.reconnect_storage_backend", out)
    }

    #[tool(
        name = "admin.delete_storage_backend",
        description = "Delete a storage backend by name or id, refused while a project uses it (platform admin only)."
    )]
    pub(crate) async fn admin_delete_storage_backend(
        &self,
        Parameters(a): Parameters<StorageBackendArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out =
            crate::tools::backends::delete_backend(&self.state, &self.person, &a.backend).await;
        to_call_result("admin.delete_storage_backend", out)
    }

    #[tool(
        name = "admin.set_storage_backend_access",
        description = "Replace the access list of a storage backend: people emails separated by commas, or * for everyone; an empty list leaves it to the platform admin (platform admin only)."
    )]
    pub(crate) async fn admin_set_storage_backend_access(
        &self,
        Parameters(a): Parameters<StorageBackendAccessArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let list = crate::tools::backends::split_access(&a.access);
        let out = crate::tools::backends::set_backend_access(
            &self.state,
            &self.person,
            &a.backend,
            &list,
        )
        .await;
        to_call_result("admin.set_storage_backend_access", out)
    }

    #[tool(
        name = "admin.drive_status",
        description = "Read the Google Drive state of the caller: whether Drive is enabled, whether her Google account is connected, and for each project she owns its linked folder, last sync result and whether a sync is running."
    )]
    pub(crate) async fn admin_drive_status(&self) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::drive::drive_status(&self.state, &self.person).await;
        to_call_result("admin.drive_status", out)
    }

    #[tool(
        name = "admin.drive_connect",
        description = "Start connecting the caller's Google account to Drive: returns the Google consent URL to open in a browser, valid ten minutes; the connection completes when Google returns to the server."
    )]
    pub(crate) async fn admin_drive_connect(&self) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::drive::drive_connect(&self.state, &self.person).await;
        to_call_result("admin.drive_connect", out)
    }

    #[tool(
        name = "admin.drive_disconnect",
        description = "Delete the caller's stored Google token; the folders she linked stop syncing until she connects again."
    )]
    pub(crate) async fn admin_drive_disconnect(&self) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::drive::drive_disconnect(&self.state, &self.person).await;
        to_call_result("admin.drive_disconnect", out)
    }

    #[tool(
        name = "admin.drive_link",
        description = "Link one Google Drive folder, given as a URL or an identifier, to a project the caller owns, read only; the folder is read first. Files are copied into target_dir, /drive by default."
    )]
    pub(crate) async fn admin_drive_link(
        &self,
        Parameters(a): Parameters<DriveLinkArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::drive::drive_link(
            &self.state,
            &self.person,
            &a.project_id,
            &a.folder,
            &a.target_dir,
        )
        .await;
        to_call_result("admin.drive_link", out)
    }

    #[tool(
        name = "admin.drive_unlink",
        description = "Unlink the Drive folder of a project the caller owns; the files already copied stay."
    )]
    pub(crate) async fn admin_drive_unlink(
        &self,
        Parameters(a): Parameters<ProjectIdArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::drive::drive_unlink(&self.state, &self.person, &a.project_id).await;
        to_call_result("admin.drive_unlink", out)
    }

    #[tool(
        name = "admin.drive_sync",
        description = "Start a one way copy of the linked Drive folder into the project in the background, refused while one is running; read the result with admin.drive_status."
    )]
    pub(crate) async fn admin_drive_sync(
        &self,
        Parameters(a): Parameters<ProjectIdArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::drive::drive_sync(&self.state, &self.person, &a.project_id).await;
        to_call_result("admin.drive_sync", out)
    }

    #[tool(
        name = "admin.list_access_tokens",
        description = "List personal access tokens, optionally filtered by owner email, never returning raw tokens or hashes (platform admin only)."
    )]
    pub(crate) async fn admin_list_access_tokens(
        &self,
        Parameters(a): Parameters<ListAccessTokensArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out =
            crate::tools::users::list_access_tokens(&self.state, &self.person, a.owner.as_deref())
                .await;
        to_call_result("admin.list_access_tokens", out)
    }

    #[tool(
        name = "admin.revoke_access_token",
        description = "Revoke a personal access token by token_id, taking effect immediately (platform admin only)."
    )]
    pub(crate) async fn admin_revoke_access_token(
        &self,
        Parameters(a): Parameters<RevokeAccessTokenArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out =
            crate::tools::users::revoke_access_token(&self.state, &self.person, &a.token_id).await;
        to_call_result("admin.revoke_access_token", out)
    }

    #[tool(
        name = "admin.add_member",
        description = "Add a person to a project (owner or platform admin)."
    )]
    pub(crate) async fn admin_add_member(
        &self,
        Parameters(a): Parameters<ProjectPersonArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.state.require_owner_or_admin(&a.project_id, &self.person).await?;
            let member =
                self.state.admin.add_member(&a.project_id, &a.person, &self.person).await?;
            crate::tools::admin::record_project_op(
                &self.state,
                &self.person,
                &a.project_id,
                "project.member_add",
                &a.person,
            );
            Ok(serde_json::json!({
                "project_id": a.project_id,
                "person": member.person,
                "role": member.role,
            }))
        }
        .await;
        to_call_result("admin.add_member", out)
    }

    #[tool(
        name = "admin.remove_member",
        description = "Remove a person from a project (owner or platform admin)."
    )]
    pub(crate) async fn admin_remove_member(
        &self,
        Parameters(a): Parameters<ProjectPersonArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.state.require_owner_or_admin(&a.project_id, &self.person).await?;
            self.state.admin.remove_member(&a.project_id, &a.person).await?;
            crate::tools::admin::record_project_op(
                &self.state,
                &self.person,
                &a.project_id,
                "project.member_remove",
                &a.person,
            );
            Ok(serde_json::json!({
                "project_id": a.project_id,
                "person": a.person,
                "removed": true,
            }))
        }
        .await;
        to_call_result("admin.remove_member", out)
    }

    #[tool(
        name = "admin.list_members",
        description = "List members of a project (member or platform admin)."
    )]
    async fn admin_list_members(
        &self,
        Parameters(a): Parameters<ProjectIdArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            if self.state.is_admin(&self.person) {
                if self.state.admin.get_project(&a.project_id).await?.is_none() {
                    return Err(ToolError::project_not_found(&a.project_id));
                }
            } else {
                self.state.admin.require_member(&a.project_id, &self.person).await?;
            }
            let members = self.state.admin.list_members(&a.project_id).await?;
            let entries: Vec<Value> = members
                .into_iter()
                .map(|m| {
                    serde_json::json!({"person": m.person, "role": m.role, "added_by": m.added_by})
                })
                .collect();
            Ok(serde_json::json!({"project_id": a.project_id, "members": entries}))
        }
        .await;
        to_call_result("admin.list_members", out)
    }

    #[tool(
        name = "admin.set_index_mode",
        description = "Set the search index mode for a project (owner or platform admin). \
             none=no index, bm25=full-text only, rag=vector only, both=full-text and vector. \
             Switching to an active mode triggers an initial full index of existing files in \
             the background. Switching to none wipes the index immediately."
    )]
    pub(crate) async fn admin_set_index_mode(
        &self,
        Parameters(a): Parameters<SetIndexModeArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::admin::set_index_mode_for(
            &self.state,
            &self.person,
            &a.project_id,
            &a.mode,
        )
        .await;
        to_call_result("admin.set_index_mode", out)
    }

    #[tool(
        name = "admin.get_index_mode",
        description = "Get the current search index mode for a project (member or platform admin)."
    )]
    async fn admin_get_index_mode(
        &self,
        Parameters(a): Parameters<ProjectIdArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            if self.state.is_admin(&self.person) {
                if self.state.admin.get_project(&a.project_id).await?.is_none() {
                    return Err(ToolError::project_not_found(&a.project_id));
                }
            } else {
                self.state.admin.require_member(&a.project_id, &self.person).await?;
            }
            let mode = self.state.admin.get_index_mode(&a.project_id).await?;
            Ok(serde_json::json!({"project_id": a.project_id, "index_mode": mode}))
        }
        .await;
        to_call_result("admin.get_index_mode", out)
    }

    #[tool(
        name = "admin.set_purge_config",
        description = "Configure auto-purge for a project: enable flag, internal-vs-external \
             driver choice, and the two independent retention thresholds (owner or platform \
             admin). Either retention value may be absent to disable that axis independently."
    )]
    pub(crate) async fn admin_set_purge_config(
        &self,
        Parameters(a): Parameters<SetPurgeConfigArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.state.require_owner_or_admin(&a.project_id, &self.person).await?;
            if a.file_retention_days == Some(0) {
                return Err(ToolError::invalid_argument("file_retention_days must be > 0"));
            }
            if a.project_retention_days == Some(0) {
                return Err(ToolError::invalid_argument("project_retention_days must be > 0"));
            }
            let config = crate::storage::traits::PurgeConfig {
                autopurge_enabled: a.autopurge_enabled,
                use_internal_purge: a.use_internal_purge,
                file_retention_days: a.file_retention_days.map(i64::from),
                project_retention_days: a.project_retention_days.map(i64::from),
            };
            self.state.admin.set_purge_config(&a.project_id, config).await?;
            crate::tools::admin::record_project_op(
                &self.state,
                &self.person,
                &a.project_id,
                "project.purge_config",
                "",
            );
            Ok(serde_json::json!({
                "project_id": a.project_id,
                "autopurge_enabled": a.autopurge_enabled,
                "use_internal_purge": a.use_internal_purge,
                "file_retention_days": a.file_retention_days,
                "project_retention_days": a.project_retention_days,
            }))
        }
        .await;
        to_call_result("admin.set_purge_config", out)
    }

    #[tool(
        name = "admin.set_project_quota",
        description = "Set or clear a project's maximum storage size in megabytes \
             (platform admin only). max_mb absent or null clears the quota \
             (unlimited); max_mb must be > 0 when present. Lowering the quota \
             below current usage is accepted and evicts nothing."
    )]
    pub(crate) async fn admin_set_project_quota(
        &self,
        Parameters(a): Parameters<SetProjectQuotaArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            // FR-NEW-014: authorization is checked before project existence.
            self.state.require_admin(&self.person)?;
            if a.max_mb == Some(0) {
                return Err(ToolError::invalid_argument("max_mb must be > 0"));
            }
            let quota_bytes = a.max_mb.map(|m| i64::from(m) * 1_048_576);
            self.state.admin.set_quota(&a.project_id, quota_bytes).await?;
            let detail = quota_bytes.map_or("unlimited".to_string(), |b| format!("{b} bytes"));
            crate::tools::admin::record_project_op(
                &self.state,
                &self.person,
                &a.project_id,
                "project.quota",
                &detail,
            );
            Ok(serde_json::json!({
                "project_id": a.project_id,
                "max_mb": a.max_mb,
            }))
        }
        .await;
        to_call_result("admin.set_project_quota", out)
    }

    #[tool(
        name = "admin.get_project_quota",
        description = "Show a project's storage quota and current usage (platform admin or \
             project owner): max_mb is the limit in megabytes, null when unlimited; used_bytes \
             is the sum of every file's size, trashed files included."
    )]
    pub(crate) async fn admin_get_project_quota(
        &self,
        Parameters(a): Parameters<GetProjectQuotaArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::admin::get_project_quota(&self.git_ctx(), &a.project_id).await;
        to_call_result("admin.get_project_quota", out)
    }

    #[tool(
        name = "admin.create_provider",
        description = "Register a model provider: a name, the base address of its service, an authentication scheme ('none' or 'bearer') and, for 'bearer', a secret that is stored encrypted and never returned (platform admin only)."
    )]
    pub(crate) async fn admin_create_provider(
        &self,
        Parameters(a): Parameters<CreateProviderArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let secret = crate::settings::SecretText::new(a.secret);
        let out = crate::tools::models::create_provider(
            &self.state,
            &self.person,
            a.name,
            a.endpoint,
            a.auth_scheme,
            secret,
        )
        .await;
        to_call_result("admin.create_provider", out)
    }

    #[tool(
        name = "admin.update_provider",
        description = "Change the fields given of a model provider; a field not given keeps its value; clear_secret removes the secret (platform admin only)."
    )]
    pub(crate) async fn admin_update_provider(
        &self,
        Parameters(a): Parameters<UpdateProviderArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let update = crate::settings::ProviderUpdate {
            name: a.name,
            endpoint: a.endpoint,
            auth_scheme: a.auth_scheme,
            secret: a.secret.map(crate::settings::SecretText::new),
            clear_secret: a.clear_secret,
            ..Default::default()
        };
        let out = crate::tools::models::update_provider(
            &self.state,
            &self.person,
            &a.provider_id,
            update,
        )
        .await;
        to_call_result("admin.update_provider", out)
    }

    #[tool(
        name = "admin.delete_provider",
        description = "Delete a model provider that has no model, with its secret (platform admin only)."
    )]
    pub(crate) async fn admin_delete_provider(
        &self,
        Parameters(a): Parameters<ProviderIdArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out =
            crate::tools::models::delete_provider(&self.state, &self.person, &a.provider_id).await;
        to_call_result("admin.delete_provider", out)
    }

    #[tool(
        name = "admin.list_providers",
        description = "List the model providers ordered by name without regard to case, 100 per answer, each with has_secret instead of its secret (platform admin only)."
    )]
    pub(crate) async fn admin_list_providers(
        &self,
        Parameters(a): Parameters<MarkerArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::models::list_providers(&self.state, &self.person, &a.marker).await;
        to_call_result("admin.list_providers", out)
    }

    #[tool(
        name = "admin.create_converter",
        description = "Register a document converter: a name and a form, 'program' (a command, a list of arguments holding {document} once and {outdir} at most once, never run through a shell), 'http' (an address, an optional header and secret stored encrypted and never returned) or 'doco' (a doco job service address with the same optional header and secret, a mode async or sync, a poll interval and a count of failed polls), with optional accepted extensions, answer cap in bytes and timeout in seconds (platform admin only)."
    )]
    pub(crate) async fn admin_create_converter(
        &self,
        Parameters(a): Parameters<CreateConverterArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let input = crate::settings::ConverterInput {
            name: a.name,
            form: a.form,
            command: a.command,
            url: a.url,
            auth_header: a.auth_header,
            secret: a.secret,
            file_field: a.file_field,
            response_field: a.response_field,
            extensions: a.extensions,
            max_input_bytes: a.max_input_bytes,
            timeout_seconds: a.timeout_seconds,
            mode: a.mode,
            poll_interval_seconds: a.poll_interval_seconds,
            max_poll_errors: a.max_poll_errors,
            ..Default::default()
        };
        let out =
            crate::tools::converters::create_converter(&self.state, &self.person, input).await;
        to_call_result("admin.create_converter", out)
    }

    #[tool(
        name = "admin.update_converter",
        description = "Change the fields given of a document converter, never its form; a field not given keeps its value; a secret not given or blank keeps the stored one, clear_secret removes it (platform admin only)."
    )]
    pub(crate) async fn admin_update_converter(
        &self,
        Parameters(a): Parameters<UpdateConverterArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let input = crate::settings::ConverterInput {
            name: a.name,
            form: a.form,
            command: a.command,
            url: a.url,
            auth_header: a.auth_header,
            secret: a.secret,
            file_field: a.file_field,
            response_field: a.response_field,
            extensions: a.extensions,
            max_input_bytes: a.max_input_bytes,
            timeout_seconds: a.timeout_seconds,
            mode: a.mode,
            poll_interval_seconds: a.poll_interval_seconds,
            max_poll_errors: a.max_poll_errors,
            clear_secret: a.clear_secret,
            converter_id: None,
            ..Default::default()
        };
        let out = crate::tools::converters::update_converter(
            &self.state,
            &self.person,
            &a.converter_id,
            input,
        )
        .await;
        to_call_result("admin.update_converter", out)
    }

    #[tool(
        name = "admin.list_converters",
        description = "List the document converters ordered by name without regard to case, 100 per answer, each with has_secret instead of its secret (platform admin only)."
    )]
    pub(crate) async fn admin_list_converters(
        &self,
        Parameters(a): Parameters<ListConvertersArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out =
            crate::tools::converters::list_converters(&self.state, &self.person, a.marker).await;
        to_call_result("admin.list_converters", out)
    }

    #[tool(
        name = "admin.set_default_converter",
        description = "Make a document converter the platform default, used by every project that has no converter of its own (platform admin only)."
    )]
    pub(crate) async fn admin_set_default_converter(
        &self,
        Parameters(a): Parameters<SetDefaultConverterArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::converters::set_default_converter(
            &self.state,
            &self.person,
            &a.converter_id,
        )
        .await;
        to_call_result("admin.set_default_converter", out)
    }

    #[tool(
        name = "admin.delete_converter",
        description = "Delete a document converter and its secret, unless it is the platform default or the converter of a project (platform admin only)."
    )]
    pub(crate) async fn admin_delete_converter(
        &self,
        Parameters(a): Parameters<SetDefaultConverterArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out =
            crate::tools::converters::delete_converter(&self.state, &self.person, &a.converter_id)
                .await;
        to_call_result("admin.delete_converter", out)
    }

    #[tool(
        name = "admin.clear_default_converter",
        description = "Remove the platform default converter; answers converter null (platform admin only)."
    )]
    pub(crate) async fn admin_clear_default_converter(&self) -> Result<CallToolResult, ErrorData> {
        let out =
            crate::tools::converters::clear_default_converter(&self.state, &self.person).await;
        to_call_result("admin.clear_default_converter", out)
    }

    #[tool(
        name = "admin.get_default_converter",
        description = "Read the platform default converter, null when none is set (platform admin only)."
    )]
    pub(crate) async fn admin_get_default_converter(&self) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::converters::get_default_converter(&self.state, &self.person).await;
        to_call_result("admin.get_default_converter", out)
    }

    #[tool(
        name = "admin.set_project_converter",
        description = "Make a document converter the converter of a project, a project in its grace period included; gives no access to the files of the project (platform admin only)."
    )]
    pub(crate) async fn admin_set_project_converter(
        &self,
        Parameters(a): Parameters<SetProjectConverterArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::converters::set_project_converter(
            &self.state,
            &self.person,
            &a.project_id,
            &a.converter_id,
        )
        .await;
        to_call_result("admin.set_project_converter", out)
    }

    #[tool(
        name = "admin.clear_project_converter",
        description = "Remove the converter of a project, which then uses the platform default; answers converter null (platform admin only)."
    )]
    pub(crate) async fn admin_clear_project_converter(
        &self,
        Parameters(a): Parameters<ProjectIdArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::converters::clear_project_converter(
            &self.state,
            &self.person,
            &a.project_id,
        )
        .await;
        to_call_result("admin.clear_project_converter", out)
    }

    #[tool(
        name = "admin.get_project_converter",
        description = "Read the converter of a project, null when it has none (platform admin only)."
    )]
    pub(crate) async fn admin_get_project_converter(
        &self,
        Parameters(a): Parameters<ProjectIdArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::converters::get_project_converter(
            &self.state,
            &self.person,
            &a.project_id,
        )
        .await;
        to_call_result("admin.get_project_converter", out)
    }

    #[tool(
        name = "admin.get_indexing_profile",
        description = "Read the indexing profile of a project: the default chunk strategy with its settings, the text embedding model and the image embedding model, each with where it comes from, and whether the vectors are out of date (member or platform admin)."
    )]
    pub(crate) async fn admin_get_indexing_profile(
        &self,
        Parameters(a): Parameters<ProjectIdArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out =
            crate::tools::profile::get_indexing_profile(&self.state, &self.person, &a.project_id)
                .await;
        to_call_result("admin.get_indexing_profile", out)
    }

    #[tool(
        name = "admin.set_indexing_profile",
        description = "Change the indexing profile of a project: the fields given only; an empty text clears a field; changing a model marks the vectors of the project out of date; answers the whole profile (owner or platform admin)."
    )]
    pub(crate) async fn admin_set_indexing_profile(
        &self,
        Parameters(a): Parameters<SetIndexingProfileArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::profile::set_indexing_profile(
            &self.state,
            &self.person,
            &a.project_id,
            a.chunk_strategy,
            a.chunk_settings,
            a.text_model_id,
            a.image_model_id,
        )
        .await;
        to_call_result("admin.set_indexing_profile", out)
    }

    #[tool(
        name = "admin.recalculate_start",
        description = "Start the recalculation of the vectors of a project, or of one file when a path is given, with the models of its profile; one runs per project at a time; answers the job (owner or platform admin)."
    )]
    pub(crate) async fn admin_recalculate_start(
        &self,
        Parameters(a): Parameters<RecalculateStartArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::recalc::recalculate_start(
            &self.state,
            &self.person,
            &a.project_id,
            &a.path,
        )
        .await;
        to_call_result("admin.recalculate_start", out)
    }

    #[tool(
        name = "admin.recalculate_status",
        description = "Read the running recalculation of a project, else the last finished one, with its progress in files, and whether the vectors are out of date (member or platform admin)."
    )]
    pub(crate) async fn admin_recalculate_status(
        &self,
        Parameters(a): Parameters<ProjectIdArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out =
            crate::tools::recalc::recalculate_status(&self.state, &self.person, &a.project_id)
                .await;
        to_call_result("admin.recalculate_status", out)
    }

    #[tool(
        name = "admin.recalculate_cancel",
        description = "Stop the running recalculation of a project after its current file; answers whether one was running (owner or platform admin)."
    )]
    pub(crate) async fn admin_recalculate_cancel(
        &self,
        Parameters(a): Parameters<ProjectIdArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out =
            crate::tools::recalc::recalculate_cancel(&self.state, &self.person, &a.project_id)
                .await;
        to_call_result("admin.recalculate_cancel", out)
    }

    #[tool(
        name = "admin.create_model",
        description = "Register a model of a provider: a name, a kind (text_embedding, image_embedding, reranker or chat), for the embedding kinds the dimension is measured with one request to the provider, and optionally a limit of input tokens (platform admin only)."
    )]
    pub(crate) async fn admin_create_model(
        &self,
        Parameters(a): Parameters<CreateModelArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let input = crate::settings::ModelInput {
            provider_id: a.provider_id,
            name: a.name,
            kind: a.kind,
            dimension: a.dimension,
            max_input_tokens: a.max_input_tokens,
        };
        let out = crate::tools::models::create_model(&self.state, &self.person, input).await;
        to_call_result("admin.create_model", out)
    }

    #[tool(
        name = "admin.update_model",
        description = "Change the name, the dimension or the input token limit of a model; a field not given keeps its value; max_input_tokens 0 removes the limit (platform admin only)."
    )]
    pub(crate) async fn admin_update_model(
        &self,
        Parameters(a): Parameters<UpdateModelArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let update = crate::settings::ModelUpdate {
            name: a.name,
            dimension: a.dimension,
            max_input_tokens: a.max_input_tokens,
        };
        let out =
            crate::tools::models::update_model(&self.state, &self.person, &a.model_id, update)
                .await;
        to_call_result("admin.update_model", out)
    }

    #[tool(
        name = "admin.delete_model",
        description = "Delete a model that is not a server default (platform admin only)."
    )]
    pub(crate) async fn admin_delete_model(
        &self,
        Parameters(a): Parameters<ModelIdArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::models::delete_model(&self.state, &self.person, &a.model_id).await;
        to_call_result("admin.delete_model", out)
    }

    #[tool(
        name = "admin.list_models",
        description = "List the models ordered by provider name then model name without regard to case, 100 per answer, optionally of one provider or one kind (platform admin only)."
    )]
    pub(crate) async fn admin_list_models(
        &self,
        Parameters(a): Parameters<ListModelsArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::models::list_models(
            &self.state,
            &self.person,
            &a.provider_id,
            &a.kind,
            &a.marker,
        )
        .await;
        to_call_result("admin.list_models", out)
    }

    #[tool(
        name = "admin.set_default_model",
        description = "Make a model the server default of its kind, text_embedding, image_embedding or reranker, replacing the previous default; a text embedding default is used at its own measured dimension; projects already indexed must recalculate their vectors (platform admin only)."
    )]
    pub(crate) async fn admin_set_default_model(
        &self,
        Parameters(a): Parameters<SetDefaultModelArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::models::set_default_model(
            &self.state,
            &self.person,
            &a.kind,
            &a.model_id,
        )
        .await;
        to_call_result("admin.set_default_model", out)
    }

    #[tool(
        name = "admin.clear_default_model",
        description = "Remove the server default of a kind, text_embedding, image_embedding or reranker; a kind with no default is not an error (platform admin only)."
    )]
    pub(crate) async fn admin_clear_default_model(
        &self,
        Parameters(a): Parameters<ClearDefaultModelArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out =
            crate::tools::models::clear_default_model(&self.state, &self.person, &a.kind).await;
        to_call_result("admin.clear_default_model", out)
    }

    #[tool(
        name = "admin.get_default_models",
        description = "Read the server default text embedding model, image embedding model and reranker, null for a kind with none (platform admin only)."
    )]
    pub(crate) async fn admin_get_default_models(&self) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::models::get_default_models(&self.state, &self.person).await;
        to_call_result("admin.get_default_models", out)
    }

    #[tool(
        name = "admin.list_setting_changes",
        description = "List the record of changes of the platform settings, newest first, 100 per answer: who changed what, when, and which fields (platform admin only)."
    )]
    pub(crate) async fn admin_list_setting_changes(
        &self,
        Parameters(a): Parameters<MarkerArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out =
            crate::tools::models::list_setting_changes(&self.state, &self.person, &a.marker).await;
        to_call_result("admin.list_setting_changes", out)
    }

    #[tool(
        name = "admin.list_settings",
        description = "List the server setting sections (safety, api, extract, doc, sqlite, db, doc_service, search, git, web, context7, server, auth, infra, backup, drive) with where each value comes from (database, yaml or default), whether a restart is needed to apply it, and who changed it last (platform admin only)."
    )]
    pub(crate) async fn admin_list_settings(&self) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::settings::list_settings(&self.state, &self.person).await;
        to_call_result("admin.list_settings", out)
    }

    #[tool(
        name = "admin.get_setting",
        description = "Read one server setting section: its value without secrets, for each secret whether it is set and its last 4 characters, where it comes from, and whether a restart is needed to apply it (platform admin only)."
    )]
    pub(crate) async fn admin_get_setting(
        &self,
        Parameters(a): Parameters<SectionArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::settings::get_setting(&self.state, &self.person, &a.section).await;
        to_call_result("admin.get_setting", out)
    }

    #[tool(
        name = "admin.set_setting",
        description = "Change keys of one server setting section: the keys given are merged over the section, an unknown key or a value that today's configuration check refuses is refused, a secret key set to an empty text is cleared; the change applies at the next start (platform admin only)."
    )]
    pub(crate) async fn admin_set_setting(
        &self,
        Parameters(a): Parameters<SetSettingArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::settings::set_setting(
            &self.state,
            &self.person,
            &a.section,
            a.value.unwrap_or(serde_json::Value::Null),
        )
        .await;
        to_call_result("admin.set_setting", out)
    }

    #[tool(
        name = "admin.get_project_disk_usage",
        description = "List a project's files from the largest to the smallest (platform admin \
             or project owner), with the limit in MB (null when unlimited), the bytes used, the \
             number of files and whether the list was cut. Trashed files are listed too."
    )]
    pub(crate) async fn admin_get_project_disk_usage(
        &self,
        Parameters(a): Parameters<GetProjectDiskUsageArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out =
            crate::tools::admin::get_project_disk_usage(&self.git_ctx(), &a.project_id, a.limit)
                .await;
        to_call_result("admin.get_project_disk_usage", out)
    }

    #[tool(
        name = "admin.get_project_folder_usage",
        description = "List one folder of a project (platform admin or project owner): its size \
             and file count, and its direct folders and files from the largest to the smallest, a \
             folder counting everything below it. Trashed files are counted."
    )]
    pub(crate) async fn admin_get_project_folder_usage(
        &self,
        Parameters(a): Parameters<GetProjectFolderUsageArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::admin::get_project_folder_usage(
            &self.git_ctx(),
            &a.project_id,
            a.folder.as_deref(),
            a.limit,
        )
        .await;
        to_call_result("admin.get_project_folder_usage", out)
    }

    // ── search.* family ────────────────────────────────────────────

    #[tool(
        name = "search.index",
        description = "Index a file or directory into the search engine for this volume."
    )]
    pub(crate) async fn search_index(
        &self,
        Parameters(a): Parameters<SearchIndexArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let sizes = a.chunk_size.is_some() || a.chunk_overlap.is_some();
        let out = crate::tools::search_semantic::index(
            &self.state,
            &self.person,
            &a.mount_id,
            &a.path,
            a.recursive,
            sizes,
        )
        .await;
        to_call_result("search.index", out)
    }

    #[tool(
        name = "search.query",
        description = "Search indexed content. mode overrides the server default (bm25, rag, both)."
    )]
    pub(crate) async fn search_query(
        &self,
        Parameters(a): Parameters<SearchQueryArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::search_semantic::query(
            &self.state,
            &self.person,
            &a.mount_id,
            &a.query,
            a.mode.clone(),
            a.top_k as usize,
            a.rerank,
        )
        .await;
        to_call_result("search.query", out)
    }

    #[tool(
        name = "search.chunks",
        description = "Find the chunks closest to one or several inputs, texts and images (an image is turned into text by the project's converter). Answers, per input labeled S1, S2, I1, lines of document, chunk number, text and similarity (1 minus cosine distance), best first, with optional chunks before and after each line marked as context."
    )]
    pub(crate) async fn search_chunks(
        &self,
        Parameters(a): Parameters<SearchChunksArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let inputs: Vec<crate::tools::search_chunks::InputArg> = a
            .inputs
            .into_iter()
            .map(|i| crate::tools::search_chunks::InputArg { text: i.text, image: i.image })
            .collect();
        let out = crate::tools::search_chunks::chunks(
            &self.state,
            &self.person,
            &a.mount_id,
            &inputs,
            a.top_k,
            a.context_before,
            a.context_after,
        )
        .await;
        to_call_result("search.chunks", out)
    }

    #[tool(
        name = "search.documents",
        description = "Find the documents closest to one or several inputs, texts and images (an image is turned into text by the project's converter). Each document is scored per input from its best chunk, lifted by its other chunks above the floor, then by the weighted mean over the inputs; an input a document does not match scores 0. Answers documents best first with the score, and per input its score, the number of chunks counted and the best chunk as proof."
    )]
    pub(crate) async fn search_documents(
        &self,
        Parameters(a): Parameters<SearchDocumentsArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let inputs: Vec<crate::tools::search_chunks::InputArg> = a
            .inputs
            .into_iter()
            .map(|i| crate::tools::search_chunks::InputArg { text: i.text, image: i.image })
            .collect();
        let out = crate::tools::search_chunks::documents(
            &self.state,
            &self.person,
            &a.mount_id,
            &inputs,
            a.top_k,
            a.floor,
            a.boost,
            a.weights.as_deref(),
        )
        .await;
        to_call_result("search.documents", out)
    }

    #[tool(
        name = "search.images",
        description = "Find the stored images closest to one or several inputs, pictures or texts, with the project's image model. Answers, per input labeled S1, S2, I1, lines of document, image number, the caption and OCR text stored beside it and similarity (1 minus cosine distance), best first."
    )]
    pub(crate) async fn search_images(
        &self,
        Parameters(a): Parameters<SearchImagesArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let inputs: Vec<crate::tools::search_chunks::InputArg> = a
            .inputs
            .into_iter()
            .map(|i| crate::tools::search_chunks::InputArg { text: i.text, image: i.image })
            .collect();
        let out = crate::tools::search_chunks::images(
            &self.state,
            &self.person,
            &a.mount_id,
            &inputs,
            a.top_k,
        )
        .await;
        to_call_result("search.images", out)
    }

    #[tool(name = "search.delete", description = "Remove a path from the search index.")]
    async fn search_delete(
        &self,
        Parameters(a): Parameters<SearchDeleteArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.state.authorize(&a.mount_id, &self.person).await?;
            let path = self.norm(&a.path)?;
            let _recursive = a.recursive;

            let backend = self.state.search.as_ref().ok_or_else(|| {
                ToolError::not_supported(
                    "search is not enabled; set search.enabled: true in config",
                )
            })?;

            let deleted = backend.delete_path(&a.mount_id, &path).await?;

            Ok(serde_json::json!({ "deleted": deleted }))
        }
        .await;
        to_call_result("search.delete", out)
    }

    #[tool(name = "search.status", description = "Report index statistics for this volume.")]
    pub(crate) async fn search_status(
        &self,
        Parameters(a): Parameters<MountOnlyArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            self.state.authorize(&a.mount_id, &self.person).await?;

            let backend = self.state.search.as_ref().ok_or_else(|| {
                ToolError::not_supported(
                    "search is not enabled; set search.enabled: true in config",
                )
            })?;

            let stats = backend.stats(&a.mount_id).await?;

            Ok(serde_json::json!({
                "bm25_docs": stats.bm25_docs,
                "vector_chunks": stats.vector_chunks,
                "mode": stats.mode,
                "bm25_warm": stats.bm25_warm,
            }))
        }
        .await;
        to_call_result("search.status", out)
    }

    // ── git.* core family (39 tools) ──────────────────────────────────────

    #[tool(name = "git.init", description = "Initialize the volume as a git repository.")]
    async fn git_init(
        &self,
        Parameters(a): Parameters<MountOnlyArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_init(self.git_ctx(), a, None).await;
        to_call_result("git.init", out)
    }

    #[tool(name = "git.status", description = "Show HEAD, current branch, and all refs.")]
    async fn git_status(
        &self,
        Parameters(a): Parameters<MountOnlyArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_status(self.git_ctx(), a, None).await;
        to_call_result("git.status", out)
    }

    #[tool(name = "git.branches", description = "List all branches with their SHA.")]
    async fn git_branches(
        &self,
        Parameters(a): Parameters<MountOnlyArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_branches(self.git_ctx(), a, None).await;
        to_call_result("git.branches", out)
    }

    #[tool(
        name = "git.branch_create",
        description = "Create a branch at a start point, optionally checking it out."
    )]
    async fn git_branch_create(
        &self,
        Parameters(a): Parameters<GitBranchCreateArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_branch_create(self.git_ctx(), a, None).await;
        to_call_result("git.branch_create", out)
    }

    #[tool(
        name = "git.branch_switch",
        description = "Switch HEAD to an existing branch, rewriting the volume to match its commit."
    )]
    async fn git_branch_switch(
        &self,
        Parameters(a): Parameters<GitBranchSwitchArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_branch_switch(self.git_ctx(), a, None).await;
        to_call_result("git.branch_switch", out)
    }

    #[tool(
        name = "git.branch_delete",
        description = "Delete a branch. Refuses the branch currently checked out, and refuses a branch holding commits reachable from no other ref unless force is true. Removes the ref only: every commit stays in the object store, so a mistaken delete is undone by recreating the branch at the reported sha with git.branch_create."
    )]
    async fn git_branch_delete(
        &self,
        Parameters(a): Parameters<GitBranchDeleteArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_branch_delete(self.git_ctx(), a, None).await;
        to_call_result("git.branch_delete", out)
    }

    #[tool(
        name = "git.branch_reset",
        description = "Move a branch pointer to another commit, the equivalent of git branch -f. Refuses a move that is not a fast-forward unless force is true, and always reports old_sha so a mistaken move is undone by moving back to it. On the branch currently checked out it also rewrites the volume to the target commit's tree, discarding uncommitted changes; on any other branch it moves the ref and leaves every file alone."
    )]
    async fn git_branch_reset(
        &self,
        Parameters(a): Parameters<GitBranchResetArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_branch_reset(self.git_ctx(), a, None).await;
        to_call_result("git.branch_reset", out)
    }

    #[tool(
        name = "git.reset",
        description = "Move the current branch's pointer to another commit, the equivalent of git reset. Mode soft moves the pointer alone and leaves every volume file exactly as it is, so the changes of the commits left behind stay in the volume ready to be committed again. Mode hard also rewrites the volume to the target commit's tree, discarding uncommitted changes. There is no mixed mode. Commits the branch no longer reaches are orphaned, never deleted, so a mistaken reset is undone by resetting back to the reported old_sha."
    )]
    async fn git_reset(
        &self,
        Parameters(a): Parameters<GitResetArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_reset(self.git_ctx(), a, None).await;
        to_call_result("git.reset", out)
    }

    #[tool(
        name = "git.tags",
        description = "List all tags with their kind, commit and, for annotated tags, message, tagger and creation time."
    )]
    async fn git_tags(
        &self,
        Parameters(a): Parameters<MountOnlyArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_tags(self.git_ctx(), a, None).await;
        to_call_result("git.tags", out)
    }

    #[tool(
        name = "git.tag_create",
        description = "Create a tag at a branch, tag or commit, by default the currently checked out commit. Refuses a name that already exists unless overwrite is true."
    )]
    async fn git_tag_create(
        &self,
        Parameters(a): Parameters<GitTagCreateArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git_tags::tool_tag_create(self.git_ctx(), a, None).await;
        to_call_result("git.tag_create", out)
    }

    #[tool(
        name = "git.tag_delete",
        description = "Delete a local tag. Removes the tag ref only: its commit, every branch, every other tag and the remote are left untouched, so a mistaken delete is undone by recreating the tag at the reported sha with git.tag_create."
    )]
    async fn git_tag_delete(
        &self,
        Parameters(a): Parameters<GitTagDeleteArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git_tags::tool_tag_delete(self.git_ctx(), a, None).await;
        to_call_result("git.tag_delete", out)
    }

    #[tool(name = "git.log", description = "List commits. ref_name defaults to HEAD.")]
    async fn git_log(
        &self,
        Parameters(a): Parameters<GitLogArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_log(self.git_ctx(), a, None).await;
        to_call_result("git.log", out)
    }

    #[tool(name = "git.show", description = "Show details and diff of a commit.")]
    async fn git_show(
        &self,
        Parameters(a): Parameters<GitShowArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_show(self.git_ctx(), a, None).await;
        to_call_result("git.show", out)
    }

    #[tool(
        name = "git.diff",
        description = "Show diff between two refs or a ref and working tree."
    )]
    async fn git_diff(
        &self,
        Parameters(a): Parameters<GitDiffArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_diff(self.git_ctx(), a, None).await;
        to_call_result("git.diff", out)
    }

    #[tool(
        name = "git.commit",
        description = "Create a commit from the current state of the volume."
    )]
    async fn git_commit(
        &self,
        Parameters(a): Parameters<GitCommitArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_commit(self.git_ctx(), a, None).await;
        to_call_result("git.commit", out)
    }

    #[tool(
        name = "git.checkout_file",
        description = "Restore a file from a commit into the volume."
    )]
    async fn git_checkout_file(
        &self,
        Parameters(a): Parameters<GitCheckoutFileArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_checkout_file(self.git_ctx(), a, None).await;
        to_call_result("git.checkout_file", out)
    }

    #[tool(name = "git.blame", description = "Show who last modified each line of a file.")]
    async fn git_blame(
        &self,
        Parameters(a): Parameters<GitBlameArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_blame(self.git_ctx(), a, None).await;
        to_call_result("git.blame", out)
    }

    #[tool(
        name = "git.remote_add",
        description = "Record a named remote for the volume, so more than one repository can be pushed to, fetched from or pulled from. The URL must be https, must not embed credentials, and its host must be declared in git.hosts; store the credential with git.auth instead. A name already in use is refused rather than overwritten."
    )]
    async fn git_remote_add(
        &self,
        Parameters(a): Parameters<GitRemoteAddArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_remote_add(self.git_ctx(), a, None).await;
        to_call_result("git.remote_add", out)
    }

    #[tool(
        name = "git.remote_remove",
        description = "Delete a named remote and every remote-tracking ref under refs/remotes/{name}/. Branches, commits and files are untouched, and the objects fetched from that remote are kept. A name matching no remote is an error, never a silent no-op."
    )]
    async fn git_remote_remove(
        &self,
        Parameters(a): Parameters<GitRemoteRemoveArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_remote_remove(self.git_ctx(), a, None).await;
        to_call_result("git.remote_remove", out)
    }

    #[tool(
        name = "git.remote_list",
        description = "List every remote recorded for the volume with its resolved host and provider. A volume with no remote returns an empty list. No credential is ever included."
    )]
    async fn git_remote_list(
        &self,
        Parameters(a): Parameters<MountOnlyArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_remote_list(self.git_ctx(), a, None).await;
        to_call_result("git.remote_list", out)
    }

    #[tool(
        name = "git.remote_clone",
        description = "Clone a remote git repository (GitHub, GitLab, or any HTTPS URL) into a volume. Uses the OAuth token stored by git.auth "
    )]
    async fn git_remote_clone(
        &self,
        Parameters(a): Parameters<GitRemoteCloneArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_remote_clone(self.git_ctx(), a, None, None).await;
        to_call_result("git.remote_clone", out)
    }

    #[tool(
        name = "git.remote_fetch",
        description = "Fetch objects and update refs/remotes/{remote}/* from a declared remote. Never advances a local branch and never touches a working tree file. A branch removed on the remote is reported in refs_stale, not pruned locally."
    )]
    async fn git_remote_fetch(
        &self,
        Parameters(a): Parameters<GitRemoteFetchArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_remote_fetch(self.git_ctx(), a, None, None).await;
        to_call_result("git.remote_fetch", out)
    }

    #[tool(
        name = "git.remote_pull",
        description = "Fetch from a declared remote, then advance the checked-out branch to the remote tip and update the volume's files to match. A fast-forward applies directly. A diverged history is merged: a clean three-way merge creates a merge commit and updates the volume, a conflicting one applies nothing and returns status conflict with both sides' content of every conflicting file, to be finished with git.merge_resolve or abandoned with git.merge_abort. Refuses a dirty volume (commit or discard first) and refuses any branch other than the one currently checked out."
    )]
    async fn git_remote_pull(
        &self,
        Parameters(a): Parameters<GitRemotePullArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_remote_pull(self.git_ctx(), a, None, None).await;
        to_call_result("git.remote_pull", out)
    }

    #[tool(
        name = "git.remote_push",
        description = "Push a local branch to a declared remote, under the same name unless remote_branch names another one. Creates the branch on the remote when it is absent there. Fails if the push is not a fast-forward, unless force is true, which requires expected_remote_sha to state the remote sha being overwritten."
    )]
    async fn git_remote_push(
        &self,
        Parameters(a): Parameters<GitRemotePushArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_remote_push(self.git_ctx(), a, None, None).await;
        to_call_result("git.remote_push", out)
    }

    #[tool(
        name = "git.remote_push_tag",
        description = "Publish one local tag to a declared remote under the same name. Sends that tag only: no branch, no other tag and no commit, so the tag's commit must already be on the remote. Reports up_to_date when the remote already holds the same tag. A remote tag of that name that differs is refused unless overwrite is true and expected_remote_commit states the commit it points at now."
    )]
    async fn git_remote_push_tag(
        &self,
        Parameters(a): Parameters<GitRemotePushTagArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git_tags::tool_remote_push_tag(self.git_ctx(), a, None, None).await;
        to_call_result("git.remote_push_tag", out)
    }

    #[tool(
        name = "git.remote_push_tags",
        description = "Publish every local tag that is due to a declared remote, in one push. Without confirm_count it only lists each local tag with its outcome (to publish, up to date, differs, commit not on remote) and sends nothing. With confirm_count equal to the number of tags to publish it sends exactly those tags: no branch, no commit, and never a replacement of a differing remote tag."
    )]
    async fn git_remote_push_tags(
        &self,
        Parameters(a): Parameters<GitRemotePushTagsArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out =
            crate::tools::git_tags::tool_remote_push_tags(self.git_ctx(), a, None, None).await;
        to_call_result("git.remote_push_tags", out)
    }

    #[tool(
        name = "git.remote_delete_tag",
        description = "Delete one tag on a declared remote. Only that tag is removed: no branch, no other tag, no commit and no local tag. The member must state the commit the remote tag points at now (expected_remote_commit, at least 7 hexadecimal characters); a missing or different commit is refused with the commit the remote tag really has."
    )]
    async fn git_remote_delete_tag(
        &self,
        Parameters(a): Parameters<GitRemoteDeleteTagArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out =
            crate::tools::git_tags::tool_remote_delete_tag(self.git_ctx(), a, None, None).await;
        to_call_result("git.remote_delete_tag", out)
    }

    #[tool(
        name = "git.merge",
        description = "Merge a branch, tag or commit into the checked-out branch. An already merged source is reported as already_up_to_date and changes nothing. A source the current branch is an ancestor of fast-forwards. Anything else is a three-way merge: a clean one creates a merge commit and updates the volume, a conflicting one applies nothing and returns status conflict with both sides' content of every conflicting file, to be finished with git.merge_resolve or abandoned with git.merge_abort. Refuses a dirty volume (commit or stash first)."
    )]
    async fn git_merge(
        &self,
        Parameters(a): Parameters<GitMergeArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_merge(self.git_ctx(), a, None).await;
        to_call_result("git.merge", out)
    }

    #[tool(
        name = "git.merge_abort",
        description = "Abandon the merge left in conflict by git.merge or git.remote_pull, discarding every resolution recorded so far and leaving HEAD and every volume file exactly as they were before the merge started."
    )]
    async fn git_merge_abort(
        &self,
        Parameters(a): Parameters<MountOnlyArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_merge_abort(self.git_ctx(), a, None).await;
        to_call_result("git.merge_abort", out)
    }

    #[tool(
        name = "git.merge_resolve",
        description = "Finish a merge left in conflict by git.merge or git.remote_pull. Each resolution names one conflicting path and carries exactly one of strategy ('ours' for the checked-out branch's side, 'theirs' for the side being merged in, both taken whole) or content (the exact bytes to use, which is how a caller merges the two sides itself). Paths may be resolved over several calls: until the last one is resolved the merge stays in progress and nothing is written, and once it is the merge commit is created and every resulting file written to the volume as one all-or-nothing unit. A path that is not in conflict rejects the whole call."
    )]
    async fn git_merge_resolve(
        &self,
        Parameters(a): Parameters<GitMergeResolveArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_merge_resolve(self.git_ctx(), a, None).await;
        to_call_result("git.merge_resolve", out)
    }

    #[tool(
        name = "git.cherry_pick",
        description = "Apply the change one commit made onto the checked-out branch, as a NEW commit with a new sha that keeps the original author and records you as the committer. A commit already in the branch's history, or whose change the branch already carries, is reported as already_present and never duplicated. A conflicting pick applies nothing and returns status conflict with both sides' content of every conflicting file, to be finished with git.cherry_pick_continue or abandoned with git.cherry_pick_abort. A merge commit needs mainline, the parent its change is taken relative to. Refuses a dirty volume (commit or stash first)."
    )]
    async fn git_cherry_pick(
        &self,
        Parameters(a): Parameters<GitCherryPickArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let mainline_val = serde_json::to_value(a.mainline).expect("serialize");
            let mainline =
                crate::tools::git::parse_mainline("git.cherry_pick", Some(&mainline_val))?;
            crate::tools::git::tool_cherry_pick(self.git_ctx(), a, mainline, None).await
        }
        .await;
        to_call_result("git.cherry_pick", out)
    }

    #[tool(
        name = "git.cherry_pick_abort",
        description = "Abandon the cherry-pick paused by git.cherry_pick, discarding every resolution recorded, and leaving the branch and every volume file exactly as they were before the pick started."
    )]
    async fn git_cherry_pick_abort(
        &self,
        Parameters(a): Parameters<MountOnlyArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_cherry_pick_abort(self.git_ctx(), a, None).await;
        to_call_result("git.cherry_pick_abort", out)
    }

    #[tool(
        name = "git.cherry_pick_continue",
        description = "Resume the cherry-pick paused by git.cherry_pick on a conflicting file. Each resolution names one conflicting path and carries exactly one of strategy ('ours' for the branch the commit is being applied onto, 'theirs' for the commit being picked, both taken whole) or content (the exact bytes to use). Paths may be resolved over several calls: until the last one is resolved the pick stays paused and nothing is written. Once every path is resolved the commit is created. A path that is not in conflict rejects the whole call, and so does a call made while something other than a cherry-pick is in progress."
    )]
    async fn git_cherry_pick_continue(
        &self,
        Parameters(a): Parameters<GitResolutionsArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_cherry_pick_continue(self.git_ctx(), a, None).await;
        to_call_result("git.cherry_pick_continue", out)
    }

    #[tool(
        name = "git.revert",
        description = "Undo what one commit did by adding a NEW commit on the checked-out branch whose change is the exact inverse, leaving the original commit in history untouched. The default message is Revert followed by the original subject in quotes. Reverting a revert restores the change. Reverting the very first commit of a history removes everything it added. A conflicting revert applies nothing and returns status conflict with both sides' content of every conflicting file, to be finished with git.revert_continue or abandoned with git.revert_abort. A merge commit needs mainline, the parent the revert is computed against. Refuses a dirty volume (commit or stash first)."
    )]
    async fn git_revert(
        &self,
        Parameters(a): Parameters<GitRevertArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = async {
            let mainline_val = serde_json::to_value(a.mainline).expect("serialize");
            let mainline = crate::tools::git::parse_mainline("git.revert", Some(&mainline_val))?;
            crate::tools::git::tool_revert(self.git_ctx(), a, mainline, None).await
        }
        .await;
        to_call_result("git.revert", out)
    }

    #[tool(
        name = "git.revert_abort",
        description = "Abandon the revert paused by git.revert, discarding every resolution recorded, and leaving the branch and every volume file exactly as they were before the revert started."
    )]
    async fn git_revert_abort(
        &self,
        Parameters(a): Parameters<MountOnlyArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_revert_abort(self.git_ctx(), a, None).await;
        to_call_result("git.revert_abort", out)
    }

    #[tool(
        name = "git.revert_continue",
        description = "Resume the revert paused by git.revert on a conflicting file. Each resolution names one conflicting path and carries exactly one of strategy ('ours' for the branch the revert is being made on, 'theirs' for the state the reverted commit is being undone back to, both taken whole) or content (the exact bytes to use). Paths may be resolved over several calls: until the last one is resolved the revert stays paused and nothing is written. Once every path is resolved the inverse commit is created. A path that is not in conflict rejects the whole call, and so does a call made while something other than a revert is in progress."
    )]
    async fn git_revert_continue(
        &self,
        Parameters(a): Parameters<GitResolutionsArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_revert_continue(self.git_ctx(), a, None).await;
        to_call_result("git.revert_continue", out)
    }

    #[tool(
        name = "git.rebase",
        description = "Replay the checked-out branch's commits onto another commit, following an explicit todo list. Each entry names one commit of the range between onto and the branch tip and one action: pick replays it, drop leaves it out, reword replays it with a new message, squash folds it into the entry above it. The whole todo is checked before anything is replayed: an unknown sha, a commit outside the range, a commit of the range left out, a duplicate sha, an unknown action, a leading squash or a blank reword message rejects the call and changes nothing. A branch that already contains onto is reported as up_to_date. Refuses a dirty volume (commit or stash first)."
    )]
    async fn git_rebase(
        &self,
        Parameters(a): Parameters<GitRebaseArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_rebase(self.git_ctx(), a, None).await;
        to_call_result("git.rebase", out)
    }

    #[tool(
        name = "git.rebase_abort",
        description = "Abandon the rebase paused by git.rebase, discarding every commit replayed so far and every resolution recorded, and leaving the branch and every volume file exactly as they were before the rebase started."
    )]
    async fn git_rebase_abort(
        &self,
        Parameters(a): Parameters<MountOnlyArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_rebase_abort(self.git_ctx(), a, None).await;
        to_call_result("git.rebase_abort", out)
    }

    #[tool(
        name = "git.rebase_continue",
        description = "Resume the rebase paused by git.rebase on a conflicting commit. Each resolution names one conflicting path of the paused commit and carries exactly one of strategy ('ours' for the side already replayed onto, 'theirs' for the commit being replayed, both taken whole) or content (the exact bytes to use). Paths may be resolved over several calls: until the last one is resolved the rebase stays paused at the same commit and nothing is written. Once every path is resolved that commit is replayed and the remaining todo entries follow, until the list is exhausted or a further conflict pauses it again. A path that is not in conflict rejects the whole call, and so does a call made while something other than a rebase is in progress."
    )]
    async fn git_rebase_continue(
        &self,
        Parameters(a): Parameters<GitResolutionsArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_rebase_continue(self.git_ctx(), a, None).await;
        to_call_result("git.rebase_continue", out)
    }

    #[tool(
        name = "git.stash_save",
        description = "Set the volume's uncommitted changes aside as a stash entry and rewrite the volume back to HEAD's tree. The entry is a commit holding the exact state the volume was in, identified by an opaque stash_id, and it survives deletion of the branch it was taken from. Refuses a volume that has no uncommitted changes, and refuses once the volume holds git.max_stash_entries entries."
    )]
    async fn git_stash_save(
        &self,
        Parameters(a): Parameters<GitStashSaveArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_stash_save(self.git_ctx(), a, None).await;
        to_call_result("git.stash_save", out)
    }

    #[tool(
        name = "git.stash_list",
        description = "List every stash entry of the volume, most recent first. The pool is per volume, not per branch: an entry taken on one branch is listed whatever branch is checked out, and base_sha names the commit it was taken against."
    )]
    async fn git_stash_list(
        &self,
        Parameters(a): Parameters<MountOnlyArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_stash_list(self.git_ctx(), a, None).await;
        to_call_result("git.stash_list", out)
    }

    #[tool(
        name = "git.stash_apply",
        description = "Apply one stash entry's changes onto the current volume state, keeping the entry listed so it can be applied again. The entry applies onto whatever branch is checked out now, even one that did not exist when it was taken. A conflicting application writes nothing to the volume and returns status conflict with both sides' content of every conflicting file, to be finished with git.merge_resolve or abandoned with git.merge_abort."
    )]
    async fn git_stash_apply(
        &self,
        Parameters(a): Parameters<GitStashIdArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_stash_apply_or_pop(
            self.git_ctx(),
            a,
            None,
            "git.stash_apply",
            false,
        )
        .await;
        to_call_result("git.stash_apply", out)
    }

    #[tool(
        name = "git.stash_pop",
        description = "Apply one stash entry's changes onto the current volume state and delete the entry, but only once the application has fully succeeded: an application that ends in conflict reports status conflict with dropped false and keeps the entry, so no work is lost. The entry applies onto whatever branch is checked out now, even one that did not exist when it was taken. A conflicting application writes nothing to the volume and is finished with git.merge_resolve or abandoned with git.merge_abort."
    )]
    async fn git_stash_pop(
        &self,
        Parameters(a): Parameters<GitStashIdArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_stash_apply_or_pop(
            self.git_ctx(),
            a,
            None,
            "git.stash_pop",
            true,
        )
        .await;
        to_call_result("git.stash_pop", out)
    }

    #[tool(
        name = "git.stash_drop",
        description = "Delete one stash entry by id, leaving every volume file untouched and every other entry in place. Removes the ref only: the commit stays in the object store."
    )]
    async fn git_stash_drop(
        &self,
        Parameters(a): Parameters<GitStashIdArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git::tool_stash_drop(self.git_ctx(), a, None).await;
        to_call_result("git.stash_drop", out)
    }

    // ── git.auth* family (4 tools) ────────────────────────────────────

    #[tool(
        name = "git.auth",
        description = "Start OAuth device flow for GitHub or GitLab. Returns user_code and verification_uri."
    )]
    async fn git_auth(
        &self,
        Parameters(a): Parameters<GitAuthArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git_auth::tool_auth(self.git_ctx(), a, None, None).await;
        to_call_result("git.auth", out)
    }

    #[tool(name = "git.auth_revoke", description = "Revoke the stored token for a provider.")]
    async fn git_auth_revoke(
        &self,
        Parameters(a): Parameters<GitAuthRevokeArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git_auth::tool_auth_revoke(self.git_ctx(), a, None).await;
        to_call_result("git.auth_revoke", out)
    }

    #[tool(
        name = "git.auth_status",
        description = "Check authentication status for a provider (or all providers)."
    )]
    async fn git_auth_status(
        &self,
        Parameters(a): Parameters<GitAuthStatusArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git_auth::tool_auth_status(self.git_ctx(), a, None).await;
        to_call_result("git.auth_status", out)
    }

    #[tool(
        name = "git.token_set",
        description = "Seed a personal access token you already hold for a host declared in git.hosts, without the interactive device flow. The token is never echoed back."
    )]
    async fn git_token_set(
        &self,
        Parameters(a): Parameters<GitTokenSetArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git_auth::tool_token_set(self.git_ctx(), a, None).await;
        to_call_result("git.token_set", out)
    }

    // ── git.pr_* family (6 tools) ────────────────────────────────────

    #[tool(
        name = "git.pr_create",
        description = "Open a pull request on GitHub, or a merge request on GitLab, for a declared remote. Fails before contacting the provider when the head branch is not on the remote yet."
    )]
    async fn git_pr_create(
        &self,
        Parameters(a): Parameters<GitPrCreateArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git_pr::tool_pr_create(self.git_ctx(), a, None, None, None).await;
        to_call_result("git.pr_create", out)
    }

    #[tool(
        name = "git.pr_diff",
        description = "Read the unified diff of one pull request on GitHub, or one merge request on GitLab. The answer is bounded by git.max_pr_diff_mb; a larger diff is returned truncated, with truncated set to true."
    )]
    async fn git_pr_diff(
        &self,
        Parameters(a): Parameters<GitPrDiffArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git_pr::tool_pr_diff(self.git_ctx(), a, None, None, None).await;
        to_call_result("git.pr_diff", out)
    }

    #[tool(
        name = "git.pr_get",
        description = "Read one pull request on GitHub, or one merge request on GitLab, normalized to one shape and enriched with its review state and its check state. Fails rather than reporting an unknown review or check state as none."
    )]
    async fn git_pr_get(
        &self,
        Parameters(a): Parameters<GitPrGetArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git_pr::tool_pr_get(self.git_ctx(), a, None, None, None).await;
        to_call_result("git.pr_get", out)
    }

    #[tool(
        name = "git.pr_list",
        description = "List the pull requests of a declared remote on GitHub, or its merge requests on GitLab, filtered by state and normalized to one shape."
    )]
    async fn git_pr_list(
        &self,
        Parameters(a): Parameters<GitPrListArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git_pr::tool_pr_list(self.git_ctx(), a, None, None, None).await;
        to_call_result("git.pr_list", out)
    }

    #[tool(
        name = "git.pr_merge",
        description = "Merge a pull request on GitHub, or a merge request on GitLab, with the chosen strategy. The merge happens on the provider: no local ref and no remote-tracking ref is updated, so git.remote_fetch is required to observe it locally. A refusal by the provider (failing checks, missing reviews, a protected branch, a strategy disabled for that repository, an already merged or closed pull request) is reported as the provider's own status and message, never as a success."
    )]
    async fn git_pr_merge(
        &self,
        Parameters(a): Parameters<GitPrMergeArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git_pr::tool_pr_merge(self.git_ctx(), a, None, None, None).await;
        to_call_result("git.pr_merge", out)
    }

    #[tool(
        name = "git.pr_review",
        description = "Submit a review verdict on a pull request on GitHub, or on a merge request on GitLab: approve it, request changes, or comment. On GitLab, which has no review verdict, approve uses the approve endpoint while the other two leave a note. A refusal by the provider (reviewing one's own pull request, a token the provider no longer accepts) is reported as the provider's own status and message, never as a success."
    )]
    async fn git_pr_review(
        &self,
        Parameters(a): Parameters<GitPrReviewArgs>,
    ) -> Result<CallToolResult, ErrorData> {
        let out = crate::tools::git_pr::tool_pr_review(self.git_ctx(), a, None, None, None).await;
        to_call_result("git.pr_review", out)
    }
}

/// Test-only (US-0008, DT-004): one extra tool, `t.notifies_then_returns`,
/// that emits a progress notification before returning, so the transport's
/// SSE-on-notification path has something real to exercise. The whole
/// `impl` block (including the `#[tool_router]` expansion) is behind
/// `#[cfg(test)]`: in a shipped build this item does not exist, not merely
/// an unreachable branch.
#[cfg(test)]
#[tool_router(router = test_tool_router)]
impl McpServer {
    #[tool(
        name = "t.notifies_then_returns",
        description = "Test-only tool: emits a progress notification before returning."
    )]
    async fn t_notifies_then_returns(
        &self,
        context: rmcp::service::RequestContext<rmcp::RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let notification = rmcp::model::ServerNotification::ProgressNotification(
            rmcp::model::ProgressNotification::new(rmcp::model::ProgressNotificationParam::new(
                rmcp::model::ProgressToken(rmcp::model::NumberOrString::Number(0)),
                1.0,
            )),
        );
        let _ = context.peer.send_notification(notification).await;
        Ok(CallToolResult::success(vec![ContentBlock::text("done")]))
    }
}

/// Wiring required to serve [`McpServer`] over `rmcp`'s streamable HTTP
/// transport (US-0008): the dispatch methods above are already complete
/// (US-0007), but nothing yet told `rmcp` how to answer `initialize` or how
/// to route a call through [`McpServer::tool_router`]. `#[tool_handler]`
/// generates `call_tool`/`list_tools` from that router; only `get_info` is
/// hand-written, to advertise the same server identity the old hand-rolled
/// transport did.
#[rmcp::tool_handler(router = self.tool_router)]
impl rmcp::ServerHandler for McpServer {
    fn get_info(&self) -> rmcp::model::ServerConfig {
        rmcp::model::ServerConfig::new(
            rmcp::model::ServerCapabilities::builder().enable_tools().build(),
        )
        .with_server_info(rmcp::model::Implementation::new(SERVER_NAME, env!("CARGO_PKG_VERSION")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::code;
    use crate::storage::traits::AdminBackend;
    use crate::tools::admin::test_support::{ADMIN, Fixture};

    /// Pulls the JSON payload out of a successful `CallToolResult`, panicking
    /// on an error result (callers assert the happy path, or inspect the raw
    /// result themselves for the conflict/error cases).
    fn ok_json(r: Result<CallToolResult, ErrorData>) -> Value {
        let r = r.expect("ErrorData (protocol error), not a tool error");
        assert_ne!(r.is_error, Some(true), "tool returned an error result: {r:?}");
        let text = r
            .content
            .iter()
            .find_map(|c| match c {
                ContentBlock::Text(t) => Some(t.text.clone()),
                _ => None,
            })
            .expect("a text content block");
        serde_json::from_str(&text).expect("tool result must be JSON")
    }

    const NAMES: &[(&str, &str)] = &[
        ("fs.read", "Read a text file with line-numbered, paged output."),
        ("fs.read_bytes", "Read raw bytes (base64) with MIME type."),
        ("fs.glob", "Find files by glob pattern, newest first (cap 100)."),
        ("fs.grep", "Search file contents (files|content|count modes)."),
        (
            "fs.documentize",
            "Convert a stored document through the document service and keep its text, images, tables and headings as metadata, no file is written. Returns path and characters.",
        ),
        (
            "admin.create_project",
            "Create a project for a designated owner and provision its volume on a storage backend, given by name or id and optional when only one is available (platform admin only).",
        ),
        ("admin.list_projects", "List projects the caller can access."),
        (
            "admin.get_index_mode",
            "Get the current search index mode for a project (member or platform admin).",
        ),
        ("search.index", "Index a file or directory into the search engine for this volume."),
        ("search.status", "Report index statistics for this volume."),
        ("git.init", "Initialize the volume as a git repository."),
        ("git.status", "Show HEAD, current branch, and all refs."),
        ("git.log", "List commits. ref_name defaults to HEAD."),
        ("git.show", "Show details and diff of a commit."),
        (
            "git.tags",
            "List all tags with their kind, commit and, for annotated tags, message, tagger and creation time.",
        ),
        (
            "git.tag_create",
            "Create a tag at a branch, tag or commit, by default the currently checked out commit. Refuses a name that already exists unless overwrite is true.",
        ),
        (
            "git.tag_delete",
            "Delete a local tag. Removes the tag ref only: its commit, every branch, every other tag and the remote are left untouched, so a mistaken delete is undone by recreating the tag at the reported sha with git.tag_create.",
        ),
        (
            "git.remote_push_tag",
            "Publish one local tag to a declared remote under the same name. Sends that tag only: no branch, no other tag and no commit, so the tag's commit must already be on the remote. Reports up_to_date when the remote already holds the same tag. A remote tag of that name that differs is refused unless overwrite is true and expected_remote_commit states the commit it points at now.",
        ),
        (
            "git.remote_push_tags",
            "Publish every local tag that is due to a declared remote, in one push. Without confirm_count it only lists each local tag with its outcome (to publish, up to date, differs, commit not on remote) and sends nothing. With confirm_count equal to the number of tags to publish it sends exactly those tags: no branch, no commit, and never a replacement of a differing remote tag.",
        ),
        (
            "git.remote_delete_tag",
            "Delete one tag on a declared remote. Only that tag is removed: no branch, no other tag, no commit and no local tag. The member must state the commit the remote tag points at now (expected_remote_commit, at least 7 hexadecimal characters); a missing or different commit is refused with the commit the remote tag really has.",
        ),
        (
            "git.auth",
            "Start OAuth device flow for GitHub or GitLab. Returns user_code and verification_uri.",
        ),
        ("git.auth_revoke", "Revoke the stored token for a provider."),
        ("git.auth_status", "Check authentication status for a provider (or all providers)."),
        (
            "git.token_set",
            "Seed a personal access token you already hold for a host declared in git.hosts, without the interactive device flow. The token is never echoed back.",
        ),
        (
            "git.pr_create",
            "Open a pull request on GitHub, or a merge request on GitLab, for a declared remote. Fails before contacting the provider when the head branch is not on the remote yet.",
        ),
        (
            "git.pr_diff",
            "Read the unified diff of one pull request on GitHub, or one merge request on GitLab. The answer is bounded by git.max_pr_diff_mb; a larger diff is returned truncated, with truncated set to true.",
        ),
        (
            "git.pr_get",
            "Read one pull request on GitHub, or one merge request on GitLab, normalized to one shape and enriched with its review state and its check state. Fails rather than reporting an unknown review or check state as none.",
        ),
        (
            "git.pr_list",
            "List the pull requests of a declared remote on GitHub, or its merge requests on GitLab, filtered by state and normalized to one shape.",
        ),
        (
            "git.pr_merge",
            "Merge a pull request on GitHub, or a merge request on GitLab, with the chosen strategy. The merge happens on the provider: no local ref and no remote-tracking ref is updated, so git.remote_fetch is required to observe it locally. A refusal by the provider (failing checks, missing reviews, a protected branch, a strategy disabled for that repository, an already merged or closed pull request) is reported as the provider's own status and message, never as a success.",
        ),
        (
            "git.pr_review",
            "Submit a review verdict on a pull request on GitHub, or on a merge request on GitLab: approve it, request changes, or comment. On GitLab, which has no review verdict, approve uses the approve endpoint while the other two leave a note. A refusal by the provider (reviewing one's own pull request, a token the provider no longer accepts) is reported as the provider's own status and message, never as a success.",
        ),
    ];

    #[test]
    fn fs_tool_count_is_thirty_six() {
        let router = McpServer::tool_router();
        let names: Vec<String> = router
            .list_all()
            .into_iter()
            .map(|t| t.name.to_string())
            .filter(|n| n.starts_with("fs."))
            .collect();
        // SPEC-0011 US-0005 adds fs.trash_restore, bumping 36 to 37; SPEC-0015 adds
        // fs.extract_archive, 38 to 39; SPEC-0019 adds fs.list_tables, 39 to 40, then fs.get_table, 41,
        // then fs.list_images and fs.get_image, 43, then fs.get_document_view, 44;
        // SPEC-0045 adds fs.diff_files, 45; SPEC-0100 adds fs.list_derived_jobs, 46,
        // and fs.recalculate, 47; SPEC-0101 adds fs.list_chunk_sets, fs.list_chunks and
        // fs.get_chunk, 50; fs.create_chunk_set and fs.delete_chunk_set, 52; SPEC-0104 adds fs.get_document_structure, 53; SPEC-0108 adds fs.get_vectors, 54; fs.trash_delete, 55.
        assert_eq!(names.len(), 55, "got: {names:?}");
    }

    #[test]
    fn total_tool_count_is_one_hundred_and_three() {
        let router = McpServer::tool_router();
        let names: Vec<String> =
            router.list_all().into_iter().map(|t| t.name.to_string()).collect();
        let fs_count = names.iter().filter(|n| n.starts_with("fs.")).count();
        let admin_count = names.iter().filter(|n| n.starts_with("admin.")).count();
        let search_count = names.iter().filter(|n| n.starts_with("search.")).count();
        let git_count = names.iter().filter(|n| n.starts_with("git.")).count();
        // SPEC-0011 US-0005 adds fs.trash_restore, bumping fs_count 36->37 and
        // the total 103->104.
        // SPEC-0015 adds fs.extract_archive: fs 39, total 106.
        // SPEC-0019 adds fs.list_tables: fs 40, total 107; fs.get_table: fs 41, total 108;
        // fs.list_images and fs.get_image: fs 43, total 110; fs.get_document_view: fs 44, total 111.
        // SPEC-0020 adds admin.get_project_quota: admin 15, total 112.
        // SPEC-0045 adds fs.diff_files: fs 45, total 113.
        // SPEC-0047 adds admin.get_project_disk_usage: admin 16, total 114.
        // SPEC-0049 adds admin.get_project_folder_usage: admin 17, total 115.
        // SPEC-0052 adds git.tag_create: git 50, total 116; git.tag_delete: git 51, total 117;
        // git.remote_push_tag: git 52, total 118. SPEC-0053 adds git.remote_delete_tag: git 53, total 119.
        // SPEC-0054 adds git.remote_push_tags: git 54, total 120.
        // SPEC-0100 adds fs.list_derived_jobs: fs 46, total 121; fs.recalculate: fs 47,
        // total 122. SPEC-0101 adds fs.list_chunk_sets, fs.list_chunks and fs.get_chunk:
        // fs 50, total 125; fs.create_chunk_set and fs.delete_chunk_set: fs 52, total 127.
        // SPEC-0102 adds five admin registry tools: admin 22, total 132; US-0284 adds
        // four model tools: admin 26, total 136; US-0285 adds three default tools: admin 29, total 139. SPEC-0104 adds fs.get_document_structure: fs 53, total 140.
        // SPEC-0106 US-0309 adds admin.create_converter and admin.list_converters: admin 31, total 142. US-0312 adds admin.update_converter: admin 32, total 143.
        // US-0313 adds six default/project converter tools: admin 38, total 149. US-0314 adds admin.delete_converter: admin 39, total 150. SPEC-0107 adds admin.get_indexing_profile and admin.set_indexing_profile: admin 41, total 152. SPEC-0108 adds fs.get_vectors: fs 54, and three admin.recalculate_* tools: admin 44, total 156. SPEC-0109 adds search.chunks and search.images (6 search tools, total 158); SPEC-0110 adds search.documents (7, total 159). SPEC-0114 adds three admin tools (admin 47, total 155 without search, 162 with it).
        assert_eq!(fs_count, 55, "got: {names:?}");
        assert_eq!(admin_count, 68, "got: {names:?}");
        assert_eq!(search_count, 7, "got: {names:?}");
        assert_eq!(git_count, 54, "got: {names:?}");
        assert_eq!(names.len(), 184, "got: {names:?}");
    }

    #[test]
    fn every_git_auth_and_pr_tool_is_registered() {
        const ALL_GIT_AUTH_PR_TOOLS: [&str; 10] = [
            "git.auth",
            "git.auth_revoke",
            "git.auth_status",
            "git.token_set",
            "git.pr_create",
            "git.pr_diff",
            "git.pr_get",
            "git.pr_list",
            "git.pr_merge",
            "git.pr_review",
        ];
        let router = McpServer::tool_router();
        let names: std::collections::HashSet<String> =
            router.list_all().into_iter().map(|t| t.name.to_string()).collect();
        for name in ALL_GIT_AUTH_PR_TOOLS {
            assert!(names.contains(name), "{name} is missing from the router");
        }
    }

    #[test]
    fn every_core_git_tool_is_registered() {
        const ALL_GIT_TOOLS: [&str; 44] = [
            "git.init",
            "git.status",
            "git.branches",
            "git.branch_create",
            "git.branch_switch",
            "git.branch_delete",
            "git.branch_reset",
            "git.reset",
            "git.tags",
            "git.tag_create",
            "git.tag_delete",
            "git.log",
            "git.show",
            "git.diff",
            "git.commit",
            "git.checkout_file",
            "git.blame",
            "git.merge",
            "git.merge_resolve",
            "git.merge_abort",
            "git.rebase",
            "git.rebase_continue",
            "git.rebase_abort",
            "git.cherry_pick",
            "git.cherry_pick_continue",
            "git.cherry_pick_abort",
            "git.revert",
            "git.revert_continue",
            "git.revert_abort",
            "git.stash_save",
            "git.stash_list",
            "git.stash_drop",
            "git.stash_apply",
            "git.stash_pop",
            "git.remote_add",
            "git.remote_remove",
            "git.remote_list",
            "git.remote_clone",
            "git.remote_push",
            "git.remote_push_tag",
            "git.remote_push_tags",
            "git.remote_delete_tag",
            "git.remote_fetch",
            "git.remote_pull",
        ];
        let router = McpServer::tool_router();
        let names: std::collections::HashSet<String> =
            router.list_all().into_iter().map(|t| t.name.to_string()).collect();
        for name in ALL_GIT_TOOLS {
            assert!(names.contains(name), "{name} is missing from the router");
        }
    }

    const OWNER: &str = "owner@test.com";
    const MOUNT: &str = "gitproj";
    const CFG: &str = "/src/config.toml";
    const BASE_CFG: &str =
        "[server]\nport = 8080\nhost = \"0.0.0.0\"\nworkers = 4\ntimeout = 30\nretries = 2\n";
    const MAIN_CFG: &str =
        "[server]\nport = 8000\nhost = \"0.0.0.0\"\nworkers = 4\ntimeout = 30\nretries = 2\n";
    const FEATURE_CFG_CONFLICT: &str =
        "[server]\nport = 9090\nhost = \"0.0.0.0\"\nworkers = 4\ntimeout = 30\nretries = 2\n";

    async fn git_env() -> (Fixture, McpServer) {
        let f = Fixture::with_config(|c| c.git.enabled = true).await;
        f.seed_project(MOUNT, OWNER).await;
        let server = McpServer::new(f.state.clone(), OWNER.to_string());
        (f, server)
    }

    async fn write(f: &Fixture, path: &str, content: &str) {
        let client = f.state.stores.client(MOUNT).await.unwrap();
        client.write_text_atomic(path, content).await.unwrap();
    }

    /// E2E-GIT-002: a genuine merge conflict (mirrors `tools::git`'s own
    /// `seed_conflict`/`e2e_new_502_conflict_response_shape` fixture) produces
    /// the exact same `status: "conflict"` shape through the new `#[tool]`
    /// method, because it runs through the exact same handler.
    #[tokio::test]
    async fn git_merge_tool_reports_conflict_shape_like_the_old_handler() {
        let (f, server) = git_env().await;

        ok_json(server.git_init(Parameters(MountOnlyArgs { mount_id: MOUNT.to_string() })).await);
        write(&f, CFG, BASE_CFG).await;
        let c0 = ok_json(
            server
                .git_commit(Parameters(GitCommitArgs {
                    mount_id: MOUNT.to_string(),
                    message: "C0".to_string(),
                    author_name: None,
                    author_email: None,
                }))
                .await,
        )["commit_sha"]
            .as_str()
            .unwrap()
            .to_string();

        ok_json(
            server
                .git_branch_create(Parameters(GitBranchCreateArgs {
                    mount_id: MOUNT.to_string(),
                    name: "feature".to_string(),
                    start_point: c0,
                    checkout: true,
                }))
                .await,
        );
        write(&f, CFG, FEATURE_CFG_CONFLICT).await;
        ok_json(
            server
                .git_commit(Parameters(GitCommitArgs {
                    mount_id: MOUNT.to_string(),
                    message: "C1".to_string(),
                    author_name: None,
                    author_email: None,
                }))
                .await,
        );

        ok_json(
            server
                .git_branch_switch(Parameters(GitBranchSwitchArgs {
                    mount_id: MOUNT.to_string(),
                    name: "main".to_string(),
                }))
                .await,
        );
        write(&f, CFG, MAIN_CFG).await;
        ok_json(
            server
                .git_commit(Parameters(GitCommitArgs {
                    mount_id: MOUNT.to_string(),
                    message: "C2".to_string(),
                    author_name: None,
                    author_email: None,
                }))
                .await,
        );

        let out = ok_json(
            server
                .git_merge(Parameters(GitMergeArgs {
                    mount_id: MOUNT.to_string(),
                    source_ref: "feature".to_string(),
                    squash: false,
                    message: None,
                }))
                .await,
        );

        // Byte-for-byte the same conflict shape `tools::git`'s own
        // `e2e_new_502_conflict_response_shape` asserts on the old handler.
        assert_eq!(out["status"], "conflict");
        assert_eq!(out["operation"], "merge");
        assert_eq!(out["source_ref"], "feature");
        assert_eq!(out["current_step"], Value::Null);
        assert_eq!(out["total_steps"], Value::Null);
        assert_eq!(out["continue_with"], "git.merge_resolve");
        assert_eq!(out["abort_with"], "git.merge_abort");
        let conflicts = out["conflicts"].as_array().expect("conflicts array");
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0]["path"], CFG);
    }

    /// `tracing_subscriber`'s `MakeWriter` over a shared buffer, same pattern
    /// as `tools::git_pr::tests::no_token_value_reaches_a_tracing_span_or_a_log_line`.
    struct CaptureWriter(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for CaptureWriter {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(data);
            Ok(data.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// E2E-GITAUTH-002: a fake token value passed to the new `git.token_set`
    /// `#[tool]` method never reaches a captured tracing span or log line,
    /// whether the call succeeds or fails.
    #[tokio::test]
    async fn git_token_set_tool_never_logs_the_token_value() {
        const FAKE_TOKEN: &str = "FAKE_SECRET_TOKEN_zzz_never_logged_123";

        let (_f, server) = git_env().await;

        let buf: std::sync::Arc<std::sync::Mutex<Vec<u8>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let writer = buf.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || CaptureWriter(writer.clone()))
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);

        let _ = server
            .git_token_set(Parameters(GitTokenSetArgs {
                host: "example-not-declared.test".to_string(),
                token: FAKE_TOKEN.to_string(),
                expires_at: None,
            }))
            .await;

        drop(guard);
        let captured = String::from_utf8_lossy(&buf.lock().unwrap()).into_owned();
        assert!(!captured.contains(FAKE_TOKEN), "token leaked into logs: {captured}");
    }

    fn normalize_schema(v: &serde_json::Value, defs: &serde_json::Value) -> serde_json::Value {
        use serde_json::Value;
        match v {
            Value::Object(map) => {
                let mut out = serde_json::Map::new();
                if let Some(Value::String(ref_path)) = map.get("$ref") {
                    let key = ref_path.rsplit('/').next().unwrap_or(ref_path);
                    if let Some(target) = defs.get(key)
                        && let Value::Object(resolved) = normalize_schema(target, defs)
                    {
                        out = resolved;
                    }
                }
                for (k, val) in map {
                    if k == "description"
                        || k == "$schema"
                        || k == "$defs"
                        || k == "format"
                        || k == "$ref"
                    {
                        continue;
                    }
                    if k == "required"
                        && let Some(arr) = val.as_array()
                    {
                        let mut sorted: Vec<String> = arr
                            .iter()
                            .map(|x| x.as_str().unwrap_or_default().to_string())
                            .collect();
                        sorted.sort();
                        out.insert(
                            k.clone(),
                            Value::Array(sorted.into_iter().map(Value::String).collect()),
                        );
                        continue;
                    }
                    if k == "type" {
                        // Collapse a nullable union (e.g. ["string","null"]) to the
                        // single non-null type: golden models optionality via
                        // `default: null` on a plain type, not a type union.
                        if let Some(arr) = val.as_array() {
                            let non_null: Vec<&Value> =
                                arr.iter().filter(|t| t.as_str() != Some("null")).collect();
                            if non_null.len() == 1 {
                                out.insert(k.clone(), non_null[0].clone());
                                continue;
                            }
                        }
                    }
                    out.insert(k.clone(), normalize_schema(val, defs));
                }
                Value::Object(out)
            }
            Value::Array(arr) => {
                Value::Array(arr.iter().map(|x| normalize_schema(x, defs)).collect())
            }
            other => other.clone(),
        }
    }

    /// US-0007/DT-005: every one of the 95 frozen `#[tool]` schemas structurally
    /// matches `tool-contract-golden.json`, modulo representational choices that
    /// carry no client-observable difference: `$ref`/`$defs` indirection vs. an
    /// inlined object (both resolve to the same validated shape), a nullable
    /// type union `["T","null"]` vs. a plain type with `default: null` (both
    /// accept and default the same values), and `required` array order (a set,
    /// not a sequence, in JSON Schema). `description` text and the transport
    /// level `$schema`/`format` annotations are deliberately excluded: DR-005's
    /// byte-identical bar is restated per Invariant 3 as being about the HTTP
    /// response bytes a client observes, not an internal struct's serde field
    /// order, and the frozen contract's own descriptions are exercised verbatim
    /// by `contract_golden.rs` against the OLD `ToolRegistry` path, not this one.
    #[test]
    fn ninety_five_tool_schemas_match_the_golden_contract_structurally() {
        let router = McpServer::tool_router();
        let tools = router.list_all();
        let frozen = crate::tools::contract_golden::frozen_tools()
            .expect("tool-contract-golden.json must be present");

        let mut checked = 0;
        for tool in &tools {
            if tool.name.starts_with("search.") {
                continue; // config-gated, not part of the frozen 100-tool surface
            }
            checked += 1;
            let entry =
                frozen.iter().find(|t| t["name"] == tool.name.as_ref()).unwrap_or_else(|| {
                    panic!("{} is missing from tool-contract-golden.json", tool.name)
                });

            let raw = serde_json::Value::Object(tool.input_schema.as_ref().clone());
            let empty = serde_json::Value::Null;
            let defs = raw.get("$defs").unwrap_or(&empty);
            let mine = normalize_schema(&raw, defs);
            let gold = normalize_schema(&entry["inputSchema"], &empty);
            assert_eq!(mine, gold, "schema structurally drifted on {}", tool.name);
        }
        assert_eq!(checked, 177, "the frozen contract covers 177 non-search tools");
    }

    /// US-0007/DT-007: `tools/list` (the router's own `list_all`) returns exactly
    /// the 100 names `TOOL_CONTRACT.txt` documents, as a set: no tool registered
    /// and undocumented, none documented and missing.
    #[test]
    fn tool_router_lists_exactly_the_100_contract_names() {
        let router = McpServer::tool_router();
        let names: std::collections::BTreeSet<String> = router
            .list_all()
            .into_iter()
            .map(|t| t.name.to_string())
            .filter(|n| !n.starts_with("search."))
            .collect();

        let frozen = crate::tools::contract_golden::frozen_tools()
            .expect("tool-contract-golden.json must be present");
        let expected: std::collections::BTreeSet<String> =
            frozen.iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();

        assert_eq!(names.len(), 177, "got: {names:?}");
        assert_eq!(expected.len(), 177, "the golden contract itself must hold 177 names");
        let missing: Vec<&String> = expected.difference(&names).collect();
        let extra: Vec<&String> = names.difference(&expected).collect();
        assert!(
            missing.is_empty() && extra.is_empty(),
            "name set drift: missing from router {missing:?}, extra in router {extra:?}"
        );
    }

    #[test]
    fn spot_checked_tool_names_and_descriptions_match_the_contract_verbatim() {
        let router = McpServer::tool_router();
        let tools = router.list_all();
        for (name, description) in NAMES {
            let found = tools.iter().find(|t| t.name == *name).unwrap_or_else(|| {
                panic!("tool '{name}' not found in router");
            });
            assert_eq!(
                found.description.as_deref(),
                Some(*description),
                "description mismatch for {name}"
            );
        }
    }

    // ── admin.set_purge_config: production handler (SPEC-0014 US-0013) ─────────
    //
    // These call `McpServer::admin_set_purge_config` directly, proving the real
    // dispatched tool handler (not `tools::admin`'s `#[cfg(test)]`-gated
    // duplicate) satisfies FR-NEW-004/005/006.

    /// E2E-NEW-provisional-1: the owner sets a valid config through the
    /// production handler, and it is persisted.
    #[tokio::test]
    async fn production_handler_accepts_valid_config_for_the_owner() {
        let f = Fixture::new().await;
        f.seed_project("proj1", "alice@test.com").await;
        let server = McpServer::new(f.state.clone(), "alice@test.com".to_string());

        let out = ok_json(
            server
                .admin_set_purge_config(Parameters(SetPurgeConfigArgs {
                    project_id: "proj1".to_string(),
                    autopurge_enabled: true,
                    use_internal_purge: true,
                    file_retention_days: Some(7),
                    project_retention_days: Some(30),
                }))
                .await,
        );
        assert_eq!(out["project_id"], "proj1");
        assert_eq!(out["autopurge_enabled"], true);
        assert_eq!(out["use_internal_purge"], true);
        assert_eq!(out["file_retention_days"], 7);
        assert_eq!(out["project_retention_days"], 30);

        let persisted = f.state.admin.get_purge_config("proj1").await.unwrap();
        assert!(persisted.autopurge_enabled);
        assert!(persisted.use_internal_purge);
        assert_eq!(persisted.file_retention_days, Some(7));
        assert_eq!(persisted.project_retention_days, Some(30));
    }

    /// E2E-NEW-provisional-1 (continued): both retention axes absent is valid,
    /// through the production handler.
    #[tokio::test]
    async fn production_handler_accepts_both_retentions_absent() {
        let f = Fixture::new().await;
        f.seed_project("proj1", "alice@test.com").await;
        let server = McpServer::new(f.state.clone(), "alice@test.com".to_string());

        let out = ok_json(
            server
                .admin_set_purge_config(Parameters(SetPurgeConfigArgs {
                    project_id: "proj1".to_string(),
                    autopurge_enabled: false,
                    use_internal_purge: false,
                    file_retention_days: None,
                    project_retention_days: None,
                }))
                .await,
        );
        assert_eq!(out["file_retention_days"], Value::Null);
        assert_eq!(out["project_retention_days"], Value::Null);

        let persisted = f.state.admin.get_purge_config("proj1").await.unwrap();
        assert_eq!(persisted.file_retention_days, None);
        assert_eq!(persisted.project_retention_days, None);
    }

    /// E2E-NEW-provisional-1 (continued): a platform admin who is not the
    /// owner may also set it, through the production handler.
    #[tokio::test]
    async fn production_handler_accepts_valid_config_for_a_platform_admin() {
        let f = Fixture::new().await;
        f.seed_project("proj1", "alice@test.com").await;
        let server = McpServer::new(f.state.clone(), ADMIN.to_string());

        ok_json(
            server
                .admin_set_purge_config(Parameters(SetPurgeConfigArgs {
                    project_id: "proj1".to_string(),
                    autopurge_enabled: true,
                    use_internal_purge: true,
                    file_retention_days: Some(1),
                    project_retention_days: Some(1),
                }))
                .await,
        );
        let persisted = f.state.admin.get_purge_config("proj1").await.unwrap();
        assert_eq!(persisted.file_retention_days, Some(1));
        assert_eq!(persisted.project_retention_days, Some(1));
    }

    /// E2E-NEW-provisional-2: zero retention is rejected as invalid argument
    /// through the production handler, for either retention axis, and
    /// nothing is persisted.
    #[tokio::test]
    async fn production_handler_rejects_zero_retention() {
        let f = Fixture::new().await;
        f.seed_project("proj1", "alice@test.com").await;
        let server = McpServer::new(f.state.clone(), "alice@test.com".to_string());

        for args in [
            SetPurgeConfigArgs {
                project_id: "proj1".to_string(),
                autopurge_enabled: true,
                use_internal_purge: true,
                file_retention_days: Some(0),
                project_retention_days: None,
            },
            SetPurgeConfigArgs {
                project_id: "proj1".to_string(),
                autopurge_enabled: true,
                use_internal_purge: true,
                file_retention_days: None,
                project_retention_days: Some(0),
            },
        ] {
            let r = server.admin_set_purge_config(Parameters(args)).await.unwrap();
            assert_eq!(r.is_error, Some(true), "expected an error result: {r:?}");
            let text = r
                .content
                .iter()
                .find_map(|c| match c {
                    ContentBlock::Text(t) => Some(t.text.clone()),
                    _ => None,
                })
                .expect("a text content block");
            assert!(
                text.contains(code::INVALID_ARGUMENT),
                "expected {}, got: {text}",
                code::INVALID_ARGUMENT
            );
        }

        let persisted = f.state.admin.get_purge_config("proj1").await.unwrap();
        assert!(!persisted.autopurge_enabled);
    }

    /// E2E-NEW-provisional-3: a non-member, non-admin caller is forbidden
    /// through the production handler.
    #[tokio::test]
    async fn production_handler_forbids_a_non_member_non_admin_caller() {
        let f = Fixture::new().await;
        f.seed_project("proj1", "alice@test.com").await;
        let server = McpServer::new(f.state.clone(), "mallory@test.com".to_string());

        let r = server
            .admin_set_purge_config(Parameters(SetPurgeConfigArgs {
                project_id: "proj1".to_string(),
                autopurge_enabled: true,
                use_internal_purge: true,
                file_retention_days: Some(7),
                project_retention_days: None,
            }))
            .await
            .unwrap();
        assert_eq!(r.is_error, Some(true), "expected an error result: {r:?}");
        let text = r
            .content
            .iter()
            .find_map(|c| match c {
                ContentBlock::Text(t) => Some(t.text.clone()),
                _ => None,
            })
            .expect("a text content block");
        assert!(text.contains(code::FORBIDDEN), "expected {}, got: {text}", code::FORBIDDEN);

        let persisted = f.state.admin.get_purge_config("proj1").await.unwrap();
        assert!(!persisted.autopurge_enabled);
    }

    /// E2E-NEW-provisional-3 (continued): an unknown project is not-found
    /// through the production handler.
    #[tokio::test]
    async fn production_handler_reports_not_found_for_an_unknown_project() {
        let f = Fixture::new().await;
        let server = McpServer::new(f.state.clone(), "alice@test.com".to_string());

        let r = server
            .admin_set_purge_config(Parameters(SetPurgeConfigArgs {
                project_id: "ghost".to_string(),
                autopurge_enabled: true,
                use_internal_purge: true,
                file_retention_days: Some(7),
                project_retention_days: None,
            }))
            .await
            .unwrap();
        assert_eq!(r.is_error, Some(true), "expected an error result: {r:?}");
        let text = r
            .content
            .iter()
            .find_map(|c| match c {
                ContentBlock::Text(t) => Some(t.text.clone()),
                _ => None,
            })
            .expect("a text content block");
        assert!(
            text.contains(code::PROJECT_NOT_FOUND),
            "expected {}, got: {text}",
            code::PROJECT_NOT_FOUND
        );
    }

    // ── SPEC-0011 US-0007: admin.create_project retention parameters ───────
    //
    // These call `McpServer::admin_create_project` directly, the real
    // dispatched tool handler, proving FR-NEW-014/015.

    /// E2E-NEW-429: retention params are applied atomically at creation.
    #[tokio::test]
    async fn e2e_new_429_create_project_applies_retention_at_creation() {
        let f = Fixture::new().await;
        let server = McpServer::new(f.state.clone(), ADMIN.to_string());

        ok_json(
            server
                .admin_create_project(Parameters(CreateProjectArgs {
                    project_id: "proj-new-purge".to_string(),
                    owner: "alice".to_string(),
                    autopurge_enabled: true,
                    use_internal_purge: true,
                    file_retention_days: Some(7),
                    project_retention_days: Some(30),
                    backend: None,
                }))
                .await,
        );

        let persisted = f.state.admin.get_purge_config("proj-new-purge").await.unwrap();
        assert!(persisted.autopurge_enabled);
        assert!(persisted.use_internal_purge);
        assert_eq!(persisted.file_retention_days, Some(7));
        assert_eq!(persisted.project_retention_days, Some(30));
    }

    /// E2E-NEW-430: omitted purge params keep today's default.
    #[tokio::test]
    async fn e2e_new_430_create_project_omitted_params_keep_default() {
        let f = Fixture::new().await;
        let server = McpServer::new(f.state.clone(), ADMIN.to_string());

        ok_json(
            server
                .admin_create_project(Parameters(CreateProjectArgs {
                    project_id: "proj-old-style".to_string(),
                    owner: "alice".to_string(),
                    autopurge_enabled: false,
                    use_internal_purge: false,
                    file_retention_days: None,
                    project_retention_days: None,
                    backend: None,
                }))
                .await,
        );

        let persisted = f.state.admin.get_purge_config("proj-old-style").await.unwrap();
        assert_eq!(persisted, crate::storage::traits::PurgeConfig::default());
    }

    /// E2E-NEW-431: negative `file_retention_days` at creation is rejected.
    #[tokio::test]
    async fn e2e_new_431_create_project_negative_file_retention_is_rejected() {
        let f = Fixture::new().await;
        let server = McpServer::new(f.state.clone(), ADMIN.to_string());

        let r = server
            .admin_create_project(Parameters(CreateProjectArgs {
                project_id: "proj-bad-retention".to_string(),
                owner: "alice".to_string(),
                autopurge_enabled: true,
                use_internal_purge: true,
                file_retention_days: Some(-1),
                project_retention_days: None,
                backend: None,
            }))
            .await
            .unwrap();
        assert_eq!(r.is_error, Some(true), "expected an error result: {r:?}");
        let text = r
            .content
            .iter()
            .find_map(|c| match c {
                ContentBlock::Text(t) => Some(t.text.clone()),
                _ => None,
            })
            .expect("a text content block");
        assert!(
            text.contains(code::INVALID_ARGUMENT),
            "expected {}, got: {text}",
            code::INVALID_ARGUMENT
        );
        assert!(f.state.admin.get_project("proj-bad-retention").await.unwrap().is_none());
    }

    /// E2E-NEW-459: partial retention params at creation don't implicitly
    /// enable autopurge.
    #[tokio::test]
    async fn e2e_new_459_create_project_partial_retention_does_not_enable_autopurge() {
        let f = Fixture::new().await;
        let server = McpServer::new(f.state.clone(), ADMIN.to_string());

        ok_json(
            server
                .admin_create_project(Parameters(CreateProjectArgs {
                    project_id: "proj-partial-purge".to_string(),
                    owner: "alice".to_string(),
                    autopurge_enabled: false,
                    use_internal_purge: false,
                    file_retention_days: Some(5),
                    project_retention_days: None,
                    backend: None,
                }))
                .await,
        );

        let persisted = f.state.admin.get_purge_config("proj-partial-purge").await.unwrap();
        assert_eq!(persisted.file_retention_days, Some(5));
        assert!(!persisted.autopurge_enabled);
        assert!(!persisted.use_internal_purge);
    }

    /// E2E-NEW-460: negative `project_retention_days` at creation is rejected.
    #[tokio::test]
    async fn e2e_new_460_create_project_negative_project_retention_is_rejected() {
        let f = Fixture::new().await;
        let server = McpServer::new(f.state.clone(), ADMIN.to_string());

        let r = server
            .admin_create_project(Parameters(CreateProjectArgs {
                project_id: "proj-bad-retention-2".to_string(),
                owner: "alice".to_string(),
                autopurge_enabled: true,
                use_internal_purge: true,
                file_retention_days: None,
                project_retention_days: Some(-3),
                backend: None,
            }))
            .await
            .unwrap();
        assert_eq!(r.is_error, Some(true), "expected an error result: {r:?}");
        let text = r
            .content
            .iter()
            .find_map(|c| match c {
                ContentBlock::Text(t) => Some(t.text.clone()),
                _ => None,
            })
            .expect("a text content block");
        assert!(
            text.contains(code::INVALID_ARGUMENT),
            "expected {}, got: {text}",
            code::INVALID_ARGUMENT
        );
        assert!(f.state.admin.get_project("proj-bad-retention-2").await.unwrap().is_none());
    }

    /// E2E-NEW-461: exact-zero retention at creation is rejected.
    #[tokio::test]
    async fn e2e_new_461_create_project_zero_retention_is_rejected() {
        let f = Fixture::new().await;
        let server = McpServer::new(f.state.clone(), ADMIN.to_string());

        let r = server
            .admin_create_project(Parameters(CreateProjectArgs {
                project_id: "proj-zero-retention".to_string(),
                owner: "alice".to_string(),
                autopurge_enabled: true,
                use_internal_purge: true,
                file_retention_days: Some(0),
                project_retention_days: None,
                backend: None,
            }))
            .await
            .unwrap();
        assert_eq!(r.is_error, Some(true), "expected an error result: {r:?}");
        let text = r
            .content
            .iter()
            .find_map(|c| match c {
                ContentBlock::Text(t) => Some(t.text.clone()),
                _ => None,
            })
            .expect("a text content block");
        assert!(
            text.contains(code::INVALID_ARGUMENT),
            "expected {}, got: {text}",
            code::INVALID_ARGUMENT
        );
        assert!(f.state.admin.get_project("proj-zero-retention").await.unwrap().is_none());
    }

    // ── SPEC-0010 T-001: admin.set_project_quota (SC-001) ───────────────────
    //
    // These call `McpServer::admin_set_project_quota` directly, the real
    // dispatched tool handler, proving FR-NEW-001/002/003/004/013/014.

    /// E2E-NEW-001: admin sets a quota.
    #[tokio::test]
    async fn e2e_new_001_admin_sets_a_quota() {
        let f = Fixture::new().await;
        f.seed_project("proj-quota-e2e", "owner@test.local").await;
        let server = McpServer::new(f.state.clone(), ADMIN.to_string());

        let out = ok_json(
            server
                .admin_set_project_quota(Parameters(SetProjectQuotaArgs {
                    project_id: "proj-quota-e2e".to_string(),
                    max_mb: Some(10),
                }))
                .await,
        );
        assert_eq!(out["project_id"], "proj-quota-e2e");
        assert_eq!(out["max_mb"], 10);

        let quota = f.state.admin.get_quota("proj-quota-e2e").await.unwrap();
        assert_eq!(quota, Some(10_485_760));
    }

    /// E2E-NEW-002: max_mb=0 is rejected, no mutation.
    #[tokio::test]
    async fn e2e_new_002_zero_max_mb_is_rejected() {
        let f = Fixture::new().await;
        f.seed_project("proj-quota-e2e", "owner@test.local").await;
        let server = McpServer::new(f.state.clone(), ADMIN.to_string());

        let r = server
            .admin_set_project_quota(Parameters(SetProjectQuotaArgs {
                project_id: "proj-quota-e2e".to_string(),
                max_mb: Some(0),
            }))
            .await;
        let text = error_text(r);
        assert!(
            text.contains(code::INVALID_ARGUMENT),
            "expected {}, got: {text}",
            code::INVALID_ARGUMENT
        );
        assert!(text.contains("max_mb must be > 0"), "unexpected message: {text}");

        let quota = f.state.admin.get_quota("proj-quota-e2e").await.unwrap();
        assert_eq!(quota, None, "unchanged (still unset)");
    }

    /// E2E-NEW-003: non-admin (even the project owner) cannot set the quota.
    #[tokio::test]
    async fn e2e_new_003_non_admin_cannot_set_the_quota() {
        let f = Fixture::new().await;
        f.seed_project("proj-quota-e2e", "owner@test.local").await;
        let server = McpServer::new(f.state.clone(), "owner@test.local".to_string());

        let r = server
            .admin_set_project_quota(Parameters(SetProjectQuotaArgs {
                project_id: "proj-quota-e2e".to_string(),
                max_mb: Some(5),
            }))
            .await;
        let text = error_text(r);
        assert!(text.contains(code::FORBIDDEN), "expected {}, got: {text}", code::FORBIDDEN);

        let quota = f.state.admin.get_quota("proj-quota-e2e").await.unwrap();
        assert_eq!(quota, None, "no mutation");
    }

    /// E2E-NEW-004: admin clears a previously set quota.
    #[tokio::test]
    async fn e2e_new_004_admin_clears_a_quota() {
        let f = Fixture::new().await;
        f.seed_project("proj-quota-e2e", "owner@test.local").await;
        let server = McpServer::new(f.state.clone(), ADMIN.to_string());

        ok_json(
            server
                .admin_set_project_quota(Parameters(SetProjectQuotaArgs {
                    project_id: "proj-quota-e2e".to_string(),
                    max_mb: Some(10),
                }))
                .await,
        );
        let out = ok_json(
            server
                .admin_set_project_quota(Parameters(SetProjectQuotaArgs {
                    project_id: "proj-quota-e2e".to_string(),
                    max_mb: None,
                }))
                .await,
        );
        assert_eq!(out["project_id"], "proj-quota-e2e");
        assert_eq!(out["max_mb"], Value::Null);

        let quota = f.state.admin.get_quota("proj-quota-e2e").await.unwrap();
        assert_eq!(quota, None);
    }

    /// E2E-NEW-029: lowering the quota below current usage is accepted and
    /// evicts nothing (FR-NEW-013). Usage is seeded directly through the
    /// meta backend to avoid any coupling to T-002's not-yet-built
    /// enforcement path.
    #[tokio::test]
    async fn e2e_new_029_lowering_below_usage_does_not_evict() {
        let f = Fixture::new().await;
        f.seed_project("proj-quota-e2e", "owner@test.local").await;
        let server = McpServer::new(f.state.clone(), ADMIN.to_string());

        // Seed two file nodes totalling 5,000,000 bytes directly via the meta
        // backend, bypassing any write path quota check (none exists yet,
        // T-002's job; this test only proves set_project_quota itself never
        // touches nodes).
        let client = f.state.stores.client("proj-quota-e2e").await.unwrap();
        let content_a = vec![0u8; 3_000_000];
        let content_b = vec![0u8; 2_000_000];
        client.write_bytes_atomic("/a.bin", &content_a).await.unwrap();
        client.write_bytes_atomic("/b.bin", &content_b).await.unwrap();

        // Set an initial quota of 10 MB (above usage), then lower it to 1 MB
        // (well below the 5,000,000-byte usage).
        ok_json(
            server
                .admin_set_project_quota(Parameters(SetProjectQuotaArgs {
                    project_id: "proj-quota-e2e".to_string(),
                    max_mb: Some(10),
                }))
                .await,
        );
        let out = ok_json(
            server
                .admin_set_project_quota(Parameters(SetProjectQuotaArgs {
                    project_id: "proj-quota-e2e".to_string(),
                    max_mb: Some(1),
                }))
                .await,
        );
        assert_eq!(out["max_mb"], 1);

        let quota = f.state.admin.get_quota("proj-quota-e2e").await.unwrap();
        assert_eq!(quota, Some(1_048_576));

        // Both nodes still exist, untouched.
        assert!(client.meta.get("/a.bin").await.unwrap().is_some(), "a.bin not evicted");
        assert!(client.meta.get("/b.bin").await.unwrap().is_some(), "b.bin not evicted");
    }

    /// E2E-NEW-037: setting a quota on a nonexistent project (admin caller)
    /// fails with ERR_PROJECT_NOT_FOUND.
    #[tokio::test]
    async fn e2e_new_037_set_quota_on_nonexistent_project() {
        let f = Fixture::new().await;
        let server = McpServer::new(f.state.clone(), ADMIN.to_string());

        let r = server
            .admin_set_project_quota(Parameters(SetProjectQuotaArgs {
                project_id: "proj-does-not-exist".to_string(),
                max_mb: Some(10),
            }))
            .await;
        let text = error_text(r);
        assert!(
            text.contains(code::PROJECT_NOT_FOUND),
            "expected {}, got: {text}",
            code::PROJECT_NOT_FOUND
        );
    }

    /// E2E-NEW-049: the minimum valid max_mb (1) is accepted.
    #[tokio::test]
    async fn e2e_new_049_minimum_valid_max_mb_is_accepted() {
        let f = Fixture::new().await;
        f.seed_project("proj-quota-e2e", "owner@test.local").await;
        let server = McpServer::new(f.state.clone(), ADMIN.to_string());

        let out = ok_json(
            server
                .admin_set_project_quota(Parameters(SetProjectQuotaArgs {
                    project_id: "proj-quota-e2e".to_string(),
                    max_mb: Some(1),
                }))
                .await,
        );
        assert_eq!(out["max_mb"], 1);
        let quota = f.state.admin.get_quota("proj-quota-e2e").await.unwrap();
        assert_eq!(quota, Some(1_048_576));
    }

    /// E2E-NEW-051: a non-admin caller naming a nonexistent project still
    /// gets ERR_FORBIDDEN, not ERR_PROJECT_NOT_FOUND (FR-NEW-014's check
    /// ordering: authorization before existence).
    #[tokio::test]
    async fn e2e_new_051_non_admin_nonexistent_project_is_forbidden_not_not_found() {
        let f = Fixture::new().await;
        let server = McpServer::new(f.state.clone(), "owner@test.local".to_string());

        let r = server
            .admin_set_project_quota(Parameters(SetProjectQuotaArgs {
                project_id: "proj-ghost".to_string(),
                max_mb: Some(10),
            }))
            .await;
        let text = error_text(r);
        assert!(text.contains(code::FORBIDDEN), "expected {}, got: {text}", code::FORBIDDEN);
        assert!(!text.contains(code::PROJECT_NOT_FOUND), "must not leak project existence: {text}");
    }

    // ── SPEC-0014 US-0014: FR-NEW-013 end-to-end through the real fs.read
    // production handler, converging the gap Phase 4.6 found after US-0004 ──

    /// Error text out of an error `CallToolResult`, same extraction the other
    /// production-handler tests in this module use.
    fn error_text(r: Result<CallToolResult, ErrorData>) -> String {
        let r = r.expect("ErrorData (protocol error), not a tool error");
        assert_eq!(r.is_error, Some(true), "expected an error result: {r:?}");
        r.content
            .iter()
            .find_map(|c| match c {
                ContentBlock::Text(t) => Some(t.text.clone()),
                _ => None,
            })
            .expect("a text content block")
    }

    /// E2E-NEW-provisional-4: `fs.read` through the real production handler
    /// (`McpServer::fs_read`, the exact dispatch path `app.rs` routes) rejects
    /// a soft-deleted project as not-found for a plain member, for the
    /// project's own owner, and for a platform admin alike. FR-NEW-013 allows
    /// no bypass, including for the admin role.
    #[tokio::test]
    async fn fs_read_rejects_a_soft_deleted_project_for_member_owner_and_admin_alike() {
        let f = Fixture::new().await;
        f.seed_project("proj1", "owner@test.com").await;
        f.state.admin.add_member("proj1", "member@test.com", "owner@test.com").await.unwrap();
        {
            let client = f.state.stores.client("proj1").await.unwrap();
            client.write_text_atomic("/a.txt", "hello\n").await.unwrap();
        }
        f.admin_store.soft_delete_project("proj1").await.unwrap();

        for caller in ["member@test.com", "owner@test.com", ADMIN] {
            let server = McpServer::new(f.state.clone(), caller.to_string());
            let r = server
                .fs_read(Parameters(ReadArgs {
                    mount_id: "proj1".to_string(),
                    path: "/a.txt".to_string(),
                    offset_lines: 0,
                    limit_lines: 2000,
                    line_numbered: true,
                }))
                .await;
            let text = error_text(r);
            assert!(
                text.contains(code::PROJECT_NOT_FOUND),
                "caller {caller}: expected {}, got: {text}",
                code::PROJECT_NOT_FOUND
            );
        }
    }

    // ── SPEC-0011 US-0004: ACL/not-found coverage for fs.trash_list, through
    // the real production handler (McpServer::fs_trash_list) rather than the
    // bare `tools::trash::trash_list` function, since that function does not
    // authorize itself ──

    fn trash_list_args(mount_id: &str) -> TrashListArgs {
        TrashListArgs {
            mount_id: mount_id.to_string(),
            path_prefix: String::new(),
            limit: 200,
            offset: 0,
        }
    }

    /// E2E-NEW-407: `fs.trash_list` on an unknown project fails with
    /// `ERR_PROJECT_NOT_FOUND`.
    #[tokio::test]
    async fn e2e_new_407_trash_list_on_unknown_project_is_not_found() {
        let f = Fixture::new().await;
        let server = McpServer::new(f.state.clone(), "alice@test.com".to_string());

        let r = server.fs_trash_list(Parameters(trash_list_args("nonexistent-proj"))).await;
        let text = error_text(r);
        assert!(
            text.contains(code::PROJECT_NOT_FOUND),
            "expected {}, got: {text}",
            code::PROJECT_NOT_FOUND
        );
    }

    /// E2E-NEW-408: `fs.trash_list` is forbidden for a non-member.
    #[tokio::test]
    async fn e2e_new_408_trash_list_forbidden_for_non_member() {
        let f = Fixture::new().await;
        f.seed_project("proj-list-1", "alice@test.com").await;
        let server = McpServer::new(f.state.clone(), "eve@test.com".to_string());

        let r = server.fs_trash_list(Parameters(trash_list_args("proj-list-1"))).await;
        let text = error_text(r);
        assert!(text.contains(code::FORBIDDEN), "expected {}, got: {text}", code::FORBIDDEN);
    }

    /// Every file name under `dir`, recursively.
    fn walkdir_names(dir: &std::path::Path) -> Vec<String> {
        let mut out = Vec::new();
        let Ok(rd) = std::fs::read_dir(dir) else { return out };
        for e in rd.flatten() {
            if e.path().is_dir() {
                out.extend(walkdir_names(&e.path()));
            } else {
                out.push(e.file_name().to_string_lossy().into_owned());
            }
        }
        out
    }

    /// E2E-NEW-004: `fs.export_zip` by a non-member is `ERR_FORBIDDEN`, through
    /// the production handler, and creates no blob (the stranger never reaches
    /// path resolution).
    #[tokio::test]
    async fn e2e_new_004_export_zip_forbidden_for_non_member() {
        let f = Fixture::new().await;
        f.seed_project("proj", "owner@test.com").await;
        let client = f.state.stores.client("proj").await.unwrap();
        client.write_bytes_atomic("/src/main.rs", b"fn main() {}").await.unwrap();
        let server = McpServer::new(f.state.clone(), "stranger@test.com".to_string());

        let r = server
            .fs_export_zip(Parameters(ExportZipArgs {
                mount_id: "proj".into(),
                paths: vec!["/src/main.rs".into()],
            }))
            .await;
        let text = error_text(r);
        assert!(text.contains(code::FORBIDDEN), "expected {}, got: {text}", code::FORBIDDEN);
        let export_dir = std::path::Path::new(&f.state.config.infra.blob.dir);
        let has_export = walkdir_names(export_dir).iter().any(|n| n.starts_with("export:"));
        assert!(!has_export, "a forbidden call must not store an export blob");

        let owner = McpServer::new(f.state.clone(), "owner@test.com".to_string());
        let ok = ok_json(
            owner
                .fs_export_zip(Parameters(ExportZipArgs {
                    mount_id: "proj".into(),
                    paths: vec!["/src/main.rs".into()],
                }))
                .await,
        );
        assert!(ok["url"].as_str().unwrap().starts_with("/exports/"), "{ok}");
    }

    /// E2E-NEW-428: a platform admin who is not a member of the project is
    /// forbidden from calling `fs.trash_list` on it.
    #[tokio::test]
    async fn e2e_new_428_trash_list_platform_admin_without_membership_is_forbidden() {
        let f = Fixture::new().await;
        f.seed_project("proj-acl", "alice@test.com").await;
        let server = McpServer::new(f.state.clone(), ADMIN.to_string());

        let r = server.fs_trash_list(Parameters(trash_list_args("proj-acl"))).await;
        let text = error_text(r);
        assert!(text.contains(code::FORBIDDEN), "expected {}, got: {text}", code::FORBIDDEN);
    }

    /// E2E-NEW-442: a member removed from the project loses trash access;
    /// "any current project member" does not mean "whoever was ever a member".
    #[tokio::test]
    async fn e2e_new_442_removed_member_loses_trash_list_access() {
        let f = Fixture::new().await;
        f.seed_project("proj-acl-2", "alice@test.com").await;
        f.state.admin.add_member("proj-acl-2", "dave@test.com", "alice@test.com").await.unwrap();
        {
            let client = f.state.stores.client("proj-acl-2").await.unwrap();
            client.write_text_atomic("/x.txt", "x").await.unwrap();
            crate::core::fs_ops::delete_path(
                &client,
                &f.state.safety,
                "dave@test.com",
                "proj-acl-2",
                "/x.txt",
                false,
                true,
            )
            .await
            .unwrap();
        }
        f.state.admin.remove_member("proj-acl-2", "dave@test.com").await.unwrap();

        let server = McpServer::new(f.state.clone(), "dave@test.com".to_string());
        let r = server.fs_trash_list(Parameters(trash_list_args("proj-acl-2"))).await;
        let text = error_text(r);
        assert!(text.contains(code::FORBIDDEN), "expected {}, got: {text}", code::FORBIDDEN);
    }

    // ── SPEC-0011 US-0005: fs.trash_restore, through the real production handler
    // (McpServer::fs_trash_restore) rather than the bare `tools::trash::
    // trash_restore` function, since that function does not authorize itself ──

    fn trash_restore_args(mount_id: &str, trash_path: &str) -> TrashRestoreArgs {
        TrashRestoreArgs { mount_id: mount_id.to_string(), trash_path: trash_path.to_string() }
    }

    async fn trashed_path(f: &Fixture, mount_id: &str, path: &str, owner: &str) -> String {
        let client = f.state.stores.client(mount_id).await.unwrap();
        client.write_text_atomic(path, "x").await.unwrap();
        let r = crate::core::fs_ops::delete_path(
            &client,
            &f.state.safety,
            owner,
            mount_id,
            path,
            false,
            true,
        )
        .await
        .unwrap();
        r["trash_path"].as_str().unwrap().to_string()
    }

    /// E2E-NEW-419: restore forbidden for a non-member.
    #[tokio::test]
    async fn e2e_new_419_restore_forbidden_for_non_member() {
        let f = Fixture::new().await;
        f.seed_project("proj-restore-1", "alice@test.com").await;
        let trash_path = trashed_path(&f, "proj-restore-1", "/doc.txt", "alice@test.com").await;

        let server = McpServer::new(f.state.clone(), "eve@test.com".to_string());
        let r = server
            .fs_trash_restore(Parameters(trash_restore_args("proj-restore-1", &trash_path)))
            .await;
        let text = error_text(r);
        assert!(text.contains(code::FORBIDDEN), "expected {}, got: {text}", code::FORBIDDEN);
    }

    /// E2E-NEW-427: any member can list/restore, not just the deleter.
    #[tokio::test]
    async fn e2e_new_427_any_member_can_list_and_restore_not_just_the_deleter() {
        let f = Fixture::new().await;
        f.seed_project("proj-acl", "alice@test.com").await;
        f.state.admin.add_member("proj-acl", "bob@test.com", "alice@test.com").await.unwrap();
        let trash_path = trashed_path(&f, "proj-acl", "/shared.txt", "alice@test.com").await;

        let server = McpServer::new(f.state.clone(), "bob@test.com".to_string());
        let listed = ok_json(server.fs_trash_list(Parameters(trash_list_args("proj-acl"))).await);
        assert_eq!(listed["entries"][0]["deleted_by"], "alice@test.com");

        let restored = ok_json(
            server.fs_trash_restore(Parameters(trash_restore_args("proj-acl", &trash_path))).await,
        );
        assert_eq!(restored["restored_path"], "/shared.txt");
    }

    /// E2E-NEW-436: full lifecycle, live → trashed → listed → restored → live.
    #[tokio::test]
    async fn e2e_new_436_full_lifecycle_live_trashed_listed_restored_live() {
        let f = Fixture::new().await;
        f.seed_project("proj-lifecycle", "alice@test.com").await;
        let server = McpServer::new(f.state.clone(), "alice@test.com".to_string());

        let client = f.state.stores.client("proj-lifecycle").await.unwrap();
        client.write_text_atomic("/cycle.txt", "v1").await.unwrap();

        ok_json(
            server
                .fs_delete(Parameters(DeleteArgs {
                    mount_id: "proj-lifecycle".to_string(),
                    path: "/cycle.txt".to_string(),
                    recursive: false,
                    trash: true,
                }))
                .await,
        );
        assert!(!client.exists("/cycle.txt").await.unwrap());

        let listed =
            ok_json(server.fs_trash_list(Parameters(trash_list_args("proj-lifecycle"))).await);
        let entries = listed["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        let trash_path = entries[0]["trash_path"].as_str().unwrap().to_string();

        let restored = ok_json(
            server
                .fs_trash_restore(Parameters(trash_restore_args("proj-lifecycle", &trash_path)))
                .await,
        );
        assert_eq!(restored["restored_path"], "/cycle.txt");

        let after_restore =
            ok_json(server.fs_trash_list(Parameters(trash_list_args("proj-lifecycle"))).await);
        assert_eq!(after_restore["total"], 0);

        let read = ok_json(
            server
                .fs_read(Parameters(ReadArgs {
                    mount_id: "proj-lifecycle".to_string(),
                    path: "/cycle.txt".to_string(),
                    offset_lines: 0,
                    limit_lines: 2000,
                    line_numbered: false,
                }))
                .await,
        );
        assert_eq!(read["content"], "v1");
    }
}
