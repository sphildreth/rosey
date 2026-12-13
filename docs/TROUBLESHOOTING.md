# Troubleshooting

## Logging

By default Rosey does not write a log file. Set `logging.file_path` in `rosey.json` to capture diagnostics, or run the CLI with `logging.log_to_console = true` (or `ROSEY_LOG=debug`) to see logs on stderr/stdout.

`ROSEY_LOG` overrides `logging.level`; `RUST_LOG` is the secondary override.

## Scans are slow

Likely causes:

- network share latency
- antivirus/indexer activity
- very large directory trees
- excessive metadata lookups
- too much parallelism on NAS/NFS/SMB paths

Mitigations:

- lower `scanning.concurrency_local`
- skip duration probing by using the TUI plan (it skips `ffprobe`) or `IdentifyOptions { skip_duration: true }`
- disable online lookups
- use dry-run and inspect logs

## Moves fail

Likely causes:

- destination permissions
- insufficient free space
- path length limits
- destination conflicts
- network share disconnection
- a sidecar destination is a directory or otherwise unwritable

Rosey reports the source path, destination path, action, and error. A sidecar failure triggers rollback: files already moved for that item are moved back to their source paths. If rollback reports an error, the destination is preserved so no surviving copy is deleted.

Live CLI moves exit with status 1 when any move fails. `rosey-cli run --json` includes `errors` and `journal_path`.

## Provider lookups fail or return no results

- Confirm `identification.use_online_providers = true` and the relevant API key is set.
- `rosey-cli cache stats` shows the cache path and entry counts.
- A failed or unauthorized request is not cached. If old empty results were cached by a previous version, run `rosey-cli cache clear` or `rosey-cli cache clear --expired-only`.
- Cache keys include the configured language/region, so changing those settings uses fresh entries.
- If the disk cache cannot open, Rosey continues with a session-only cache; the warning is written to the configured log.

## The TUI leaves the terminal in a broken state

Rosey installs a panic hook and a drop guard that restore raw mode and the alternate screen on normal exit, errors, and panics. If a hard kill (`SIGKILL`) or terminal crash occurs, run `reset` (or open a new terminal).

## Identification looks wrong

- Check the item's reasons in the plan. Unconfirmed `[tmdbid-*]` path hints are reported as "unconfirmed" and do not raise confidence.
- Items below the review threshold are excluded from moves; use `i` in the TUI or `rosey-cli identify` to inspect them.
- Add an NFO sidecar or enable providers to confirm an ID.
- `identification.title_remove_segments` removes custom fragments before matching.
