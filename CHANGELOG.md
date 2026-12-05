# Changelog

All notable changes to **CutBear** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- EPS and PostScript import. Filled and stroked paths keep their exact cubic
  Bezier curves, so a vector file like `ohgeeze.eps` cuts as drawn instead of
  tracing a raster companion. The page comes from the file's bounding box,
  arcs and rounded corners become curves, `show` text is outlined through the
  font selected by `findfont` as glyph curves, and images, clipping, and
  shadings are reported and skipped. `cutbear-cli inspect` reads the same
  files.

## [0.1.2] - 2026-12-05

### Changed

- Pinned the `editor-core-v1.2.2` engine tag.

### Fixed

- Fixed the Windows installer build by using Inno Setup's `AppSupportURL` directive instead of the unsupported `SupportURL` name.
- Rebuilt the 0.1.1 release as 0.1.2 because the 0.1.1 archives were never published.

## [0.1.1] - 2026-12-04

### Changed

- CutBear now pins the dedicated `editor-core-v1.2.1` engine tag and publishes a compatibility matrix.
- Added mirrored SVG, PDF, DXF, PSD, and RPSD compatibility fixtures shared with PhotoBear.
- Added an upgrade note for users coming from the PhotoBear 1.1.0 combined release.
- Hardened CI with dependency, license, and vulnerability checks; added Dependabot updates and release provenance.

## [0.1.0] - 2026-12-04

### Added

- CutBear now ships from its own repository with independent releases for the desktop app and CLI.
- Independent Linux, Windows, and macOS release archives with the desktop app, CLI, README, license, logo, and SHA-256 manifests.
- A `cutbear-plotter` crate for cut planning, SVG and raster tracing, tiling, serial transport, and cancellable send jobs.
- `cutbear-core` geometry cleanup, blade offset and overcut, inside-out ordering, weeding boxes and easy-weed split lines, material presets, preflight, multi-pass output, and HP-GL/GP-GL/DMPL encoders.
- `cutbear-cli` commands for inspection, preflight, protocol export, serial sending, TCP sending, CUPS raw queues, material presets, and protocol discovery.
- Standalone project creation from a name and physical size in millimetres or inches, plus Add Artwork import for SVG, PDF, DXF, and images.
- PDF and DXF vector import with warnings for unsupported text, images, forms, clipping, and entities.
- Automatic tiling for artwork larger than the cutter media, with overlapping sheets, registration crosses, and an operator-confirmed batch queue.
- Built-in Roland CAMM-1 CM-12, CM-24, and GX-24 profiles plus a custom cutter profile.

### Changed

- Extracted CutBear from the PhotoBear 1.1.0 repository so the editor and cutter can be discovered, downloaded, and versioned independently.
- CutBear now consumes PhotoBear's `editor-core` document engine at the tagged `v1.1.0` release instead of sharing a workspace with the PhotoBear application.
- CutBear releases no longer depend on PhotoBear's release workflow or archive names.

[0.1.0]: https://github.com/morganlowe/CutBear/releases/tag/v0.1.0
[0.1.2]: https://github.com/morganlowe/CutBear/releases/tag/v0.1.2
[0.1.1]: https://github.com/morganlowe/CutBear/releases/tag/v0.1.1
