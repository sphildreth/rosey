# ADR-0010: Track identification provenance separately from trusted metadata

Status: Accepted
Date: 2026-12-13

## Context

ADR-0006 requires path-embedded `[tmdbid-*]` / `[imdbid-*]` values to stay untrusted until
a provider or cache lookup succeeds, and requires unconfirmed path tags not to inflate
confidence scores. The implementation instead inserted path IDs into the same `tmdbid` /
`imdbid` fields used by the planner and scorer:

- an offline movie in a `[tmdbid-603]` directory scored 70% (Green) with no provider
  confirmation;
- the planner appended `[tmdbid-603]` to the destination folder;
- the scorer labelled the ID as coming from an NFO file.

That made an unverified path hint authoritative for automatic moves.

## Decision

- Path-embedded IDs are stored under `path_tmdbid` and `path_imdbid`, never under the
  trusted `tmdbid` / `imdbid` keys.
- Only an `.nfo` sidecar or a successful provider/cache lookup may set `tmdbid` /
  `imdbid`. Provider confirmation also sets `_source = "identification"`.
- The planner, show builder, and confidence scorer read only the trusted keys. A path
  hint therefore cannot affect destination naming or confidence until it is confirmed.
- The scorer keeps a defensive provenance check: if a future caller sets `_id_source =
  "path"` on a trusted key, the ID earns no points and is reported as unconfirmed.
- The CLI identify JSON exposes `path_tmdb_id` / `path_imdb_id` separately from the
  confirmed `tmdb_id` so automation can see the hint without treating it as fact.

## Consequences

- Offline identification of `[tmdbid-*]` paths no longer auto-moves files; those items
  land in review or lower confidence bands until a provider confirms them. This is the
  behavior described by ADR-0006 and the README.
- Destinations no longer include `[tmdbid-*]` from unconfirmed path hints. Users who
  want the tag in the destination must enable providers (or supply an NFO ID) so the
  identity is confirmed.
- NFO IDs and provider-confirmed IDs keep their existing point values, so confirmed
  results stay Green.
- Golden/parity expectations for path-only identification change; the metadata tests
  assert the unconfirmed hint and the low score explicitly.

## Alternatives considered

- Keep path IDs in `tmdbid` and only suppress scoring: rejected because the planner
  would still propagate an unverified ID into the library layout.
- Keep path IDs for naming but not scoring: rejected as inconsistent with ADR-0006 and
  because show-level assets would need the same unconfirmed ID to stay consistent.
- Require providers for all `[tmdbid-*]` paths: rejected because NFO IDs must keep
  working offline.

## Validation

- `crates/rosey-core/tests/scorer_tests.rs` covers path-only, NFO, and confirmed IDs.
- `crates/rosey-core/tests/identifier_tests.rs` asserts path IDs land in the hint keys.
- `crates/rosey-metadata/src/identifier.rs` tests assert providers-disabled results keep
  the tag unconfirmed and below the Green threshold.
- `crates/rosey-core/src/show_builder.rs` tests assert unconfirmed path IDs do not
  become show metadata.
