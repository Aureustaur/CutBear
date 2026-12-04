<div align="center">
  <img src="assets/cutbear-logo.jpg" alt="CutBear logo" width="180" />

  # CutBear

  **Standalone sign-vinyl cutting for the PhotoBear workspace**
</div>

CutBear is version 0.1.0 and lives in the
[PhotoBear repository](https://github.com/morganlowe/PhotoBear).

CutBear is the local-first sign-vinyl cutting companion to PhotoBear. It is a
pure-Rust workspace with no accounts, cloud calls, telemetry, or generative AI.
The desktop application uses `eframe`/`egui`; every cutter-facing calculation
also runs headlessly through `cutbear-core` and `cutbear-cli`.

## Workspace

| Crate | Purpose |
| :--- | :--- |
| `cutbear-core` | Geometry cleanup, blade offset and overcut, weeding aids, inside-out ordering, preflight, material presets, PDF and DXF import, HP-GL/GP-GL/DMPL encoders, TCP/CUPS/file transports. No GUI dependency. |
| `cutbear-ui` | Shared cutter panel used by PhotoBear's right dock and the standalone application. |
| `cutbear-app` | Standalone `eframe` shell. The binary is named `cutbear`. |
| `cutbear-cli` | Headless inspection, preflight, protocol export, and TCP/CUPS sending. |

The existing `editor-core` document engine remains separate from the cutter
production layer. This keeps the CAD-like path work testable without a window
and lets PhotoBear and CutBear use the same document model.

## Run

```bash
# Standalone CutBear window
cargo run -p cutbear-app

# Shared panel inside PhotoBear
cargo run -p editor-app
```

At launch, use New Project... to create a blank project from a name and a
physical width and height in millimetres or inches. Add Artwork... then brings
SVG, PDF, DXF, or image files into that project without replacing it.

The PhotoBear release workflow also packages the standalone `cutbear` and
`cutbear-cli` binaries as `cutbear-linux-x86_64.tar.gz`,
`cutbear-windows-x86_64.zip`, and `cutbear-macos-aarch64.zip`. The archives
contain both binaries, this README, and the project license.

From PhotoBear, use File > Open in CutBear to hand off the current project. The
handoff writes a temporary RPSD so vector paths, text layers, and raster artwork
arrive without a flattened export.

## Command Line

```bash
# Inspect a document and list its cuttable layers
cargo run -p cutbear-cli -- inspect artwork.rpsd

# Run preflight and print blocking errors and warnings
cargo run -p cutbear-cli -- preflight artwork.svg

# Compile a protocol stream for archival or manual transfer
cargo run -p cutbear-cli -- encode artwork.svg cut.plt --protocol hpgl
cargo run -p cutbear-cli -- encode artwork.pdf cut.plt --protocol hpgl
cargo run -p cutbear-cli -- encode artwork.dxf cut.plt --protocol hpgl

# Send to a network plotter
cargo run -p cutbear-cli -- send artwork.svg --tcp 192.168.1.50:9100

# Send through a local CUPS raw queue
cargo run -p cutbear-cli -- send artwork.svg --cups cutter-raw

# Send through a serial port
cargo run -p cutbear-cli -- send artwork.dxf --serial /dev/ttyUSB0

# List material starting points and supported protocols
cargo run -p cutbear-cli -- materials
cargo run -p cutbear-cli -- protocols
```

Encode and send accept `--material`, `--passes`, `--offset`, `--overcut`,
`--weed-box`, `--weed-margin`, `--weed-split-horizontal`,
`--weed-split-vertical`, and `--no-order`. The CLI refuses to write or send a
job that has blocking preflight errors.

Material presets are starting points, not certified recipes. Test a scrap
corner before a production run, especially for reflective film and HTV. GP-GL
and DMPL output is marked experimental until it has been verified on hardware.

## Production Pipeline

`cutbear-core` runs the same ordered pipeline for the preview, the desktop
sender, and the CLI:

1. Deduplicate points, remove zero-length paths, close safe contours, and
   simplify with Ramer-Douglas-Peucker.
2. Compensate closed paths for the drag-knife pivot offset and extend the
   overcut past each start point.
3. Sort inner details before outer borders and choose the nearest reasonable
   start point for each path.
4. Add an outer weeding box and horizontal or vertical easy-weed split lines
   only where an empty band exists.
5. Repeat each path for the requested pass count.
6. Run preflight against the selected media and report duplicate, tiny,
   zero-length, open, self-intersecting, and out-of-bounds geometry.

## Current Scope

Implemented in this workspace:

- Standalone app, shared PhotoBear panel, and headless CLI.
- New Project creation and Add Artwork import for blank standalone projects.
- PDF and DXF vector import with warnings for text, images, forms, and
  unsupported DXF entities.
- Direct SVG cutting, raster tracing, selection cuts, copies, mirroring,
  tiling, registration crosses, and the operator-confirmed batch queue.
- Smart cleanup, blade offset, overcut, inside-out ordering, weeding box and
  split lines, material presets, preflight, and multi-pass output.
- Serial HP-GL sending in the app; HP-GL, GP-GL, and DMPL export; TCP and CUPS
  raw sending from the CLI.

Not yet implemented from the product proposal:

- EPS and AI import. PDF import is path-only; text, images, forms, and some
  filters are reported and skipped.
- Boolean weld/subtract/intersect/exclude operations.
- True-shape nesting with part-in-part placement.
- Native USB bulk transfer and live carriage/roll controls.
- Print-and-cut optical registration, barcode recall, job costing, inventory,
  mockups, variable data, and watch folders.

Those gaps are tracked in the
[repository roadmap](https://github.com/morganlowe/PhotoBear/blob/main/ROADMAP.md).

## Verification

The offline quality gate is:

```bash
make gate
cargo fmt --all -- --check
```

No physical cutter is attached to this development machine. Serial output,
force, registration, and multi-machine behavior still need hardware
verification; automated tests cover encoding, geometry, tiling, preflight, and
transport framing.
