# Changelog

All notable changes to Discover are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/) and versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- Global launcher window (`Ctrl+Space`) with app and file search
- Segment-based in-memory index with on-demand path rebuilding
- NTFS MFT indexing with a directory-walker fallback
- Pathless columnar index cache guarded by a rules hash and CRC
- JSON configuration at `%APPDATA%\Discover\config.json`, reloaded at runtime
- Tray menu, single-instance guard and startup toggle
- NSIS installer: per-user install, uninstall entry, optional data removal
- Custom Kode Mono SemiBold icon for the app, tray, installer and uninstaller
- Installer and uninstaller "Star on GitHub" links and privacy disclosures
- Shared `assets/` folder for application and installer artwork
- 1280x640 GitHub social preview artwork in `assets/social-preview.png`

### Changed

- Search runs in parallel chunks on a dedicated thread pool
- Results rank by match tier first, then item signals
- Installer wordmark bitmaps use higher resolution and measured optical centring with a SemiBold initial D to match the icon
- License acceptance and data removal are unchecked opt-in choices
- Desktop shortcut is unchecked by default on new installs and kept in sync on upgrades
- Components page lists optional features by priority and keeps the disabled required entry last
- Search precomputes query character counts before scanning rows

### Fixed

- Components page no longer highlights the first component by default
- Configuration reloads are no longer dropped when the launcher signal channel is busy
- Invalid hotkey or glob patterns in `config.json` fall back to defaults with a problem message
- Index cache saves always match the rules hash of the snapshot; empty rebuilds keep the current index
- Launcher anchors the search bar centre on the monitor under the cursor on every show, so expanding results grow downwards without shifting the bar
- Missing-path status messages expand the launcher instead of being clipped
- In-flight app and launch-history loads can no longer overwrite newer reloads or a frecency clear
- File results with broken paths are skipped and superseded app scans stop early
- Non-ASCII query length checks use characters and repeated query tokens are removed everywhere
- The startup toggle checks that the registry command targets the current executable and supports long paths
- A second launch can no longer signal the show event before the first launch has created it
- Public API docs build without warnings and data paths use `Discover` casing consistently
