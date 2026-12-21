# Discover

Discover is a fast rust based application launcher made with GPUI

## Developer Notes:

- Launcher uses polling instead of event driven channels - fine for such a small application, but might change in the future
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
- dynamic window sizing for the search bar and file lists
- The app starts hidden, registers itself for Windows startup in release builds, and closing the window only hides it
