# User Guide

Rosey organizes movie and TV files into Jellyfin-friendly folders.

Rosey supports:

- scanning source folders
- identifying movies and TV episodes
- previewing destination paths
- dry-run mode
- safe move/copy operations with rollback and journals
- sidecar, NFO, and show artwork handling
- operation logs and journal inspection
- recovery after failed moves

## Workflow

1. Choose a source folder.
2. Choose Movies and TV target folders.
3. Scan (`s`).
4. Build the plan (`p`).
5. Review confidence and destination paths; fix low-confidence items (`i`) or jump to the next one (`n`).
6. Resolve destination conflicts (`c`).
7. Run a dry-run (`d` toggles; `m` executes the current mode).
8. Execute the move (`m`, then `y` in live mode).
9. Review the Transfer Queue and journal.
10. Optionally clean up moved source folders (`x`, then `y`).

## TUI keys

```text
1-8      Switch screens (Dashboard, Scan, Plan, Transfer, Logs, Settings, Doctor, Help)
s        Scan the source directory
p        Build/refresh the plan (scans first when needed)
m        Execute the plan; live mode asks for confirmation
d        Toggle dry-run mode
c        Cycle conflict policy (Skip -> Replace -> Keep Both; Ask blocks live moves)
/        Filter the plan by title (Esc clears the filter)
i        Manually identify the selected scan result or planned item
n        Jump to the next plan item that needs review
Del      Remove the selected planned item, or delete the selected scan directory
D        In the removal dialog: also delete the source file from disk
x        Preview post-move cleanup; y confirms
r        Inspect the last move journal on Logs / Recovery
o        Refresh Doctor checks
+/-      Adjust the confidence threshold
G        Toggle the TV show group view
e        Edit the selected Settings field
w / s    Save settings on the Settings screen
?        Toggle help
q        Quit (blocked while an operation is running)
```

A filter only affects the plan view. Clear it with `Esc` before pressing `m`; Rosey refuses to move a filtered plan so a filtered view can never silently move the whole library.

## Destructive actions

- `Del` removes a plan item or deletes a scanned file's containing directory. Both ask for confirmation when `behavior.confirm_delete` is enabled.
- In the plan-removal dialog, `D` (not `Del`) deletes the source file from disk. This is intentionally a different key so a repeated `Del` cannot destroy a file.
- `x` cleanup always asks for confirmation and is disabled in dry-run. It only deletes files matching `behavior.auto_delete_patterns` (sample files by default) and empty directories under the source root.
- Live moves are journaled. The journal path is shown after the move.

## Naming goals

Movies:

```text
Movies/Movie Title (Year)/Movie Title (Year).ext
```

TV:

```text
TV/Show Name/Season 01/Show Name - S01E02 - Episode Title.ext
```

Path tags such as `[tmdbid-603]` are preserved as hints, but Rosey only treats the ID as confirmed after an NFO ID or successful provider/cache lookup. Unconfirmed tags do not raise confidence or appear in destination folder names.

## Review queue

Items below `identification.confidence_thresholds.yellow` are marked `~` and excluded from moves. Use `i` to identify them manually, `n` to jump between them, and `+`/`-` to adjust the threshold for the current session.

A cleanly parsed title + year or title + season/episode reaches yellow (40) by default, so well-named files are eligible to move without an external ID. Only NFO/provider-confirmed IDs reach green. Raise the threshold if you want to review every non-confirmed item before moving.
