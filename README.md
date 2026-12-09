<div align="center">
<a id="readme-top"></a>
<h1>
<img src="assets/cutbear-logo.svg" alt="CutBear" width="440" />
</h1>

**Completely local sign-vinyl cutting in Rust. No account, no AI, no nonsense.**

  [![Version: v1.1.1](https://img.shields.io/badge/Version-v1.1.1-success.svg)](https://github.com/Aureustaur/CutBear/releases)
  [![License: Apache-2.0](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)
  [![Platform: Linux | Windows | macOS](https://img.shields.io/badge/Platform-Linux_%7C_Windows_%7C_macOS-orange.svg)](#install)
  [![Stack: Rust | egui](https://img.shields.io/badge/Stack-Rust_%7C_egui-red.svg)](#architecture--production-pipeline)
  [![Local: No AI | No Telemetry](https://img.shields.io/badge/Local-No_AI_%7C_No_Telemetry-success.svg)](#why-cutbear)

[**Releases**](https://github.com/Aureustaur/CutBear/releases) · [**Report Bug**](https://github.com/Aureustaur/CutBear/issues) · [**Request Feature**](https://github.com/Aureustaur/CutBear/issues) · [**Security**](SECURITY.md)

---

[Why CutBear](#why-cutbear) · [Bear Family](#which-app-do-i-need) · [Architecture](#architecture--production-pipeline) · [Features](#features) · [Install](#install) · [Build](#build-from-source) · [CLI](#command-line) · [Verification](#verification) · [FAQ](#faq) · [Security](#security-and-privacy) · [License](#license--acknowledgements)
</div>

---

CutBear is version 1.1.1 and lives at [github.com/Aureustaur/CutBear](https://github.com/Aureustaur/CutBear). It is the completely local sign-vinyl cutting companion to [ImageBear](https://github.com/Aureustaur/ImageBear) (formerly PhotoBear) for signs, decals, and apparel — a pure-Rust workspace with no account, no AI, no cloud calls, and no telemetry. The desktop application uses `eframe`/`egui`, and every cutter-facing calculation also runs headlessly through `cutbear-core` and `cutbear-cli`.

CutBear uses ImageBear's `editor-core` document engine at the dedicated `editor-core-v2.0.0` engine tag for RPSD, PSD, SVG, PDF, DXF, and image import (fetched by Cargo during a source build; it does not bundle or launch ImageBear). EPS and PostScript are read by CutBear's own `cutbear-core` importer rather than the engine so vector files cut their true cubic curves: each paint colour becomes its own layer with that fill (separating multi-colour artwork into one vinyl job per colour), and a full-page white background — or a white fill spanning all painted artwork when no `%%BoundingBox` is declared — is automatically skipped instead of being cut.

## Which App Do I Need?

CutBear, [ImageBear](https://github.com/Aureustaur/ImageBear), and [InkBear](https://github.com/Aureustaur/InkBear) form the Bear family of local-first creative tools, with separate downloads and release notes:

| Goal                                                                 | Application                                                       |
|----------------------------------------------------------------------|-------------------------------------------------------------------|
| Cut vinyl, make signs, or send jobs to a plotter                     | **CutBear**                                                       |
| Edit photos, composites, vectors, text, and animation                | [**ImageBear**](https://github.com/Aureustaur/ImageBear)          |
| Paint and illustrate with a SAI or Clip Studio Paint style workspace | [**InkBear**](https://github.com/Aureustaur/InkBear)              |
| Edit a design and then cut it                                        | Save an RPSD or PSD in ImageBear, then open it in CutBear         |
| Paint an illustration, refine it, and cut it                         | Save RPSD in InkBear -> edit/text in ImageBear -> open in CutBear |

<details>
<summary><strong>Coming from ImageBear 1.1.0 (formerly PhotoBear) (Click to expand)</strong></summary>

ImageBear 1.1.0 bundled the cutter workspace. CutBear is now a separate application with its own releases; its **Image** page covers ImageBear-style drawing and the focused pixel edits a cutting job needs (light, colour, filters, raster transforms, and canvas crop), while ImageBear remains the full compositing and illustration editor. Existing ImageBear `.rpsd` and `.psd` projects open directly in CutBear with no project conversion step. See [COMPATIBILITY.md](COMPATIBILITY.md) for the engine tag and release matrix.

</details>
---

## Why CutBear?

Plotter software often locks users into proprietary dongles, cloud subscriptions, or opaque Windows-only drivers. CutBear takes the opposite approach:

> **Core Philosophy:** Deterministic local geometry cleanup + blade-aware nesting & preflight + direct HP-GL / GP-GL / DMPL output.

* **Local and air-gap friendly:** Zero accounts, zero telemetry, zero generative AI, and zero update clients. Network transports reach only the plotter address you configure.
* **True production pipeline:** Drag-knife blade offset, overcut, inside-out path ordering, weeding boxes/splits, preflight checks, and protocol encoders run identically in the GUI preview, desktop sender, and `cutbear-cli`.
* **Multi-format vector & Bear-family parity:** Open `.rpsd` and `.psd` directly from ImageBear alongside SVG, PDF, AI, EPS/PostScript, DXF, or traced raster artwork.
* **Fail-closed hardware control:** Every job starts with a pen-up, cancellation or transport errors issue a best-effort `PU;` + flush, and durable `queue.json` checkpoints let multi-sheet jobs resume cleanly after interruptions.

---

## Architecture & Production Pipeline

`cutbear-core` runs one ordered geometry and preflight pipeline shared across the interactive preview, desktop sender, and headless CLI:

```mermaid
flowchart TD
    In["Inputs<br/>(RPSD, PSD, SVG, PDF/AI, EPS/PS, DXF, Raster)"] --> Core["editor-core (v1.2.2) &amp; cutbear-core Importers"]
    Core --> Pipe["6-Step Pipeline<br/>(Cleanup -> Offset/Overcut/Weld -> Order -> Weed -> Passes -> Preflight)"]
    Pipe --> Plotter["cutbear-plotter<br/>(Nesting, Tiling, Roll Tracking &amp; Send Worker)"]
    Plotter --> Enc["Protocol Encoders<br/>(HP-GL / CAMM-GL, GP-GL, DMPL)"]
    UI["cutbear-ui / cutbear-app<br/>(eframe/egui Image &amp; Cut UI + Spool/IPP)"] --> Plotter
    CLI["cutbear-cli<br/>(Headless Inspect, Preflight, Encode, Send, Replay)"] --> Plotter
    Enc --> Out["Outputs<br/>(USB-Serial, TCP, CUPS Raw, .capture, File)"]
```

### Workspace Crates

| Crate             | Purpose                                                                                                                                                                                                                                    |
|-------------------|--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------|
| `cutbear-core`    | Geometry cleanup, blade offset and overcut, weeding aids, inside-out ordering, preflight, material presets, PDF/DXF/EPS import, HP-GL/GP-GL/DMPL encoders, TCP/CUPS/file transports, and USB-serial identity discovery. No GUI dependency. |
| `cutbear-plotter` | Cut planning, SVG and raster tracing, true-shape nesting, tiling, serial transport, and cancellable send worker.                                                                                                                           |
| `cutbear-ui`      | The Image and Cut screens shown by the standalone application.                                                                                                                                                                 |
| `cutbear-app`     | Standalone `eframe` shell (binary named `cutbear`).                                                                                                                                                                                        |
| `cutbear-cli`     | Headless inspection, preflight, protocol export, `.capture` record/replay, calibration, and TCP/CUPS/serial sending.                                                                                                                       |

`editor-core` (published upstream as `photobear-editor-core`) supplies the shared document model; the cutter production layer is owned entirely by this repository.

<details>
<summary><strong>Six-Step Geometry < /> Preflight Pipeline (Click to expand)</strong></summary>

1. Deduplicate points, remove zero-length paths, close safe contours, and simplify with Ramer-Douglas-Peucker.
2. Compensate closed paths for the drag-knife pivot offset and extend the overcut past each start point, then weld overlapping closed paths when welding is enabled.
3. Sort inner details before outer borders and choose the nearest reasonable start point for each path.
4. Add an outer weeding box and horizontal or vertical easy-weed split lines only where an empty band exists.
5. Repeat each path for the requested pass count.
6. Run preflight against the selected media (reporting duplicate, tiny, narrow-gap, zero-length, open, self-intersecting, and out-of-bounds geometry using bucket-indexed duplicate/intersection checks) before finalizing media fit.

</details>
<div align="right"><a href="#readme-top">↑ Back to top</a></div>

---

## Features

CutBear 1.1.1 keeps the local-only cutting baseline across four subsystems:

<details open>
<summary><strong>1. Image < /> Cut Workspace</strong></summary>

* **Separate Image and Cut screens:** Image handles artwork, booleans, and layer roles; Cut draws the vinyl sheet at true proportions with pin strips, cut-area border, copy grid, gap, rotation, mirroring, true-shape copies, tile overlap, weed box, and easy-weed splits. **File > Export Artwork SVG...** writes the design itself as editable millimetre-scale paths, one copy at its true size, while **Export Cut Job SVG...** writes the laid-out cut outlines, while **Export Cutter File...** writes HPGL, GPGL, or DMPL for the machine; there is no web or flattened-image export.
* **Canvas setup for signs and decals:** **New Project** starts with a preset
  canvas — decal 4 × 6 in, bumper sticker 3 × 8 in, small sign 12 × 18 in,
  yard sign 18 × 24 in, storefront sign 24 × 36 in, banner 24 × 48 in, or
  Custom —   drawn as a live outline at its real proportions, with
  Portrait/Landscape and millimetre or inch entry. A **Detail** setting chooses
  1, 2, 4, or 8 pixels per millimetre (Detail, 4 px/mm, is the default) so a
  placed photo keeps detail when it is traced; a canvas above 24 MP or 16,384
  px on an edge disables **Create** with the reason. The new canvas opens on
  the Image screen at that physical size (rounded to whole millimetres).
* **Direct Sizing & Trim to Artwork:** **Cut area follows the artwork** sizes the cut area automatically around artwork, copies, gaps, and margins unless set manually (with ratio lock and `in` / `mm` / `%` entry). **Trim to Artwork** crops wide empty margins in one undo step while keeping blade offset and overcut inside the edge.
* **Artwork tools, then cutting:** the left rail is an icon-only ImageBear-style tool column rather than a row of letters. **Select**, **Pen**, **Rectangle**, **Ellipse**, and **Type** draw and edit vectors with V/P/R/O/T shortcuts, while **Marquee**, **Brush**, **Eraser**, **Eyedropper**, **Fill**, and **Smart fill** paint pixels with M/B/E/I/G/H — Smart fill reads the visible artwork as its boundary and closes small gaps first, so filling line art on another layer colours inside the outlines instead of flooding the whole layer. The right dock leads with ImageBear's **Color** block — a live colour well and twelve swatches — above the **Layers**, **Object**, **Type**, **Image**, **Paths**, and **Print** pages, with Layers open by default. The Pen adds corner points, clicking its first point closes a filled shape, and double-clicking finishes an open cut line; Rectangle and Ellipse drag out filled layers. Type places a live text layer where you click or drag on the same white sheet; a drag smaller than one line places point text instead of a clipping box, and the view no longer refits to the new letters. The Type page adds a fill colour well with the paint swatches, a rotation angle about the text's own centre, optional area text in a box with a width that wraps and a height that clips (drag one out with the Type tool and see the box preview while dragging; the cut clips the letters on the same edges), bold, italic, left/centre/right alignment, line height, and an arc bend alongside a larger installed-font list. A resizable brush cursor and `[` / `]` brush sizing remain available. The brush uses the bundled engine's twelve named presets in a preview picker beside the brush name (grouped General, Calligraphy, and Dry Media, with size and hardness at its foot), tip shapes, 27 blend modes, size, hardness, opacity, flow, spacing, smoothing, and scatter; eraser strokes lift pixels, the eyedropper samples the composite, and the paint bucket honours tolerance, contiguous mode, opacity, and the pixel selection. The canvas is the whole sheet (not the layer's tight ink bounds), so the first dab, erasing to empty, and painting into transparent margins never re-fit or shift the view. It shows the engine's visible composite — raster, vector, text, opacity, blend modes, masks, and adjustment layers — while brush and fill edits target the active raster. **+ Paint layer** in Layers adds a transparent raster layer for multi-layer artwork, and the Layers header carries the active layer's blend mode and opacity (one undo step per opacity drag). Both are labelled canvas-composite-only for cutting: raster tracing follows the active layer's raw pixels, so fading or blending a layer changes the canvas composite but not the cut outline. Selections are outlined by their real contour, including added and subtracted islands. Each brush or eraser drag is one undo step, a live stroke repaints through a reduced-size proxy only on very large images when no other visible layer would disappear, settles at native pixels on release, and a click the pixel selection refuses is reported in the status bar instead of failing silently. **Send to cut →** in the options bar leaves the artwork canvas for **Cut** when it is time to trace and send; it is disabled while an unapplied adjustment or filter preview is visible, so the cutter cannot receive the unedited pixels by accident. The menus follow the same order: File, Edit, Image, Layer, Select, Filter, View, and Help.
* **Vector drawing, type, and layers:** the Image canvas is also a vector workspace. The Select tool picks paths, type, and images directly; the Pen and shape tools add editable vector layers; and Type adds live text with installed fonts, fill colour, rotation, wrapping, bold, italic, alignment, line height, tracking, and arc warping, convertible to outlines for cutting. The Type page also carries the engine's non-destructive layer effects — a stroke with an outside, centre, or inside edge, a drop shadow, and an outer glow, each with its own colour and size in millimetres — which preview as you drag and undo as one step; they render on the canvas, and the stroke and shadow also cut — the stroke widens the letters' cut outline (outside by its full width, centre by half, inside stays on the letters) and the shadow adds an offset copy of it, while the glow stays a canvas-only effect. The Layers page keeps the full stack, pull-down colour, blend, opacity, visibility, reorder, and delete controls together.
* **Image workspace with real pixel edits:** the **Image** page opens the visible layer composite on a white vinyl sheet instead of the cutter paths, with the active raster as the paint target; **View → White canvas** swaps the paper for the transparency checkerboard. The sheet has millimetre or inch rulers on by default (a 1/2/5 step that stays readable at every zoom, with a cyan pointer mark), cyan guides dragged from either ruler (Alt-drag to move, drop on a ruler to delete, View → Guides or Ctrl+;), an optional grid, fit and 100% views (native pixels up to 24 MP), wheel zoom, Space-drag, middle-drag, the **Hand** tool, the **Zoom** tool (Z), and a drag marquee with Shift-add and Alt-subtract selection; right-clicking the canvas opens Undo, selection, zoom, view, and tool-setting commands. Select all and Deselect sit in the inspector. These selections limit pixel edits only and never change the cut source. It applies the bundled `editor-core` adjustments (brightness/contrast, exposure, hue/saturation, vibrance, black & white, shadows/highlights, threshold, posterize, invert, desaturate) and filters (Gaussian blur, sharpen, unsharp mask, vignette, mosaic, noise, emboss, find edges); scales, rotates, and flips image pixels; and turns, flips, or crops the whole sheet. Moving an adjustment or filter slider previews the result live on the canvas without changing the document, and choosing a preset previews it immediately, including slider-free Invert and Find Edges; large full-image drags and large rectangular selections use a reduced-size preview that settles on exact pixels when released, while small or free-form selections preview at full resolution; if another visible layer contributes pixels, the preview stays full-size so no layer disappears during the drag. **Apply** commits that preview as one undo step; only the matching tool's Apply is enabled while a preview is visible, changing tools or inspector pages cancels it, saving while it is visible writes the committed pixels with a note that the preview was not applied, and export waits for Apply or Cancel. Every operation is one undo step, and the cut preview returns as soon as another inspector page is open. The cut source remains the active layer, which the artwork options row says before **Send to cut**; when the pixels are final, trace them from **Cut → Source → Active layer trace** or choose another source there.
* **Named Layouts & Persistent Roll Tracking:** Named layouts preserve copies, gap, origin, rotation, cut area, weeding, vinyl size, cutter, force, and speed across restarts. The panel tracks loaded roll width, remaining length, and consumption with the queue.
* **Load Image Welcome Flow & Settings:** **Load Image...** on the welcome screen opens rasters with an immediate trace-or-keep choice, or opens SVG, PDF, AI, DXF, EPS, PS, PSD, and RPSD projects. **Settings** configures Dark, Midnight, or Light palettes, interface scale, and panel layout (`ui.json`).
* **Autosave, Crash Recovery & Job Ledger:** Modified projects show `*` and autosave lossless recovery snapshots (`recovery.rpsd.corrupt` quarantine if damaged). An About section and `cutbear --about` report version, git commit, and build time, and a recent-job ledger retains the newest 50 finished, failed, and cancelled jobs.

</details>
<details>
<summary><strong>2. Vector < /> Format Importers (64 MiB < /> Resource Guards)</strong></summary>

* **ImageBear RPSD & PSD:** Open `.rpsd` and `.psd` projects directly to cut vector paths, true Bezier glyph outlines for text layers (counters included), and imported SVG paths, or trace raster layers with **Trace active layer**.
* **SVG:** Supports direct cutting, `<text>` / `<tspan>` / inline `font-family` glyph outlining through installed fonts, stroke-only bands cut along both edges, multi-contour/concave/even-odd clip paths, and opaque masks (reporting unsupported blended masks or external stylesheets clearly).
* **PDF, Adobe Illustrator & DXF:** Full vector import with unit conversion and installed-font text outlining (including rotated text).
* **EPS & PostScript:** Preserves exact Bezier anchors and `findfont` glyph outlines, splits paint colours into one cut layer per colour, and skips full-page white backgrounds.
* **Parser Limits & Subprocess Isolation:** Imported files (non-RPSD) are capped at **64 MiB**, DXF/PDF/PostScript stop at **50,000 paths**, DXF paths cap at **250,000 points**, and a **20-second deadline** stops slow parses (with SVG and PSD conversions isolated in a reaped child process). Tested against a malformed-input corpus across every vector importer.

</details>
<details>
<summary><strong>3. Cut Planning, Nesting, Booleans < /> Simulation</strong></summary>

* **Boolean Operations:** Weld (app + `--weld` CLI), subtract, intersect, and exclude overlapping closed paths directly in the Image panel.
* **Multi-Colour & Multi-Station Workflows:** **Cut all colours** queues every colour layer in order in one click with per-job vinyl-swap prompts ("Colour 2 of 2 · Black") and 1–50 copies per colour. Mixed score/cut jobs use dedicated force/speed, sending automatically on 2–8 tool station HP-GL profiles or pausing for tool changes on single-station cutters.
* **True-Shape Nesting & Tiling:** Capped at 100 parts and 20,000 points, including nesting inside larger closed holes, plus quarter-turn rotations, mirroring, tiling, and registration crosses.
* **Cut Simulation & Calibration:** **Simulate** animates the cutter head along the sheet in orange with elapsed/estimated seconds and a scrub slider; **Show cut order** numbers paths and draws travel moves. `cutbear-cli calibrate` exports an HP-GL calibration pattern paired with per-machine scale and origin corrections.

</details>
<details>
<summary><strong>4. Plotter Transports, Print Spool < /> Fail-Closed Sending</strong></summary>

* **Protocols:** HP-GL / CAMM-GL, GP-GL, and DMPL (GP-GL and DMPL are marked experimental pending hardware verification), selectable per machine or overridden via `--protocol`.
* **USB-Serial Discovery & Reconnect:** On Linux, `ttyUSB*` and `ttyACM*` nodes show vendor/product IDs and product names from sysfs, rescan every 2 seconds, attempt bounded reconnects, and resume interrupted batch sheets from flushed path checkpoints (`queue.json`). Built-in CAMM-1 profiles query `ESC.O` buffer and `ESC.E` error status.
* **Network, CUPS &** `.capture` **Record/Replay:** Send via TCP (`host:port`), local CUPS raw queues, or record/replay exact `.capture` streams (GUI **Save Capture...** or CLI `capture` / `replay`, verified byte-for-byte against `compatibility/captures`).
* **Local Print Spool & Loopback IPP Endpoint:** Watches a per-user spool (`CUTBEAR_SPOOL`) for incoming RPSD, SVG, PDF, AI, DXF, EPS, PS, and PSD files, and exposes a loopback-only IPP printer endpoint at `ipp://127.0.0.1:8631/printers/cutbear` (`CUTBEAR_IPP_ADDR`).
* **Fail-Closed Sending:** Every job begins with pen-up; cancellation, errors, or dropped workers issue a best-effort `PU;` + flush to lift the blade.

</details>
### Roadmap & Planned Features

Features from the product proposal not yet implemented — including full part-in-part nesting improvements, native USB bulk transfer with live carriage/roll controls, cutter-camera print-and-cut alignment, barcode recall, job costing, inventory, mockups, variable data, and watch folders — are tracked in [ROADMAP.md](ROADMAP.md) and [docs/proposals/cutbear-product-proposal.md](docs/proposals/cutbear-product-proposal.md).

<div align="right"><a href="#readme-top">↑ Back to top</a></div>

---

## Install

### Prebuilt Releases

Download the latest build from the [**GitHub Releases**](https://github.com/Aureustaur/CutBear/releases) page:

| Platform                   | Asset                              | Run                                               |
|----------------------------|------------------------------------|---------------------------------------------------|
| Linux x86_64 (`.deb`)      | `cutbear_1.1.1_amd64.deb`          | `sudo apt install ./cutbear_1.1.1_amd64.deb`      |
| Linux x86_64 (Tarball)     | `cutbear-linux-x86_64.tar.gz`      | Extract, then run `./cutbear/cutbear`             |
| Windows x86_64 (Installer) | `cutbear-windows-x86_64-setup.exe` | Run the installer                                 |
| Windows x86_64 (Portable)  | `cutbear-windows-x86_64.zip`       | Extract, then run `cutbear.exe`                   |
| macOS Apple Silicon        | `cutbear-macos-aarch64.zip`        | Extract `CutBear.app` and drag it to Applications |

Each archive includes the `cutbear` desktop application, `cutbear-cli`, this README, the project license, and both the CutBear logo and app icon. SHA-256 manifests and build provenance attestations are published beside every archive.

<details>
<summary><strong>macOS Gatekeeper Launch < /> Build Provenance Verification (Click to expand)</strong></summary>

CutBear is unsigned and not notarized on macOS. On first launch, choose one of:

1. In Finder, right-click (or Control-click) `CutBear.app`, choose **Open**, and confirm **Open** in the dialog.
2. Or clear the download quarantine flag once:

   ```sh
   xattr -dr com.apple.quarantine /Applications/CutBear.app
   ```

`cutbear-cli` beside the app in the macOS archive runs without that prompt. Verify any release archive's SHA-256 manifest or build provenance with:

```sh
sha256sum -c SHA256SUMS.txt
gh attestation verify <archive> --repo Aureustaur/CutBear
```

</details>
---

## Build From Source

### Prerequisites

* **Rust** `1.85` or newer with Cargo (edition 2024)
* **Linux:** X11 and Wayland development headers

  ```bash
  sudo apt-get install -y \
    libxkbcommon-dev libwayland-dev libx11-dev libxcursor-dev \
    libxrandr-dev libxi-dev libgl1-mesa-dev
  ```
* **Windows:** MSVC build tools
* **macOS:** Xcode command line tools

### Build and Run

```bash
git clone https://github.com/Aureustaur/CutBear.git
cd CutBear
cargo run -p cutbear-app --release
```

Cargo fetches the pinned ImageBear `editor-core` tag (`editor-core-v2.0.0`) on the first build. The desktop binary is written to `target/release/cutbear`.

<details>
<summary><strong>Local Desktop Integration (`make install-local`) < /> Brand Assets (Click to expand)</strong></summary>

#### Per-User Desktop Install

Run `make install-local` (or `scripts/install-local.sh`) to build the release binary and install the binary, desktop entry, and icons under `~/.local` without root (`CUTBEAR_PREFIX` and `XDG_DATA_HOME` override the targets). Use `scripts/install-local.sh --watch` to reinstall automatically after every build until `Ctrl-C`, `--debug` for debug builds, or `--no-build` to install an existing binary.

#### Brand Assets

CutBear ships layered SVGs (`assets/cutbear-logo.svg`, `assets/cutbear-icon.svg`) and a 1024 px PNG source (`assets/cutbear-icon-1024.png`) used to generate `packaging/cutbear.ico` and macOS `AppIcon.icns` during release packaging.

</details>
<div align="right"><a href="#readme-top">↑ Back to top</a></div>

---

## Usage & Command Line

### Quick Desktop Workflow

1. Click **New Project...** to create a sheet from a name and physical dimensions (`mm` or `in`), or **Load Image...** / **Open** to load SVG, PDF, AI, DXF, EPS, PS, `.rpsd`, or `.psd` files.
2. In **Image**, assign layer roles (cut, score, ignore), trace raster layers, run booleans, or **Trim to Artwork**.
3. Switch to **Cut**, configure copies, rotation, mirroring, weeding, and material preset, preview cut order or **Simulate**, and send via **Set up -> Send -> Cut**.

### Command Line

```bash
# Inspect a document and list its cuttable layers
cargo run -p cutbear-cli -- inspect artwork.rpsd

# Run preflight and print blocking errors and warnings
cargo run -p cutbear-cli -- preflight artwork.svg

# Compile a protocol stream for archival or manual transfer
cargo run -p cutbear-cli -- encode artwork.svg cut.plt --protocol hpgl
cargo run -p cutbear-cli -- encode artwork.pdf cut.plt --protocol hpgl
cargo run -p cutbear-cli -- encode artwork.dxf cut.plt --protocol hpgl

# Send to a network, CUPS, or USB-serial plotter
cargo run -p cutbear-cli -- send artwork.svg --tcp 192.168.1.50:9100
cargo run -p cutbear-cli -- send artwork.svg --cups cutter-raw
cargo run -p cutbear-cli -- send artwork.dxf --serial /dev/ttyUSB0

# Record and replay exact cutter streams
cargo run -p cutbear-cli -- capture artwork.svg session.capture
cargo run -p cutbear-cli -- replay session.capture --tcp 192.168.1.50:9100
cargo run -p cutbear-cli -- replay session.capture --write replayed.plt

# Export calibration sheet, list materials, and list protocols
cargo run -p cutbear-cli -- calibrate cal.plt
cargo run -p cutbear-cli -- materials
cargo run -p cutbear-cli -- protocols
```

`encode` and `send` accept `--material`, `--passes`, `--offset`, `--overcut`, `--weed-box`, `--weed-margin`, `--weed-split-horizontal`, `--weed-split-vertical`, `--weld`, and `--no-order`. The CLI refuses to write or send jobs with blocking preflight errors.

> **Hardware Note:** Material presets are starting points, not certified recipes — test a scrap corner before production runs (especially reflective film and HTV). GP-GL and DMPL output remain marked experimental pending hardware verification.

---

## Verification

```bash
make gate
cargo fmt --all -- --check
```

Automated tests cover geometry cleanup, encoding (`compatibility/captures` byte-for-byte replay), tiling, nesting, preflight, malformed inputs, and transport framing. Physical serial output, force/speed tuning, registration, and multi-machine behavior still require hardware verification on a connected plotter.

<div align="right"><a href="#readme-top">↑ Back to top</a></div>

---

## FAQ

<details>
<summary><strong>Does CutBear connect to the internet or bundle AI features?</strong></summary>

No. CutBear has zero accounts, zero telemetry, zero update client, and zero AI. Network transports connect strictly to the plotter address you enter, and the optional print-to-CutBear IPP endpoint binds only to loopback (`127.0.0.1:8631`).

</details>
<details>
<summary><strong>Do I need to install ImageBear or InkBear to use CutBear?</strong></summary>

No. CutBear is completely standalone. If you already use [ImageBear](https://github.com/Aureustaur/ImageBear) or [InkBear](https://github.com/Aureustaur/InkBear), CutBear opens their `.rpsd` and `.psd` files directly without any conversion step.

</details>
<details>
<summary><strong>Why are GP-GL and DMPL marked experimental?</strong></summary>

HP-GL / CAMM-GL, GP-GL, and DMPL encoders are covered by automated protocol framing and `.capture` replay tests, while no physical cutter is attached to the development machine. Always run a pen or scrap-corner test when trying GP-GL or DMPL on hardware.

</details>
<details>
<summary><strong>How do I verify an unsigned macOS download or release archive?</strong></summary>

Every release publishes `SHA256SUMS.txt` and GitHub build provenance attestations (`gh attestation verify <archive> --repo Aureustaur/CutBear`). On macOS, right-click `CutBear.app` -> **Open** (or run `xattr -dr com.apple.quarantine /Applications/CutBear.app`) once to allow the unsigned bundle.

</details>
---

## Contributing

Bug reports, hardware protocol captures, and pull requests are welcome at [github.com/Aureustaur/CutBear](https://github.com/Aureustaur/CutBear).

1. Fork the repository and create a feature branch.
2. Keep `cutbear-core` strictly free of GUI dependencies and match [COMPATIBILITY.md](COMPATIBILITY.md) when updating `editor-core`.
3. Run `make gate` and `cargo fmt --all -- --check` before opening a Pull Request against `main`.

## Security and Privacy

CutBear has no network client for accounts, telemetry, or updates. Network transports are limited to the plotter address supplied by the operator, and the IPP print endpoint is bound to loopback (`127.0.0.1`) with no authentication. File parsers (`RPSD`, `PSD`, `SVG`, `PDF`, `DXF`, `EPS`) and serial/TCP/CUPS transport paths are the highest-risk surfaces.

Report a suspected vulnerability privately through [GitHub Security Advisories](https://github.com/Aureustaur/CutBear/security/advisories/new). See [SECURITY.md](SECURITY.md) for supported versions and scope.

---

## License & Acknowledgements

Copyright © 2026 **Aureus K'Tharr**. Licensed under the [**Apache License, Version 2.0**](LICENSE).

CutBear is an independent project and is not affiliated with, endorsed by, or sponsored by Adobe, Roland, or Graphtec. Photoshop and PSD are trademarks of Adobe Inc.

<details>
<summary><strong>View Full Acknowledgements, AI Collaborators &amp; Open-Source Stack (Click to expand)</strong></summary>

### Primary Author & Systems Architecture

* **Morgan Lowe** — Creator, systems architecture, geometry/plotter pipeline design, multi-platform packaging, and engineering direction.
* **Aureus K'Tharr** — Testing, packaging, and UI engineering.

### AI Model Collaborators

*Note: CutBear itself ships with zero AI, ML inference, or cloud calls. The models below assisted during development and verification only.*

* **Google Gemini Models** — Google Antigravity agentic orchestration, Gemini Pro and Gemini Flash for architectural reasoning, geometry pipeline design, and verification workflows.
* **OpenAI ChatGPT & Codex CLI** — Systems engineering, protocol encoder hardening, refactoring, and core implementation.
* **Anthropic Claude Models** — Deep analytical reasoning, architectural synthesis, and test scaffolding.
* **Proton Lumo** — Privacy-first collaborative peer and debugging partner.
* **Local Ollama Models** — `llama3.2:3b`, `qwen2.5-coder:7b`, and `qwen2.5-coder:14b` running offline on local hardware for code review, test scaffolding, and syntax verification.

### Core Technologies, Languages & Runtimes

* **Rust Ecosystem:** [Rust](https://www.rust-lang.org/) (2024 edition), [`eframe` / `egui`](https://github.com/emilk/egui), `serial2`, `resvg`, `cosmic-text`, `flate2`, `serde` & `serde_json`, `rfd`, and ImageBear's `editor-core` (`editor-core-v2.0.0`).
* **Platform Packaging & Tooling:** Debian / Ubuntu (`dpkg-deb`), Linux tarballs, Windows (`Inno Setup`), macOS (`.app` / `.zip`), and GitHub Actions.

### Reference Dev Machine ("Frank")

| Component            | Specification                                                   |
|----------------------|-----------------------------------------------------------------|
| **System**           | ASUS ProArt PX13 (13-inch laptop)                               |
| **CPU**              | AMD Ryzen AI 9 HX 370 (12 cores / 24 threads, Radeon 890M iGPU) |
| **GPU**              | NVIDIA GeForce RTX 4050 Laptop GPU (6 GB VRAM)                  |
| **Memory**           | 32 GB System RAM                                                |
| **Storage**          | 2 TB NVMe SSD                                                   |
| **Operating System** | CachyOS Linux (Arch-based, KDE Plasma)                          |

</details>
<div align="center">
<br />
<picture>
<source media="(prefers-color-scheme: dark)" srcset="assets/bear-built-logo-dark.png" />
<source media="(prefers-color-scheme: light)" srcset="assets/bear-built-logo-light.png" />
<img src="assets/bear-built-logo-dark.png" alt="Bear Built" width="180" />
</picture>
<p><strong>Created and Engineered by Aureus K'Tharr</strong></p>
<p><a href="#readme-top">↑ Back to top</a></p>
</div>