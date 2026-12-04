# **Product Proposal: CutBear — Local-First Sign Vinyl Cutting Companion to PhotoBear**

# **1\. Executive Summary**

Modern sign shops and independent fabricators are stuck with a fragmented software landscape: either clunky, legacy Windows-only production suites locked behind expensive subscriptions and hardware dongles, or general-purpose vector drawing apps that lack real plotter intelligence.

**CutBear** is the dedicated, local-first sign vinyl cutting companion to **PhotoBear**. Building on the cutter workspace already pioneered inside PhotoBear, CutBear graduates vinyl production into a standalone, pure-Rust desktop and CLI suite—sharing PhotoBear's deterministic, zero-AI, zero-cloud philosophy, Apache-2.0 open-source license, and native egui/eframe architecture. It unifies non-destructive vector preparation, intelligent nesting and weeding automation, and direct hardware plotter control into a single fast application with seamless .rpsd, .psd, and .svg handoff from PhotoBear.

# **2\. Shared Philosophy & Rust Architecture (PhotoBear Ecosystem)**

CutBear mirrors PhotoBear's engineering discipline so both tools feel like one cohesive, local-first production suite:

* **Local, Deterministic, Zero Bloat:** No generative AI, no cloud APIs, no user accounts, no DRM dongles, and no telemetry. Every trace, nest, offset calculation, and plotter job runs deterministically on local hardware.  
* **Permissive Open-Source Licensing:** Released under the **Apache License 2.0**, built strictly on pure-Rust, permissively licensed crates and verified with an offline test suite and make gate (Clippy warnings denied).  
* **Separated Workspace Crate Architecture:** Following PhotoBear's clean decoupling of core logic from UI:  
  * crates/cutbear-core — Pure-Rust vector geometry, Boolean operations, raster-to-vector tracing, true-shape nesting, blade-physics compensation, and plotter protocol encoders. Zero egui, eframe, or rfd dependencies.  
  * crates/cutbear-app — Native eframe/egui desktop shell with multi-document tabs, familiar CS6-inspired docks/history/layers, crash-recovery snapshots, background saves, and fixed tool keys matching PhotoBear (P Pen, T Type, A Path Selection, U Vector Shape, H/Space Hand, Z Zoom, Ctrl+T Free Transform).  
  * crates/cutbear-cli — Headless command-line tool sharing cutbear-core for scripted batch tracing, nesting, HPGL/GPGL compilation, file inspection, and automated watch-folder pipelines.  
* **Seamless PhotoBear Integration:**  
  * Opens PhotoBear's native lossless .rpsd and .psd layered documents directly—importing vector paths, editable text layers, saved alpha selections, and raster artwork without requiring a flattened export step.  
  * Supports one-click handoff between PhotoBear (raster retouching, layer styles, color separation) and CutBear (contour cutting, nesting, weeding, and plotting).  
* **Cross-Platform Native Distribution & Portability:**  
  * Prebuilt native binaries for Linux x86\_64, Windows x86\_64, and macOS Apple Silicon (Rust 1.85+, Edition 2024).  
  * Linux desktop integration via make install (/usr/local/bin, .desktop entry, MIME registration) and CUTBEAR\_BACKEND=x11 fallback for Wayland drag-and-drop compatibility.  
  * Platform-standard config paths (\~/.config/cutbear/settings.conf, %APPDATA%\\cutbear\\settings.conf, \~/Library/Application Support/cutbear/settings.conf) with a CUTBEAR\_CONFIG environment override for portable shop installs.

# **3\. Vector Design & Automated File Preparation**

* **One-Click Deterministic Image-to-Vector Auto-Conversion:** Built-in, high-speed local bitmap tracer (no cloud or AI models) that fits smooth Bezier curves with minimal anchor points to prevent plotter chatter. Includes automatic color-layer separation so multi-color PNG, JPEG, WebP, or PhotoBear raster layers split directly into cuttable vinyl layers, with controls for corner sharpness, speckle filtering, and smoothing.  
* **Smart Auto-Cleanup & Pre-Flight Warnings on Import:** Automatically scans .svg, .pdf, .eps, .dxf, .ai, .rpsd, and .psd files on import—flagging unsupported SVG features (building on PhotoBear's direct SVG warnings) and repairing duplicate overlapping paths, unclosed contours, stray zero-length segments, and excessive nodes without distorting curves.  
* **Non-Destructive Production Pipeline:** Outlines, inline contours, drop shadows, text-on-a-path, font welding, and weeding boxes stay live and editable right up until the cut command is sent. Fixing a typo automatically updates every dependent cut line, registration cross, and weeding box.  
* **Essential Vector & Typography Toolkit:**  
  * Full Boolean operations: Weld/Union (critical for script and cursive fonts), Subtract, Intersect, and Exclude.  
  * Precision node and Bezier handle editing, path simplification, and curve smoothing.  
  * Sign-focused typography: optical kerning, text-on-a-path, envelope warping, and multi-layer inline/outline contour generation.

# **4\. Production, Nesting & Weeding Automation**

* **True-Shape Nesting Engine:** Interlocks irregular vector contours—rather than simple rectangular bounding boxes—with automatic rotation, part-in-part placement (nesting small decals inside the hollow centers of larger shapes), and common-line cutting to reduce vinyl waste by up to 40–50%.  
* **Intelligent Weeding Tools:** Automated outer weeding boxes, smart horizontal and vertical easy-weed split lines that route cleanly around artwork without slicing through shapes, and optional per-letter weeding borders for small, intricate text.  
* **Multi-Color Layer Separation & Registration:** Groups and sends cuts by vinyl color, automatically generates diamond or crosshair alignment marks on every color layer, and includes one-click horizontal mirroring for Heat Transfer Vinyl (HTV) and inside-glass window graphics.  
* **Oversized Sign Tiling (Paneling):** Expands on PhotoBear's existing CutBear tiling with automated panel splitting for graphics wider than the loaded roll, configurable overlap seams, numbered tile labels, and registration crosses.  
* **Operator-Confirmed Batch Queue & Step-and-Repeat:** Retains and expands PhotoBear's operator-confirmed sheet/roll batch queue so multi-sheet and multi-color jobs pause safely between material swaps, paired with rapid row/column step-and-repeat duplication.

# **5\. Precision Cut Physics & Hardware Control**

* **Blade Offset & Overcut Compensation:** Calculates exact corner compensation for the physical offset between a drag knife's pivot shaft and cutting tip so corners stay sharp rather than rounded or clipped. Adds configurable overcut past closed-path start points so shapes release cleanly without hanging threads.  
* **Tangential Emulation & Multi-Pass Cutting:** Automates blade-lift corner turns and multi-pass cutting at stepped pressure/depth settings for thick or demanding media such as reflective vinyl, stencil board, sandblast resist, and heavy HTV flock.  
* **Cut Order Optimization & Visual Simulation:** Sorts paths to cut inner details (such as letter counters) before outer borders while minimizing wasted carriage travel. Includes a live visual cut preview displaying exact blade order, travel path, and estimated cut time before committing material.  
* **Per-Material Presets:** Saves complete, one-click material profiles (blade offset, overcut, speed, downforce, pass count, and mirror state) for specific media like cast vinyl, calendered vinyl (e.g., Oracal 651), HTV, reflective sheeting, and mask film.  
* **Direct, Driver-Free Hardware Communication:** Native support for industry-standard plotter protocols (**HPGL**, **GPGL**, **DMPL**) over USB, Serial, CUPS Raw queues, and TCP/IP network connections. Includes live roll-width polling, manual carriage jog/origin controls, and built-in test-cut utilities (weedable square-in-triangle patterns).  
* **Print-and-Cut Optical Integration:** Generates optical registration marks (crop marks, quad-alignment targets, and barcodes) compatible with optical-eye plotters (such as Roland OPOS/Quadralign and Graphtec ARMS) alongside automated contour-cut bleed offsets.

# **6\. High-Value Shop & Workflow Add-Ons (100% Local)**

* **Instant Local Client Mockup Generator:** Uses local compositing (aligned with PhotoBear's raster/layer-style engine) to overlay vector designs onto realistic templates (van doors, storefront glass, apparel, banners, yard signs) with simulated matte, gloss, metallic, or frosted vinyl finishes for fast client approval.  
* **Built-In Job Estimator & Quoting:** Calculates exact vinyl square footage, weeding complexity, and estimated machine run time against configurable material costs and shop hourly rates to generate instant local quotes.  
* **Roll Inventory & Scrap/Offcut Tracker:** Tracks active vinyl rolls by brand, color, finish, and width in a local database. Deducts material used per job and catalogs leftover offcut dimensions so CutBear can suggest using scraps for smaller decals.  
* **Barcode / QR Job Recall:** Prints a compact barcode or QR code on print-and-cut sheets that the plotter's optical sensor scans to load the exact matching cut file, orientation, and blade profile automatically.  
* **Local System Font Matcher:** Compares flattened artwork or raster text deterministically against locally installed system fonts (no external web lookups) so operators can recreate crisp vector text instead of tracing blurry letters.  
* **Batch & Variable Data Merging:** Imports .csv spreadsheets (via GUI or cutbear-cli) to auto-generate sequential numbers, jersey names, locker tags, or parking permits with automatic true-shape nesting.  
* **Parametric Sign Library & CLI Watch-Folders:** Built-in parametric generators for shop staples (arrows, plaques, badges, DOT/OSHA safety templates), a searchable local customer-logo library, and cutbear-cli watch-folder automation to auto-contour and queue incoming print-ready files.

# **7\. Phased Development Roadmap**

| Phase | Milestone | Scope & Core Deliverables | Target Objective |
| :---- | :---- | :---- | :---- |
| **Phase 1** | **Standalone Core & PhotoBear Parity (MVP)** | Split and expand PhotoBear's CutBear workspace into cutbear-core, cutbear-app, and cutbear-cli. Native Linux/Windows/macOS builds; .rpsd, .psd, .svg, .pdf, and .dxf import with unsupported-feature warnings; smart path cleanup; Boolean ops; weeding boxes/lines; blade offset & overcut math; per-material presets; operator-confirmed batch queue; and direct HPGL/GPGL/DMPL output (USB, Serial, CUPS Raw, TCP/IP). | Deliver a fast, Apache-2.0, zero-bloat standalone cutter that replaces legacy Windows drivers and basic plot utilities. |
| **Phase 2** | **Smart Design & Production (v1.0)** | Non-destructive live effects pipeline, deterministic color-separated raster-to-vector auto-conversion, true-shape nesting engine with part-in-part optimization, multi-color layer separation with registration marks, enhanced oversized panel tiling with overlap/crosses, and interactive visual cut-order simulation. | Provide a complete standalone design-to-cut suite seamlessly paired with PhotoBear's .rpsd workflow. |
| **Phase 3** | **Shop Powerhouse & Automation (v2.0)** | Optical print-and-cut alignment (OPOS/ARMS), barcode/QR job recall, local client mockup generator, built-in job cost estimator, roll/offcut inventory tracker, CSV variable data merging, local system font matcher, cutbear-cli watch-folder automation, and local scripting/plugin API. | Evolve CutBear into a complete offline sign-shop production hub with zero cloud or subscription lock-in. |

# **8\. Key Success Metrics**

* **Time-to-Cut:** Reduce average prep time from raw client file (or PhotoBear .rpsd) to running plotter by 50% compared to multi-app workflows.  
* **Material Savings:** Achieve 25–50% vinyl waste reduction through true-shape nesting and offcut tracking.  
* **Reliability & Quality:** Zero cloud-outage downtime, 100% deterministic cut-path accuracy across supported HPGL/GPGL/DMPL plotters, and full offline CI verification via make gate.

