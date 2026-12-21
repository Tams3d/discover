# Discover

Discover is a fast rust based application launcher made with GPUI

## Privacy

Discover runs entirely on your machine. It has no network features and sends
no telemetry. Everything it stores (index cache, launch history, logs) stays
under `%LOCALAPPDATA%\discover`.

## Shortcuts

- `Ctrl + Space` - show or hide the launcher
- `Up` / `Down` - move the selection
- `Enter` - open the selected item and hide the launcher
- `Ctrl + Enter` - reveal the selected item in Explorer
- `Ctrl + Shift + C` - copy the selected path
- `Escape` - clear the query and hide the launcher
- Mouse hover selects a row, click opens it, and the wheel scrolls a long list

## Internals

- `main.rs` installs the allocator and logging, then calls `app::run`
- `app::run` registers autostart, starts the hotkey thread and opens a hidden launcher window
- The hotkey thread owns `GlobalHotKeyManager`, forwards presses to an async channel and parks in a blocking `GetMessageW` loop
- `ui/launcher.rs` owns the `Index` and the search task; it watches the index generation and re-runs searches after a debounce
- `index/` builds the snapshot: `roots.rs` finds volumes and priority directories, `walk.rs` walks directories, `mft_win.rs` reads the NTFS MFT, `build.rs` applies exclusions and assigns row ids
- `index::Index` swaps immutable snapshots with `ArcSwap`, so the UI never locks the indexer
- `search.rs` scans the snapshot in parallel chunks on its own rayon pool and keeps a bounded top-k
- `cache.rs` persists the compacted snapshot with a rules hash and CRC; `rules.rs` decides what is excluded
- `providers/` holds the app and frecency sources that are merged with file results

## Developer Notes:

- The runtime is event driven: hotkey presses and index updates arrive on channels, search runs as a background task with a debounce, and there are no polling timers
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
- USN records are parsed by a pure parser (`usn.rs`) covered by fixtures and property tests
- scans in parallel with about 2 to 8 workers for multiple drives
- Network drives are skipped by default - only local fixed, removable and RAM disks are indexed
- dynamic window sizing for the search bar and file lists
- The app starts hidden, registers itself for Windows startup in release builds, and closing the window only hides it
