# CutBear Roadmap

Last updated: 2026-12-06 (1.0.0)

This document covers CutBear and the cutter-facing plotter surface. It is a
planning document, not a release commitment. "Shipped" means the feature is in
the codebase and covered by automated tests; it does not mean it has been
verified on a physical cutter.

## Status Key

- **Shipped:** implemented and covered by automated tests.
- **Next:** highest-value work.
- **Planned:** queued behind its prerequisites.
- **Hardware-gated:** acceptance requires a physical cutter.
- **Candidate:** recently discussed, not yet ranked.
- **Later:** useful after the foundations above.

## Shipped in 1.0.0

CutBear 1.0.0 is the first stable release. It covers the whole local-only
cutting workflow, the Layout & cut screen, saved layouts and the colour queue.


- The app has separate **Design** and **Layout & cut** screens. The sheet draws
  the vinyl, pin strips, cut-area border and every repeated copy at true size,
  with copies across and along, gap, rotation, mirroring, true-shape copies,
  tile overlap, weed box and easy-weed sections on the sheet itself.
- **Cut area follows the artwork** measures one built copy's real cut bounds and
  sizes the area to the artwork, copies, gaps, origin and weed margin, so an
  oversized canvas no longer leaves a cut area that does not match the job.
  Artwork width and height are editable directly, a ratio lock keeps proportions,
  and sizes accept inches, millimetres or percentages.
- Named layouts persist in the app settings across restarts, the layout preview
  draws every copy instead of truncating long paths, and the paging note offers
  a weed margin that is checked by rebuilding the job.
- Colour preview and the colour queue use one layout: a colour defaults to the
  layout's copy grid and an explicit per-colour quantity lays that many copies in
  one row, so Simulate shows exactly what the queue will send.
- The cutter panel has a fixed machine/status frame, a Set up / Send / Cut
  stepper, a pinned footer, a Send stage for summary, preflight, colours and
  destination, and a collapsible section layout. A Settings window controls the
  palette, interface scale and panel layout.
- CAMM-GL III support: the built-in Roland PNC-900 profile selects its tool with
  `!ST`, waits for documented `ESC.B` buffer space, aborts a cancel with
  `ESC.K`, and can hold its motors with `!MC`; `SP`/`!FS`, `!ZO` host blade
  offset and tool commands are per-profile capabilities. Every cutter declares
  its command dialect.
- Vinyl stock presets carry pin feed and pin margins, saved vinyl sizes persist,
  and the panel tracks the loaded roll and consumption.

## Shipped in 0.1.6

- Every cutter profile now declares its command dialect. The three built-in
  Roland profiles and the custom cutter default to HP-GL / CAMM-GL, a profile
  file can set `protocol = hpgl | gpgl | dmpl`, and an older file or saved
  custom setting without the key keeps the previous HP-GL behavior.
- Sending, the score flow, the batch, export, and the worker use the declared
  dialect instead of always HP-GL. The CLI keeps `--protocol` as an explicit
  override and reports when it replaced the profile's choice.
- Every dialect encodes as a header plus one chunk per path, so cancel and
  progress work the same way and concatenating the chunks stays byte-exact
  with the single-stream encoder.
- Fail-closed parking is dialect-aware: HP-GL parks with `PU;`, DMPL uses its
  own park sequence, and GP-GL only lifts and flushes. A GP-GL stop no longer
  writes a foreign HP-GL command.
- Setup names the active dialect, installed machines show theirs, and the
  custom cutter has a command selector. A dialect that cannot transmit force
  or speed says so instead of letting the controls look effective.
- The profile-file key is validated with its line number, and an unknown value
  skips that file rather than silently choosing a stream. Saved custom settings
  with an unknown value keep their limits and serial settings.
- Recorded cutter sessions. `cutbear-cli capture` writes the profile,
  dialect, force and speed, passes, serial settings, and exact stream to a text
  capture, and `replay` sends those bytes unchanged. Control bytes are escaped
  so GP-GL's ETX survives the round trip.
- A capture/replay corpus in `compatibility/captures` for HP-GL, GP-GL, and
  DMPL plus a two-pass cut and a score-then-cut flow. Every capture replays
  byte-for-byte; the synthetic streams match their encoders, the multipass
  capture checks its repeated path, and the flow checks its score settings and
  score-before-cut composition. Physical acceptance is still hardware-gated:
  no capture has been recorded from a real cutter yet.
- The standalone app's Save Capture... action writes the same format from the
  send panel. It records the selected sheet or score flow the Send action
  would use, without opening the port or touching the cutter.
- The send queue and ledger are durable. A batch writes its captured sheets,
  machine, port, and per-sheet completed-path checkpoint to `queue.json` in
  the per-user state directory. A restart restores the unfinished batch as
  waiting, and the next send writes the header and resumes after the flushed
  paths. A corrupt queue is quarantined instead of blocking launch.
- The CutBear panel lists the newest 50 finished, failed, and cancelled jobs
  with their path counts and messages. The ledger is restored with the queue
  and kept when a different project is opened.
- A local IPP print endpoint at
  `ipp://127.0.0.1:8631/printers/cutbear`, with
  `CUTBEAR_IPP_ADDR` as an override. It answers printer and job attributes,
  accepts Print-Job and Create-Job plus Send-Document for PDF, PostScript,
  and SVG, and writes the document atomically into the watched spool. The
  existing stability and clean-project rules then apply. It is loopback-only
  and rejects formats CutBear cannot import.
- USB-serial discovery and reconnect. Linux `ttyUSB*` and `ttyACM*` nodes
  carry vendor, product, manufacturer, and serial-number identity into the
  port picker, and the list rescans every two seconds. A selected port that
  disappears stays selected, and a worker thread retries it three times
  before failing while the panel shows the attempt. A batch sheet that loses
  its port after a flushed path reopens the captured port and resumes from
  that saved queue checkpoint, up to two times, instead of failing the
  sheet; a sheet with no flushed path still fails. Built-in CAMM-1 profiles
  query `ESC.O` and `ESC.E` for buffer, pause, and error state and show
  ready, cutting, or fault; a profile without a documented command reports
  that instead. A direct USB bulk transport remains hardware-gated.
- Direct SVG cutting follows the artwork more closely. A clip path trims the
  cut with any number of contours, concave shapes, holes, and even-odd rules,
  and a single convex clip is trimmed in linear time; a stroke-only path cuts
  as both edges of its band; a mask of fully opaque shapes trims the cut with
  its rectangle. A clip or mask the cut cannot intersect is reported and cut
  unclipped. An external stylesheet is out of scope by design and reported,
  because the import is local and has no base path to resolve one against.
- The release workflow can sign and notarize the macOS bundle, but releases
  are unsigned by decision: notarization requires a paid Apple Developer
  Program membership. The tag workflow assembles `CutBear.app` and will sign
  the app and `cutbear-cli` with the hardened runtime, submit to Apple's
  notary service with either an App Store Connect key or Apple ID credentials,
  staple the ticket, and check the result with Gatekeeper if a certificate is
  ever configured, before zipping; a partial secret set or a rejected
  submission fails the release. A release without secrets publishes unsigned,
  and the README documents both Gatekeeper overrides plus the checksum
  manifest and build provenance attestation that let a user check a download
  without a certificate.
- Several CutBear windows can run at once without losing each other's crash
  recovery. Each window claims one of four instance slots in the autosave
  directory through an operating-system file lock (`flock` on Unix, a zero
  share mode on Windows), and writes `recovery-<slot>.rpsd` beside its own
  source path. The kernel releases the lock when the process exits or dies, so
  a suspended or unresponsive window keeps its slot and a killed one frees its
  slot immediately. Recovery restores the newest snapshot that no live window owns and
  consumes it, quarantines a corrupt snapshot without hiding a good one in
  another slot, and still finds a snapshot left under the old single-instance
  name. A fifth window reports that autosave is off rather than overwriting
  anyone's recovery data.
- A direct SVG cut is bounded like every other import. A document above the
  64 MiB limit is refused before it is parsed, the deadline is rechecked for
  every visited group, one path is capped at 250,000 points, and the whole
  cut at 50,000 contours and 2,000,000 points. The same overall point ceiling
  now covers DXF, PDF, and PostScript, and PostScript also caps one subpath's
  points. The extractor keeps a deterministic seeded harness: corrupted and
  generated documents must return a result or an error, stay inside the caps,
  and finish in bounded time.
- The common CutBear operations are reachable from the keyboard. In the panel,
  `Ctrl+Enter` sends, `Ctrl+P` pauses or resumes, `Ctrl+.` cancels and `Ctrl+R`
  recomputes the preview; in the app, `Ctrl+O` opens, `Ctrl+S` saves and
  `Ctrl+Shift+S` saves to a new file, and every button names its chord on hover.
  Pause is real: the worker holds between paths and keeps whatever the cutter
  already buffered, reports which path it stopped after, and a cancel still
  ends a paused job. The standalone app had no project Save at all before, so
  Save and Save As write the open project beside the existing autosave.
- The send queue is safe for more than one window on a shared machine. A
  parked batch records the autosave slot that confirmed it, every save merges
  with the queue already on disk instead of replacing it, and the ledger is
  the union of both windows, bounded as before. The read, merge, and write is
  serialised by the same operating-system file lock the autosave slots use,
  so two windows saving at the same moment cannot both read the queue before
  the other's write and then drop its batch, ledger entry, or roll; a save that
  waits on a stuck holder reports the timeout instead of hanging. A batch owned by another live
  window is left alone: this window restores the ledger and roll but not the
  batch and says whose it is, which closes the case where two windows both
  resumed the same unfinished batch and cut the sheet twice. A batch with no
  live owner still restores after a crash, and the window that resumes it
  claims it in the file. Two windows sending to the cutter at the same instant
  is still unarbitrated.

## Shipped in 0.1.5

- Completed the branding rollout. The README header shows the primary logo,
  and a new Branding section documents both the app icon and primary logo,
  the SVG sources, and derived platform icons.
- Every portable archive carries `cutbear-logo.svg` and
  `cutbear-icon.svg`; Linux, Windows, and macOS packaging all copy both.
- The 1024 px icon remains the single raster source for the Windows `.ico`,
  macOS `.icns`, and Debian hicolor icon.

## Shipped in 0.1.4

- New layered SVG logo and app icon, plus a regenerated Windows `.ico`.
- Current branding and engine references moved from PhotoBear to ImageBear,
  while the upstream crate keeps its historical `photobear-editor-core` name.
- Fail-closed sending: every stream starts with a pen-up, cancel/failure/drop
  paths attempt `PU;` and flush, and TCP now has bounded read/write timeouts.
- Byte-exact HP-GL, GP-GL, and DMPL conformance tests, including chunked
  writes and parking behavior.
- SVG missing-font detection for `<text>`, `<tspan>`, family fallbacks, and
  inline `style="font-family: ..."`.
- Autosave fsync, stale-temp cleanup, and corrupt-snapshot quarantine.
- Reproducible Linux packages, post-publish asset verification, release-note
  platform detection, and Windows/macOS workspace checks in CI.

## Remaining After 1.0.0

- Physical cutter acceptance on CM-24/GP-GL/DMPL hardware, including force,
  speed, multi-pass, score/through, and stop-on-disconnect behavior. This is
  hardware-gated and cannot be closed by automated tests alone.
- Camera or scan-assisted print-and-cut instead of measuring two marks by hand.
- Preemptible SVG parsing and coverage-guided fuzzing. Every importer is now
  bounded by size, path, point, and deadline caps, but usvg's own parse has no
  cooperative hook, so it is stopped by the size cap and the child worker's
  kill instead of being interrupted mid-document. The SVG harness is
  deterministic and seeded; a coverage-guided fuzzer needs a toolchain the
  offline build does not carry.
- Font resolution from CSS for SVG text. Geometry styles from an external
  stylesheet are out of scope by design and reported instead; fonts a text run
  names only in CSS remain the open part.
- Travel-order optimization and a visible travel-distance estimate; the
  existing cut-time estimate already ships.
- SBOM or signed release artifacts. Build provenance attestations already ship.
- Multi-instance autosave locking and Windows/macOS recovery testing.
- Keyboard-first and accessibility checks for send, pause, cancel, and preview.

## Ranked Post-1.0.0 Backlog

This is a product-priority view, not a new release commitment. Ranks are by
user risk and value, not effort. **Existing** means the item is already tracked
elsewhere in this roadmap. **New** means it was proposed in the post-0.1.5
review and was not previously listed. **Existing + new** combines a tracked
item with a newly proposed extension.

| Rank | Candidate | Status | Why it matters |
| ---: | :--- | :--- | :--- |
| 1 | Physical cutter acceptance plus a real-device capture/replay corpus | **Existing + new; software half shipped** | The capture format, CLI capture/replay, and corpus tests have shipped. Hardware behavior is still unverified, and the corpus still needs real HP-GL/GP-GL/DMPL sessions from a cutter before force, speed, parking, and score/through regressions are meaningful. |
| 2 | Resumable, persistent send queue and job ledger | **Existing + new; shipped** | The queue now saves its captured sheets, machine, port, and per-sheet path checkpoint to `queue.json`, restores an unfinished batch after a restart, and resumes after the paths already flushed. A lost batch port reopens automatically and resumes from the saved checkpoint, up to two times. The CutBear panel shows a recent-job ledger. Physical resume behavior still needs a cutter run. |
| 3 | Import boundary hardening plus a real-world compatibility corpus | **Existing + new; started** | A 64 MiB file/buffer cap runs before SVG, PSD, raster, PDF/AI, DXF, and EPS/PS parsing; native `.rpsd` projects are exempt. DXF, PDF, and   PostScript stop collecting at 50,000 paths, and one DXF path is capped at 250,000 points by its declared count and by accumulation. They also have a 20-second cooperative parser deadline. SVG and PSD run in a child CutBear process that converts them to native RPSD, and a 20-second deadline kills and reaps the child, so no parser outlives a timeout. A deterministic seeded malformed-input corpus covers all five vector importers, DXF, PDF, PostScript, SVG, and PSD. SVG still needs a path budget before its conversion; a corpus of real SVG/PDF/AI/EPS/DXF/PSD files remains. |
| 4 | True-shape nesting plus media and roll-utilization tracking | **Existing + new; shipped** | True-shape copy nesting is in the layout and the CutBear panel: copies are placed by their actual cut segments with 0/90/180/270 rotations instead of a bounding-box grid, capped at 100 parts and 20,000 points. A part can nest inside a larger closed hole. The loaded roll's width, remaining length, and consumption are tracked in the panel, saved with the queue, and restored after a restart; an empty roll stops the preview. A stock of separate rolls, offcut inventory, and common-line cutting remain. Material is the recurring cost, so those remaining pieces still matter. |
| 5 | Virtual cutter or print-to-CutBear endpoint | **New; shipped** | The desktop app watches a local spool folder and opens stable RPSD, SVG, PDF, AI, DXF, EPS, PS, and PSD files when the current project is clean, moving handled files to `processed` or `failed`. A loopback IPP endpoint also accepts PDF, PostScript, and SVG print jobs and writes them atomically into that spool; `CUTBEAR_SPOOL` and `CUTBEAR_IPP_ADDR` override the defaults. Automatic CUPS queue registration, discovery, and raster handoffs remain. |
| 6 | Native USB discovery, cutter status, and reconnect | **Existing + new; software half shipped** | Linux USB-serial identity, a two-second port rescan, missing-port status, and three bounded reopen attempts on a connection worker are in place. A batch sheet that loses its port after a flushed path automatically reopens and resumes from the saved queue checkpoint, up to two times. The CAMM-1 profiles query `ESC.O` and `ESC.E` for ready, cutting, or fault state, and unsupported profiles say so. Serial, TCP, CUPS, IPP, and the watched spool still carry jobs. A direct USB bulk transport remains hardware-gated, and the status query needs a real cutter run. |
| 7 | Color-separated and multi-tool production flows | **Existing + new; shipped** | Visible through-cut layers are grouped by fill or stroke colour into one operator-confirmed job per colour, and a mixed score/cut job uses its own force and speed. An HP-GL profile with two or more tool stations changes tools inline, sending the score on station 1 and the outline on station 2; a one-station profile keeps the confirmed tool change. Colour queues are rejected while oversized artwork is tiled. Each colour can request 1–50 copies and preview that colour with its copies before queueing. Real media and color validation remains part of the physical cutter acceptance work. |
| 8 | Camera or scan-assisted print-and-cut | **Existing + new; software half shipped** | A scan of the printed sheet is decoded and its four registration crosses are detected from the greyscale pixels. A scan cannot supply machine coordinates — its origin and rotation are unrelated to the cutter bed — so the typed two-mark measurement stays, and the scan reports what it can know: the print's size and shape from its six mark-to-mark distances, a flag when the print is stretched, and a flag when the typed gap disagrees with the print. A cutter-mounted camera, its bed calibration, and scanned-image testing on real prints remain hardware-gated. |
| 9 | SVG fidelity beyond path extraction | **Existing + new; shipped** | `<use>`, `<symbol>` instances, `<style>` rules, and pattern or gradient fills already resolve through the parser and are covered by tests. A clip path trims the cut geometry with any number of contours, concave shapes, holes, and even-odd clip children, including nested groups and the clip's own transform; a path that lies wholly inside keeps its curves, a single convex clip is trimmed in linear time with the half-plane clipper, and a concave or multi-contour clip flattens the cut through the Boolean. A clip that cannot be intersected — a nested one, or one above the point cap — is reported and cut unclipped. A stroke-only path is expanded to its visible band — width, caps, joins, and dashes — so both edges are cut instead of the centre line, while a filled path is cut at its fill. A mask of fully opaque shapes trims the cut like a clip path, rectangle included, while a mask that blends or paints with partial alpha is reported. External stylesheets are out of scope by design: the importer holds the document text and no base path, is deliberately offline, and a partial CSS cascade would drop fills silently, so a document that links one is reported rather than cut unstyled. |
| 10 | Code signing and macOS notarization | **Declined for now; releases stay unsigned** | Signing and notarization are wired into the release workflow, but they need a paid Apple Developer Program membership, which the project does not pay for, so macOS releases are unsigned by decision. The README explains the two Gatekeeper overrides and points at the SHA-256 manifest and build provenance attestation, which give users a way to check a download without a certificate. Windows Authenticode has the same paid-authority problem and stays open. SBOM and signed release artifacts are tracked separately. |
| 11 | Operator accessibility and recovery hardening | **Existing; autosave slots, keyboard operation and the shared send queue shipped** | Keyboard-first operation covers send, pause, cancel, preview, open and save through command chords, with job pause implemented in the worker rather than only in the simulation. Each window claims one of four autosave slots through an operating-system file lock and writes its own `recovery-<slot>.rpsd`, so two windows cannot overwrite each other's crash recovery; the kernel releases a lock when its process dies, recovery restores the newest snapshot no live window owns, and a window that cannot claim a slot says autosave is off. The shared send queue now stamps its parked batch with the slot that confirmed it: a save merges with the queue another window left on disk instead of erasing it, the ledger is the union of both windows, and a batch owned by a live window is neither restored nor cleared by the other window, so a shared machine cannot send the same sheet twice. Windows/macOS crash-recovery testing remains, as does arbitration when two windows try to send to the cutter at the same moment. |
| 12 | Packaging breadth | **New** | AppImage/Flatpak, Linux ARM64, Windows ARM64, and optional universal macOS builds would reduce installation friction, though they rank below cutter correctness. |
| 13 | Watch folders, job costing, and barcode recall | **New** | These appear in the product proposal but not the roadmap. They are useful shop features, but should follow the reliability and workflow foundations above. |

The suggested first slice is **rank 1 plus rank 2**: prove the real hardware
path, then make a failed job resumable without wasting the sheet.

## Machine Support Horizon

Support order is a validation order, not a promise that every model in a family
works. **Existing** means some profile or protocol support is already present;
it does not mean the machine has been verified. Machine-profile files now
declare a command dialect, but the field only selects the stream; it does not
verify a machine. Generic and professional support remains capture-led.

| Support order | Machine family | Status | What is needed | Why it matters |
| ---: | :--- | :--- | :--- | :--- |
| 1 | Roland CAMM-1 and GX series, starting with the existing CM-24/GX-24 profiles | **Existing** | Record real CM-24/GX-24 streams and validate force, speed, parking, score/through, and serial versus USB behavior; then add nearby Roland models from captures. | This is the highest-confidence route: the profile and HP-GL path already exist. It proves the core before CutBear makes broader machine claims. |
| 2 | SignWarehouse and Vinyl Express machines, including Graphtec-derived models | **New** | Add profile IDs, GP-GL/CAMM-GL dialect selection, serial/USB settings, and real captures before labeling a model supported. | These are common prosumer and production machines and are likely closest to the existing protocol work. One validated profile can cover several rebadged models. |
| 3 | Generic Chinese and Amazon.com cutters, such as Vevor, USCutter, and no-name bundles | **New** | Add a per-profile command dialect, initialization and tool-select sequence, units and origin, baud/flow settings, USB-serial discovery, a capture wizard, and a known-good profile list. | This is the largest and least standardized group. A capture-guided generic HP-GL/GP-GL path is more honest than claiming a long list of unsupported model names. |
| 4 | Other professional cutters, including Graphtec CE/FC, Mimaki CG, and Summa | **New / partial** | Add capture-led profiles for GP-GL and HP-GL variants, tool or pen stations, force/speed limits, and status/reconnect behavior. | These are high-value production machines, but each family needs real captures and hardware validation. Roland behavior cannot be assumed to transfer. |
| 5 | Cricut Explore, Maker, Joy, and Venture | **Declined** | Not planned and not supported: Cricut publishes no command language, and its machines are driven only through Design Space and Cricut's cloud services under their terms. CutBear stays with documented plotter protocols (CAMM-GL III/HP-GL, GP-GL, DM/PL) that a user can send to a machine they own without an account, an app, or a bypass. | Cricut is a closed, cloud-linked ecosystem, not a generic plotter. Listing it as supported would promise a path that does not exist. |

Machine support should remain capture-led: do not label a model supported until its
real command stream, force/speed behavior, and park/stop behavior have been
verified on that machine or an identical unit.

## Command Dialect and Profile Migration

The machine-profile files describe limits and serial settings, but they do not
select a command dialect. Generic and professional support needs a per-machine
dialect before broad model lists are credible. This section is the plan; the
status notes below track what has shipped.

### Field

- `CutterProfile`, `CustomCutter`, and `MachineProfile` gain a `protocol` field
  with the existing `Protocol` type. Built-in Roland profiles and every profile
  file without the key use HP-GL / CAMM-GL.
- Profile files accept `protocol = hpgl | gpgl | dmpl`, including the existing
  `from_key` aliases. An unknown value skips that file and names its line; it
  never falls back silently.
- Persisted custom settings use the same key. Missing protocol loads as HP-GL;
  a value this build does not know also falls back to HP-GL, so a bad string
  cannot discard limits, baud, or force/speed. The host that serializes
  `CustomCutter` needs to confirm that behavior.
- Saved job presets keep `profile_id` only. The dialect resolves from the
  current machine definition when the preset is applied.
- A running job or batch captures the profile and keeps its dialect.

### Sending

- Every sender uses the profile's dialect: the app's Send, score flow, batch,
  export, and the worker. The CLI keeps `--protocol` as an explicit override
  and says so when it differs from the profile.
- The encoded stream is chunked per path for every dialect so cancel and
  progress keep the same meaning; concatenating the chunks stays byte-exact
  with the single-stream encoder.
- Fail-closed parking is dialect-aware: HP-GL parks with `PU;`, DMPL with its
  own park sequence, and GP-GL only flushes. A stop must never send an HP-GL
  command to another dialect.
- GP-GL sends speed as a 1-10 level and no force; DMPL sends neither force
  nor speed. Setup shows that instead of pretending the controls apply.

### Migration

| Source | Before | After |
| :--- | :--- | :--- |
| Built-in CM-12/CM-24/GX-24 | HP-GL assumed | HP-GL declared, identical bytes |
| Existing `*.ini` without the key | HP-GL assumed | HP-GL, identical bytes, no rewrite |
| `*.ini` with `protocol = gpgl` | ignored | GP-GL |
| `*.ini` with an unknown value | ignored | file skipped with its name and line |
| Saved `CustomCutter` without the key | loaded | loaded as HP-GL |
| Saved `CustomCutter` with an unknown value | n/a | loaded as HP-GL |
| Saved job preset | `profile_id` | unchanged; dialect comes from the machine |
| Running job or batch | captured profile | unchanged |

### Phases

1. **Shipped.** Data model and serde compatibility. No behavior change, and
   every existing conformance fixture stays byte-identical.
2. **Shipped.** Profile-file key, default, error, template, and docs. Inert
   until a sender reads the field.
3. **Shipped.** Send, export, and worker dispatch plus dialect-aware parking
   and chunked encoding.
4. **Shipped.** Setup readout, installed-profile label, custom cutter
   selector, force and speed caveats, and the CLI override notice.
5. **Shipped.** Changelog and roadmap status. GP-GL and DMPL stay
   experimental and capture-led; this field makes them addressable, not
   supported.

### Migration Checks

- Built-in profiles declare HP-GL and their encoded bytes are unchanged.
- A legacy `*.ini` without the key loads as HP-GL and is not rewritten.
- A file with `protocol = gpgl` or `GP-GL` loads as GP-GL; an unknown value
  is skipped with its file name and line.
- A saved `CustomCutter` without the key loads as HP-GL; an unknown value
  keeps the other settings.
- A saved job preset still resolves its dialect from the current machine.
- A running job or batch keeps the dialect captured when it started.

## Already Shipped

- CutBear cutter workspace with selected-artwork, vector-layer, raster-trace,
  and selection-boundary sources; copies, mirroring, fit-to-media, preview,
  test cut, and direct sending.
- Automatic tiling for artwork larger than the media, with overlapping sheets,
  registration crosses, sheet navigation, and selected-sheet sending.
- An operator-confirmed batch queue for tiled sheets, color-separated jobs,
  and score-to-cut tool changes, with per-job labels and status, retry for a
  failed job, and cancellation of the whole queue. Multi-station HP-GL
  profiles change score and cut tools automatically; one-station profiles
  require the operator's tool-change confirmation.
- Direct cutting of imported SVG layers, preserving curves, holes, multiple
  subpaths, and layer and group transforms, with warnings for unsupported text,
  clip paths, masks, filters, and embedded images.
- Click-selection cuts across all visible layers by default, with fallback to
  the active trace or visible vector layers when nothing is selected.
- A machine menu with built-in Roland CAMM-1 CM-12, CM-24, and GX-24 profiles.
- A custom CAMM-GL cutter profile with editable cut area, units, force and
  speed limits and defaults, serial settings, and persistence in preferences.
- CutBear settings persistence for the selected machine and custom profile.
- A pure-Rust `cutbear-core` production layer with cleanup, blade offset and
  overcut, inside-out ordering, weeding boxes and split lines, material
  presets, preflight, passes, HP-GL/GP-GL/DMPL encoders, and TCP/CUPS/file
  transports.
- A standalone `cutbear-app` shell and a headless `cutbear-cli` with
  inspection, preflight, protocol export, TCP send, and CUPS raw send.
- New Project creation in the standalone app with physical size and units, and
  Add Artwork import that fits vector or image files into the current project.
- PDF, Adobe Illustrator, PostScript/EPS, and DXF vector import with unit
  conversion. SVG and PDF text is outlined into glyph contours through the
  installed fonts, including rotated text, and EPS curves, arcs, rounded
  corners, and outlined text stay exact Bezier anchors. Missing fonts, images,
  forms, unsupported entities, and clipping are reported.

## Current Constraints

- No physical cutter is connected, so serial output, force, speed, registration,
  and multi-machine behavior remain unverified.
- HP-GL is the verified command set. GP-GL and DMPL encoders are experimental
  until tested on hardware, and other brands are not supported merely by
  importing their profile metadata.
- Selected artwork uses the pixel selection boundary when a selection exists.
- True-shape nesting, native USB bulk transfer, and live carriage controls
  are not implemented yet. EPS import outlines show text through its findfont
  font but skips images and clipping, and text whose font is unavailable is
  reported and skipped.

## Phase 1 Remaining

The standalone core and production pipeline are in place. The next Phase 1
slice is:

1. A native USB bulk send path beyond serial, TCP, CUPS, and IPP.
2. Hardware verification of GP-GL and DMPL output on their target machines.

## Ranked Roadmap

### 1. Cutter calibration and serial diagnostics

**Status:** Partially shipped; hardware-gated. **Effort:** Medium.

**Gap:** The app assumes the profile's plotter units per millimetre and has no
way to measure or correct scale, origin, or mirroring against a real cut. A
correction stored globally would be wrong once more than one machine is in use.

**Build:**
- A calibration job that cuts a ruler, nested squares, and a cross.
- Per-profile scale correction, origin offset, and mirror check.
- A blade-depth and force-ramp test.
- A serial TX/RX log with explicit raise-blade, home, and stop actions.

**Done when:** A measured cut matches the preview across the full sheet and
across tiled panels, and the correction is stored with the selected machine
profile for later material work.

**Shipped as:** `cutbear-core` builds the ruler, nested-square, cross, and
scale-bar pattern that fits the profile's media, solves the scale from a
measured span, solves the origin from where the cross landed, and applies a
stored correction after placement in both the sheet and tiled paths. The
app has Scale X, Scale Y, Origin X, and Origin Y controls with a reset, and
`cutbear-cli calibrate` writes the pattern as HP-GL. The serial TX/RX log
with raise-blade, home, and stop actions, and physical verification, remain.

### 2. Batch send across tiled sheets

**Status:** Shipped. **Effort:** Small to medium.

**Gap:** Multi-sheet tiling currently requires selecting a sheet, sending,
waiting, selecting the next sheet, and repeating.

**Build:**
- Send-remaining-sheets queue with operator-confirmed advancement.
- Load-sheet-N-of-M confirmation and per-sheet status.
- Retry for a failed sheet and cancel for the whole queue.
- A configurable pause, but not unattended advance by default.

**Done when:** A complete tiled job can be sent without repeatedly re-entering
the sheet controls, and a failed sheet can be retried without rebuilding the
queue.

**Shipped as:** "Send all sheets" captures the tiled sheets when the queue
starts, shows Waiting, Sending, Sent, Failed, or Cancelled for each sheet, and
waits for a per-sheet send click before advancing. A failed sheet is retried in
place, and Cancel batch cancels the queue and marks the remaining sheets. There
is no timed auto-advance.

### 3. Direct SVG layer cutting

**Status:** Shipped. **Effort:** Medium to large.

**Gap:** Imported SVG layers are visible in CutBear but are not cuttable. The
current fallback is raster tracing, which loses curve fidelity and adds edge
noise.

**Build:**
- A core helper that extracts normalized path data from the existing `usvg`
  tree and produces cut-ready geometry.
- Layer and group transforms, holes, and multiple subpaths preserved.
- Clear warnings for unsupported text, masks, and clips instead of silently
  dropping geometry.
- Keep extraction in `editor-core`; keep `cutbear-plotter` dependent only on
  core document types.

**Done when:** An imported SVG cuts its true flattened curves, preserves holes,
and reports unsupported features before sending.

**Shipped as:** SVG path elements are extracted from the parsed `usvg` tree in
`editor-core` as Bezier subpaths with element and group transforms baked in.
Filled open contours are closed, a stroke-only path is expanded to the band it
draws, both edges with the file's own caps, joins, and dashes, and the plotter
flattens the result with the same tolerance as editable paths. A clip
path trims the geometry under it, so the cut follows the visible artwork: any
number of contours, concave shapes, and holes are honoured, a path that lies
wholly inside the clip keeps its curves, a path a single convex clip cuts is
trimmed in linear time with the half-plane clipper, and a path a concave or
multi-contour clip cuts is flattened and intersected through the Boolean.
Even-odd clip children are folded to the nonzero rule before either, so their
counters cut. A mask of fully opaque shapes becomes the same kind of region,
rectangle included, while a mask that blends or paints with partial alpha, a clip that cannot be intersected, filters, and embedded images are reported on
the cut plan and shown in CutBear. A stylesheet the document only links to is
not fetched — the import is local, has no base path to resolve one against,
and a partial cascade could quietly drop a fill — so the cut reports it and
says the shapes it alone styles may come out unstyled, while a style block
inside the document resolves as before. SVG text is outlined through the installed fonts; missing fonts are
reported and only that text is skipped.

### 4. Object-aware Selected artwork

**Status:** Shipped for whole-layer selections. **Effort:** Medium.

**Gap:** The selected-artwork default cuts the pixel selection boundary. For
filled shapes that is acceptable, but vector strokes become double-line
outlines and anti-aliased or feathered edges become jagged paths.

**Build:**
- When a selection covers whole vector subpaths or objects, cut their true
  flattened geometry instead of the selection mask.
- Cut stroke centerlines once rather than outlining both sides.
- Fall back to the pixel mask for raster, text, SVG, and partially covered
  shapes.

**Done when:** Selecting completed vector objects preserves curves and stroke
centerlines, while partial selections still use the mask.

**Shipped as:** When the selection mask covers every point of every cuttable
vector layer, the plan cuts that layer's true flattened geometry, so a square
keeps four corners and a stroke is not outlined twice. A partial selection,
a raster layer, or an unreadable SVG falls back to the pixel mask. Sampling
uses the mask's 128 coverage threshold, so a feathered edge below half
coverage is treated as unselected.

### 5. Preflight checks and richer cut preview

**Status:** Partially shipped. **Effort:** Medium.

**Gap:** The current validation catches empty jobs, invalid layout values, and
media-fit failures, but does not identify geometry that is likely to ruin vinyl.

**Build:**
- Report open paths, zero-length or duplicate segments, overlapping cuts,
  self-intersections, features smaller than the blade width, geometry outside
  the media, and registration marks colliding with artwork.
- Show path order, start points, direction, blade width, and cut length per
  layer or color.
- Offer simple fixes: close paths, remove duplicate points, and simplify.

**Done when:** A cut can be reviewed path-by-path and obvious geometry defects
are reported before the port is opened.

**Shipped as:** `cutbear-core` reports duplicate paths, tiny features,
zero-length paths, open contours, self-intersections, and geometry outside
the media, with errors blocking Send in the desktop panel and CLI. Duplicate
paths match within a tolerance (0.05 mm by default) and are found through a
bounds bucket index; self-intersections use a segment bucket index. The tiny
feature check now also measures the gap between non-adjacent segments, which
catches a long thin sliver that chord length alone misses. Path order, start
points, and direction are not drawn on the preview yet.

### 6. Nesting and auto-arrange

**Status:** Planned. **Effort:** Medium to large.

**Gap:** Tiling splits oversized artwork on a rigid grid, and copies repeat on a
fixed grid. Neither packs separate decals efficiently.

**Build:**
- Pack selected pieces or layers onto sheets with the configured gap.
- Optional 90-degree rotation.
- Preserve grouped artwork and report sheet utilization.
- Combine with copies and the batch sheet queue.

**Done when:** A multi-decal job uses materially less media than the fixed grid,
and the resulting sheet order can be sent as a batch.

### 7. Material recipes, passes, and per-layer cut type

**Status:** Partially shipped; calibration remains. **Effort:** Medium.

**Gap:** One global force and speed pair cannot cover vinyl, heat-transfer film,
paper, and cardstock, and mixed jobs cannot separate score lines from through
cuts.

**Build:**
- Named persistent recipes with force, speed, pass count, blade offset or
  overcut, and material notes.
- Per-layer or per-color roles: through cut, score, and ignore.
- Start multi-pass as repeated jobs; defer per-layer force changes until the
  hardware behavior is verified.

**Done when:** A job can select a material recipe and assign different cut roles
without editing global settings for each pass.

**Shipped as:** Named material presets set force, speed, passes, blade offset,
overcut, and mirror state; the UI and CLI expose them. The Layers pane assigns
per-layer through, score, and ignore roles, with score force and speed. A mixed
sign sends the score job first and the outline second on one port and loaded
media, and the outline keeps the blade offset, overcut, and weeding box. Tiled
sheets still cut through layers only. Preset values require scrap testing and
hardware calibration.

### 8. HP-GL export and dry-run replay

**Status:** Partially shipped. **Effort:** Small.

**Gap:** There is no way to inspect or archive the encoded stream without
opening a port, which makes hardware-free verification and interoperability
harder.

**Build:**
- Export Job writes the encoded CAMM-GL stream to a file with the settings used.
- Replay view shows path order, lift and travel moves, and estimated time.
- Reuse the same encoder and validation path as a real send.

**Done when:** A job can be exported, reopened, and replayed without a cutter,
and the replay matches the encoded send stream.

**Shipped as:** The standalone app exports the selected job as HP-GL, the CLI
exports HP-GL, GP-GL, or DMPL, and both use the same encoder as a send. The
CLI also writes the calibration pattern as HP-GL. A dedicated replay view is
still planned.

### 9. Color-separated jobs

**Status:** Shipped. **Effort:** Medium.

**Gap:** The Colors section is informational only. Layered-vinyl work needs
separate jobs or sheet sets per color.

**Build:**
- Split layers by fill or stroke color.
- Per-color previews, quantities, and swap prompts.
- Keep this as separate one-blade jobs, not inline multi-color cutting.

**Done when:** A multi-color design produces an ordered set of per-color jobs
with clear operator prompts for changing vinyl.

**Shipped as:** Visible through-cut layers are grouped by fill or stroke
colour and queued as one operator-confirmed job per colour. Each job shares
the layout and cut settings, so a vinyl swap starts the next colour from the
same origin. Colour queues are rejected while oversized artwork is tiled,
because one colour cannot fit the media as a single sheet; the tiled queue is
used instead. Each colour can request 1–50 copies, and a Preview button
shows that colour with its copies in the large canvas before the job is
queued. The queue saves colour labels and per-job progress, and retry,
cancel, and automatic port resume still apply. A score layer and outline
also use their own force and speed. An HP-GL profile with two or more tool
stations selects them inline: score on station 1 and outline on station 2 in
one send, with `SP1` and `SP2` in the stream. A one-station profile keeps
the operator-confirmed tool change. Custom HP-GL profiles declare 2–8
stations; GP-GL and DMPL stay at one. Real media and color validation is
tracked with physical cutter acceptance.

### 10. Print-and-cut alignment

**Status:** Manual and scan-assisted alignment shipped; camera alignment is
hardware-gated. **Effort:** Large.

**Gap:** The existing registration crosses help align tiled panels after
cutting, and the manual flow aligns a cut to pre-printed artwork but asks the
operator to measure two marks by hand.

**Build:**
- Adjustable registration-mark geometry and a printable calibration sheet.
- Manual two-point alignment that corrects origin, scale, and rotation.
- Keep the first version manual and offline; no camera or vision dependency.

**Done when:** A printed sheet can be aligned with a manual two-point flow and
the cut lands within the chosen tolerance.

**Shipped as:** Registration crosses at the four artwork corners, with arm and
inset from the Print & Cut panel, and a two-point correction for origin,
scale, and rotation that refuses marks that are too close or a length that is
implausible. A scan of the printed sheet is decoded and its four crosses are
found by shape, then the print's own size and shape are compared with the
artwork from the six mark-to-mark distances; a stretched print, or a typed
gap that disagrees with the print, is flagged. The typed marks remain the
machine measurement, because a scan's origin and rotation are unrelated to
the cutter bed. A printable calibration sheet, a cutter-mounted camera, an
optical sensor, and bed calibration remain.

## Build Order While the Cutter Is Unavailable

The value ranking above puts calibration first because every hardware result
depends on it. Implementation order should still use the hardware-free work:

1. Boolean operations for closed editable paths.
2. Object-aware selected artwork and a preview overlay for cut order.
3. SVG and PDF text outlining.
4. Calibration and serial diagnostics when the CM-24 is available.
5. Native USB bulk and live carriage controls after calibration.
6. True-shape nesting and color separation after the queue and registration
   foundations.
7. Print-and-cut after manual registration is proven.

## After the Foundations

- Trace-mask overlay with minimum-area filtering, hole handling, and smoothing.
- Travel-order optimization by color, layer, or nearest endpoint.
- Recent job history with saved geometry and one-click resend.
- Optional physical sheet numbers or assembly labels.
- Port auto-reconnect and cutter-state querying.

## Recently Discussed Candidates

### FlexiSign CSM profile metadata import

**Status:** Candidate. **Effort:** Small to medium.

Use `.csm` sections to discover model names, serial settings, dimensions,
resolution, and force or speed metadata. Prefill the custom cutter where those
values map, and add a machine to the built-in catalog only after its command
dialect is verified. Do not copy proprietary command templates into the
repository or assume every profile uses the current CAMM-GL output.

## Open Decisions

- Whether material recipes or cutter profiles own the default force and speed.
- Whether batch advancement should require a confirmation on every sheet or
  allow an explicitly enabled timed pause.
- Whether SVG extraction should return normalized path data or flattened
  polylines to the plotter layer.
- Whether print-and-cut alignment should use the tiling registration geometry
  or a separate printed-mark standard.
