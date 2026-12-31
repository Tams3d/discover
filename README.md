# Discover

Discover is a fast Rust-based application launcher built with GPUI

## Privacy

Discover runs entirely on your machine. It has no network features and sends
no telemetry.

## Shortcuts

- `Ctrl + Space` (configurable) - show or hide the launcher
- `Up` / `Down` - move the selection (wraps around)
- `Enter` - open the selected item, clear the query and hide
- `Ctrl + Enter` - reveal the selected item in Explorer
- `Ctrl + Shift + C` - copy the selected path
- `Escape` - hide the launcher (the query is kept for next time)
- Mouse hover selects a row, click opens it, the wheel scrolls a long list

## Where data lives

- `%LOCALAPPDATA%\Discover` - index cache, launch history and logs
- `%APPDATA%\Discover\config.json` - user configuration

## Configuration

Discover reads `%APPDATA%\Discover\config.json` at startup and reloads valid
changes at runtime. The show hotkey, search debounce and result limit, theme
and exclusion rules are configurable. Missing values use defaults. Invalid
JSON, out-of-range values, invalid hotkeys and invalid glob patterns fall back
to the defaults and report the problem at startup; invalid changes during a
reload are logged and ignored.

## How it works

- `main.rs` installs the allocator and logging, then calls `app::run`, which
  takes the single-instance guard, loads the config, and starts the hotkey
  thread and tray icon.
- The launcher window starts hidden and is a tool window: the hotkey shows it,
  closing it only hides it, and it is left out of the taskbar and Alt+Tab.
  Each show anchors the search bar on the monitor under the cursor, centred
  horizontally with the bar centre a third of the way down; expanded results
  grow downwards.
- The UI is event driven. Hotkey presses and index updates arrive on bounded
  channels; search runs as a debounced background task on its own rayon pool.
- `index/` builds the snapshot. `roots.rs` finds volumes and priority
  directories, `walk.rs` walks directories and `mft_win.rs` reads the NTFS MFT
  (with the walker as fallback when the volume is not accessible), `build.rs`
  applies the exclusion rules and assigns row ids, and `delta.rs` turns USN
  journal changes into index deltas.
- The index is a set of immutable segments (keys, parent links, flags, name
  arenas) behind an `ArcSwap` snapshot, so readers never block the indexer.
  Full paths are not stored; they are rebuilt only for rows that get displayed.
- The cache is pathless and columnar, guarded by a CRC and the exclusion rules
  hash of the snapshot it contains. Startup publishes it first, then rescans
  in the background and swaps the fresh index in when it finishes; an empty
  rebuild keeps the previous index.
- Exclusion rules live in `rules.rs`: hidden and dot directories, heavy
  directories (whose row is kept), registry hives and Windows system paths are
  pruned; user document folders are never excluded.
- Search keeps 5 result rows visible, ranks by match tier first and item
  signals second, and matches multi-word queries in any order.
- `providers/` supplies app results (Start Menu, Desktop, and Store apps via
  `shell:AppsFolder`) and frecency ranking; `ranking.rs` owns the tiers and
  scores, `platform/` the Windows integration.

## Development

Requires Windows and the Rust toolchain with the MSVC build tools.

```sh
cargo run
cargo test
cargo bench
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo build --release --locked
cargo doc --no-deps
```

A tag-driven GitHub workflow builds and publishes releases; run those checks
locally before pushing. The installer is built with NSIS through
`installer\build.ps1`. Release history and versioning live in
[CHANGELOG.md](CHANGELOG.md).
