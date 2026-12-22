-- store: meta
CREATE TABLE IF NOT EXISTS "nodes" ("volume_id" TEXT NOT NULL, "path" TEXT NOT NULL, "parent" TEXT, "name" TEXT NOT NULL, "kind" TEXT NOT NULL, "size" BIGINT NOT NULL DEFAULT 0, "mode" BIGINT NOT NULL, "mtime" DOUBLE PRECISION NOT NULL, "ctime" DOUBLE PRECISION NOT NULL, "atime" DOUBLE PRECISION NOT NULL, "sha256" TEXT, PRIMARY KEY ("volume_id", "path"))

CREATE TABLE IF NOT EXISTS "blob_refs" ("volume_id" TEXT NOT NULL, "sha256" TEXT NOT NULL, "refcount" BIGINT NOT NULL, "size" BIGINT NOT NULL, PRIMARY KEY ("volume_id", "sha256"))

CREATE TABLE IF NOT EXISTS "trash_entries" ("volume_id" TEXT NOT NULL, "trash_path" TEXT NOT NULL, "original_path" TEXT NOT NULL, "size" BIGINT NOT NULL DEFAULT 0, "kind" TEXT NOT NULL, "deleted_at" TEXT NOT NULL, "deleted_by" TEXT, PRIMARY KEY ("volume_id", "trash_path"))

CREATE TABLE IF NOT EXISTS "volume_usage" ("volume_id" TEXT NOT NULL, "used_bytes" BIGINT NOT NULL DEFAULT 0, PRIMARY KEY ("volume_id"))

CREATE TABLE IF NOT EXISTS "export_links" ("token" TEXT NOT NULL, "volume_id" TEXT NOT NULL, "created_at" TEXT NOT NULL, "expires_at" TEXT NOT NULL, PRIMARY KEY ("token"))

CREATE TABLE IF NOT EXISTS "doc_artifact_current" ("volume_id" TEXT NOT NULL, "path" TEXT NOT NULL, "set_id" TEXT NOT NULL, "node_rev" TEXT NOT NULL, "updated_at" BIGINT NOT NULL, PRIMARY KEY ("volume_id", "path"))

CREATE TABLE IF NOT EXISTS "doc_artifact_sets" ("volume_id" TEXT NOT NULL, "set_id" TEXT NOT NULL, "path" TEXT NOT NULL, "node_rev" TEXT NOT NULL, "text_sha" TEXT, "text_len" BIGINT NOT NULL DEFAULT 0, "report" TEXT NOT NULL, "superseded_at" BIGINT, "created_at" BIGINT NOT NULL, "note" TEXT, "converted_sha" TEXT, PRIMARY KEY ("volume_id", "set_id"))

CREATE TABLE IF NOT EXISTS "doc_images" ("volume_id" TEXT NOT NULL, "set_id" TEXT NOT NULL, "seq" BIGINT NOT NULL, "caption" TEXT NOT NULL, "page" BIGINT, "format" TEXT NOT NULL, "sha256" TEXT NOT NULL, "size" BIGINT NOT NULL, "line_start" BIGINT NOT NULL, "line_count" BIGINT NOT NULL, "caption_line" BIGINT, "ocr_text" TEXT, PRIMARY KEY ("volume_id", "set_id", "seq"))

CREATE TABLE IF NOT EXISTS "doc_tables" ("volume_id" TEXT NOT NULL, "set_id" TEXT NOT NULL, "seq" BIGINT NOT NULL, "caption" TEXT NOT NULL, "row_count" BIGINT NOT NULL, "col_count" BIGINT NOT NULL, "quality" TEXT NOT NULL, "cells" TEXT NOT NULL, "line_start" BIGINT NOT NULL, "line_count" BIGINT NOT NULL, "csv_text" TEXT, "page" BIGINT, PRIMARY KEY ("volume_id", "set_id", "seq"))

CREATE TABLE IF NOT EXISTS "doc_headings" ("volume_id" TEXT NOT NULL, "set_id" TEXT NOT NULL, "seq" BIGINT NOT NULL, "level" BIGINT NOT NULL, "title" TEXT NOT NULL, "page" BIGINT, PRIMARY KEY ("volume_id", "set_id", "seq"))

CREATE TABLE IF NOT EXISTS "companion_origin" ("volume_id" TEXT NOT NULL, "md_path" TEXT NOT NULL, "source_path" TEXT NOT NULL, "source_sha" TEXT NOT NULL, "md_sha" TEXT NOT NULL, "created_at" BIGINT NOT NULL, PRIMARY KEY ("volume_id", "md_path"))

CREATE TABLE IF NOT EXISTS "chunk_sets" ("volume_id" TEXT NOT NULL, "path" TEXT NOT NULL, "request_key" TEXT NOT NULL, "set_id" TEXT NOT NULL, "strategy" TEXT NOT NULL, "settings" TEXT NOT NULL, "requested_strategy" TEXT NOT NULL, "requested_settings" TEXT NOT NULL, "is_default" BIGINT NOT NULL DEFAULT 0, "fallback_from" TEXT, "chunk_count" BIGINT NOT NULL, "token_count" BIGINT NOT NULL, "source_sha" TEXT NOT NULL, "built_at" TEXT NOT NULL, PRIMARY KEY ("volume_id", "path", "request_key"))

CREATE TABLE IF NOT EXISTS "chunks" ("volume_id" TEXT NOT NULL, "set_id" TEXT NOT NULL, "number" BIGINT NOT NULL, "unit" BIGINT NOT NULL, "text" TEXT NOT NULL, "heading_path" TEXT NOT NULL, "page_start" BIGINT, "page_end" BIGINT, "token_count" BIGINT NOT NULL, "figures" TEXT NOT NULL, "document_title" TEXT NOT NULL, PRIMARY KEY ("volume_id", "set_id", "number"))

CREATE INDEX IF NOT EXISTS "idx_nodes_parent" ON "nodes" ("volume_id", "parent")

CREATE INDEX IF NOT EXISTS "idx_trash_entries_deleted_at" ON "trash_entries" ("volume_id", "deleted_at")

CREATE INDEX IF NOT EXISTS "idx_doc_artifact_sets_path" ON "doc_artifact_sets" ("volume_id", "path")

CREATE INDEX IF NOT EXISTS "idx_chunk_sets_id" ON "chunk_sets" ("volume_id", "set_id")

-- store: admin
CREATE TABLE IF NOT EXISTS "project" ("id" TEXT NOT NULL, "owner" TEXT NOT NULL, "created_at" TEXT NOT NULL, PRIMARY KEY ("id"))

CREATE TABLE IF NOT EXISTS "project_member" ("project_id" TEXT NOT NULL, "person" TEXT NOT NULL, "role" TEXT NOT NULL, "added_by" TEXT NOT NULL, "added_at" TEXT NOT NULL, PRIMARY KEY ("project_id", "person"), FOREIGN KEY ("project_id") REFERENCES "project" ("id") ON DELETE CASCADE)

CREATE TABLE IF NOT EXISTS "project_purge_config" ("project_id" TEXT NOT NULL, "autopurge_enabled" BIGINT NOT NULL DEFAULT 0, "use_internal_purge" BIGINT NOT NULL DEFAULT 0, "file_retention_days" BIGINT, "project_retention_days" BIGINT, PRIMARY KEY ("project_id"), FOREIGN KEY ("project_id") REFERENCES "project" ("id") ON DELETE CASCADE)

CREATE TABLE IF NOT EXISTS "derived_job" ("job_id" TEXT NOT NULL, "project_id" TEXT NOT NULL, "path" TEXT NOT NULL, "kind" TEXT NOT NULL, "state" TEXT NOT NULL, "cause" TEXT NOT NULL, "hidden" BIGINT NOT NULL DEFAULT 0, "created_at" TEXT NOT NULL, "ended_at" TEXT, "reason" TEXT, "set_id" TEXT, "progress_done" BIGINT, "progress_total" BIGINT, PRIMARY KEY ("job_id"), FOREIGN KEY ("project_id") REFERENCES "project" ("id") ON DELETE CASCADE)

CREATE TABLE IF NOT EXISTS "provider" ("name_key" TEXT NOT NULL, "provider_id" TEXT NOT NULL, "name" TEXT NOT NULL, "endpoint" TEXT NOT NULL, "auth_scheme" TEXT NOT NULL, "secret_enc" BYTEA, "created_at" TEXT NOT NULL, "updated_at" TEXT NOT NULL, PRIMARY KEY ("name_key"))

CREATE TABLE IF NOT EXISTS "model" ("provider_id" TEXT NOT NULL, "name_key" TEXT NOT NULL, "model_id" TEXT NOT NULL, "name" TEXT NOT NULL, "kind" TEXT NOT NULL, "dimension" BIGINT, "max_input_tokens" BIGINT, "created_at" TEXT NOT NULL, "updated_at" TEXT NOT NULL, PRIMARY KEY ("provider_id", "name_key"))

CREATE TABLE IF NOT EXISTS "default_model" ("kind" TEXT NOT NULL, "model_id" TEXT NOT NULL, "set_at" TEXT NOT NULL, PRIMARY KEY ("kind"))

CREATE TABLE IF NOT EXISTS "setting_change" ("change_id" TEXT NOT NULL, "at" TEXT NOT NULL, "person" TEXT NOT NULL, "action" TEXT NOT NULL, "target_kind" TEXT NOT NULL, "target_id" TEXT NOT NULL, "target_name" TEXT NOT NULL, "fields" TEXT NOT NULL, PRIMARY KEY ("change_id"))

CREATE TABLE IF NOT EXISTS "activity_log" ("id" TEXT NOT NULL, "at" TEXT NOT NULL, "person" TEXT NOT NULL, "project" TEXT NOT NULL, "op" TEXT NOT NULL, "path" TEXT NOT NULL, "detail" TEXT NOT NULL, "source" TEXT NOT NULL, PRIMARY KEY ("id"))

CREATE TABLE IF NOT EXISTS "converter" ("name_key" TEXT NOT NULL, "converter_id" TEXT NOT NULL, "name" TEXT NOT NULL, "form" TEXT NOT NULL, "command" TEXT, "url" TEXT, "auth_header" TEXT, "secret_enc" BYTEA, "file_field" TEXT, "response_field" TEXT, "extensions" TEXT NOT NULL, "max_input_bytes" BIGINT NOT NULL, "timeout_seconds" BIGINT NOT NULL, "created_at" TEXT NOT NULL, "updated_at" TEXT NOT NULL, PRIMARY KEY ("name_key"))

CREATE TABLE IF NOT EXISTS "conversion_job" ("job_id" TEXT NOT NULL, "project_id" TEXT NOT NULL, "path" TEXT NOT NULL, "source_sha256" TEXT NOT NULL, "converter_id" TEXT NOT NULL, "doco_job_id" TEXT NOT NULL, "state" TEXT NOT NULL, "doco_state" TEXT, "attempts" BIGINT NOT NULL, "errors" BIGINT NOT NULL, "error" TEXT, "result_json" TEXT, "claimed_by" TEXT, "claimed_at" TEXT, "created_at" TEXT NOT NULL, "updated_at" TEXT NOT NULL, "finished_at" TEXT, PRIMARY KEY ("job_id"))

CREATE TABLE IF NOT EXISTS "server_setting" ("section" TEXT NOT NULL, "value" TEXT NOT NULL, "secret_enc" BYTEA, "updated_at" TEXT NOT NULL, "updated_by" TEXT NOT NULL, PRIMARY KEY ("section"))

CREATE TABLE IF NOT EXISTS "converter_default" ("slot" TEXT NOT NULL, "converter_id" TEXT NOT NULL, PRIMARY KEY ("slot"))

CREATE TABLE IF NOT EXISTS "local_user" ("email_key" TEXT NOT NULL, "user_id" TEXT NOT NULL, "email" TEXT NOT NULL, "password_hash" TEXT NOT NULL, "is_admin" BIGINT NOT NULL, "disabled" BIGINT NOT NULL, "must_change" BIGINT NOT NULL, "created_at" BIGINT NOT NULL, "password_changed_at" BIGINT NOT NULL, PRIMARY KEY ("email_key"))

CREATE TABLE IF NOT EXISTS "local_session" ("sid_hash" TEXT NOT NULL, "email_key" TEXT NOT NULL, "created_at" BIGINT NOT NULL, "last_seen" BIGINT NOT NULL, PRIMARY KEY ("sid_hash"))

CREATE TABLE IF NOT EXISTS "login_failure" ("fkey" TEXT NOT NULL, "failures" BIGINT NOT NULL, "level" BIGINT NOT NULL, "locked_until" BIGINT NOT NULL, "updated_at" BIGINT NOT NULL, PRIMARY KEY ("fkey"))

CREATE TABLE IF NOT EXISTS "account_lock" ("slot" TEXT NOT NULL, "n" BIGINT NOT NULL, PRIMARY KEY ("slot"))

CREATE TABLE IF NOT EXISTS "mfa_recovery" ("email_key" TEXT NOT NULL, "code_hash" TEXT NOT NULL, PRIMARY KEY ("email_key", "code_hash"))

CREATE TABLE IF NOT EXISTS "mfa_proof" ("proof_hash" TEXT NOT NULL, "email_key" TEXT NOT NULL, "csrf_hash" TEXT NOT NULL, "created_at" BIGINT NOT NULL, PRIMARY KEY ("proof_hash"))

CREATE TABLE IF NOT EXISTS "backup_run" ("run_id" TEXT NOT NULL, "trigger_kind" TEXT NOT NULL, "state" TEXT NOT NULL, "started_at" TEXT NOT NULL, "ended_at" TEXT, "size" BIGINT NOT NULL, "row_count" BIGINT NOT NULL, "files_sent" BIGINT NOT NULL, "error" TEXT, PRIMARY KEY ("run_id"))

CREATE TABLE IF NOT EXISTS "storage_backend" ("id" TEXT NOT NULL, "name" TEXT NOT NULL, "kind" TEXT NOT NULL, "config" TEXT NOT NULL, "secret_enc" BYTEA, "created_at" TEXT NOT NULL, "created_by" TEXT NOT NULL, PRIMARY KEY ("id"))

CREATE TABLE IF NOT EXISTS "storage_backend_access" ("backend_id" TEXT NOT NULL, "person" TEXT NOT NULL, PRIMARY KEY ("backend_id", "person"))

CREATE TABLE IF NOT EXISTS "drive_account" ("person" TEXT NOT NULL, "email" TEXT NOT NULL, "secret_enc" BYTEA NOT NULL, "connected_at" TEXT NOT NULL, PRIMARY KEY ("person"))

CREATE TABLE IF NOT EXISTS "drive_link" ("project_id" TEXT NOT NULL, "folder_id" TEXT NOT NULL, "folder_name" TEXT NOT NULL, "target_dir" TEXT NOT NULL, "owner" TEXT NOT NULL, "state" TEXT NOT NULL, "last_at" TEXT, "last_status" TEXT, "last_summary" TEXT, "last_error" TEXT, PRIMARY KEY ("project_id"))

CREATE TABLE IF NOT EXISTS "drive_file" ("project_id" TEXT NOT NULL, "drive_id" TEXT NOT NULL, "path" TEXT NOT NULL, "version" TEXT NOT NULL, "absent" BIGINT NOT NULL, PRIMARY KEY ("project_id", "drive_id"))

CREATE TABLE IF NOT EXISTS "sharepoint_account" ("person" TEXT NOT NULL, "email" TEXT NOT NULL, "secret_enc" BYTEA NOT NULL, "connected_at" TEXT NOT NULL, PRIMARY KEY ("person"))

CREATE TABLE IF NOT EXISTS "sharepoint_link" ("project_id" TEXT NOT NULL, "folder_id" TEXT NOT NULL, "folder_name" TEXT NOT NULL, "target_dir" TEXT NOT NULL, "owner" TEXT NOT NULL, "state" TEXT NOT NULL, "last_at" TEXT, "last_status" TEXT, "last_summary" TEXT, "last_error" TEXT, PRIMARY KEY ("project_id"))

CREATE TABLE IF NOT EXISTS "sharepoint_file" ("project_id" TEXT NOT NULL, "item_id" TEXT NOT NULL, "path" TEXT NOT NULL, "version" TEXT NOT NULL, "absent" BIGINT NOT NULL, PRIMARY KEY ("project_id", "item_id"))

CREATE TABLE IF NOT EXISTS "personal_access_token" ("token_id" TEXT NOT NULL, "email_key" TEXT NOT NULL, "owner_email" TEXT NOT NULL, "name" TEXT NOT NULL, "prefix" TEXT NOT NULL, "token_salt" TEXT NOT NULL, "token_hash" TEXT NOT NULL, "created_at" BIGINT NOT NULL, "expires_at" BIGINT NOT NULL, "last_used_at" BIGINT, "revoked_at" BIGINT, PRIMARY KEY ("token_id"))

CREATE INDEX IF NOT EXISTS "idx_pat_prefix" ON "personal_access_token" ("prefix")

CREATE INDEX IF NOT EXISTS "idx_pat_owner" ON "personal_access_token" ("email_key")

CREATE INDEX IF NOT EXISTS "idx_local_session_user" ON "local_session" ("email_key")

CREATE INDEX IF NOT EXISTS "idx_activity_at" ON "activity_log" ("at")

CREATE INDEX IF NOT EXISTS "idx_activity_person" ON "activity_log" ("person", "at")

CREATE INDEX IF NOT EXISTS "idx_activity_project" ON "activity_log" ("project", "at")

CREATE INDEX IF NOT EXISTS "idx_activity_op" ON "activity_log" ("op", "at")

CREATE INDEX IF NOT EXISTS "idx_provider_id" ON "provider" ("provider_id")

CREATE INDEX IF NOT EXISTS "idx_model_id" ON "model" ("model_id")

CREATE INDEX IF NOT EXISTS "idx_converter_id" ON "converter" ("converter_id")

CREATE INDEX IF NOT EXISTS "idx_model_kind" ON "model" ("kind")

CREATE INDEX IF NOT EXISTS "idx_derived_job_key" ON "derived_job" ("project_id", "path", "kind")

CREATE INDEX IF NOT EXISTS "idx_conversion_job_state" ON "conversion_job" ("state", "converter_id")

CREATE INDEX IF NOT EXISTS "idx_conversion_job_file" ON "conversion_job" ("project_id", "path")

CREATE INDEX IF NOT EXISTS "idx_derived_job_page" ON "derived_job" ("project_id", "state", "ended_at")

-- store: git
CREATE TABLE IF NOT EXISTS "git_objects" ("volume_id" TEXT NOT NULL, "hash" TEXT NOT NULL, "type" TEXT NOT NULL, "size" BIGINT NOT NULL, PRIMARY KEY ("volume_id", "hash"))

CREATE TABLE IF NOT EXISTS "git_refs" ("volume_id" TEXT NOT NULL, "name" TEXT NOT NULL, "target" TEXT NOT NULL, "symbolic" BIGINT NOT NULL DEFAULT 0, PRIMARY KEY ("volume_id", "name"))

CREATE TABLE IF NOT EXISTS "git_operations" ("volume_id" TEXT NOT NULL, "op_type" TEXT NOT NULL, "state" TEXT NOT NULL, "source_ref" TEXT, "onto_sha" TEXT, "original_tip_sha" TEXT, "todo" TEXT, "current_step" BIGINT NOT NULL DEFAULT 0, "total_steps" BIGINT NOT NULL DEFAULT 0, "conflicts" TEXT, "resolutions" TEXT, "created_at" TEXT NOT NULL, "updated_at" TEXT NOT NULL, PRIMARY KEY ("volume_id"))

CREATE TABLE IF NOT EXISTS "git_remotes" ("volume_id" TEXT NOT NULL, "name" TEXT NOT NULL, "url" TEXT NOT NULL, PRIMARY KEY ("volume_id", "name"))

-- store: oauth
CREATE TABLE IF NOT EXISTS "oauth_tokens" ("person" TEXT NOT NULL, "host" TEXT NOT NULL, "provider" TEXT NOT NULL, "token_enc" BYTEA NOT NULL, "scopes" TEXT NOT NULL, "expires_at" TEXT, "instance_url" TEXT, PRIMARY KEY ("person", "host"))

