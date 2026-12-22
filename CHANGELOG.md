# Changelog

All notable changes to Discover are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/) and versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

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
