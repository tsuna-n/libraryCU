# Changelog

## 0.8.0 — AI agent memory upgrades

### Added

- In-memory, mtime-validated `CachedRetrievalStore` used by the MCP server:
  repeated `search_knowledge`, `inspect_knowledge`, and `explain_error` calls
  reuse parsed documents and the retrieval index in RAM, auto-invalidate when
  project or user knowledge files change, and never write cache files to disk.
- Bounded IDF (term-rarity) weighting so rare technical terms and identifiers
  outweigh generic words while preserving exact error-code, exact identifier,
  title, complete phrase, source-priority, and no-match abstention invariants.
- camelCase, snake_case, and dotted symbol sub-tokenization (for example
  `ConnectionRefused`, `std::io::Error`, `async_trait`) in indexing and query
  matching.
- Deterministic verification and freshness tie-breaker on equal relevance and
  source tier (`recorded_verification` > user-reported > unverified, then newer
  `updated_at_unix`).
- `resolve_related_ids` in retrieval to surface `related_ids` linking an entry
  to its referenced knowledge.
- Enriched MCP `search_knowledge` results with additive fields `kind`, `tags`,
  `references`, `related_ids`, `updated_at_unix`, and `troubleshooting`
  (`problem`, `solution`, `recorded_verification`) so an agent can read the
  actionable solution and related entries in one round-trip.
- Opt-in `lbc mcp --allow-write` mode exposing `remember_knowledge` (safe
  atomic save into `<project>/.lbc/knowledge/` with secret redaction,
  duplicate detection, `force_new`, path-traversal protection, and metadata
  inference) and `list_knowledge` (filter by `source`, `kind`, `tag`, `limit`).
  The default MCP mode remains strictly read-only and disk-write free.

### Changed

- Built-in documents are cached through `OnceLock` so YAML frontmatter is
  parsed once per process instead of on every load.
- `KnowledgeIndex` builds an inverted posting index and pre-lowercased
  identifiers/phrases, removing repeated lowercase allocations during search
  and selection.
- `search_knowledge` excerpts are ranked faster with the same historical
  verification labelling and offline behaviour.
- MCP `inspect_knowledge` now also returns `related_ids` when applicable.

## 0.7.1 — Offline retrieval

### Added

- Optional read-only MCP stdio server with local search, knowledge inspection,
  and offline error explanation; fixed project scope and Codex/OpenCode setup.
- Small VS Code tasks and Neovim Lua examples for selected text and error logs,
  plus `explain --text` for process-based editor tasks.
- `--project-only` for search, ask, explain, and MCP; project stack metadata
  improves ranking while retaining historical evidence labels and isolation.

### Changed

- Improved lexical relevance and quoted evidence, recognized Git content
  conflicts, and reused verified package contents to reduce retrieval latency.
  See the [before-and-after measurements](docs/retrieval-offline-optimization.md).

### Removed

- In-process model inference, provider configuration, credentials lookup, and
  connectivity checks. Remove `--ai` and provider options from scripts. See the
  [CLI upgrade notes](docs/cli-reference.md#upgrading-to-the-offline-cli).
- Patch generation in `fix`, which now provides local diagnostic guidance.
  `apply-proposal` and `rollback` support existing authenticated records.

## 0.7.0 — Knowledge maintenance (2026-11-12)

### Added

- Read-only `knowledge validate` warnings for malformed Markdown/YAML, IDs,
  references, overrides, and dates; `knowledge review` finds entries to revisit
  with a configurable age threshold.
- Offline installation of the bundled 40-note Python/FastAPI package through
  `knowledge install --bundled python-fastapi-basics`, with bundled/installed
  listings and JSON output.
- Creation/update dates for new notes, stable IDs and custom YAML preservation
  during edits, and exact private revisions before edits or confirmed imports
  replace existing notes. Revisions are never automatically pruned.

### Changed

- `knowledge remove NAME` now requires `--yes` to confirm deletion of the entire
  package directory, including any local modifications.
- Incoming package checksum manifests are verified before installation;
  corrupted packages, duplicate IDs/paths (including case collisions), and
  installed directory/manifest aliases are rejected.

### Fixed

- Duplicate override targets no longer select an arbitrary entry.
- Arbitrary custom YAML values survive editing without breaking JSON responses.

See [v0.7.0 release notes](docs/release-0.7.0.md). This source version does not
claim published, signed production assets.

## 0.6.0 — Release candidate (2026-11-12)

### Added

- English/Thai CLI errors with causes, fixes and next commands.
- `search/list --limit`, global `--quiet`/`--no-color`, and `NO_COLOR` support.
- Guided `lbc setup` with safe offline defaults and environment-only AI keys.
- Verified local-archive installation on Unix and Windows without Rust, plus
  clearer PATH guidance and shorter installation/quick-start/CLI documentation.

### Fixed

- Doctor now diagnoses store types, read permissions, symlinks and invalid
  documents, explains absent optional stores and never repairs user data.
  Provider connectivity remains explicit opt-in.
- Warnings/progress use stderr while command results and JSON stay on stdout;
  default search limits and existing JSON fields/types are preserved.
- Invalid config changes no longer echo private input values; TOML/YAML error
  diagnostics omit source values while retaining useful recovery guidance.
- Personal stores use stable USERPROFILE paths on fresh Windows environments
  without HOME/XDG, preserving existing relative stores and extension settings.
- Installer/signing failures preserve existing installs, configuration, knowledge,
  unsafe output paths and unrelated user files.

### Security

- Redact recognizable credentials, provider keys and encoded URL credential keys.
- Patch rustls, rustls-webpki and Tokio advisories; replace the archived YAML
  backend with its maintained compatible successor and metadata regressions.
- Retain source identity, native signing and production approval gates.

See [v0.6.0 release notes](docs/release-0.6.0.md). The candidate requires hosted
verification and signed assets before production publication.

## 0.5.0 — Historical production candidate

The existing public release has no assets, as checked on 2026-11-12. Its signed
source tag is preserved; it is not a verified production artifact set.
See the [2026-11-08 release audit](docs/release-readiness-2026-11-08.md) and
[onboarding validation receipt](docs/onboarding-validation.md) for dated evidence.

### Historical checkpoint — 2026-10-01

- Added `fix --ai --save-proposal` and offline `apply-proposal ID`, authenticated
  private records bound to project/target/source hash/replacement, source-change
  rejection, and shared verify/recovery/rollback behavior.
- Doctor now distinguishes local health, key presence and untested connectivity;
  `--connectivity` opts into a bounded models-endpoint GET without generation.
- Fixed duplicate query weighting, Latin substring matches, underscore error
  codes, metadata phrases, exact-code priority and weak cross-language matches.
  Code-specific user notes remain in grounded context.
- Added an immutable 40-case retrieval benchmark and per-case CI regression
  comparison. Top-1 28/31 → 31/31; Top-3 30/31 → 31/31; strict citation relevance
  24/40 → 33/40. Measurements are not incident-resolution accuracy.
- Hardened both SSE providers with a shared 2 MiB wire budget including hidden
  reasoning/framing, UTF-8 across arbitrary byte boundaries, immediate DONE
  termination and line-buffered redaction before callbacks/display. Added actual
  HTTP regressions and fixed inherited nonblocking Windows mock sockets.
- Added a v0.5 acceptance ledger with exact evidence, separate repository and
  production denominators, and external gates. Starting `08bcba6` is confirmed
  green on CircleCI 158/160/159/161; earlier pending-CI claims are superseded.

### Historical checkpoint — 2026-09-17

- Confirmed the public GitHub `v0.5.0` Release is empty and contradicts its
  DRAFT title/body; it is not a verified production release. Existing publication
  safety remains fail closed and refuses this public release.
- Added independently diagnostic source-gate regressions, explicit context/variable
  errors, exact GitHub transport/origin allowlisting and replacement-object/custom
  OpenPGP verifier rejection. Hosted gate 153 failed on missing maintainer public
  key; all four candidate jobs passed the starting signed revision `ac16da5`.
- Extended final archive validation to Linux and all ZIP member data/CRCs,
  rejected weak OpenPGP primary/signing-subkey identities, and exposed verified
  native outputs as CI artifacts for pre-approval owner inspection. The real
  archive-policy suite now has 25 cases; native mocks remain test evidence only.
- Final publication now sets canonical title/body and `prerelease=false` only
  after all gates pass, avoiding stale DRAFT metadata on a resumed owner draft.
  A resumed-draft regression proves this without touching the public release.

- Implemented tag-only, separately credential-scoped Windows Authenticode and
  macOS Developer ID/hardened-runtime/notarization/stapling jobs. They sign and
  re-test existing candidate binaries, verify repackaged bytes and emit
  digest-bound native records; a signed/stapled DMG accompanies the macOS tar.
  Production native identities/execution remain external and unverified.
- Added a pinned signed-commit/annotated-tag source gate, post-native owner
  approval, and deterministic 25-asset production manifest. Provenance now binds
  exact repository origin, source, version/tag/ref, workflow and all 11 final
  build subjects; native records are not hosted attestations.
- Hardened OpenPGP against ambiguous JSON, private public-key material,
  expired/known-revoked identities, weak digests and wrong signing-subkey pins;
  protected keys read masked passphrases through a private descriptor.
- Publication freezes/re-verifies a private upload snapshot and rechecks draft
  state before every mutation. Added intervening-public-state and local-mutation
  fixtures, real disposable source/OpenPGP cases, a 19-case real ZIP/tar policy
  suite, 22 Mac and 26 Windows signing mocks, and three hosted Windows disposable
  PFX lifecycle cases.

- Added pinned `cargo audit` and `cargo deny` policy checks to a dedicated
  dependency-security CI job.
- Fixed `ask --ai` and `chat --ai` to send the documented default model for
  named providers and report the configured provider identity in JSON.
- Updated locked `rustls` from 0.23.43 to 0.23.45 to resolve
  `RUSTSEC-2026-0285` in the release-candidate dependency gate.
- Added release CycloneDX SBOM generation, artifact digest provenance, detached
  OpenPGP signatures, and signature verification before publication.
- Added the security policy, vulnerability response targets, repository ruleset
  checklist, and signed-release operating procedure.
- Project commands now use the exact supplied directory instead of discovering
  and ascending to a parent root. Git ignore matching supports Git-compatible
  recursive patterns, character classes, escapes, negation, nested files, global
  excludes, repository excludes, and ignored-parent behavior.
- Knowledge package installs now stage and publish atomically under an advisory
  process lock. New installs include SHA-256 integrity manifests; corrupted
  packages are excluded while legacy packages remain readable as unverified.
- Added advisory locking and atomic replacement for mutable configuration,
  history, knowledge, and package stores, plus concurrent package-install tests.
- Hardened Unix atomic replacement against parent-directory symlink swaps and
  added failure-injection coverage for file and package publication. Mutable
  store lock paths now reject FIFOs, symlinks, other non-regular files, a
  different owner, and group/other-accessible modes without blocking.
- Package staging is synced before anchored directory publication; Linux uses a
  no-clobber rename, and symlinked package content and observed existing targets
  are rejected.
- Release publication now requires the exact three-platform archive/checksum
  set and a valid SBOM, records their final digests, verifies every detached
  signature independently, and keeps the GitHub Release in draft state until
  every verified remote asset name, size, state, and SHA-256 digest matches.
- Added disposable-key and mock-GitHub-API CI regressions for missing
  credentials, fingerprint mismatch, missing assets, bad checksums, tampered
  release bytes, interrupted and resumed uploads, API and response failures,
  unexpected/duplicate assets, remote digest mismatch, complete publication,
  and refusal to modify a public release.
- Candidate branches and pull requests now run the macOS and Windows package
  jobs as well as Linux, leaving publication restricted to matching version tags.
- Expanded package-integrity regressions for malformed, duplicate, missing,
  unexpected, symlinked, and tampered content, plus post-validation source
  mutation; recovery retention now proves expired records are actually removed.
- Recovery records now use HMAC-SHA256 authentication with a private per-project
  key and prune to a maximum of 100 records and 30 days.
- Override validation now rejects self-overrides and cycles while preserving the
  existing deterministic same-priority conflict checks.

- Added fail-closed single-owner mutable-store validation on Linux, macOS, and
  Windows: descriptor/handle ownership and ACL checks, unsafe ancestors and
  inherited grants, private key/history reads, and Windows junction rejection.
  Added platform-specific ACL and shared-store regressions; this does not enable
  shared writable collaboration or establish production signing evidence.
- Windows administrative ownership now requires an enabled effective-token SID;
  disabled/deny-only membership cannot authorize a private store. macOS atomic
  replacement refuses existing deny-only ACLs rather than stripping restrictions.
  Native Linux/macOS/Windows and dependency-security validation passed the exact
  source candidate recorded in `docs/release-0.5.0.md`; production gates stay open.

## 0.4.0 — 2026-09-07

- Added `fix --ai --apply --verify "COMMAND"`, with explicit executable/arguments,
  a configurable deadline, bounded/redacted output, exit status, and honest
  verification reporting. No implicit shell or provider-selected commands.
- Every CLI apply saves a private local recovery record. Verification failure
  attempts rollback; `lbc rollback ID --project PATH` restores a prior application
  only when its file still matches, preserving later edits.
- Added TypeScript, Node.js, and Go diagnostic parsing, selected offline rules,
  Windows paths, CRLF/ANSI handling, and malformed/mixed-log regressions.
- Added GitHub Actions for Linux, macOS, and Windows: formatting, locked check,
  strict Clippy, full tests, release build, release-binary CLI tests, and artifacts.
- Added portable verification process fixtures and rollback/privacy/filesystem
  regressions. See the [0.4.0 audit](docs/release-0.4.0.md) for actual validation.

## 0.3.4 — 2026-09-06

### Added

- `lbc fix`: offline guidance, an AI-generated single-file replacement with
  `--ai`, and explicit application with `--ai --apply`. JSON output and
  English/Thai presentation are supported. No repair or verification commands
  are executed, and applied patches remain `unverified`.
- Patch validation for exact unique before text, diagnostic-line intersection,
  source/excerpt/response byte limits, recognizable secrets, path containment,
  symlinks, special files, and detected source changes. Publication is atomic
  and retains file permissions.
- Parsing for ordinary Python tracebacks and syntax-error frames, including
  chained exceptions, ANSI input, and mixed Rust/Python diagnostics.
- An optional local Python/FastAPI knowledge package with 40 bilingual notes.
  Install from the checkout with
  `lbc knowledge install ./packages/python-fastapi-basics`.
- Regression coverage for version output, fix preview/application, provider
  failure, no implicit network access, privacy, file safety, and Python workflows.

### Changed

- Unknown Python failures may retrieve a generic traceback playbook as
  `general_guidance`. The answer explicitly states that evidence for a specific
  fix is insufficient, and this fallback cannot authorize a patch.
- Exact-code/title matches retain priority. Python fallback signals avoid
  accidental substring matches, and equal retrieval scores/titles use source
  identity to break ties deterministically.
- Cargo package and lockfile version updated together; CLI version reporting
  continues to use Cargo metadata.
- README, usage examples, and AGENT.md now describe the explicit fix workflow,
  JSON statuses, limits, and verification semantics.

See the [release audit](docs/release-0.3.4.md) for exact validation results,
installation status, and remaining limitations. Structural patch validation
does not establish that the proposed code is correct.
