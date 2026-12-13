# Setup

Rosey is a media organizer for Jellyfin.

## Requirements

- Rust 1.100.1 or newer (workspace `rust-version`; required by DecentDB 3.0.0)
- Cargo
- A terminal with ANSI support
- For Windows, Windows Terminal is recommended

## Build

```bash
cargo build --workspace
```

## Test

```bash
cargo test --workspace
```

## Run CLI

```bash
cargo run -p rosey-cli -- scan /path/to/source --json
cargo run -p rosey-cli -- identify "Example.Show.S01E02.mkv" --json
cargo run -p rosey-cli -- doctor
cargo run -p rosey-cli -- run /path/to/source --movies-target /movies --tv-target /tv
```

`scan`, `doctor`, and `run` can use `paths.source` from `~/.config/rosey/rosey.json` when the source argument is omitted.

## Run TUI

```bash
cargo run -p rosey-tui -- /path/to/source /movies /tv
```

The TUI also reads `paths.source`, `paths.movies`, and `paths.tv` from config when those positional arguments are omitted. Use tab `7` for Doctor checks and `o` to refresh them.

Theme selection is controlled in `rosey.json` under `ui.theme`.
Supported values are:

- `default`
- `terminal`
- `high_contrast`
- `no_color`
- `rainbow`

If you set an unknown value, Rosey falls back to `default`; Doctor reports the mismatch.
