# fsa: File System Agentic (Rust)

A **streamable-HTTP MCP server** exposing a **simulated multi-project filesystem**:
155 `fs.*` / `admin.*` / `git.*` tools, a parallel REST data plane at `/api/fs` with
OpenAPI docs, and an optional Git HTTP smart server. Runs from a single binary with
**no external service by default**.

Server state (metadata tree, ACL, git index, OAuth tokens) = **SQLite** by default, or
**PostgreSQL** chosen per store in the config. File bytes = **local
filesystem** (default) or **MinIO/S3**, content-addressed by sha256. Auth = verified
**RS256 bearer JWT**.

This began as a Rust port of a C# implementation. **That is history**: the port constraint
is gone, the two projects have separate lifecycles and deployment targets, and they are
diverging by design (the C# has no PostgreSQL support, because that is not its target).
The tool surface is still a contract and is still pinned by tests. See
[`.agent_docs/lineage.md`](.agent_docs/lineage.md) for the lineage and the design
decisions worth knowing.

## Cargo features

A default build is SQLite only and carries no database driver beyond bundled `rusqlite`.

| Feature | Adds | Driver |
|---|---|---|
| (default) | SQLite | `rusqlite`, bundled |
| `postgres` | PostgreSQL | `sqlx` |
| `all-backends` | PostgreSQL and vector search | `sqlx` |

SQL Server support was removed on 2026-10-23 (SPEC-0051).

```bash
cargo build --release --features postgres
cargo build --release --features all-backends
```

The PostgreSQL driver is optional, so a default build carries neither the dependency nor
its TLS stack.

## Install and first start

```bash
git clone git@github.com:smorand/fsa.git && cd fsa
make install                 # release build, copied to ~/.local/bin/fsa (BINDIR=... changes the folder; put it on your PATH)
fsa                          # first start: no file, no variable
```

A start with no configuration file and no variable works with built in defaults. It creates the
data folder `~/.local/share/fsa` (mode 700) holding the administration database (`admin.db`),
the volumes, the blobs and the key file `key` (mode 600, a new random key, never overwritten),
then prints where they are, `setup pending: no administrator exists yet` and one line
`setup code: <code> open http://HOST:PORT/setup` (a new random code at each start, printed once on
standard output and once in the log, only its hash is kept). Open that page, type the code and create
the first administrator. It listens on port 5002, or on
`--port N`.

Two variables change it, nothing else is needed:

| Variable | Meaning |
|---|---|
| `FSA_DATABASE_URL` | the administration database: `postgres://...` or `sqlite:PATH` |
| `FSA_KEY_FILE` | the file holding the key that encrypts the secrets stored in the database; created with mode 600 when absent |

`FSA_TOKEN_KEY` (the key itself, base64 of 32 bytes) still works as an alternative; when both are
set the key file wins and a warning says so. Refusals, each one line `error: ...`: a key file that
group or others can read (`chmod 600` is named), a key file that is a folder, empty or not a valid
key, a missing key file while the database already holds encrypted settings (a new key would make
them unreadable), a database that cannot be reached (the password is never shown), a second server
on the same data folder. A project volume written by an older version (a file table without the
volume column) is reported by one warning at each start and left untouched; the purge cycle skips it.
The git OAuth tokens are encrypted under the same key, whether it comes from the key file or from `FSA_TOKEN_KEY` (the key file wins); with no key at all they stay in memory.

`make uninstall` removes `~/.local/bin/fsa` and nothing else; the data folder and the key file stay.
The toolchain is pinned to Rust 1.99.1 (`rust-toolchain.toml`); `make run ARGS='serve --port 5003'`
builds and starts from source.

## Quickstart with a configuration file

```bash
cp config/local.yaml.template config/local.yaml
cargo run --release -p fsa -- keys --dir .keys     # a development keypair
make run                                           # builds, sources .env, serves :5002
```

In another terminal:

```bash
TOKEN=$(./target/release/fsa token you@example.com --key .keys/jwt.key)

curl http://127.0.0.1:5002/health

# list the tools
curl -s -X POST http://127.0.0.1:5002/mcp \
  -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -H "X-Forwarded-Authorization: Bearer $TOKEN" \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}'

# call one
curl -s -X POST http://127.0.0.1:5002/mcp \
  -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' \
  -H "X-Forwarded-Authorization: Bearer $TOKEN" \
  -d '{"jsonrpc":"2.0","id":2,"method":"tools/call",
       "params":{"name":"admin.list_projects","arguments":{}}}'
```

Interactive API docs: <http://127.0.0.1:5002/api/docs> (spec at `/api/swagger.json`).

## CLI

```
fsa serve [--config PATH] [--database-url URL]   run the server
fsa keys  [--dir DIR]          generate an RS256 keypair (default .keys)
fsa token <email> [--key PATH] [--ttl SECONDS]
fsa migrate --from A.yaml --to B.yaml   copy relational state between backends
fsa version
```

Config resolution, highest priority first: `--config`, else `$FSA_CONFIG`, else
`~/.config/fsa/config.yaml` (or the deprecated `~/.config/mcp-fs/config.yaml`) when it exists, else
`${FSA_CONFIG_DIR:-config}/${FSA_CONFIG_NAME:-local}.yaml`. The first two are used
as given; the last two are probed, and when neither exists the error lists every path
tried.

`--database-url URL` (or `$FSA_DATABASE_URL`, the flag wins) names the admin store: `postgres://...`,
`postgresql://...` or `sqlite:PATH`. It replaces `infra.admin` of the file and makes the file optional:
with only the URL and `FSA_TOKEN_KEY` the server reads the settings stored in that database (see
"Server settings in the database"). With neither a file nor a URL the start is refused as before.

### Switching backend with data in place

`migrate` is how you move an existing deployment onto PostgreSQL. It copies
every row the server owns, from the engines one config names to the engines the other
names.

```bash
fsa migrate --from config/sqlite.yaml --to config/postgres.yaml
```

**Run it with the server stopped**: it takes no locks against a live writer, so a
concurrent write would be missed. The copy is row for row rather than a replay through the
store API, so every `mtime` and `ctime` is preserved exactly.

Two things are deliberately not moved. **Blob bytes** stay put, because the blob store is
configured separately and a relational change does not affect it; every `sha256` is
instead checked against the destination blob store and reported when missing. **OAuth
tokens** are skipped, because they are session state encrypted with `FSA_TOKEN_KEY` and
copying ciphertext to a deployment with a different key would produce rows that never
decrypt. A device flow re establishes them.

## Configuration

`config/local.yaml` is your personal working copy and is **gitignored**. Two templates
are tracked, copy one:

```bash
cp config/local.yaml.template config/local.yaml   # SQLite + local blobs, zero services
cp config/minio.yaml.template config/local.yaml   # SQLite + MinIO/S3 blobs
```

Each of the four relational stores is configured independently under `infra`, so you can
move them one at a time:

```yaml
infra:
  meta:                          # the per volume file tree
    backend: postgres            # sqlite | postgres
    dsn: "${FSA_META_DSN}"     # secret, required for a server engine
    schema: mcpfs                # postgres only
    pool: { max_connections: 20, acquire_timeout_secs: 10 }
  admin: { backend: postgres, dsn: "${FSA_META_DSN}" }   # projects and ACL
  git:   { backend: postgres, dsn: "${FSA_META_DSN}" }   # git index
  oauth: { backend: sqlite }                               # OAuth tokens
```

Pointing several stores at one dsn is the expected setup: table names do not collide and
one connection pool is shared. Misconfiguration fails at boot, not on first use: a missing
dsn, a dsn set on a `sqlite` store, an unknown backend name, or a backend whose cargo
feature was not compiled in are each rejected with the offending key named.

`${VAR}` and `${VAR:-default}` are expanded from the environment before the YAML is
parsed, so **secrets never live in a committed file**. Put them in a gitignored `.env`
(template: `.env.example`), which `make run` sources:

| Variable | Purpose |
|---|---|
| `FSA_MINIO_SECRET_KEY` | S3/MinIO secret key |
| `FSA_GITHUB_CLIENT_SECRET` | GitHub App secret for the `git.auth` device flow |
| `FSA_TOKEN_KEY` | 32 byte base64 key; OAuth tokens are persisted encrypted (AES-256-GCM). A key file (`FSA_KEY_FILE`) gives the same effect and wins. No key means in-memory only |
| any name you pick | a store `dsn`, for example `${FSA_META_DSN}` |

**Renamed from `mcp-fs` (SPEC-0099).** The old variables `MCP_FS_CONFIG`, `MCP_FS_CONFIG_DIR`,
`MCP_FS_CONFIG_NAME` and `MCPFS_TOKEN_KEY`, and the directory `~/.config/mcp-fs/`, still work
until release 1.0.0 and print one deprecation line on standard error; see
`.agent_docs/config.md`, "Deprecated names", for the full table and what was not renamed.

A dsn normally carries a password, so it is treated as a secret: the type redacts itself in
both `Debug` and `Display`, and a test asserts it never reaches a log line, a boot banner
or an error message.

Full schema in [`.agent_docs/config.md`](.agent_docs/config.md).

## What lives where

| Data | Backend | Location under the SQLite default |
|---|---|---|
| File tree metadata | `infra.meta` | `state/volumes/{project}.db` |
| File bytes | local fs or S3 | `state/blobs/{bucket}/{sha[..2]}/{sha}` or bucket `mcpfs-{project}` |
| Projects and ACL | `infra.admin` | `state/admin.db` |
| Git objects and refs | blob store + `infra.git` | key `git:{sha}`, `state/git/{project}.db` |
| OAuth tokens (opt-in) | `infra.oauth`, encrypted | `state/oauth.db` |
| Git working directories | always on disk | `state/git-repos/{project}/` |

`state/` is the whole database under the default. Back it up, and note that in MinIO mode
the bytes live in the bucket while the metadata stays in `state/`: a project needs **both
halves**.

On PostgreSQL one database holds every volume, discriminated by a
`volume_id` column, since creating a database per project on the fly is not viable. Blob
bytes never move into the relational database, and `state/git-repos/` stays on disk
because libgit2 needs a real working directory.

## Document as a service

An upload can be converted on the way in. Set `trigger_documentation_service` on a
byte upload and the file is stored **and** converted by an external, stateless document
service. The converted text, pictures, tables and headings are kept as metadata of the
document: no `.md` file is written next to it. `fs.extract_text` answers from that text,
and search finds the document by its own path.
PowerPoint, Word, PDF, audio and video only. The feature is **off by default**:

```yaml
doc_service:
  enabled: true
  mode: cli                      # cli | api
  extensions: []                 # empty = the built-in eligible set
  max_input_bytes: 536870912     # 512 MiB
  cli:
    command: ["doc-convert", "--quiet", "-o", "{outdir}", "{document}"]
    timeout_secs: 900
  api:
    url: "https://converter.internal/convert"
    auth_header: Authorization   # header NAME, not necessarily a bearer
    auth_token: "Bearer ${FSA_DOC_SERVICE_TOKEN}"   # secret, sent verbatim
    file_field: file             # name of the multipart part carrying the document
    response_field: ""           # empty = the response body IS the markdown
    timeout_secs: 900
```

In `cli` mode the converter is an **argv list, never a shell string**, and every call runs
in a fresh temporary directory: the input is staged inside it under a sanitized name, the
child's working directory and `TMPDIR` point there, `{document}` expands to a relative
`./name.ext`, and the directory is removed on every exit path including a timeout, which
kills and reaps the child first. That contains a tool which writes beside its input; it is
not a hard OS sandbox, so wrap argv[0] in `sandbox-exec`, `bwrap` or `docker run` if you
need one. In `api` mode the request is `POST {url}`, `multipart/form-data`, one part named
`file`; `scripts/doc_service_fake.py` implements exactly that contract for local
development (`--bundle` answers the JSON bundle below).

The converter may return a **bundle** rather than bare Markdown. In `cli` mode an optional
`{outdir}` placeholder (the default command uses it) names a fresh empty directory inside
the sandbox: the server reads `{outdir}/document.md` as the Markdown, every regular file
below it (symlinks not followed, total capped by `max_input_bytes`), and
`{outdir}/artifacts.json` as the manifest; without `{outdir}` stdout is the Markdown, as
before. In `api` mode an `application/json` answer (with `response_field` empty) is
`{"markdown": "...", "files": {"figures/f1.png": "<base64>"}, "manifest": {...}}`. Pipe
tables of the Markdown are kept as table artifacts (`fs.list_tables`, `CSV quality:
approximate`); each line holding one `![alt](target)` whose target is a bundle file in
`png`, `jpeg`, `gif`, `webp`, `tiff` or `bmp` is kept as an image artifact, captioned and
paged by the manifest (`fs.list_images`, `fs.get_image`); every conversion result carries
an `artifacts_report`.

The manifest `{outdir}/artifacts.json` (or the bundle's `manifest`) is optional:
`{"pictures": {"figures/f1.png": {"caption": "...", "caption_failed": false, "page": 3}}}`;
a missing field means an empty caption, no failure marker, no page.

**Manifest version 2** (SPEC-0103). The manifest may carry `"version": 2` (no version or 1 is
the reading above; a newer number is read as 2 with a note; an invalid one ignores the whole
manifest). Version 2 adds, all optional and typed field by field (a wrong typed field is
dropped with a report line, the conversion still succeeds):

* `pictures.<file>.ocr_text` (at most 100 000 characters) and `ocr_failed`: the text read
  inside a picture, stored with the image and charged to the session write quota;
* `tables`: one entry per pipe table in reading order, `{"csv": "<bundle file>", "caption":
  "...", "page": 3}`; a `csv` file of the bundle (UTF-8, at most 5 000 000 characters) is the
  table's exact CSV, so `fs.list_tables` shows `CSV quality: exact` and `fs.get_table` in
  `csv` answers that file verbatim; without it the CSV stays derived (`approximate`);
* `headings`: `[{"level": 1, "title": "...", "page": 1}]`, at most 10 000, kept as the
  structure of the document; without the field the headings of the Markdown are derived.

A version 2 manifest adds one line after the `<N> images, <M> tables` header of the
`artifacts_report`: `metadata: <a> images with OCR text, <b> tables with exact CSV, <c>
headings`. No manifest or version 1: no metadata line, and the report is what it was. A new
conversion replaces the images, tables, OCR text, CSV and structure of the document as one
set; a failed one keeps the previous set; documents converted before keep their data and
nothing is converted at upgrade. The built in text extraction is unchanged (exact tables, no
metadata line). Tests: `cargo test -p fsa-core --lib -- e2e_0103_`.

The doc service surfaces, two tools and two routes:

| Surface | Purpose |
|---|---|
| `fs.write_bytes` | write raw bytes (base64), with the `trigger_documentation_service` flag |
| `fs.documentize` | convert a file already stored in the volume, the retry surface |
| `POST /api/fs/{mount_id}/write-bytes` | the JSON mirror of `fs.write_bytes` |
| `POST /api/fs/{mount_id}/documentize` | the JSON mirror of `fs.documentize` |

**Document artifacts.** Each conversion keeps the document's images and tables beside its
Markdown sibling, readable by six read only tools and their REST twins, one implementation,
byte identical payloads:

| Tool | Route | Returns |
|---|---|---|
| `fs.list_images` | `GET /api/fs/{mount_id}/images?path=&marker=` | `images[{id,caption,page,ocr_text}]`, `marker` (`ocr_text` null when the converter gave none) |
| `fs.get_image` | `GET .../image?path=&id=` | `id`, `format`, `caption`, `page`, `ocr_text`, `base64` |
| (REST only) | `GET .../image-file?path=&id=` | the picture file as a download |
| `fs.get_document_structure` | `GET .../structure?path=&marker=` | `headings[{level,title,page}]`, `marker` (empty list for a document converted before or by the built in reading) |
| `fs.list_tables` | `GET .../tables?path=&marker=` | `tables[{id,caption,rows,columns,csv_quality}]`, `marker` |
| `fs.get_table` | `GET .../table?path=&id=&format=` | `id`, `format` (`markdown` or `csv`), `content` |
| `fs.get_document_view` | `GET .../document-view?path=&captions=&table_mode=&view=` | `path`, `text` with image lines and tables (`markdown`, `csv-reference`, `both`); `view` is `standard` (default), `text` (converter text as is) or `full` (adds `[OCR image-n: text]` lines and `structure`) |

Lists page by 100; the continuation marker is valid for its project, list and document,
for any member. A document changed since its conversion has no artifacts until it is
converted again. Artifacts follow their document: a move or rename (a folder too), a trash
and a restore keep them, a copy gives the copy its own set, and none of these calls the
converter. A copy adds the artifacts' weight to the session write allowance and is refused
whole when it does not fit. A move onto, into or over an ancestor of itself is refused.
Tests: `cargo test -p fsa-core --lib -- e2e_0105_`. The set is charged to the session write quota together with the sibling,
before anything is written; artifacts are not files and never show in listings or exports.
A converter that writes no manifest yields images without page or caption and tables with an
approximate CSV; the real `doc-convert` emits PNG only and deduplicates identical figures.

The existing multipart `POST /api/fs/{mount_id}/upload` takes the same flag as a form field
(`"true"` or `"1"`), applied to every file of the form, and answers with a `documentation`
array holding one entry per file.

Two rules worth knowing, both deliberate. **Eligibility is checked before the first byte is
written**, so a flag set on a `.txt`, or on a mixed batch, fails with `ERR_NOT_SUPPORTED`
and nothing is stored. **A failed conversion never rolls the upload back**: the file stays,
the response carries `documentation.error`, and `fs.documentize` retries. Conversion is
synchronous and slow (tens of seconds for a small PDF, minutes for a video), so set your
client's read timeout accordingly.

## Comparing two files

`fs.diff_files` (and `GET /api/fs/diff?mount_id_a=&path_a=&mount_id_b=&path_b=`) compares two
text files, in one project or two, and returns a unified diff with 3 lines of context by default; the optional `context_lines`
(a whole number from 0 to 10000000, as a number or as digit text) chooses another number of
unchanged lines around each change (2026-10-20, SPEC-0046). Anything else is refused with
`ERR_INVALID_ARGUMENT: 'context_lines' must be a whole number from 0 to 10000000`. The
caller must be a member of both projects. Each file is capped at `safety.max_diff_file_bytes`
(5 MiB by default); a binary or non UTF-8 file is refused.

```bash
{"name": "fs.diff_files", "arguments": {"mount_id_a": "alpha", "path_a": "/a.txt", "mount_id_b": "beta", "path_b": "/b.txt"}}
# -> {"identical": false, "diff": "--- alpha:/a.txt\n+++ beta:/b.txt\n@@ -1 +1 @@\n-a\n+b\n"}
```

## Extracting archives in place

`fs.extract_archive` (and `POST /api/fs/{mount_id}/extract-archive`) unpacks an archive that
is already stored in the project, with no download and re upload through the client:

```bash
# MCP: extract /uploads/report.tar.gz into /uploads/report
{"name": "fs.extract_archive", "arguments": {"mount_id": "proj", "path": "/uploads/report.tar.gz"}}
# -> {"destination": "/uploads/report", "files_written": 2, "dirs_created": 1, "bytes_written": 10}
```

Formats, by extension: `.zip`, `.7z`, `.tar`, `.tar.gz`/`.tgz`, `.tar.bz2`/`.tb2`/`.tbz2`/`.tbz`,
`.tar.xz`/`.txz`, plus `.gz`, `.bz2` and `.xz`, plus `.rar` (RAR 4 and RAR 5,
opt in cargo feature `rar`: build with `--features rar` or `--all-features`; without it `.rar` is
refused as an unsupported extension). `.rar` is read by the `unrar` crate (MIT OR Apache-2.0), which
wraps RARLAB's UnRAR source; that source is free of charge to use for reading RAR archives but its
licence forbids using it to build a RAR compatible archiver or to re create the RAR compression
algorithm, which is why the feature is off by default. A truncated `.rar` (version 4 or 5, encrypted
file names included once the password is right) is refused as corrupt, `unexpected end of archive`, and nothing is
written. A wrong non empty password on a version 4 archive with encrypted file names is told as such
(`ERR_PASSWORD_REQUIRED`), judged on the first protected block; in rare cases (at most 9 in 300 generated
passwords) a wrong password reads as a cut archive instead. A bare gzip, bzip2 or xz file (not a
`.tar.gz`, `.tar.bz2` or `.tar.xz`) holds one file: it is decompressed next to the archive, or into
`destination`, under the archive name minus `.gz`, `.bz2` or `.xz`; passwords are refused, several gzip
members, bzip2 streams or xz streams are decoded as one stream, bytes after a bzip2 stream are
refused as corrupt (an xz file accepts zero padding of a multiple of 4 bytes between and after its
streams), every xz file, bare or inside a `.tar.xz`/`.txz`, is decoded by liblzma (C code, not pure Rust), and decompression stops at the project's remaining storage or the session write allowance.
A compressed tar (`.tar.gz`/`.tgz`, `.tar.bz2`/`.tb2`/`.tbz2`/`.tbz`, `.tar.xz`/`.txz`) is bounded the same way: decoding stops at the lower of the project's remaining storage (plus the bytes already stored under the destination) and the session write allowance, plus 1 MiB of tar bookkeeping, so a small archive that expands enormously is refused instead of filling memory. A plain `.tar` is read as is, without that bound.
Otherwise `destination` defaults to the archive path minus
its suffix; `overwrite` defaults to `false`. **One destination rule for every format**
(`resolve_destination`): the `destination` is read from the project root, typed relative or absolute,
and `.` segments and repeated slashes are collapsed, so `out`, `/out`, `./out//` and `a/../out` all
mean `/out`. A `..` that climbs above the root is refused with `ERR_PATH_OUT_OF_BOUNDS` and
`path escapes the volume root: <destination as typed>` for zip, 7z, RAR, tar and bare files alike
(it is never clamped to the root), including a climb that would land back inside the project
(`a/../../x`). A name that merely starts with two dots, such as `..out`, is an ordinary folder name.
This is checked before the archive is read, so a refused call writes and charges nothing. The other
tools that take a path still clamp such a climb to the root (BL-0135). **Passwords are a plain retry**: an encrypted zip
or 7z answered without (or with a wrong) `password` fails with `ERR_PASSWORD_REQUIRED` (HTTP
428) and the caller sends the same call again with `password`; nothing is stored between
calls and the password is never logged. **All or nothing**: the whole archive is checked
before the first write, so a symlink or device entry, an entry escaping the
destination (zip slip), a collision without `overwrite`, or a declared size above a limit
rejects the call with nothing written. **Limits are checked on declared sizes before decoding**
(`.zip`, `.7z` and `.rar`): the headers are listed first, the declared total is checked against the
session write allowance and the declared net growth (the declared sizes minus the files already
stored at the target paths) against the project's remaining storage, and only then is any entry
decoded, so a small archive that expands enormously is refused with zero bytes decoded. Sums use
checked arithmetic and a declared size of 2^63 or more is refused at the limit. An entry that
holds more than it declares stops at its declared size plus at most 64 KiB and the call is refused
(`ERR_INVALID_ARGUMENT`). A zip whose entry headers disagree with its central directory
(name, sizes, checksum, compression, encryption, modification time), that holds two entries of
the same name, or whose entries share bytes is refused the same way (`ERR_INVALID_ARGUMENT`,
`archive is corrupt or not a valid zip file: header inconsistency detected: ...`), after the
password answer for an encrypted one.

## Office text extraction limits

`fs.extract_text` (and `POST /api/fs/{mount_id}/extract-text`) on a Word, Excel or PowerPoint
document (`.docx`, `.xlsx`, `.xlsm`, `.pptx`, `.pptm`, `.potx`, `.ppsx`, any letter case) is
bounded by three limits, none configurable:

* one part: at most 104857600 bytes once decoded, checked on the size the part declares before
  anything is decoded;
* one call: the parts read declare at most 268435456 bytes together (a part read twice counts
  twice);
* the extracted content (Markdown and table cells) is at most 268435456 bytes.

A refusal is `ERR_INVALID_ARGUMENT` (HTTP 400) with one of four messages, each starting
`could not extract <path>: `: `document part '<part>' is <n> bytes once decoded, over the limit of
104857600 bytes`, `the document parts read total more than 268435456 bytes once decoded`, `the
extracted content exceeds 268435456 bytes`, and `document part '<part>' decodes to more bytes than
declared <n>`. The last one is new: a part holding more than it declares was read as absent
(a sheet or slide silently dropped); it is refused now. Parts that are never read (images,
embedded files, nested archives) do not count, and an up to date cached companion is answered
without reading the document. A refusal writes no companion, artifact, charge or audit line, and
logs one INFO line; both the assistant tool and the REST door log it. Both doors give the same
code and message. A damaged part that does not exceed its size is still read as absent (BL-0144).

Known gaps, not fixed by this limit: a damaged part is read as absent (BL-0144),
transient copies are not counted (BL-0145).

## PDF text extraction limits

(2026-11-11, SPEC-0089.) `fs.extract_text` (and `POST /api/fs/{mount_id}/extract-text`) on a PDF
measures every stream before the reader decodes it, so a file of a few kilobytes cannot inflate to
gigabytes in memory. Design in one paragraph: the file is scanned and each stream is measured
(Flate, LZW and ASCII85 chains included; a stream with more than 8 filters is left stored, not
decoded); a stream that would pass its limit is defused (its filter is renamed so the reader sees
raw bytes) and the call is refused; an encrypted file has its `/Encrypt` entry renamed for the
measure and is then decrypted by lopdf; cross reference streams are measured before the load; the
text of each page is written into a sink that stops at its limit. The limits, none configurable:

* 1 000 000 objects in the file;
* 104 857 600 bytes for one decoded stream;
* 268 435 456 bytes for the compressed object streams together, at load;
* 268 435 456 bytes of decoded streams per page;
* 268 435 456 bytes of extracted text.

A refusal is `ERR_INVALID_ARGUMENT` (HTTP 400), message starting `could not extract <path>: `, one of:
`the PDF holds more than 1000000 objects`, `a PDF stream decodes to more than 104857600 bytes`,
`the PDF object streams decode to more than 268435456 bytes together`, `page <n> decodes more than
268435456 bytes of PDF streams`, `the extracted content exceeds 268435456 bytes`, and, new,
`pdf: the cross reference stream could not be measured` (also `pdf: the encryption dictionary could
not be isolated`). A refusal leaves no trace: no companion, artifact, charge or audit line. Both
doors give the same code and message. PDFs within the limits are answered as before.

(2026-11-11, SPEC-0092.) Three nestings are refused too, each as `ERR_INVALID_ARGUMENT` before the
reader runs, so a file of a few kilobytes can no longer end the server with a stack overflow: forms
drawn more than 64 deep, a self drawing form or two forms drawing each other included
(`could not extract <path>: page <N> draws PDF forms nested more than 64 deep`); a page tree climb past
256 page groups for `Resources` or `MediaBox` (`could not extract <path>: page <N> inherits from more than
256 levels of the PDF page tree`); a character map or composite font code map nested more than 64 levels
(`could not extract <path>: a PDF character map is nested more than 64 deep`). A refusal leaves no
companion, artifact, charge or audit line. The REST door answers the same code and message. The code
search (`fs.find_definition`, `fs.find_references`, `GET` routes alike) scans with explicit stacks and
answers a source of any nesting; it is never refused for depth.

Known gaps: the page list is quadratic (BL-0149), a growing bundle file is read while it grows
(BL-0150), parsed structures can be larger than their bytes (BL-0151), the converter's own
children survive the kill (BL-0152), no total across cross reference streams (BL-0153).

## Remote answers of the optional web families are bounded

(2026-11-12, SPEC-0093.) The `web` and `context7` families are off by default (`web.enabled`,
`context7.enabled`); while off, their tools are not offered and no remote request is made. When on,
every remote answer they hand back is read under a bound: `web.fetch` (page and saved page),
`web.download`, `web.search`, `web.news`, `web.suggestions`, `context7.resolve_library_id` and
`context7.get_library_docs`. An answer past 16 777 216 bytes is refused as `ERR_INVALID_ARGUMENT`
`response from host '<host>' exceeds the 16 MiB limit`: a declared length past the limit is refused before
any body byte is read, and a chunked answer is abandoned (connection closed) at the limit. No
decompression is done by the server, so a compressed answer is counted as received. At most the limit
plus 1 048 576 bytes are held during one call (reqwest delivers pieces up to 507 904 bytes). A download or a
saved page into a project stops at the lower of the project side (remaining storage, the file replaced
counted out) and the session write allowance, computed before the request, a tie going to the project;
the refusal is today's storage message (`session write quota of 52428800 bytes exceeded`, or the project
message with net growth). Order of refusals: argument checks, membership and path, then the request
(transport failure, time limit, size), then the write checks on the whole answer (read before write,
project, session). A refused call writes nothing, charges nothing and leaves no audit line, only the one
log line of any refused call. Accepted limits: redirects and timeouts are as before, and which addresses
a member may make the server fetch (CWE-918) is out of scope; the other remote readers (git clone and the
rest of the class sweep of the spec) are not bounded here. Security note 2026-11-12: CWE-400 and CWE-770,
an unbounded body read into memory, closed for these seven tools.

## Web access lists

`web.black_list_url` and `web.white_list_url` (in the `web` section, both empty by default) limit
which sites `web.fetch` and `web.download` may reach. An entry is a host name, a `*.host` name, an
IP address or an address range; a bad entry stops the server at boot. A site is refused when it
matches the black list, by name or by any address its name resolves to; with a white list set, only
a site whose name matches, or whose every resolved address matches, is served. The refusal is
`ERR_FORBIDDEN: host '<site>' is not allowed by the web access lists`, decided before any storage is
charged. The name is looked up once and the connection goes to the checked address; every redirect
is judged like a first request before it is followed. Both lists empty changes nothing. Behind a
proxy set in the environment, the proxy opens the connection. Details: `.agent_docs/config.md`.

## Document extraction does not hold up other requests

(2026-11-12, SPEC-0091.) The six built in readers of `fs.extract_text` (and `POST
/api/fs/{mount_id}/extract-text`: Word, PowerPoint, Excel, PDF, HTML, CSV) decode on blocking threads,
never on the threads that answer requests. Before this, a PDF at the stream limit made a trivial request
wait 5.5 s on a server with one worker thread; now another request that decodes no document is delayed by
at most 250 ms while documents decode. At most as many documents decode at once as the runtime has worker
threads (a fair ceiling); an extraction over the ceiling waits for a place and the waiting ones start in
arrival order. A request refused before decoding (not a member, a missing path) and a cached companion
never wait for a place. The text, preview, character count, truncation, notes, companion, artifacts, audit
line, charge and every refusal code and message are those of the inline readers, through the assistant
tool and the REST door alike. A reader that stops answers `ERR_INTERNAL_ERROR` (HTTP 500) with `could not
extract <path>: the document reader stopped unexpectedly`, leaves no companion, artifact, audit line or
charge, and frees its place. A client that gives up (tool call cancelled, connection closed) leaves nothing
either; its place comes back when its decoding ends, because the decoding itself is not interrupted, and
asking again decodes afresh. Accepted limits: `Extractor::extract_text` builds its own places and only
tests call it; the code search scan and the Markdown to Word rendering still run on the request thread.

## Document converter output limit

(2026-11-11, SPEC-0089.) `doc_service.max_input_bytes` also caps what the converter sends back:
the text on standard output (cli), the response body (api, text and JSON bundle) and the files of a
bundle. The answer is read in chunks; the call stops reading as soon as the cap is passed, the child
is killed and reaped before its working folder is removed, and the call is refused with
`ERR_INTERNAL_ERROR` and `document service output is over the doc_service.max_input_bytes limit of
<cap>`. The same message is the `documentation.error` of an upload with the conversion flag (the
source file is kept, no companion) and the answer of `POST /api/fs/{mount_id}/documentize`
(HTTP 500). Diagnostic output (stderr) keeps only its last 8 192 bytes; in bundle mode standard
output is discarded. An answer within the cap is unchanged, as are the failure messages.

## Search entries are rebuilt after the file settles

With search on, a write, edit, patch or upload no longer indexes its file at once: one
rebuild is scheduled and runs once the file has stayed unchanged for
`search.settle_delay_seconds` (default 30, whole seconds, `0` keeps the old immediate
timing). Each further save pushes the rebuild back, so a burst of saves costs one rebuild.
Until it ends the previous entries are served; a rebuild whose file changed meanwhile is
discarded, and a failed one keeps the old entries. Waiting rebuilds survive a restart.

```yaml
search:
  enabled: true
  settle_delay_seconds: 30
```

Git operations and archive extraction follow the same rule (SPEC-0112): every file that
`git.remote_pull`, `git.remote_clone`, `git.merge`, `git.merge_resolve`, `git.branch_switch`,
`git.branch_create`, `git.branch_reset`, `git.reset`, `git.rebase`, `git.cherry_pick`, `git.revert`,
`git.stash_save`, `git.stash_apply`, `git.stash_pop` or `git.checkout_file` really writes is scheduled
like a saved file, and a file one of them deletes leaves the index (a rename is a delete plus a create).
`fs.extract_archive` (every format, the single file ones too) schedules each file it wrote, also when it
fails halfway. A conflict, a quota refusal, a project whose index mode is `none` or a server with search
off schedule nothing; audit lines and answers are unchanged.

Two MCP tools follow the work: `fs.list_derived_jobs` lists each file's waiting, running and
last finished job (state, cause `change` or `manual`, seconds left, failure reason), and
`fs.recalculate` rebuilds one thing of one file now: kind `search_index` the search entries
(replacing the waiting rebuild), kind `chunks` one chunk set, with the optional `set_id` (empty
is the default set), kind `conversion` the converted version of a source document. Details:
`.agent_docs/search.md`, "Rebuild scheduler" (SPEC-0100).

#### A converted document follows its source (SPEC-0113)

`fs.documentize` and an upload with the conversion flag keep the converted text, its images, its
tables and its headings as metadata of the document (SPEC-0130: no `/a.md` is written; `fs.grep` and
`fs.read` do not see the text, `fs.extract_text`, `search.*` and the File metadata screen do). When the
source is written again, a `conversion` job is queued like any rebuild and runs after the settle delay:
the document is converted again by the project converter and the metadata is replaced. A source written
again with the very bytes it was converted from never calls the converter. The conversion weighs the
session write budget once and never the project quota (a failing converter fails the job and keeps
the former metadata until replaced; a source that changes while the conversion runs discards its result).
`fs.documentize` or an upload with the flag during the delay cancels the waiting job; a moved or trashed
source gets no new rebuild. Ask it by hand with `fs.recalculate` kind `conversion` (it always converts).
At start the server settles the `.md` files of the previous version once: an untouched one is deleted,
one edited by hand is kept as an ordinary file, one whose stored text is gone is kept and logged. It needs search enabled (the scheduler), not
an active index mode. Details: `.agent_docs/search.md`, "Converted documents follow their source".

### Chunk sets (SPEC-0101)

A file of an indexing project keeps its text cut into **chunk sets**, stored as file metadata:
the default set (strategy `structural`, server defaults from `search.chunking.*`) is made and
refreshed by every rebuild, and search entries are built from its chunks. Up to 5 sets per file
(the default plus extras made by hand with `fs.create_chunk_set`, strategy `fixed` or
`structural`) follow the file through moves and deletes. Five MCP tools read and manage them:
`fs.list_chunk_sets` (state `current` or `out_of_date`), `fs.list_chunks`, `fs.get_chunk`,
`fs.create_chunk_set`, `fs.delete_chunk_set`. `fs.recalculate` with kind `chunks` cuts one set
again at once from the current text, ignoring the settle delay; it works with search disabled
and in a project that does not index (the default set then refreshes the search entries only
when search is on and the project indexes). A text file is cut from its bytes, a converted
document from its document view. Run the acceptance tests with
`cargo test -p fsa-core --lib -- e2e_0101_`. Details: `.agent_docs/search.md`.

## Model registry and platform settings

Platform administrators keep the model providers and their models in the admin database (SPEC-0102):
a provider has a name, an endpoint, an authentication scheme (`none` or `bearer`) and, for `bearer`, a
secret stored encrypted under `FSA_TOKEN_KEY` and never returned (answers carry `has_secret` only). A model
has a provider, a kind (`text_embedding`, `image_embedding`, `reranker`, `chat`), a dimension for
the embedding kinds and an optional input token limit. The server defaults, one text embedding model and
one reranker, replace the `search.embedding` and `search.reranking` YAML blocks while set (clearing a
default returns to the YAML); a text embedding default is used at its own measured dimension (no platform width to declare); projects indexed before must recalculate.
Every change is recorded (who, what, when, which fields, never a value).

Three doors, one implementation (`settings::Registry`), all platform admin only, reading included:
the 12 `admin.*` tools (`admin.create_provider` to `admin.list_setting_changes`), the REST routes under
`/api/admin/{providers,models,defaults,setting-changes}`, and the browser screen `/app/models` (always
mounted, same identity sources and one time form token as `/app/tokens`: the token is required only
when the `mcpfs_token` cookie authenticated the request). The screen shows providers (`Secret stored` or
`No secret`), the models under them, the defaults (text, image, reranker) in three tabs (Defaults, Providers, Models; a provider is added first, then its models by type); the change record is the Change logs screen after Settings, with a form for every
operation; secret inputs are password fields, never prefilled, and an empty secret on an edit keeps the
stored one. Tests: `cargo test -p fsa-core --lib -- e2e_0102_`.

## Document converters set up by an administrator

(SPEC-0106.) A platform administrator defines document converters at run time, with no restart and no
edit of the configuration file. A converter has a unique name (compared without regard to case), a form
and the fields of that form. The `program` form is an argument list with one `{document}` placeholder and
at most one `{outdir}` placeholder, run as the file converter runs (no shell). The `http` form is a
URL, a header name, an optional secret, a file field and a response field. Both take a timeout, an answer
cap (`max_input_bytes`) and a list of extensions. The secret is write only: it is encrypted under
`FSA_TOKEN_KEY`, never returned (the answers carry `has_secret`), never logged and redacted from failure
texts. An `http` converter never follows a redirect, so a token header cannot leave for another host.

One converter may be the **platform default**, and each project may have its **own converter**. For every
conversion (`fs.write_bytes` with the flag, an upload, `fs.documentize`) the platform resolves, in this
order: the converter of the project, the platform default, the `doc_service` converter of the
configuration file. With an empty registry the platform behaves exactly as before, and the file converter
is still checked when the platform starts. A change applies to the next conversion; a conversion already
running keeps the converter it began with. A converter that is the default or that a project uses cannot
be deleted until it is cleared. Every change is recorded (field names only, never a value).

Three doors, all platform administrator only: the ten `admin.*` tools (`admin.create_converter`,
`update_converter`, `list_converters`, `delete_converter`, `set_default_converter`,
`get_default_converter`, `clear_default_converter`, `set_project_converter`, `get_project_converter`,
`clear_project_converter`), the REST routes under `/api/admin/{converters,converter-default,projects/{id}/converter}`
and the browser screen `/app/converters`. Tests: `cargo test -p fsa-core --lib -- e2e_0106_`.

## The doco converter and asynchronous conversion

(SPEC-0127.) A third converter form, `doco`, talks to the doco job service (`POST /jobs`, `GET /jobs`,
`GET /jobs/{id}`, `GET /jobs/{id}/result`). Create it like the other forms (`admin.create_converter`,
`/api/admin/converters`, the **Doco service** tab of `/app/converters`) with a `url` ending in `/api/v1`, an
optional `auth_header` and `secret` (the token, stored encrypted, never returned), a `mode`, a
`poll_interval_seconds` (default 5), a `max_poll_errors` (default 20) and the usual `timeout_seconds` and
`max_input_bytes`.

* **`async` (default).** `fs.documentize`, the flag of `fs.write_bytes` and the upload, `fs.recalculate`
  kind `conversion` and the rebuild after a source change hand the document to doco and answer
  `{"status": "converting", "job_id": "cj-...", "service_job_id": "..."}` at once. A background poller (one
  per server, awake only while a job is pending) reads doco with one list walk per cycle and writes the
  companion through the same engine as every other conversion, so the origin, the images, the tables and the
  search entries follow. A changed or deleted source supersedes the job; a companion that was not made by a
  conversion is never overwritten (the job fails with that reason). doco's `/result` is called once per job; a
  companion write that fails is retried from the result kept in the tracker row.
* **`sync`.** The call waits (a `wait` of up to 60 seconds, then polling until `timeout_seconds`) and answers
  the converted file as the other forms do.
* **Where a job stands.** `GET /api/fs/{mount_id}/conversion-status[?path=...]` (members only) answers
  `{"files": [{"path", "status": "converting|done|failed", "job_id", "service_state", "error", "updated_at"}]}`.
  The explorer and the file metadata screen show it and refresh it every 3 seconds only while a file is
  converting and the tab is visible (`conversion.js`).
* **Tracker.** The admin table `conversion_job` (SQLite and PostgreSQL) survives a restart; rows that ended
  are dropped after 30 days.

Tests: `cargo test -p fsa-core --lib -- e2e_0127_` (a stand-in doco service in `docs/doco_testkit.rs`; the
PostgreSQL ones need `MCPFS_TEST_PG_DSN`). Live tests against a real doco:
`FSA_TEST_DOCO_URL=http://127.0.0.1:5003/api/v1 cargo test -p fsa-core --lib -- e2e_0127_16`.

## Indexing profile of a project

(SPEC-0107.) Each project has an indexing profile: the default chunk strategy with its settings, the text
embedding model and the image embedding model, each model chosen from the model registry. The owner of the
project or a platform administrator changes it with `admin.set_indexing_profile` (only the fields given;
an empty text clears a field); a member or an administrator reads it with `admin.get_indexing_profile`.
The strategy and settings follow `fs.create_chunk_set`. The text model must be of kind `text_embedding` and
the image model of kind `image_embedding`. Changing a model marks the vectors of the project out of date
(`vectors_out_of_date`, `vectors_out_of_date_since`), because a vector from one model cannot be compared
with one from another; changing only the chunk fields does not. A project with no text model reads the
server default text model (`source: server_default`), else the `search.embedding` model
(`source: configuration`); the image model has no fallback. A model a profile names cannot be deleted
(`model '<name>' is used by <n> project(s)`). The profile is shown, read only, on `/app/models`, is kept
by `fsa migrate`, and every change is recorded (field names only). The text and image models are read
by the vector engines (next section); search and the default chunk set will use the chunk fields in the
following parts.
Tests: `cargo test -p fsa-core --lib -- e2e_0107_`.

## Vectors at the project dimension and their recalculation

(SPEC-0108.) The vectors of a project are computed with the models of its profile and stored at the width
(dimension) of those models, in PostgreSQL (pgvector, one table per kind and dimension, created on first use;
the table `search_chunks` keeps the width of `search.embedding.dimensions`) and in SQLite (sqlite-vec, one
table per width in the project's in memory store). Two projects with different models and widths work side by
side. A project with no text model embeds with the server default model, else `search.embedding`. An embedding
that has the wrong length, is a zero vector or holds a value that is not finite is refused and nothing is stored
for the file. Image vectors are computed with the image model of the profile for the pictures kept from a
converted document, the picture sent as a `data:` URI in the `input` of the same OpenAI compatible `/embeddings`
call; they are built by a file rebuild and by a recalculation.

* `fs.get_vectors(mount_id, path, kind?, after?, limit?)` (member): the vectors of a file with the text each
  was computed from, `kind` `text` (default) or `image`, 20 per page (1 to 100), `next_after` when more follow.
* `admin.recalculate_start(project_id, path?)` (owner or administrator): a `vectors` job over every file of the
  project, or over one file; one runs per project (the same scope again answers the running job with
  `already_running`, another scope is refused). `admin.recalculate_status(project_id)` (member or
  administrator) reads the running job, else the last finished one, with `progress {done, total}` in files and
  `vectors_out_of_date`. `admin.recalculate_cancel(project_id)` stops it after its current file.
* The marker `vectors_out_of_date` is set by a change of the text or image model of a profile and by
  `admin.update_model` changing the dimension or the name of a model a profile names (only those projects). It
  is cleared only when a recalculation of the whole project ends `done` and no model changed meanwhile; a
  document recalculation, a failed or cancelled job leaves it. A recalculation never wipes first: a cancel
  leaves old and new vectors, never none. A file edited while the job reads it is indexed from its new
  content. After a restart the interrupted job ends `failed` (`interrupted by a server restart`) and starts again.
* The index mode must be `rag` or `both`; with `bm25` or `none` the three admin tools and `fs.get_vectors`
  answer `ERR_NOT_SUPPORTED`.

Tests: `cargo test -p fsa-core --lib --features rag -- e2e_0108_` (the `rag` feature compiles the vector
engines and their tests); the PostgreSQL ones need `MCPFS_TEST_PG_DSN` on a pgvector server (`.agent_docs/testing.md`).

## Search by chunk and by image

(SPEC-0109.) Two read tools, MCP only, available when search is on and the project index mode is `rag` or
`both`, for the members of the project (administrators included only when members). Both take `inputs`, 1 to 10
objects each holding exactly one of `text` (1 to 8000 characters) or `image` (the absolute path of a png, jpg,
jpeg, gif, webp or bmp file of the project, at most 10 MiB). Inputs are labeled `S1, S2` (texts) and `I1, I2`
(images) in order, `top_k` (1 to 50, default 10) is the number of lines per input.

* `search.chunks(mount_id, inputs, top_k?, context_before?, context_after?)`: an image is sent to the converter
  of the project and its Markdown (caption and OCR) is used as text, shown as `query_text`. Per input a dense
  list and a keyword list of 50 candidates each are fused by `1/(60 + rank)`; ties go to the best rank, then to
  the path and the chunk number; one line per chunk. A line is `document`, `chunk`, `text`, `heading_path` and
  `similarity` (1 minus cosine distance, 0 to 1, `null` when the chunk has no vector at the current width).
  `context_before` and `context_after` (0 to 5) add the neighbour chunks as `context` objects marked
  `role: "context"`, each with its own similarity and never repeating a line.
* `search.images(mount_id, inputs, top_k?)`: the stored images (SPEC-0108) closest to a picture or a text,
  embedded with the image model of the profile; a line is `document`, `image`, `text` (caption and OCR) and
  `similarity`. A project with no image model gets `ERR_NOT_SUPPORTED`.
* `search.query` is unchanged.

Tests: `cargo test -p fsa-core --lib --features rag -- e2e_0109_` (the PostgreSQL ones need `MCPFS_TEST_PG_DSN`
on a pgvector server). Details: `.agent_docs/search.md`, "Search by chunk and by image".

## Search documents

(SPEC-0110.) `search.documents(mount_id, inputs, top_k?, floor?, boost?, weights?)` takes the same inputs as `search.chunks`
and answers whole documents, best first (`top_k` 1 to 50, default 10), for one question that may be spread over
several passages, texts and pictures. Per input a document scores `S = m + boost * (1 - m) * (1 - product(1 - s))`:
`m` is its best chunk similarity, `s` the similarities of its other chunks at or above `floor` (default 0.5, a chunk
exactly at the floor counts), `boost` (default 0.5, 0 to 1) how much of the gap to 1 they may fill. The document
score is the weighted mean of its per input scores (`weights`, one per input, default equal); an input a document does not
match scores 0. Each answered document shows, per input, `score`, `counted` (chunks used) and `best`, the best chunk
as proof. With `boost` 0 a single input ranks by best passage. A document is judged on the 100 best chunks per input
(the pool of `search.chunks`). If the keyword list fails, `search.chunks` and `search.documents` answer from the vector
list, say `mode_used: rag` and add a `warning`. Tests: `cargo test -p fsa-core --lib --features rag -- e2e_0110_ reconcile`.

## Browser screens and the design system

The seven browser screens (`/app/tokens`, `/app/trash`, `/app/deleted-projects`, `/app/file-metadata`, `/app/models`,
`/app/converters`, `/app/settings`) share one page shell drawn with the design system of
`~/projects/perso/app-design/`: a sidebar that lists only the screens the person can open (tokens when git is on, file
metadata for a member of a project, models, converters and settings for a platform administrator), a top bar with the
person, light and dark themes chosen with the floating bar and kept by the browser, and design components (cards,
tables, buttons, alerts, empty states). A delete or remove asks for a confirmation in a modal; the form it posts is the
same one, with the same one time token. The design files are copied into `crates/core/web/assets/` by
`scripts/sync-design.sh`, embedded in the binary with `rust-embed` and served without authentication at
`/app/assets/...` (nothing is fetched from a CDN, nothing is built at install). To take a new version of the design:
run `scripts/sync-design.sh`, then `cargo test -p fsa-core --lib -- e2e_0118_`, which fails while an embedded copy
differs from `MANIFEST.sha256` or from the design folder. Routes, cookie, one time token, authorization and the tools the
screens call are unchanged. Details in `.agent_docs/screens.md`.

Every button and icon of the screens explains itself in the same white bubble after one second of hover or focus (`data-tip`); the browser's own black tooltip never shows. On a touch screen a tap on an `(i)` icon opens the bubble at once and a second tap closes it.

### Phone and tablet (SPEC-0134)

Every screen works from 360 px wide: no horizontal page scroll, tables and tab bars scroll inside their own box, card headers wrap, modals fill the screen with stacked footer buttons, inputs are 16 px (no iOS zoom) and icon buttons get a 40 px hit area. The rules live in `crates/core/web/assets/css/fsa.css` (breakpoints 900 px and 600 px); the design files are untouched and desktop above 900 px is unchanged. In the project explorer a phone shows one "more" button per row that opens a bottom sheet with every row action as text (Download, Preview, File metadata, Recalculate search entries, Convert again, Rename, Move, Copy, Delete); it closes on Escape, on a tap outside and after an action. The bulk bar sticks to the bottom of the screen.

Check it (opt in, needs Google Chrome, not part of `make check`):

```
make test-mobile    # throwaway server, every screen at 360, 390 and 768 px, exit 1 on any overflow
```

Without Chrome it prints `skipped: Chrome not found` and exits 0. Contract tests: `cargo test -p fsa-core --lib -- e2e_0134_`.

## The file metadata screen

`/app/file-metadata` is a browser page (always mounted, session cookie, as `/app/tokens`) where a member follows
the metadata of one file. Open `/app/file-metadata?mount_id=<project>&path=/<file>`; without `mount_id` the page
lists your projects. It shows the conversion text (the first 20000 characters), the images with their id, page,
caption and OCR text, the tables, the headings, every chunk set (strategy, settings, default, counts, state,
build time), the chunks of the set shown 100 rows at a time, one chunk in full with `Previous` and `Next`
(`&set_id=<id>&chunk=<n>`), and the jobs of the file. A file with no conversion shows `No conversion yet` for
each part, a file with no set `No chunk set`. Two buttons recalculate the file (`search_index`, or the chunk
set shown), call the same function as `fs.recalculate` and answer the job with its state; a file already
being rebuilt answers the job that waits, never a second one. A person who is not a member gets 403, an
unknown file 404 (`file not found`), no identity 401. A post made with the cookie needs the one time token the
page carries (403 otherwise). Every stored value is escaped and the page has no script. Tests:
`cargo test -p fsa-core --lib -- e2e_0111_`.

## Server settings in the database

Thirteen sections of the configuration (`safety`, `api`, `extract`, `doc`, `sqlite`, `db`, `doc_service`,
`search`, `git`, `web`, `context7`, `server`, `auth`) are settings a platform administrator reads and changes without editing a file: the tools
`admin.list_settings`, `admin.get_setting` and `admin.set_setting`, `GET /api/admin/settings`,
`GET|PUT /api/admin/settings/{section}` (body `{"value": {...}}`) and the `/app/settings` page. A change
merges the keys given over the section, is checked by the same rules as the YAML (same messages, an unknown
key or a wrong type is refused naming the section) and is applied **at the next start**: every answer says
`restart_required`. The only secret of these sections, `doc_service.api.auth_token`, is stored encrypted under
`FSA_TOKEN_KEY` and never returned: `get` shows `has_value` and the last 4 characters (none under 8
characters); an empty text clears it. The change record (`admin.list_setting_changes`, `target_kind` `setting`)
holds the key names, never a value.

The YAML stays as an optional seed and fallback. At start a section with a stored row takes the stored value
(the database wins); a section with no row takes the YAML or the default. When the configuration was read from a
YAML file, each section with no row is imported once; **a later edit of the YAML does not override the database**
(the start logs a warning when they differ). A stored secret needs the key it was stored with: a missing or other
`FSA_TOKEN_KEY` stops the start naming the section. The command line flags `--sqlite`, `--db`, `--doc`, `--git`, `--web`, `--context7` still force
their switch on (and are never stored). Since SPEC-0117 every section is a setting except the admin store (`--database-url`
or `FSA_DATABASE_URL`) and `FSA_TOKEN_KEY`: a start with those two alone reads the rest from the database. `fsa purge` and `fsa
migrate` read the file only. Tests: `cargo test -p fsa-core --lib -- e2e_0114_`.

The `git`, `web` and `context7` sections (SPEC-0115) follow the same rules. `git.hosts` is the list of trusted git
hosts, an object of host to provider (`github`, `gitlab`, `generic`, `anonymous`); a change that gives `hosts`
**replaces** the whole list (so a host can be removed), keeps each key as typed (`GitHub.com` and `github.com` are two
hosts, a remote URL is matched in lower case) and reads back in byte order. A list of `[host, provider]` pairs is
accepted too, which is how a repeated host is still refused (`git.hosts contains duplicate host 'x'`; a JSON object
cannot hold a repeated key). The two web access lists are checked when they are set, with the messages of the start.
These sections hold no secret value: provider client secrets are the names of environment variables, and host
credentials stay in the encrypted token store, which a change of the host list never touches. A stored `git`
section publishes its host list at the start, so a server started from a database URL alone resolves the stored
hosts. `max_pack_size_mb` and every other key apply at the next start. Tests:
`cargo test -p fsa-core --lib -- e2e_0115_` (PostgreSQL ones need `MCPFS_TEST_PG_DSN`).

### Server and auth (SPEC-0116)

`server` (listen `host`, `port`, `mcp_path`, `public_base_url`) and `auth` (`jwt.public_keys`, `jwt.public_key_path`,
`jwt.header`, `jwt.algorithms`, `jwt.issuer`, `jwt.audience`, `jwt.username_claim`, `admins`) follow the same tools,
routes and page. The server listens where the stored `server` section says and prints its banner after the stored settings
are applied (`Serving fsa <version> on <host>:<port> (config=<file or none, settings from the database>)`); a change of the
address needs a restart, the running server keeps its address. A token is verified with **every** public key of the list
and with the key file, so two keys are accepted while a key is rotated (give both, restart, then give the new one alone,
restart). Keys are public data given as PEM text (SPKI `PUBLIC KEY` or `RSA PUBLIC KEY`, RSA 2048 to 8192 bits, at most 8):
a private key, a certificate, an elliptic curve key or a key of another size is refused **before it is saved** and is never
echoed; a change that would leave no key, no administrator or no identity claim is refused, because it would lock every
caller out. The server refuses to serve when it holds no key at all (`no auth key is configured: ...`); a first start from a
YAML file (`fsa serve --config config.yaml --database-url sqlite:state/admin.db`) imports the keys, after that
`fsa serve --database-url ... ` and `FSA_TOKEN_KEY` are enough. The 30 second clock skew, the order of the token header and
the `Authorization` header and every message of the token check are unchanged. `server.public_base_url` is not changeable
through the tools (it prefixes export links that carry a credential); the MCP path must be one the router can mount.

The variables that name a secret (`git.github_client_secret_env`, `git.gitlab_client_secret_env`,
`search.embedding.api_key_env`) accept, through the tools, the default name of the key or
`FSA_SECRET_<GITHUB|GITLAB|EMBEDDING>_` followed by capital letters, digits and underscores; the twelve variables
the server itself reads (`FSA_TOKEN_KEY`, `FSA_DATABASE_URL`, the MinIO and DSN variables) are never read as such a secret.
A YAML file keeps any other name with a warning at the start; a name that a stored section holds outside the namespace is
not used.

### Infra stores (SPEC-0117)

`infra` (`meta`, `blob`, `git`, `oauth`; never `admin`) is the last section. Only the admin store (`--database-url`) and
`FSA_TOKEN_KEY` stay outside the database. The S3 keys (`blob.access_key`, `blob.secret_key`) and the three DSNs
(`meta.dsn`, `git.dsn`, `oauth.dsn`) are write only secrets, encrypted under `FSA_TOKEN_KEY`: a read shows `has_value` and
`last4` (the DSNs show an empty `last4`, their tail may be a password), a change record names keys only. A change applies at
the next start. **The server never moves data.** Before a change is saved:

- a relational store whose place differs (backend, DSN, schema, `meta.dir`, or for git and oauth the state root, the parent of
  `meta.dir`) is opened (its schema applied, as any open does) and must hold the same rows as the current one, project by
  project (`nodes`, `blob_refs` and content addresses; the git tables; `oauth_tokens`). If not, the change is refused with
  `... run fsa migrate --from <current config> --to <new config> first`. Run the migration, then change the setting.
- a blob store that moves must hold every content address of every project (`fsa migrate` reports the missing ones; it copies
  no blob bytes, copy them with the tool of your choice); S3 (`minio`, `s3`) is probed with one `HEAD`
  (`<bucket_prefix>probe/fsa-probe`) and refused with `infra.blob cannot be used: ...` when the endpoint or the keys do not work
  (15 second limit).
- an unreachable DSN is refused with `infra.<store> cannot be reached: ...`, the DSN and the keys never in the message.

A YAML start imports the section once (the keys encrypted; with no master key a YAML that holds a key is not imported and
stays in force). `fsa migrate` copies the row with the admin tables. Tests: `cargo test -p fsa-core --lib -- e2e_0117_`
(PostgreSQL ones need `MCPFS_TEST_PG_DSN` and `--features postgres`).

## OAuth 2.1 / OIDC authentication (SPEC-0146)

Off by default. Backed by `scm-auth` (`v0.1.1`) for Rauthy or any standard OIDC provider. When on:

- Visiting `/login` when `auth.oidc.client_id` is set redirects (`303 See Other`) straight to `/auth/oidc/start` (preserving safe `?next=`) for seamless SSO using Authorization Code + PKCE S256 + state + nonce, opening the standard session cookie. The break glass local email and password form remains reachable at `/login?local=1` (or `local=true`, also showing the "Sign in with SSO" button), and SSO refusal pages link to `/login?local=1` so they never loop.
- Inbound Bearer JWTs (`EdDSA` and `RS256`) are verified lazily against `{issuer_url}/.well-known/openid-configuration` and its JWKS on `/mcp`, `/api/fs/*`, `/api/admin/*`, and `POST /api/access-tokens`. Personal access tokens (`fsa_pat_...`), local accounts with MFA, and static PEM `auth.jwt` keep working alongside OIDC.
- Public RFC 9728 Protected Resource Metadata is served at `GET /.well-known/oauth-protected-resource` and `GET /.well-known/oauth-protected-resource/mcp`, and HTTP 401/403 responses on `/mcp` and `/api/*` include `WWW-Authenticate: Bearer resource_metadata="..."` so MCP OAuth clients discover the IdP automatically.
- User identity resolves from `auth.oidc.username_claim` (default `email`, rejecting `email_verified: false`). Empty `allowed_domains` and `allowed_emails` allow any account from the trusted issuer; when either list is populated, filtering is enforced. Existing local accounts are reused (keeping local MFA); new users get a passwordless account and may set a password later in `/app/account`. `auth.require_mfa` exempts OIDC SSO sessions unless local MFA is enrolled on the account. Platform admins remain controlled by `auth.admins` and local admin promotion.
- Outbound OAuth 2.0 `client_credentials` is optionally available on `doco` converters (`oauth_token_url`, `oauth_client_id`, `oauth_scope`, `oauth_resource`) and model providers (embeddings and rerankers), reusing the encrypted secret column for `client_secret`, with token caching and single 401 refresh retry.
- Every SSO login or refusal writes an activity row (`login.oidc`, `login.oidc.refused`, never a token or secret).

### Configure OIDC (Rauthy example)

Register a client in your OIDC provider with redirect URI `<public_base_url>/auth/oidc/callback` (for example `https://fsa.scm-platform.org/auth/oidc/callback`), then configure `auth.oidc` in `/app/settings` (tab `auth`) or via `PUT /api/admin/settings/auth` (change applies at next start; `client_secret` is optional for public PKCE clients and encrypted under `FSA_TOKEN_KEY` when provided):

```
curl -X PUT $FSA/api/admin/settings/auth -H "Authorization: Bearer $ADMIN_TOKEN" -H 'Content-Type: application/json' \
  -d '{"value":{"oidc":{"enabled":true,"issuer_url":"https://auth.scm-platform.org/auth/v1","audience":"https://fsa.scm-platform.org/mcp","client_id":"fsa-web","client_secret":"..."}}}'
```

Tests: `cargo test -p fsa-core --lib -- e2e_0146_` (in process `FakeIdp`, no network).

## Project quota enforcement

A platform admin caps a project's storage with `admin.set_project_quota` (`max_mb`, or
none for unlimited). Usage is the sum of the declared sizes of the project's files, each path
counted once even when content is shared, trashed files included; export zips, version
control history and conversion artifacts do not count. Every operation that grows the
project (writes, edits, appends, uploads, copies, archive extraction, conversion siblings,
clone, pull, merge, switch, cherry pick, stash pop, file restore) is checked on its net
change and refused, with nothing written, by `ERR_PROJECT_QUOTA_EXCEEDED` (HTTP 507):

```
project storage quota of 1 MB exceeded: 1040000 bytes used, 40000 bytes requested
```

The project limit is checked before the per session write quota, so a refusal spends no
session budget. A shrinking or same size change always passes; reaching the limit exactly is
allowed. Moves, deletes to the trash, trash restores, version control aborts and pushes are
never checked. A delete keeps the bytes counted until the trash is purged permanently. A
limit lowered below the current usage is accepted and removes nothing; every growing
operation is refused until usage drops. Concurrent operations on one project are admitted
one at a time, so they never leave usage above the limit.

`admin.get_project_quota` (also `GET /api/admin/projects/{project_id}/quota`) returns
`{project_id, max_mb, used_bytes}`, `max_mb` null when unlimited; it answers a platform
admin or the project owner only.

`admin.get_project_disk_usage` (also `GET /api/admin/projects/{project_id}/disk-usage?limit=`)
lists a project's files from the largest to the smallest, so an owner refused by the limit
can find what to delete. It answers the same two callers with the same refusals as the quota
read, and returns `{project_id, max_mb, used_bytes, file_count, truncated, entries}`; each
entry is `{path, size, state, original_path}` with `state` `Active` or `In trash` (a trashed
file also shows the path it had before its delete). `limit` is a whole number from 1 to 500
(default 100); anything else is refused with `limit must be between 1 and 500`. Equal sizes
are ordered by path in character code order. The figures come from one moment: the read takes
the project's admission lock, so it never shows half of a write.

`admin.get_project_folder_usage` (also `GET /api/admin/projects/{project_id}/folder-usage?folder=&limit=`)
reads one folder at a time, to find the heavy folder by drilling down from `/`: the folder's size and
file count, and its direct items, folders and files mixed, largest first. A folder's size counts every
file below it (trashed ones included, so the trash folder, `.mcp_trash` by default, shows what the trash
weighs). Each item is `{path, kind, size}` with `kind` `Folder` or `File`, plus `file_count` for a
folder. Same two callers, same refusals, same cap (1 to 500, default 100) and cut sign as the file list;
the folder is refused with `folder '<path>' not found`, `'<path>' is not a folder` or `path must start
with /` (one trailing `/` is accepted).

## Security model

- **Authentication**: RS256 JWT, signature, issuer and expiry verified (30s clock skew,
  matching the reference implementation). Read from `X-Forwarded-Authorization`, then
  `Authorization`. Basic auth is accepted with the token as the password, for git CLI use.
- **Authorization**: a project has an owner and members. Every `fs.*` and `git.*` tool
  requires membership.
- **Separation of duties**: a *platform admin* (`auth.admins`) manages projects and
  membership and can list everything, but does **not** get implicit access to a
  project's files. An admin who needs the files adds itself as a member.
- **Safety rails**: path normalization (NUL rejected, traversal contained), must-read
  before-write, per-session write quota, capped audit log, soft delete to
  `.mcp_trash/` unless hard delete is enabled.
- Secrets are read from the environment and never logged.

## Build and test

```bash
make build                       # ./build.sh -> cargo build --release
make test                        # ./test.sh -> cargo test --workspace
make lint                        # cargo clippy --all-targets --all-features -- -D warnings
make check                       # format-check + lint + typecheck + security + test
```

`make` wraps the existing scripts unchanged (`make help` lists every target); the scripts
themselves still work exactly as before for anyone who prefers them directly:

```bash
./build.sh                       # cargo build --release
./test.sh                        # cargo test --workspace
cargo clippy --all-targets --all-features -- -D warnings
```

The suite is the quality gate and must be green before any commit. Use `--all-features` on
clippy, otherwise the optional driver is never compiled and their warnings never
surface.

The default run needs no database and no Docker. To exercise PostgreSQL,
bring the service up and pass its dsn; the cases skip themselves when the variable is
absent:

```bash
docker compose -f docker-compose.test.yml up -d

MCPFS_TEST_PG_DSN=postgres://mcpfs:mcpfs@127.0.0.1:55432/mcpfs \
  cargo test --workspace --all-features

docker compose -f docker-compose.test.yml down -v
```

One conformance suite runs the same assertions against every engine, which is what proves a
store behaves identically on both. See
[`.agent_docs/testing.md`](.agent_docs/testing.md).

## Interactive CLI agent

`crates/agent` builds an `agent` binary that drives the 152 tools through an LLM. It is a
**client**, so it exercises the real MCP wire protocol the way any other client would.

```bash
mkdir -p .agent_keys
./target/release/fsa token you@example.com \
    --key .keys/jwt.key > .agent_keys/you                   # one raw JWT per file
export IBM_ICA_MODEL_KEY=...                                # or put it in .env
./agent.sh --user you
```

`agent.sh` starts the server itself when nothing answers on the configured endpoint, logging
to `mcp_<datetime>.log`, and stops it again when the agent exits. A server that was already
running is left alone. A watchdog keyed on the agent's pid covers the case where the wrapper
is killed outright.

Configured by `config/agent_test.yaml`: MCP endpoint, token directory, and any OpenAI
compatible chat endpoint. `--conversation ID` resumes a transcript, `/help` lists the
commands. It also works non interactively, which makes it scriptable:

```bash
printf 'Liste mes projets.\nexit\n' | ./target/release/agent --user you
```

`.agent_keys/` (bearer tokens) and `.agent_history/` (transcripts) are gitignored. See
[`.agent_docs/agent.md`](.agent_docs/agent.md) for the terminal invariants it relies on.

The line editor is verified on a real pty, because terminal geometry bugs pass every unit
test: a wrong prompt width is a mistake at the call site, not in the width function.

```bash
cargo build -p agent -p fsa && python3 scripts/pty_check.py
```

## The tool contract is frozen

The 140 tool names, descriptions and `inputSchema` values are a client and an LLM facing
contract, so they are snapshotted in `tool-contract-golden.json` and compared on every test
run, serialized form included, which means even a reordered schema key fails the build.
`TOOL_CONTRACT.txt` is the human readable companion.

Changing the contract is deliberate, never a hand edit:

```bash
MCPFS_REWRITE_TOOL_CONTRACT=1 cargo test -p fsa-core --lib tool_contract_golden_is_current
```

Then review the diff: a description edit is one line, and 57 changed tools means something
went wrong.

## Design decisions worth knowing

Stated on their own terms; the full record is in
[`.agent_docs/lineage.md`](.agent_docs/lineage.md), and each is documented at its call site.

**Errors are usable.** Every failure carries one of the 16 `ERR_*` codes, and the REST
status suggests a remedy rather than a generic 400: a missing file is 404, a spent quota
429, a missing read before write or a missing archive password 428, a duplicate project 409, an unsupported extraction
format 501, a project over its storage limit 507, and an edit that matched nothing or matched ambiguously 422.

**A real `git clone` and `git push` work.** Smart HTTP is unforgiving: `upload-pack`
advertises `multi_ack_detailed`, the pack is built from a revwalk so a commit's ancestry is
included (otherwise any repository with more than one commit is incomplete), and the
`receive-pack` report is side-band framed once the client negotiated it, or git aborts after
the push has already landed. `unpack ok` is sent, project membership is enforced on every
git route, `max_pack_size_mb` is enforced, and pushed objects are really indexed.
Verified end to end: clone, commit, push, reclone.

**One implementation per operation.** `core::fs_ops` is the only place an operation is
written; the MCP tool layer and the REST plane are thin adapters over it, including the V4A
patch engine. This is why the REST `delete` honours trash, `allow_hard_delete` and
`recursive`, why `upload` is quota charged and audited like any other write, and why
`git.remote_clone` charges the whole import up front so a repository that does not fit
leaves the volume untouched instead of half populated. `git.checkout_file` is charged too:
restoring from history is a write.

**Correctness.** `auth.jwt.algorithms` is honoured, with unsupported names logged at
startup and the HMAC family refused on purpose (an `HS*` algorithm with a public key file
would let anyone holding that key mint tokens). Listing a file is a 400 rather than an
invented empty listing. `fs.tree` at exactly the node cap returns every node. Symbol
references come back ordered by line. An invalid `fs.grep` regex is a stable 400. A
subtree `LIKE` pattern is escaped, so a file named `a_b` no longer matches its sibling
`axb` and a subtree delete cannot remove unrelated rows. No custom libgit2 ODB backend
(`git2` cannot express one from safe Rust): the blob store is the source of truth, with
identical stored bytes.

## Not supported

Audio and video extraction (needs a speech model) and legacy binary Office formats
(`.doc`, `.xls`, `.ppt`). `object_format: sha256` is accepted and ignored: the bundled
libgit2 is sha1 only. RAR archives are extracted only in a build with the cargo feature `rar`, and multi volume archives
(`.rar` parts, `.7z.001`, `.zip.001`) are not extracted.

On the relational side: there is no online migration (`fsa migrate` is offline, run with
the server stopped) and no automated downgrade, since a database written by the current
code carries a `volume_id` column older code does not know about. Blob bytes are never
stored in the relational database.

## Documentation

Browser screens include local accounts (`/setup`, `/login` with optional OIDC SSO, `/app/account` with password and TOTP MFA, `/app/users`), personal access tokens (`/app/access-tokens`, usable as `Authorization: Bearer` on `/mcp`, `/api/fs` and `/git/{mount_id}/`), the home and projects dashboard (`/app/home` and `/app/projects/{mount_id}` with self service project creation, member management, ownership transfer, quota and an embedded browser file explorer with upload, download, select and bulk actions (delete, info, download all, move, reconvert, recalculate search), a folder picker for move and copy, a new folder window, safe preview and search), and administration screens (`/app/settings` with typed forms across all 14 sections, `(i)` helpers, section reset and first run setup guide; `/app/models`; `/app/converters`).

`AGENTS.md` is the compact index. Details live in [`.agent_docs/`](.agent_docs/):
architecture, tools, api, git, config, backends, testing, lineage, agent.

## License

MIT

### Explorer selection and bulk actions

Tick rows (or ctrl and cmd click) in the project file list: a bar offers Delete (to the trash, after a confirmation), Info, Download all (one zip), Move (folder picker), Reconvert and Recalculate search. Each action reports `N requested, S skipped, F failed: reason` and never stops at the first failure. Info calls `GET /api/fs/{mount_id}/selection-info?path=..&path=..` (members only, at most 500 paths, folders expanded to their files) and shows files, folders, bytes, files up to date, searchable files and missing paths. Move and Copy open a folder picker (tree, keyboard, New folder inside). The New folder button opens a window: `a/b/c` creates every level, an existing folder is accepted, and an empty name, a `.` or `..` part, `a//b`, a part over 255 characters or control characters are refused with nothing created.

## Activity log and Change logs (SPEC-0133)

Every successful file or project mutation (write, edit, move, copy, delete, restore, upload, archive extraction, conversion, recalculation, git changes, project and member operations) is recorded in the admin store table `activity_log`, through MCP, REST and the screens alike. Rows are written in the background in batches; the log survives restarts. `safety.activity_retention_days` (default 180, `0` keeps everything) sets how long the purge cycle keeps them. Platform administrators search it, merged with the platform setting changes, at `/app/change-logs` (dates, users, actions, projects, a case insensitive regex on `project:path`, type) or with `GET /api/admin/activity` and `GET /api/admin/activity/facets` (see `.agent_docs/api.md`). Tests: `cargo test -p fsa-core --lib -- activity_e2e e2e_0133`.

## Deploy on the VPS

`make deploy-vps TAG=vX.Y.Z` tags, pushes and deploys that tag on the VPS (`fsa.scm-platform.org`, container `fsa`, data in `/app/data/fsa`, `HOME=/data` in the container so the data folder, the key file and the databases live under that volume). The image is built on the VPS from `Dockerfile` (`cargo build --release --features all-backends`, two jobs). `make undeploy-vps` removes the service and keeps the data. After the first start: read the setup code in `docker logs fsa`, create the first administrator, then in Settings, Access set the Google client, the allowed domains and `server.public_base_url` (`https://fsa.scm-platform.org`), restart the container.

## Restore a backup (SPEC-0136)

Stop the server, then run `fsa restore latest --endpoint URL --bucket NAME [--folder fsa] [--region R] [--database-url URL]` with `FSA_BACKUP_ACCESS_KEY` and `FSA_BACKUP_SECRET_KEY` set and the same master key (`FSA_KEY_FILE`) as the source. `fsa restore --list` lists the snapshots. The destination must be empty; every check (archive checksums, version, key fingerprint, blobs present) runs before the first write. Sessions are not restored; recalculate the search indexes after the first start. Keep the key file apart from the backup, and note that MinIO on the same host does not protect from losing the host.

## Google Drive linked folder (SPEC-0137)

Read only, one way: a project owner links one Google Drive folder and fsa copies it into a project folder (default `/drive`). Google Docs, Sheets and Slides arrive as docx, xlsx and pptx; files follow the normal write path (quota, conversion, search). A file that leaves Drive stays in the project and is marked gone; a copy edited in the project is replaced when its Drive file changes.

Setup, once, as platform admin:
1. In Google Cloud Console enable the Drive API and create an OAuth client of type Web application. Register the redirect URL shown on the `/app/drive` screen (`<server.public_base_url>/app/drive/callback`). The scope is `drive.readonly`; in test mode the people who connect must be listed as test users.
2. Settings, section Google Drive: client id, client secret (write only), automatic sync interval (0 = manual), largest file. Enable it and restart.

Use, as any person: open Google Drive in the person menu, connect your Google account (the refresh token is stored encrypted under the key file), then on a project you own paste the folder URL and press Link, then Sync now. API: `GET /api/drive`, `PUT|DELETE /api/drive/links/{project}`, `POST /api/drive/links/{project}/sync`, `DELETE /api/drive/account`. MCP: `admin.drive_status`, `admin.drive_connect` (returns the Google URL to open in any browser, no session needed to finish), `admin.drive_disconnect`, `admin.drive_link`, `admin.drive_unlink`, `admin.drive_sync`; needs `server.public_base_url`. The accounts, links and copy records are part of the backup.

## Storage backends (SPEC-0138)

A project keeps its files, git objects and exports in a **storage backend** chosen when it is created. A fresh install has none: a platform administrator creates one or more in `/app/storage` (or with the `admin.*_storage_backend*` tools or `/api/storage/backends`), each of kind **local** (a folder) or **s3** (MinIO is S3), tested with a throwaway object before it is saved, with its keys stored encrypted and never shown. Each backend has an access list: people emails, or `*` for everyone; the administrator may use any. A person creates a project (screen, `admin.create_project backend=...`) on a backend she may use; if only one is available it is the default; if none, creation is refused. The backend of a project is fixed at creation. A backend cannot be deleted while a project uses it.

An install made before the registry gets a backend called `default` at the first start, built from its `infra.blob`, attached to every existing project and open to everyone. Nothing moves on disk. The backup carries the backend rows (secrets stay encrypted) and the restore writes each project's blobs to its own backend after checking that every backend answers.

### Google Drive as a storage backend (SPEC-0139)

A third backend kind, `gdrive`, keeps the blobs of its projects in a Google Drive: a folder `fsa blobs`, one subfolder per project, one file per blob. It asks Google only for the `drive.file` scope, so fsa sees nothing but what it made. It reuses the OAuth client of Settings, section Google Drive (client id and secret, Drive enabled), and Google must know the return address `<server.public_base_url>/app/storage/gdrive/callback`. In `/app/storage` choose "Google Drive", name it, press Create: you sign in to Google and come back to a saved, tested backend. From a tool, `admin.create_storage_backend kind=gdrive` returns the Google URL to open in any browser; `admin.reconnect_storage_backend` does the same after a revoked token. Drive is slower than S3 (one API call per read or write) and counts against the quota of the Google account: it suits a small install.

### Pictures on their own (SPEC-0141)

A `.png`, `.jpg`, `.jpeg`, `.gif`, `.bmp`, `.webp` or `.tif` file is converted by the document converter like a Word or PDF file (doco 0.28.0 or later; it needs an image OCR or caption role). Write it with `trigger_documentation_service` or run `fs.documentize` on it: its description and the text read inside it are stored with it (see `fs.list_images`, `fs.extract_text`), it is found by keyword search through that text, and it is vectorized with the image embedding model when one applies (the project profile, else the server default in Models). Copying or moving it carries its metadata without calling the converter again. A picture already in a project is not reconverted by itself. `extract.ocr` (the old multimodal reader) is ignored; the start says so if it is set.

### Mobile apps: mint a token after an OIDC sign in
Add the mobile OAuth audience or client id to `auth.oidc.extra_audiences`, then the app calls `POST /api/access-tokens` with its OIDC token as `Authorization: Bearer` and `{"name":"phone","days":365}`. The answer holds the token once. Revoke it in `/app/access-tokens`.
