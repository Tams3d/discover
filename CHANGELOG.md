# Changelog

All notable changes to Discover are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/) and versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- Custom Kode Mono SemiBold icon for the app, tray, installer and uninstaller
- Installer and uninstaller "Star on GitHub" links and privacy disclosures
- Shared `assets/` folder for application and installer artwork
- 1280x640 GitHub social preview artwork in `assets/social-preview.png`

### Changed

- Installer wordmark bitmaps use higher resolution and measured optical centring with a SemiBold initial D to match the icon
- License acceptance and data removal are unchecked opt-in choices
- Desktop shortcut is unchecked by default on new installs and kept in sync on upgrades
- Components page lists optional features by priority and keeps the disabled required entry last

### Fixed

- Components page no longer highlights the first component by default

## [0.1.0] - 2026-12-22

### Added

- Global launcher window (`Ctrl+Space`) with app and file search
- Segment-based in-memory index with on-demand path rebuilding
- NTFS MFT indexing with a directory-walker fallback
- Pathless columnar index cache guarded by a rules hash and CRC
- JSON configuration at `%APPDATA%\Discover\config.json`, reloaded at runtime
- Tray menu, single-instance guard and startup toggle
- NSIS installer: per-user install, uninstall entry, optional data removal

### Changed

- Search runs in parallel chunks on a dedicated thread pool
- Results rank by match tier first, then item signals
