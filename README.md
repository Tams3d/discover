# Discover

Discover is a fast rust based application launcher made with GPUI

## Privacy

Discover runs entirely on your machine. It has no network features and sends
no telemetry. The index cache, launch history and logs stay under
`%LOCALAPPDATA%\discover`; the configuration file lives under
`%APPDATA%\discover`.

## Shortcuts

- `Ctrl + Space` - show or hide the launcher
- `Up` / `Down` - move the selection (wraps around)
- `Enter` - open the selected item, clear the query and hide
- `Ctrl + Enter` - reveal the selected item in Explorer
- `Ctrl + Shift + C` - copy the selected path
- `Escape` - hide the launcher (the query is kept for next time)
- Mouse hover selects a row, click opens it, and the wheel scrolls a long list

## Internals

- `main.rs` installs the allocator and logging, then calls `app::run`
- `app/` is the runtime: `mod.rs` wires the window, tray, single instance, hotkey signals and config watcher; `hotkey.rs` owns the global hotkey thread with a blocking message loop
- `ui/launcher/` is the view: `mod.rs` holds the window state, `query.rs` merges provider results, `actions.rs` opens, reveals and copies items
- `index/` builds the snapshot: `roots.rs` finds volumes and priority directories, `walk.rs` walks directories, `mft_win.rs` reads the NTFS MFT and USN journal, `build.rs` applies exclusions and assigns row ids, `delta.rs` turns journal changes into index deltas, `indexer.rs` orchestrates scans and rescans
- `index::Index` swaps immutable snapshots with `ArcSwap`, so the UI never locks the indexer
- `ranking.rs` classifies matches into tiers and turns a tier plus item signals into one score
- `search.rs` scans the snapshot in parallel chunks on its own rayon pool and keeps a bounded top-k
- `cache.rs` persists the compacted snapshot with a rules hash and CRC; `rules.rs` decides what is excluded
- `providers/` holds the app and frecency sources; `providers/apps/packaged.rs` enumerates Store apps through COM
- `identity.rs` is the single place for the app name, paths and file names
- `watcher.rs` coalesces file system events, `tray.rs` owns the tray icon, `single_instance.rs` and `autostart.rs` handle the OS integration
- `config.rs` reads and watches `%APPDATA%\discover\config.json`

## Developer Notes:

- The UI runtime is event driven: hotkey presses and index updates arrive on channels and search runs as a background task with a debounce; background index maintenance uses slow safety-net timers (USN journal checks, periodic rescans and cache saves)
- If `GlobalHotKeyManager` fails to register, the error is written to the log
- We completely customize the appearance of the window
- The launcher is shown with `Ctrl + Space` - this hotkey may be used elsewhere (like vscode suggestions), and the window stays visible unless the same keys are pressed again
- NTFS MFT based indexing with a directory walker fallback - hidden folders, dot folders and heavy directories are pruned, but a pruned directory keeps its own row so it can still be found
- Exclusion rules live in one place (`rules.rs`) and are shared by the walker, the MFT scanner and the cache
- The index is segment based: immutable segments (keys, parents, flags, name arenas) behind an `ArcSwap` snapshot, so readers always see a consistent view without locking
- Full paths are not stored - they are rebuilt from parent links only for the rows that get displayed
- The index cache is pathless and columnar, guarded by a CRC and by the exclusion rules hash; changing the rules discards it and triggers a rescan
- Startup publishes the cache first, then rescans in the background and swaps in the fresh index when it finishes
- Search runs in parallel chunks on a dedicated thread pool with a small top-k per chunk; multi-word queries match tokens in any order
- Results are ranked by match tier first (exact name, exact stem, prefix, word, word prefix, suffix, substring, then scattered multi-token matches), then by item signals; app results sort above files and folders
- Five results are visible at a time; a longer list scrolls and the selection stays in view
- Packaged (Store/UWP) apps are launched by AUMID, and a packaged app is skipped when a Start Menu shortcut already represents it (same name or same executable)
- USN records are parsed by a pure parser (`usn.rs`) covered by fixtures and property tests
- Dependency advisories are not checked by the normal build; run `cargo audit` or `cargo deny check advisories` before a release
- scans in parallel with about 2 to 8 workers for multiple drives
- Network drives are skipped by default - only local fixed, removable and RAM disks are indexed
- dynamic window sizing for the search bar and file lists
- The app starts hidden, registers itself for Windows startup in release builds, and closing the window only hides it
- The tray offers show, config file, data folder, logs, rebuild index, development tools (debug builds) and quit; a second launch just shows the running instance
