# Discover

Discover is a fast rust based application launcher made with GPUI

## Developer Notes:

- Launcher uses polling instead of event driven channels - fine for such a small application, but might change in the future
- If `GlobalHotKeyManager` fails to register, the error is written to the log
- We completely customize the appearance of the window
- The launcher is shown with `Ctrl + Space` - this hotkey may be used elsewhere (like vscode suggestions), and the window stays visible unless the same keys are pressed again
- NTFS MFT based indexing with a directory walker fallback - skips hidden folders, dot folders, `node_modules`, `.gitignore`d files and registry hives
- scans in parallel with about 2 to 8 workers for multiple drives
- dynamic window sizing for the search bar and file lists
