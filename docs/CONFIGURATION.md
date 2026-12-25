# Configuration

Rosey reads `rosey.json` from the platform config directory:

- Linux/macOS: `$XDG_CONFIG_HOME/rosey/rosey.json`, or `~/.config/rosey/rosey.json`
- Windows: `%APPDATA%\rosey\rosey.json`

If the file is missing or invalid, Rosey uses built-in defaults.

## Example

```json
{
  "version": "1.0",
  "paths": {
    "source": "/mnt/incoming",
    "movies": "/mnt/media/Movies",
    "tv": "/mnt/media/TV"
  },
  "ui": {
    "theme": "default",
    "window": {
      "width": 1200,
      "height": 800,
      "maximized": false
    },
    "splitters": {
      "main": [300, 900],
      "vertical": [600, 200]
    }
  },
  "behavior": {
    "dry_run": true,
    "auto_select_green": true,
    "confirm_delete": true,
    "conflict_policy": "skip",
    "auto_delete_patterns": ["sample.mkv", "sample.mp4"]
  },
  "scanning": {
    "concurrency_local": 8,
    "concurrency_network": 2,
    "follow_symlinks": false,
    "enforce_one_media_per_folder": false
  },
  "identification": {
    "use_online_providers": false,
    "confidence_thresholds": {
      "green": 70,
      "yellow": 40
    },
    "prefer_nfo_ids": true,
    "minimum_movie_duration_minutes": 60,
    "movies_always_in_own_directory": false,
    "title_remove_segments": ["fan edit", "director commentary"]
  },
  "providers": {
    "tmdb_api_key": "",
    "tmdb_language": "en-US",
    "tmdb_region": "US",
    "tvdb_api_key": "",
    "tvdb_language": "eng",
    "cache_ttl_days": 30
  },
  "logging": {
    "level": "INFO",
    "file_path": "",
    "max_file_size_mb": 10,
    "backup_count": 5,
    "redact_secrets": true,
    "log_to_console": false
  }
}
```

## Current Support

The TUI reads configured source, movie target, TV target, theme, dry-run mode, confirm-delete mode, conflict policy, scan concurrency, symlink behavior, confidence thresholds, `movies_always_in_own_directory`, `minimum_movie_duration_minutes`, title remove segments, provider settings, and auto-delete patterns. On the Settings screen, use Up/Down to select a field, `e` to edit it, and `w` or `s` to save the runtime snapshot back to `rosey.json`. The Doctor screen reports whether configured paths, provider settings, cache paths, flat-movie directory constraints, and system tools look usable.

The CLI reads configured source and target paths, scan concurrency, symlink behavior, conflict policy, confidence thresholds, identification settings, title remove segments, and provider settings. `rosey-cli doctor` reports configuration and system readiness, with `--json` for machine-readable output. `rosey-cli run --save-config` persists explicitly supplied path arguments. CLI live moves still require `--no-dry-run`; a stored `behavior.dry_run = false` does not make `rosey-cli run` destructive by default.

`rosey-cli run` treats `identification.confidence_thresholds.yellow` as the review threshold: items below it appear under `needs_review` and are not moved. Use `--confidence N` to override the threshold for one run.

With default thresholds, a cleanly parsed title + year (movies) or title + season/episode (episodes) scores 40 and therefore passes the yellow review threshold. Such items are eligible to move without an external ID. Unconfirmed `[tmdbid-*]` path hints do not add points, so they also score 40 and are labelled unconfirmed; only NFO or provider-confirmed IDs reach green. Raise the yellow threshold (or pass a higher `--confidence`) if every move should require confirmation. Live moves are written to a JSON Lines journal and the journal path is reported in both text and `--json` output. The process exits with status 1 when any move fails.

`rosey-cli cache stats` and `rosey-cli cache clear [--expired-only]` inspect and maintain the provider cache. Cache keys include the configured TMDB language/region and TVDB language so changing provider settings does not reuse stale results.

Provider results are cached in `cache/provider_cache.ddb` beside `rosey.json`.
If that cache cannot open, Identify and other provider lookups continue using a
temporary cache for the current operation or batch. The cause and cache path are
logged; results from the temporary cache are not saved between sessions. Older
DecentDB formats require the matching `decentdb-migrate` tool to restore persistent
caching. Put it in `PATH` or set `ROSEY_DECENTDB_MIGRATE` to its executable path.

Rosey preserves the `ui` section when loading and saving config, although the terminal UI does not use desktop window geometry or splitter settings. Those keys are retained for compatibility with the earlier desktop configuration format.

## Reserved keys

The following keys are parsed and preserved but are not currently used by the Rust implementation:

- `ui.window`, `ui.splitters`
- `behavior.auto_select_green`
- `scanning.concurrency_network` (caps bounded concurrent provider lookups during batch planning, clamped to `1..=4`)
- `scanning.enforce_one_media_per_folder`
- `identification.prefer_nfo_ids`
- `logging.redact_secrets` (Rosey does not log provider API keys, so there is nothing to redact today)

Keeping them in the file is safe; removing them is also safe because all config sections use defaults.

## Delete and Cleanup Confirmation

`behavior.confirm_delete` defaults to `true`. When enabled, the TUI asks before `Del` removes a selected item from the Move Plan or deletes a selected scan result's containing directory from disk. When disabled, those plan/scan delete actions happen immediately.

Post-move cleanup (`x` on the Transfer Queue) always shows a confirmation dialog before deleting anything, regardless of `confirm_delete`, and is disabled in dry-run mode. Only files matching `auto_delete_patterns` in the source directories of completed transfers are deleted, followed by empty directories up to the configured source root. The default patterns are `sample.mkv` and `sample.mp4`; cleanup never deletes `.nfo` or `.txt` files unless you add those patterns yourself.

## Logging

Both `rosey-cli` and `rosey-tui` initialize tracing from the `logging` section.

- `level`: Default tracing level. Use `DEBUG` when troubleshooting scans, planning, provider search, deletion, and move behavior.
- `file_path`: When set, logs are appended to this file. Parent directories are created if needed.
- `max_file_size_mb`: At startup, Rosey rotates the configured log file when it is larger than this size.
- `backup_count`: Number of rotated files to keep, using suffixes like `rosey.log.1`.
- `log_to_console`: Used when `file_path` is empty. Console logging is most useful for the CLI; file logging is usually better for the TUI.

`ROSEY_LOG` overrides `logging.level`, and `RUST_LOG` is used as a secondary override. For example:

```bash
ROSEY_LOG=debug cargo run -p rosey-cli -- scan
```

## TUI Theme configuration

The TUI reads the `ui.theme` config key for its built-in palette.

- `default` (default): Rosey default terminal palette.
- `terminal`: Uses ANSI terminal colors with minimal custom RGB styling.
- `high_contrast`: High-contrast palette for low-visibility terminals.
- `no_color`: Disable colors for monochrome environments.
- `rainbow`: Bright multi-color palette.

Set it in `rosey.json`:

```json
"ui": {
  "theme": "rainbow"
}
```

If `ui.theme` contains an unknown value, the TUI falls back to `default` behavior and continues running.
Doctor reports the configured theme as unrecognized.

## Title Cleanup

Rosey removes common release tags and technical markers from parsed titles before matching, including resolution, codecs, sources, bit depth, audio markers, and bracketed release groups. `identification.title_remove_segments` adds your own case-insensitive title fragments to remove after normal cleanup.

```json
"identification": {
  "title_remove_segments": ["fan edit", "director commentary"]
}
```

During planning, movie identification first parses the filename. If the filename does not produce both a title and release year, Rosey tries the containing directory name. With online providers enabled, a movie that has both title and year will be searched against configured providers; Rosey auto-selects the provider identity when the search returns one result or a result exactly matches the parsed title and year.
