<div align="center">
  <img src="assets/cutbear-logo.svg" alt="CutBear logo" width="180" height="180" />

  # CutBear

  **Completely local sign-vinyl cutting in Rust. No account, no AI, no nonsense.**
</div>

CutBear is version 1.0.0 and lives in its own repository at
[github.com/morganlowe/CutBear](https://github.com/morganlowe/CutBear).

CutBear 1.0.0 is the first stable release: the local-only cutting workflow,
the Layout & cut screen, saved layouts and the colour queue are now the 1.0
baseline.

CutBear is the completely local sign-vinyl cutting companion to
[ImageBear](https://github.com/morganlowe/ImageBear) (formerly PhotoBear), for signs, decals,
and apparel. It is a pure-Rust workspace with no account, no AI, no cloud calls, and no
telemetry. The desktop application uses `eframe`/`egui`; every cutter-facing calculation
also runs headlessly through `cutbear-core` and `cutbear-cli`.

CutBear uses ImageBear's `editor-core` document engine at the dedicated
`editor-core-v1.2.2` engine tag for RPSD, PSD, SVG, PDF, DXF, and image import.
EPS and PostScript are read by CutBear's own `cutbear-core` importer rather
than the engine, so a vector file like `ohgeeze.eps` cuts its true cubic
curves. Each paint colour becomes its own layer with that fill, so a file drawn
with black letters and a red heart separates into a black job and a red job, and
a white paint that spans the page, or spans all of the painted artwork when the
file declares no `%%BoundingBox`, is recognised as the background and left out
instead of being cut. It does not bundle or launch the ImageBear application. The tagged
engine is fetched by Cargo during a source build.

## Branding

CutBear's current mark is shipped as two layered SVGs:

- [`assets/cutbear-logo.svg`](assets/cutbear-logo.svg) is the primary logo used
  in this README and in the documentation.
- [`assets/cutbear-icon.svg`](assets/cutbear-icon.svg) is the square application
  icon used by the desktop app, portable archives, and package metadata.
- [`assets/cutbear-icon-1024.png`](assets/cutbear-icon-1024.png) is the raster
  source for `packaging/cutbear.ico` and the macOS `AppIcon.icns`; the Debian
  package installs it as the application icon.

Every portable archive includes both SVG files. The Windows installer and macOS
application bundle use native icon formats generated from the 1024 px source
during release packaging.

## Which App Do I Need?

| Goal | Application |
| :--- | :--- |
| Cut vinyl, make signs, or send jobs to a plotter | **CutBear** |
| Edit photos, composites, vectors, text, and animation | **ImageBear** |
| Edit a design and then cut it | Save an RPSD or PSD in ImageBear, then open it in CutBear |

## Coming from ImageBear 1.1.0 (formerly PhotoBear)

ImageBear 1.1.0 included the cutter workspace. CutBear is now a separate
application with its own releases. Download CutBear here; you do not need to
install ImageBear unless you also want to edit the artwork.

Existing ImageBear RPSD and PSD projects open directly in CutBear. There is no
project conversion step. See [COMPATIBILITY.md](COMPATIBILITY.md) for the
engine tag and release matrix.

## Install

Download the latest CutBear build from the
[CutBear Releases page](https://github.com/morganlowe/CutBear/releases).

| Platform | Asset | Run |
| :--- | :--- | :--- |
| Linux x86_64 | `cutbear_1.0.0_amd64.deb` | `sudo apt install ./cutbear_1.0.0_amd64.deb` |
| Linux x86_64 | `cutbear-linux-x86_64.tar.gz` | Extract, then run `./cutbear/cutbear` |
| Windows x86_64 | `cutbear-windows-x86_64-setup.exe` | Run the installer |
| Windows x86_64 | `cutbear-windows-x86_64.zip` | Extract, then run `cutbear.exe` |
| macOS Apple Silicon | `cutbear-macos-aarch64.zip` | Extract `CutBear.app` and drag it to Applications |

Each archive contains the `cutbear` desktop application, `cutbear-cli`, this
README, the project license, and both the CutBear logo and app icon. SHA-256
manifests and build provenance attestations are published beside every archive.

CutBear does not pay for an Apple Developer Program membership, so the macOS
build is unsigned and not notarized. macOS stops the first launch with a
message that Apple could not verify the app. Both ways past it are yours to
choose:

1. In Finder, right-click (or Control-click) `CutBear.app`, choose **Open**, and
   confirm **Open** in the dialog. macOS remembers the choice.
2. Or clear the download quarantine flag once:
   `xattr -dr com.apple.quarantine /Applications/CutBear.app`

What you run is still checkable without a certificate: the archive is built by
the public release workflow from this repository, its SHA-256 is in the
manifest beside the download, and its build provenance can be verified with
`gh attestation verify <archive> --repo morganlowe/CutBear`. The release
workflow can sign and notarize instead if a Developer ID certificate is ever
configured (`.github/scripts/macos-sign-notarize.sh`), but no release is built
that way today. The CLI is the `cutbear-cli` file beside the app in the macOS
archive; it is unsigned too and starts without that prompt, because Gatekeeper
enforces the check on downloaded bundles rather than bare binaries.

## Workspace

| Crate | Purpose |
| :--- | :--- |
| `cutbear-core` | Geometry cleanup, blade offset and overcut, weeding aids, inside-out ordering, preflight, material presets, PDF and DXF import, HP-GL/GP-GL/DMPL encoders, TCP/CUPS/file transports, and USB-serial identity discovery. No GUI dependency. |
| `cutbear-plotter` | Cut planning, SVG and raster tracing, tiling, serial transport, and the cancellable send worker. |
| `cutbear-ui` | The cutter workspace shown by the standalone application. |
| `cutbear-app` | Standalone `eframe` shell. The binary is named `cutbear`. |
| `cutbear-cli` | Headless inspection, preflight, protocol export, and TCP/CUPS/serial sending. |

The CAD-like path and transport work stays testable without a window. The
document model comes from ImageBear's `editor-core` (published upstream as
`photobear-editor-core`); the cutter production
layer is owned by this repository.

## Build From Source

Requirements:

- Rust 1.85 or newer with Cargo (edition 2024)
- Linux: X11 and Wayland development headers
- Windows: MSVC build tools
- macOS: Xcode command line tools

On Debian or Ubuntu, install the Linux windowing dependencies with:

```bash
sudo apt-get install -y \
  libxkbcommon-dev libwayland-dev libx11-dev libxcursor-dev \
  libxrandr-dev libxi-dev libgl1-mesa-dev
```

Clone and run:

```bash
git clone https://github.com/morganlowe/CutBear.git
cd CutBear
cargo run -p cutbear-app --release
```

Cargo fetches the pinned ImageBear `editor-core` tag on the first build. The
desktop binary is written to `target/release/cutbear`.

To use a checkout as the installed app while testing, run
`make install-local` (or `scripts/install-local.sh`). It builds the release
binary and installs it, its menu entry, and its icons under `~/.local`, with no
root needed; `CUTBEAR_PREFIX` and `XDG_DATA_HOME` move that. Re-run it after a
build, or use `scripts/install-local.sh --watch` to reinstall automatically on
every new build until you stop it with Ctrl-C. `--debug` installs the debug
build and `--no-build` installs the binary that is already built.

## Use

At launch, use New Project... to create a blank project from a name and a
physical width and height in millimetres or inches. Add Artwork... then brings
SVG, PDF, AI, DXF, EPS, or image files into that project without replacing it.

Open an ImageBear RPSD or PSD project directly to cut its vector layers, text
layers, and imported SVG paths. Text layers cut the font's true Bezier glyph
outlines, counters included; raster layers reach the blade through Trace
active layer, which traces the layer's cached pixels. Save the project in
ImageBear first, then open the `.rpsd` or `.psd` file here.

Imported artwork often lands on a canvas with wide empty margins. **Trim to
Artwork** in the top bar crops the canvas around the geometry that will be cut,
moving every layer with it, so the sheet matches the artwork; the blade offset
and overcut stay inside the new edge. It measures what the cutter panel will
send: layers set to Ignore keep their margins, scored fold lines count. It is one
undo step, and a project with nothing to cut reports that instead of cropping to
nothing.

Changed projects are autosaved as lossless recovery snapshots after a short
delay, and the project name shows `*` while changes are pending. If CutBear
closes unexpectedly, the next launch restores the snapshot and its original
source path. Closing normally removes the recovery snapshot.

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

# Record the exact stream with its profile, dialect, and serial settings
cargo run -p cutbear-cli -- capture artwork.svg session.capture

# Replay the recorded bytes unchanged, or write them to a file
cargo run -p cutbear-cli -- replay session.capture --tcp 192.168.1.50:9100
cargo run -p cutbear-cli -- replay session.capture --write replayed.plt

# List material starting points and supported protocols
cargo run -p cutbear-cli -- materials
cargo run -p cutbear-cli -- protocols
```

Encode and send accept `--material`, `--passes`, `--offset`, `--overcut`,
`--weed-box`, `--weed-margin`, `--weed-split-horizontal`,
`--weed-split-vertical`, and `--no-order`. The CLI refuses to write or send a
job that has blocking preflight errors.

`capture` records the encoded stream with the profile, dialect, force and
speed, passes, and serial settings; `replay` sends those bytes unchanged, so a
recorded session can be replayed or diffed without hardware. The corpus in
`compatibility/captures` is checked against every encoder in the test suite.

Material presets are starting points, not certified recipes. Test a scrap
corner before a production run, especially for reflective film and HTV. GP-GL
and DMPL output is marked experimental until it has been verified on hardware.

The standalone app can simulate a cut before sending. Simulate in the job
pane runs a cutter head along the selected sheet at its feed rate, draws the
completed path in orange, and shows the elapsed and estimated seconds. The
slider scrubs to any point in the job, and Reset returns to the start. Show
cut order numbers each path and draws travel moves so the order can be checked
before sending.

## Production Pipeline

`cutbear-core` runs the same ordered pipeline for the preview, the desktop
sender, and the CLI:

1. Deduplicate points, remove zero-length paths, close safe contours, and
   simplify with Ramer-Douglas-Peucker.
2. Compensate closed paths for the drag-knife pivot offset and extend the
   overcut past each start point, then weld overlapping closed paths when
   welding is enabled.
3. Sort inner details before outer borders and choose the nearest reasonable
   start point for each path.
4. Add an outer weeding box and horizontal or vertical easy-weed split lines
   only where an empty band exists.
5. Repeat each path for the requested pass count.
6. Run preflight against the selected media and report duplicate, tiny,
   narrow-gap, zero-length, open, self-intersecting, and out-of-bounds
   geometry. Duplicates and self-intersections are found through a bucket
   index rather than every pair, and the correction is applied before the
   media fit is finalized.

## Current Scope

Implemented in this repository:

- Standalone app and headless CLI.
- New Project creation and Add Artwork import for blank standalone projects.
- Separate **Design** and **Layout & cut** screens. Layout & cut draws the whole
  vinyl sheet at true proportions with the pin strips and cut-area border, and
  sets copies across and along, gap, rotation, mirroring, true-shape copies, tile
  overlap, weed box and easy-weed sections. **Cut area follows the artwork** sizes
  the cut area to the artwork, every copy, the gaps and the origin margins, unless
  the size is set by hand; the artwork's own width and height, a ratio lock, and
  inch, millimetre or percentage entry make sizing direct. Every copy is drawn in
  the preview, and named layouts keep their copies, gap, origin, rotation, cut
  area, weeding, vinyl size, cutter, force and speed across a restart.
- Autosave and crash recovery for open projects, with a dirty marker and
  clean-shutdown cleanup.
- PDF, Adobe Illustrator, PostScript/EPS, and DXF vector import with unit
  conversion. EPS paint colours split into one layer per colour, for cutting
  one vinyl per colour, and a full-page white background is skipped. EPS lines,
  curves, and arcs stay exact Bezier anchors, and show
  text follows its findfont font as glyph Bezier anchors, so it cuts as drawn
  instead of as a traced raster. SVG and PDF text is outlined through the
  installed fonts, including rotated text; a missing font is reported and only
  that text is skipped. Images, forms, and clipping are reported.
- A local print-to-CutBear spool. The standalone app watches a per-user
  folder (`CUTBEAR_SPOOL` overrides it) for RPSD, SVG, PDF, AI, DXF, EPS,
  PS, and PSD files. It waits for a stable write, opens only a clean
  project, and moves handled files into `processed` or `failed`.
- A local IPP print endpoint at
  `ipp://127.0.0.1:8631/printers/cutbear` (`CUTBEAR_IPP_ADDR` overrides
  it). It accepts PDF, PostScript, and SVG print jobs, stores the document
  atomically in the spool, and answers with a completed IPP job. Add it as an
  IPP printer, for example with
  `lpadmin -p CutBear -E -v ipp://127.0.0.1:8631/printers/cutbear`.
  Automatic CUPS queue registration, discovery, and raster handoffs are not
  implemented yet.
- USB-serial discovery and reconnect. On Linux, `ttyUSB*` and `ttyACM*`
  nodes carry their vendor/product ids and product name from sysfs into the
  port picker. The list rescans every two seconds, a selected port that
  disappears stays selected, and a worker thread makes three bounded
  attempts to reopen it before reporting failure. The panel stays
  responsive and shows each opening or waiting attempt. A batch sheet that
  loses its port after a flushed path automatically reopens the saved port
  and resumes from that queue checkpoint, up to two times; with no flushed
  path the sheet fails normally. The built-in CAMM-1 profiles can query the
  cutter with the documented `ESC.O` buffer and `ESC.E` error commands and
  show ready, cutting, or fault in the panel; a profile without a documented
  status command says so instead. Other systems keep the serial-path list
  without USB metadata. A direct USB bulk transport is not implemented yet.
- Direct SVG cutting, raster tracing, selection cuts, grid copies,
  true-shape nested copies with quarter-turn rotations, mirroring, tiling,
  registration crosses, and the operator-confirmed batch queue. An SVG clip
  path trims the cut to the visible artwork, with any number of contours,
  concave shapes, holes, and even-odd clip rules, and a mask of fully opaque
  shapes trims it the same way, mask rectangle included; a clip that cannot be
  intersected and a mask that blends or paints with partial alpha are reported
  rather than silently unclipped, and a document that links an external
  stylesheet is reported rather than cut unstyled. A stroke-only SVG path cuts
  as both edges of its visible band, not as a line down the middle. Visible
  through-cut layers can be grouped by fill or stroke colour into one
  operator-confirmed job per colour, with a vinyl swap between jobs, while
  oversized artwork stays with its tiled sheets instead. The canvas zooms to
  the cut geometry and paints each cut layer in its fill colour under the blade
  lines, so a black-and-red design is recognisable at a glance. **Cut all colours**
  queues the whole order in colour order in one click and names each colour and
  its place ("Colour 2 of 2 · Black") at every prompt, so no colour needs
  previewing by hand. Each colour defaults to the layout's copy grid, can request
  1–50 copies, and is previewed with exactly the copies its job will queue. A mixed
  score/cut job uses its own force and speed. An HP-GL profile with two or
  more tool stations sends the score on station 1 and the outline on station
  2 in one automatic stream; a one-station profile queues the tool change and
  waits for confirmation. Custom HP-GL profiles declare 2–8 tool stations.
  Nesting is
  capped at 100 parts and 20,000 points, and a part can nest inside a
  larger closed hole. The panel tracks the loaded roll's width, remaining
  length, and consumption, persists it with the queue, and stops the
  preview when the roll is empty; a stock of separate rolls and offcut
  inventory are not implemented yet.
- Smart cleanup, blade offset, overcut, inside-out ordering, weeding box and
  split lines, material presets, preflight, and multi-pass output.
- Boolean weld, subtract, intersect, and exclude of overlapping closed paths.
  Weld is exposed in the app and as `--weld` in the CLI; subtract, intersect,
  and exclude have controls in the Design panel. Each operation replaces both
  source layers with the combined result.
- A calibration pattern of a ruler, nested squares, cross, and scale bar,
  exported as HP-GL by `cutbear-cli calibrate`, plus a per-machine scale and
  origin correction applied after placement and stored with the job preset.
- Preflight that also measures the gap between non-adjacent segments, so a
  long thin sliver is caught, and that treats near-duplicate paths within a
  configurable tolerance as duplicates.
- Serial sending in the app uses the active machine's declared command
  dialect: HP-GL / CAMM-GL, GP-GL, or DMPL. Export writes the same dialect,
  and the CLI's `--protocol` overrides it for a one-off job.
- Recorded cutter sessions. `capture` writes the exact stream with its
  profile, dialect, tool and serial settings, and `replay` sends it unchanged.
  The `compatibility/captures` corpus is replayed byte-for-byte and compared
  with each encoder in tests; a real capture still needs a physical cutter.
- The standalone app's Save Capture... action writes the same `.capture` file
  from the send panel. It encodes the exact stream the Send button would use,
  including a score-then-cut flow, without opening the port or touching the
  cutter.
- A **Settings** window for the palette (Dark, Midnight or Light), interface
  scale, and panel layout, saved to `ui.json`. The cutter panel has a fixed
  machine/status frame, a Set up / Send / Cut stepper, a pinned footer, and a Send
  stage that reviews the summary, preflight, colours and destination before one
  primary button sends the job.
- A durable send queue. The captured batch, machine, port, and per-sheet
  path checkpoint are saved as `queue.json` in the per-user state directory.
  A restarted app restores the unfinished batch, turns a `Sending` sheet back
  into a waiting sheet, and resumes after the flushed paths instead of
  re-cutting the sheet. A corrupt queue is quarantined for diagnosis so it
  cannot block launch.
- A **Load Image...** button on the standalone welcome screen, opening an
  image as a fresh project and offering the trace-or-keep-raster choice at
  once; the same dialog opens SVG, PDF, AI, DXF, EPS, PS, PSD, and RPSD files
  as projects of their own.
- An About section at the bottom of the CutBear panel showing the running
  version, the git commit and build time of the binary, license, host, cutter
  language, supported imports, and the project link. The standalone welcome
  screen shows the same details before a project is opened, and
  `cutbear --about` prints them in a terminal.
- A recent-job ledger in the CutBear panel. It records finished, failed, and
  cancelled jobs with their path counts and messages, keeps the newest 50, and
  survives a restart with the queue.
- Import limits. The app and CLI refuse an imported file over 64 MiB before
  it is read, including SVG, PSD, raster, PDF/AI, DXF, and EPS/PS. Native
  `.rpsd` projects are not imports and do not get this cap. The in-memory
  importers refuse an oversized buffer. DXF, PDF, and PostScript stop
  collecting at 50,000 paths, so a compact file cannot allocate millions
  before rejection. One DXF path is capped at 250,000 points, checked from
  the declared polyline/spline counts and again as points accumulate, so a
  single formula-heavy path cannot grow past that first. A 20-second
  parser deadline stops a slow parse between chunks of work. SVG and PSD
  run in a child CutBear process that converts them to native RPSD; on the
  same 20-second deadline the app kills and reaps that child, so no parser
  outlives the timeout. A deterministic malformed-input corpus covers
  every vector import entry point, DXF, PDF, PostScript, SVG, and PSD, and
  checks that each returns a result or an error instead of panicking.
- Fail-closed sending. Every job starts with a pen-up, cancellation and
  transport failures make a best-effort `PU;` plus flush, and dropping a
  running job lifts the blade before the worker exits.
- SVG text detection covers `<text>`, `<tspan>`, fallback family lists, and
  inline `style="font-family: ..."`; CSS `<style>` rules and external
  stylesheets are not resolved yet.
- Durable autosaves. Snapshots and source paths are synced before rename;
  stale temporary files are cleaned, and a corrupt snapshot is quarantined
  as `recovery.rpsd.corrupt` instead of blocking startup.
- Reproducible release archives and Debian packages, post-publish checksum
  and archive verification, and Windows/macOS workspace checks in CI.

Not yet implemented from the product proposal:

- True-shape nesting with part-in-part placement.
- Native USB bulk transfer and live carriage/roll controls.
- Print-and-cut alignment from a cutter-mounted camera and its bed
  calibration; a scan of the printed sheet already checks the print's size and
  shape. Barcode recall, job costing, inventory, mockups, variable data, and
  watch folders remain.

Those gaps are tracked in the [roadmap](ROADMAP.md) and the
[product proposal](Product%20Proposal_%20CutBear%20%E2%80%94%20Sign%20Vinyl%20Cutting%20Companion%20to%20ImageBear.md).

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

## Security and Privacy

CutBear has no network client for accounts, telemetry, or updates. The network
transports are limited to the plotter address supplied by the operator. File
parsers and serial/TCP/CUPS transport paths are the highest-risk surfaces.

Report a suspected vulnerability privately through
[GitHub Security Advisories](https://github.com/morganlowe/CutBear/security/advisories/new).

## License

CutBear is released under the [Apache License 2.0](LICENSE).

CutBear is an independent project and is not affiliated with, endorsed by, or
sponsored by Adobe, Roland, or Graphtec. Photoshop and PSD are trademarks of
Adobe Inc.
