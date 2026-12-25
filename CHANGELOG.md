# Changelog

This file records notable project changes. It follows the
[Keep a Changelog](https://keepachangelog.com/en/1.0.0/) format and uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

All notable changes are recorded by capability and acceptance criteria, not by
date or duration estimates.

## [Unreleased]

### Added

- **Automated bulk movie identification and suggestions:** movie auto-search
  now runs even without a parsed year, falls back across `±1` year release
  drift, normalizes Latin diacritics and `&`/`and`, checks `original_title`,
  strips modern release tags (`REMUX`, `AV1`, `HDR10+`, `DoVi`) and trailing
  `-GROUP` suffixes, and confirms `[imdbid-tt...]` path tags via TMDB `/find`.
  When no single match is auto-selected, up to 5 ranked `ProviderSuggestion`
  entries are preserved on `IdentificationResult` and TUI `IdentifiedItem`. See
  [ADR-0011](design/adr/0011-bulk-movie-identification-and-suggestions.md).
- **Concurrent batch identification:** `BatchIdentifier::identify_batch`
  processes batch lookups with bounded concurrency (`concurrency_network`) in
  both `rosey-cli run` and TUI planning, backed by a thread-safe
  `ProviderCache`.
- **TUI bulk suggestion accept & planned review loop:** Plan Preview shows
  top suggestions for `needs_review` items, adds `a` (accept selected) and `A`
  (accept all `>=80%`), pre-loads suggestions into the identify overlay,
  advances across `ManualEditTarget::Planned` items on `Enter`, and exposes
  `Movies Own Directory` and `Min Movie Duration` in Settings. `rosey doctor`
  warns when `movies_always_in_own_directory` is enabled for a flat directory
  with multiple video files.
- **Identification provenance:** path-embedded `[tmdbid-*]` and `[imdbid-*]`
  values are now stored under `path_tmdbid` / `path_imdbid` and only promoted to
  the trusted `tmdbid` / `imdbid` metadata after an NFO or provider/cache lookup
  confirms them. The planner, show builder, scorer, and destination naming read
  only confirmed IDs, and `rosey-cli identify --json` exposes
  `path_tmdb_id` / `path_imdb_id` separately. See
  [ADR-0010](design/adr/0010-identification-provenance.md).
- **Parse-tier confidence scoring:** a cleanly parsed title plus year (movies)
  or title plus season/episode or date (episodes) now reaches the yellow band
  without an external ID, while NFO and provider-confirmed IDs remain green.
  Unconfirmed path hints earn no ID points. See
  [ADR-0008](design/adr/0008-confidence-score-recalibration.md).
- **Provider cache maintenance:** `rosey-cli cache stats` and
  `rosey-cli cache clear [--expired-only]` inspect and clear the cache, with
  `--json` output for automation.
- **TUI show and season asset moves:** after every episode of a show moves
  successfully, show and season artwork (`poster.jpg`, `fanart.jpg`,
  `tvshow.nfo`, theme music, season posters, and related assets) moves through
  the same conflict and journal path. Relative asset destinations are skipped so
  an unset TV root cannot write into the process directory.
- **TUI cleanup confirmation:** `x` on the Transfer Queue now opens a
  confirmation dialog showing the source root, completed-transfer count, and
  active delete patterns. Cleanup is skipped entirely in dry-run.
- **CLI integration tests:** tests cover valid `run --json` output, flag
  conflicts, missing identify paths, self-move refusal without a target root,
  and cache statistics output.
- **Fixture-driven tests:** shared assets under `tests/fixtures` are now
  exercised by parser tests (all sample filenames) and a scanner test over
  `media_tree_001`.
- **Atomic, private configuration saves:** `rosey.json` is written to a
  temporary file, fsync'd, and renamed into place with `0600` permissions on
  Unix; the configuration directory is restricted to `0700`. Doctor now reports
  invalid JSON instead of only reporting that the file is readable.
- **Windows CI:** the Rust workflow now runs fmt, clippy, and the full test
  suite on both Ubuntu and Windows with `--locked`.
- **CLI version output:** `rosey --version`.

### Changed

- **Rollback is now source-restoring:** a sidecar failure walks completed moves
  in reverse and restores each destination to its source path (rename, or
  copy-verify-remove across volumes) instead of deleting moved destinations.
  Rollback failures preserve the destination and are reported.
- **Same-path moves are rejected:** a source equal to its destination is
  reported as an error before dry-run or journaling, so a missing target root
  can no longer rename a file onto itself.
- **Dry-run is side-effect-free:** destination preflight (directory creation and
  write probes) is skipped in dry-run, and dry-run never creates target
  directories.
- **CLI `run` contract:** `--json` emits only JSON and includes `tv_shows`,
  `moved`, `errors`, and `journal_path`; live CLI moves are journaled; any move
  failure exits with status 1. The review threshold defaults to
  `identification.confidence_thresholds.yellow`, `--confidence` overrides it,
  `--dry-run` and `--no-dry-run` conflict at the argument parser, and
  `--group-shows` requires a TV target.
- **TUI deletion keys:** the plan-removal dialog uses `D` (not `Del`) to delete
  the source file from disk, so a repeated `Del` cannot destroy a file. Help and
  dialog text follow the actual bindings.
- **TUI plan filtering:** moving a filtered plan is blocked until the filter is
  cleared with `Esc`; the live-move confirmation reports the actual non-review
  item count.
- **Safer cleanup defaults:** `behavior.auto_delete_patterns` defaults to
  `sample.mkv` and `sample.mp4`; metadata files such as `*.nfo` are never
  deleted by default.
- **Provider cache keys include language and region:** changing TMDB
  language/region or TVDB language no longer reuses stale cached results.
  Empty or failed search results are not cached, so one transient failure cannot
  poison the cache for the whole TTL.
- **Provider HTTP handling:** non-2xx responses are no longer deserialized as
  data, TVDB retries once after a 401 by refreshing its token, and the rate
  limiter safely handles a zero rate and re-checks its window after waiting.
- **TUI terminal lifecycle:** a panic hook and drop guard restore raw mode and
  the alternate screen on normal exit, errors, and panics.
- **Journal durability:** entries are flushed and `sync_data` is attempted, and
  temporary journal names include the process ID and nanoseconds.
- **Dependency refresh:** workspace dependencies were updated to their latest
  releases. DecentDB moved from the `v2.18.0` git tag to `v3.0.0` (existing
  database and WAL formats remain compatible); `walkdir` moved from 2.5 to
  3.1.1, and `anyhow`, `clap`, `regex`, `serde`, `serde_json`, and `tokio`
  were refreshed. The workspace MSRV is now Rust 1.100.1 to match DecentDB
  3.0.0, and the README badge/requirements were updated accordingly.
- **Documentation and design records:** README, configuration, safety model,
  user guide, and troubleshooting now describe the implemented behavior; the
  ADR index includes ADR-0007, ADR-0008, and ADR-0010; ADR-0004 is marked
  superseded because the Python golden harness was never wired into Cargo.

### Fixed

- **Move rollback data loss:** a failed sidecar move previously deleted the only
  surviving copy of the already-moved media file. Rollback now restores every
  completed move and never removes the last copy.
- **Resolution tags parsed as episode ranges:** `Show.S01E02.1080p.mkv` and
  `Show.S01E02.2160p.mkv` previously expanded to episodes 2–1080. A second
  episode now requires an explicit `E` marker or a plausible dash range, and
  implausible spans are ignored.
- **UTF-8 panic during year parsing:** the date-context window no longer slices
  mid-character on filenames such as `a.2001.bcdefghijé.mkv`.
- **Duplicate show asset moves:** episode sidecar subtitles are no longer
  rediscovered as season assets, eliminating the spurious
  "asset source does not exist" error after a successful grouped show move.
- **Flat show folders:** the show root is no longer derived from the parent of a
  flat show directory, preventing sibling shows' artwork from being attributed
  to the wrong show.
- **Unconfirmed path tags scored as confirmed metadata:** a `[tmdbid-*]` path
  tag no longer scores 70% Green or appears in destination folder names before a
  provider or NFO confirms it.
- **Invalid CLI JSON:** `rosey-cli run --json` previously printed text after the
  JSON document and reported placeholder `moved`/`errors` values. It now emits a
  single valid document with real results.
- **CLI failures exited successfully:** move failures now exit with status 1 and
  are included in JSON `errors`.
- **CLI review queue disabled:** the default threshold was `0`, so low-confidence
  items were moved instead of queued for review.
- **Cache poisoning:** 401/404/500 responses and empty results were cached as
  successful lookups for the configured TTL.
- **TUI cleanup could delete metadata by default:** the default `*.nfo`/`*.txt`
  patterns were removed, and cleanup now always confirms.
- **TUI cleanup could climb outside the source root:** cleanup refuses to remove
  empty directories when the configured source root is empty.
- **TUI left the terminal broken on panic:** raw mode and the alternate screen
  are restored by the panic hook and drop guard.
- **Doctor accepted malformed configuration:** invalid JSON is now an error check
  rather than silently activating defaults.
- **Partial cross-volume copies** are removed when `fs::copy` fails.

### Removed

- **Dead `grouper` module:** `rosey-core::grouper` and its tests were removed;
  the module had no production callers and used stringly typed classifications.
- **Unwired golden harness:** `tests/golden/parser_golden.rs`,
  `tests/golden/README.md`, and `scripts/golden_exporter.py` were removed. The
  test was not a Cargo target and its expected JSON files were never generated;
  fixture- and table-driven tests now cover the same behavior.
- **Unused metadata traits:** the unused `MetadataProvider`, `ProviderMatch`, and
  `MetadataError` types were removed.
- **Unused dependencies:** the unused `directories` and `toml` workspace
  dependencies were dropped.

### Security

- Configuration files can contain provider API keys; saves are now atomic and
  restricted to owner-only permissions (`0600` file, `0700` directory on Unix).
- Provider error bodies are no longer deserialized as metadata, and API keys
  remain out of logs.
- Cleanup defaults no longer delete `.nfo` or other metadata files, and same-path
  moves are rejected before any filesystem change.

## [0.1.0] - [2026-10-27]

### Added

- **Rust workspace:** five crates with enforced boundaries —
  `rosey-core` (domain models, parser, planner, scorer, config, doctor),
  `rosey-fs` (scanner, sidecars, mover, journal), `rosey-metadata`
  (TMDB/TVDB providers, DecentDB cache, rate limiting), `rosey-cli`, and
  `rosey-tui`.
- **Offline identification:** filename, folder, season, date, multipart, NFO,
  and companion-file signals; Jellyfin destination naming for movies, episodes,
  multi-episode ranges, and specials.
- **Safe move engine:** dry-run by default, same-volume rename, cross-volume
  copy-verify-delete, conflict policies, sidecar handling, preflight checks,
  and JSON Lines operation journals.
- **Terminal UI and CLI:** scan, identify, plan, move, review, settings, doctor,
  logs/recovery screens; headless `scan`, `identify`, `doctor`, `run`, and
  `missing-by-person` commands with JSON output.
- **Optional online metadata:** TMDB primary and TVDB support, DecentDB-backed
  caching with TTL expiry, rate limiting, and a session-only cache fallback when
  the disk cache cannot open.
- **Automatic identification and review queue:** provider search auto-selection
  for unambiguous movie/show matches, low-confidence items retained for manual
  identification, and a TUI review workflow.
- **Diagnostics and testing:** `rosey-cli doctor`, temporary-directory
  filesystem tests, property-based parser/path tests, and render smoke tests.

### Security

- Online providers are disabled by default, no telemetry is collected, and API
  keys are read only from configuration and are not logged. Destinations are
  sanitized, cleanup is opt-in, and live moves require an explicit opt-out of
  dry-run.
