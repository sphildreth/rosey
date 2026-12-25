# ADR-0011: Automate bulk movie identification and preserve review suggestions

Status: Accepted
Date: 2026-12-25

## Context

Users organizing dozens of movies from a flat downloads/staging directory still hit excessive manual review steps despite ADR-0007 and ADR-0008:

1. `identification.movies_always_in_own_directory` defaulted to `true`, which classified every movie in a multi-file staging directory as `MediaKind::Unknown` (`confidence = 0`) and skipped provider lookup completely.
2. Movie provider auto-search aborted whenever no release year was parsed, even when TMDB/TVDB returned a single unambiguous title or a clear popularity/vote lead.
3. Movie auto-matching required exact ASCII title equality and exact year equality, rejecting ±1 year release-date drift, diacritics (`Amélie` vs `Amelie`), `&` vs `and`, localized `title` vs `original_title`, and filenames with modern release tags (`REMUX`, `AV1`, `HDR10+`, `DoVi`) or unknown trailing `-GROUP` suffixes.
4. Path-embedded `[imdbid-tt...]` tags were extracted as `path_imdbid` hints but never confirmed via TMDB `/find`.
5. Near-miss provider search results were discarded instead of attached to `IdentificationResult`, and the TUI identify loop did not advance across `ManualEditTarget::Planned` items.

## Decision

1. **Default `movies_always_in_own_directory` to `false`.** Flat movie folders now identify as `MediaKind::Movie` out of the box. The setting remains available in `rosey.json` and TUI Settings, and `rosey doctor` warns when `movies_always_in_own_directory` is `true` for a source folder containing multiple direct video files.
2. **Relaxed, provenance-safe movie auto-matching.**
   - Clean up modern codecs/sources and trailing `-GROUP` suffixes preceded by release tokens in `rosey_core::patterns`.
   - Confirm `path_imdbid` via TMDB `/find/{imdb_id}?external_source=imdb_id`.
   - Normalize Latin diacritics and `&`/`and`, and match against both `title` and `original_title`.
   - Search movies even without a parsed year (auto-selecting an unambiguous single hit or an exact-title match with a `>=100` vote count and `>=5x` lead over the runner-up), and fall back to a yearless search when a year-filtered search returns empty to tolerate `±1` year release drift.
3. **Preserve ranked `ProviderSuggestion`s and speed up batches.**
   - When auto-selection cannot pick a single match, attach up to 5 ranked `ProviderSuggestion` entries (`0..=100`) to `IdentificationResult` and TUI `IdentifiedItem`.
   - TUI Plan Preview displays the top suggestion for `needs_review` items, adds `a` (accept selected) and `A` (accept all `>=80%`), pre-populates the identify overlay from suggestions, and continues the apply-and-next loop across planned `needs_review` items.
   - `BatchIdentifier::identify_batch` runs batch identification with bounded concurrency (`concurrency_network.clamp(1, 4)`), backed by a `Mutex`-synchronized `ProviderCache`.

## Consequences

Positive:

- Flat movie staging folders and modern release filenames identify automatically without per-file edits.
- Ambiguous movies retain ranked provider candidates for one-key confirmation in the TUI.
- Batch planning executes provider lookups concurrently within rate limits.

Negative:

- Users who relied on `movies_always_in_own_directory = true` to prevent loose show extras in multi-file folders from being treated as movies must re-enable it explicitly in `rosey.json` or TUI Settings.
- Automatic selection without a year can pick the most popular film of a shared title when a niche remake has few votes; the `>=100` votes and `5x` lead guard limits false positives.

## Validation

- `crates/rosey-core/tests/patterns_tests.rs` and `config_tests.rs` cover modern release-tag cleanup, trailing `-GROUP` removal, and the `movies_always_in_own_directory = false` default.
- `crates/rosey-core/src/doctor.rs` tests cover the flat-movie directory rule warning.
- `crates/rosey-metadata/src/identifier.rs` tests cover no-year movie auto-selection, `±1` year fallback, diacritics/`&`/`original_title` matching, `path_imdbid` confirmation, ranked `suggestions`, and `identify_batch`.
- `crates/rosey-tui/src/app.rs` and `main.rs` tests cover `a`/`A` suggestion acceptance, pre-populated manual identify suggestions, Settings fields, and planned review advancement.
