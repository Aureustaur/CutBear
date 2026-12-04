# Changelog

All notable changes to **CutBear** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - 2026-12-04

### Added

- A standalone CutBear repository with the `cutbear` desktop application, `cutbear-cli`, the shared `cutbear-ui` workspace, and the `cutbear-core` production layer.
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
