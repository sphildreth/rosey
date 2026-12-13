# Safety Model

Rosey handles valuable media libraries, so destructive operations must be explicit and recoverable.

## Principles

- Dry-run by default. The TUI and CLI both default to dry-run; the CLI requires `--no-dry-run` for a live move even when config says `behavior.dry_run = false`.
- Preview before execution. The plan is shown before `m`/live execution, and unknown targets are refused rather than treated as self-moves.
- Never delete a source file until cross-volume copies are verified. Same-volume moves use rename; cross-volume moves copy, compare size and content, then delete the source.
- Multi-file media moves are one operation. A failure while moving a sidecar restores every file already moved by that item by moving it back to its original source path.
- Same-volume moves use atomic rename. Cross-volume moves use copy, verify, then delete.
- Operation journals are written before and during destructive steps, and are available to CLI and TUI live moves.
- Cleanup and deletion are explicit, confirmed actions. Cleanup is disabled in dry-run and default patterns only cover sample files.

## Conflict policies

- `skip`: leave the existing destination untouched; the source stays in place.
- `replace`: replace the destination only when explicitly selected. The replaced destination content is not backed up, so prefer `keep_both` when the destination may be valuable.
- `keep_both`: generate suffixes such as `Movie (1).mkv`.

The CLI cannot ask interactively; a configured `ask` policy becomes `skip` for CLI runs. The TUI blocks a live move when `ask` is configured and destination conflicts exist, and asks the user to choose a policy first.

## Rollback

A media move is a sequence of file operations (primary plus sidecars). If a later file fails, Rosey walks the completed moves in reverse and restores each destination to its source path. It never deletes the only surviving copy:

- same-volume rollback renames the destination back to the source;
- cross-volume rollback copies back, verifies size and content, then removes the destination;
- if rollback itself fails, the error is reported and the destination is preserved.

Rollback does not resurrect a destination that a `replace` policy already overwrote. Use `keep_both` or `skip` when existing destinations must be preserved.

## Operation journal

Live CLI and TUI moves write JSON Lines entries (`move_started`, `copy_started`, `copy_verified`, `source_deleted`, `completed`, `failed`, `rolled_back`, `skipped`, `replaced`, `kept_both`). The TUI shows the journal path after a move; the CLI prints it and includes `journal_path` in `--json` output. The Logs / Recovery screen can inspect the last journal.

Each journal entry is flushed and `sync_data` is attempted (best effort). There is no automatic resume yet: recovery is an explicit inspection/manual repair step.

## Dry-run

Dry-run performs no filesystem mutation: it does not create destination directories, write probe files, rename, copy, or delete. It reports `would_move` outcomes.

## Cleanup

`x` on the TUI Transfer Queue shows a confirmation dialog before deleting anything. Only files matching `behavior.auto_delete_patterns` in the source directories of completed live transfers are deleted, then empty directories are removed up to (but never including) the configured source root. Cleanup is skipped when the source root is empty or when no live transfer completed.

## Known limitations

- `replace` is destructive for the existing destination and is not reversible.
- Journal entries are not fsync'd, and interrupted operations are not resumed automatically.
- Destination paths are not currently checked against the full Windows `MAX_PATH` limit; only the filename length is probed.
- Free-space preflight uses `statvfs` on Unix; Windows relies on the copy failure instead.
- Symlinked sidecars are moved as links; cross-volume copies materialize the target content.
