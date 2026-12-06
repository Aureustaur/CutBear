# Changelog

All notable changes to **CutBear** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [1.0.0] - 2026-12-06

CutBear 1.0.0 is the first stable release: the local-only cutter workflow, the
Layout & cut screen, saved layouts and the colour queue are now the 1.0
baseline. The changes since 0.1.6 are below.

### Added

- **The artwork's own ratio lock.** Placement and the Layout & cut toolbar have a
  Lock ratio box next to the artwork size, on by default. Untick it and Artwork
  width and Artwork height size the two axes independently (the artwork is then
  stretched); the Scale % field, Actual size and Fit artwork to sheet put it back
  in proportion.
- **The right panel folds.** Every section (Cutter Setup, Production, Print &
  Cut, Saved Jobs, Cut Source and its parts, Placement, Vinyl Layout, About, and
  the Send stage's Summary, Colours, Batch, Preflight and Destination) is a
  collapsible header. Placement and Vinyl Layout open by default; the rest start
  folded.
- **- and + buttons on the Layout & cut amounts.** Instances across and along,
  Gap, Size, Rotation and Sheet overlap can be nudged with the mouse alone, next
  to the number.
- **The artwork's own size on the Layout & cut sheet.** The caption under the
  sheet now reads "24.00 in vinyl · 4.00 in cut area · artwork 4.213 x 2.244 in",
  following Scale and Rotation, and turns red when the artwork is larger than the
  cut area, so a size can be checked without triggering an error.
- **"Scale to fit cut area" in the does-not-fit banner.** One click scales the
  artwork down so the job fits inside the cut area after its origin, then rebuilds
  the preview in place, instead of sending the operator to Fit media and Origin.
- **Rotation for Layout & cut.** The sheet has a rotation field plus 90°, -90° and
  0° buttons. The whole job is turned about its own centre before copies, the fit
  check and the preview, so a job that is too wide for the cut area can be cut on
  its side. Rotation is saved with cut jobs and restored with them.
- **Design and Layout are separate screens.** A project opens in the Design
  editing area with its design tools and no cutter panel; **Layout & cut** shows
  the sheet and the cutter panel, with the vinyl and machine settings as the
  secondary side panel. The switch is in the header bar.
- The Layout & cut sheet paints the blade paths themselves, not a resampled fill
  of the artwork, so the sheet shows the exact geometry that will cut.
- **Layout & cut** screen: a **Layout & cut / Design** switch in the header bar,
  and a new project or opened file starts on Layout & cut. It draws the whole vinyl
  sheet at true proportions, with the pin strips, the cut-area border, and the
  repeated job at its real size and position. The sheet screen sets the
  **instances** (copies across and along), the **gap** between them, the total
  instance count, **Fit media** / **Single copy**, **Size %**, **Mirror**,
  **True-shape copies**, **Tile oversized** with its overlap, and quick **Weed
  box** / **Easy-weed sections** switches. The vinyl and machine settings stay in
  the side panel.
- **Easy-weed sections** in Production: cuts a split line through every empty band
  in both directions, so a large waste web lifts in smaller pieces. Lines are only
  placed where no path crosses them, and a warning is shown when no band is wide
  enough.
- **Units** are chosen in **Settings** (millimetres or inches) and saved to
  `ui.json`, so the cutter panel, every readout, speeds, and new projects open
  in the chosen units on the next launch.
- **Vinyl stock** entry in the Production panel, just under **Material**: a preset
  picker with 15 in pin feed
  (14 in usable) and 12 in pin feed, plain 24/15/12 in rolls, or a custom stock
  with its full width, feed type, and the pin margin reserved on each side. The
  usable width feeds the roll and cut area, and the stock is saved with the app
  settings.
- **Saved vinyl sizes**: "Save size…" beside the vinyl picker names the current
  width, feed, and pin margin, and the size then appears under **Saved sizes** in
  the same dropdown, where it can be picked again or removed. Up to 12 sizes are
  kept in the app settings, so they survive a restart.
- **New Project** can fill the canvas from the vinyl cut area ("Match vinyl cut
  area"), so a project is laid out on the sheet the cutter will use.
- The Send sections name the colour they describe — **Summary · Colour 1 of 2 ·
  Red**, and the same suffix on Layout, Cut simulation and Preflight — and with
  a colour queue open the main button becomes **Send colour 2 of 2**, or
  **Colour queue complete** once everything is sent, instead of a disabled Send
  Cut.
- The Send panel now works on **one colour at a time**: with several colours it
  focuses the first ticked one, each colour row has a **Simulate** button, and
  the layout, cut simulation, preflight and summary describe that colour's job
  only. The main button reads **Cut colour 1 of N** and starts the colour queue.
- Colour **checkboxes** in the Send panel and under Set up choose which colours
  the colour queue sends; the footer button then names how many of them it will
  cut. When a colour job finishes, a **Next colour** dialog asks for the vinyl
  swap and sends the next job from the same origin, or waits.
- A **Colours** section in the Send panel listing the colour jobs and their
  copies, with a line saying so when every cut layer shares one colour, and a
  **Cut all N colours** button beside Send instead of only inside the More…
  menu.
- A **Layout** picture in the Send panel: the job drawn to scale under its
  summary, with the cut-order numbers and travel lines when that view is on and
  a blade marker that follows the cut simulation slider, so the layout can be
  checked without leaving the panel.
- A **Settings** window, opened from the top bar, with three palettes (Dark,
  Midnight and Light), an interface scale from 0.8x to 1.6x for small laptop
  screens and wall displays, and a button that lays the side panels out again
  for the current window. The palette repaints the panels, the canvas surround
  and every control; the choices are saved to `ui.json` in the user's config
  directory as they change, so the next launch opens the same way.
- A fixed frame at the top of the cutter panel: a machine and port chip that
  opens Settings when clicked, the cutter's own status with its Query status
  button, and a `Set up · Send · Cut` stepper marking the stage the panel is in
  (a running job shows Cut) with the earlier stages clickable. The frame and the
  footer stay put while only the stage body between them scrolls.
- A **Send** stage between the frame and the send: the job summary, the
  preflight findings and the destination (machine, port, and the speed, force
  and passes the cutter will receive), reached with **Review and send** on Set
  up, by clicking the stepper, or with Ctrl+Enter. The send button lives there
  beside **Back**, so one screen is one primary.
- A pinned footer under the cutter panel with one primary button that follows
  the stage — Review and send on Set up, Send (or Cut all N colours when the
  artwork has more than one) on Send — plus a **More…** menu holding Save
  Capture, the colour queue, the score-and-cut queue, the test square, the
  handoff to the standalone app and Refresh preview. While a job runs the same
  row carries Cancel and Pause.
- An optional `blade_offset = host` machine-profile setting sends `!ZO 0`, so
  a host that compensates the blade offset itself can turn the cutter's own
  compensation off. It is off unless a profile asks for it — the PNC-900 manual
  has no `!ZO` and the CAMM-GL II manual names no offset command, while only a
  third-party CM-24 guide documents it — and every other profile, and every
  non-HP-GL stream, never sends it. The cut settings name the command while
  such a profile is active, next to the motor-hold note, and the custom cutter
  panel sets it without hand-editing a machine file.
- An optional `motor_hold` machine-profile setting: a CAMM-GL III job that
  asks for it starts with `!MC`, releases the motors with `!MC 0` when its
  last path is buffered, and releases them on cancel as well. It is off
  unless a profile asks for it, and the cut settings note when the active
  machine holds its motors.
- Cancelling a CAMM-GL III job sends the documented `ESC.K` abort before the
  pen-up, so the cutter ends the instruction in progress and clears its buffer
  instead of finishing every path already streamed into it; a transport
  failure still only lifts the blade. Profiles whose manuals document no abort
  keep the pen-up alone.
- A built-in **Roland PNC-900** profile, the CAMM-GL III machine the manual in
  `info/` documents: a job selects its tool with `!ST0` — the manual's
  "Select Tool", numbered from zero — sends no force because the blade force
  is a panel slider, and uses the documented `ESC.B`, `ESC.O` and `ESC.E`
  queries. The CM-12, CM-24 and GX-24 profiles still send `SP` and `!FS`.
- A CAMM-GL III send spends the buffer space its last `ESC.B` answer reported
  and asks again only when that runs out, so a long job costs one round trip
  per bufferful instead of one per path. A full buffer makes the worker wait
  instead of relying only on the serial handshake. A transport without a read
  channel, an unreadable or failed answer, or a cutter that stays full for 30
  seconds streams on as before, and cancelling a job still stops it while it
  waits.
- A `tool_commands` key for machine profile files: `sp-and-force` (the default,
  `SP` and `!FS`) or `camm-gl3`, which selects the tool with `!ST` and sends no
  force at all, for machines whose CAMM-GL III firmware has no force command.
- While a job is running the cutter panel leads with what the machine is doing:
  the machine name, a progress bar of paths sent, the estimated time left at
  the job's speed, and the current status, with the outcome staying there once
  the job stops. The Job section keeps the job details and no longer repeats
  the progress bar or the status line.
- **Saved layouts survive a restart.** The Saved Layouts section keeps its named
  layouts (copies, gap, origin, rotation, cut area, weeding, vinyl size, cutter,
  force, and speed) in the app's settings file, so Save layout followed by Load
  still works after quitting and reopening CutBear.

### Changed

- **The cut area follows the artwork and its copies.** "Cut area follows the
  artwork" (on by default) sizes the cut area to the artwork, every copy, the
  gaps and the origin margins, so resizing the art or adding instances widens or
  lengthens the sheet instead of shoving them into tiles. Sizing the cut area by
  hand, or unticking it, leaves the size alone. The proportional sizing toggle is
  now "Lock cut area ratio" and only applies when the cut area is sized by hand.
- **Sizing the artwork sizes its cut area.** Typing a width or height now sets
  the cut area to the artwork plus its origin margin, so the sheet no longer stays
  the size of the previous artwork. The Layout & cut toolbar's Artwork size shows
  the artwork's width and height in the current units and edits the width, instead
  of showing only a percentage.
- **Artwork size is editable directly.** Placement now starts with Artwork width
  and Artwork height fields (inches, millimetres, or a percentage of the artwork's
  own size) that change Scale and keep the proportions, so sizing the object no
  longer means finding Scale. The sheet fields below are renamed Cut area width
  and Cut area length, and the Fit media button is now Fit artwork to sheet.
- **Lock ratio is on by default**, so changing the cut width now keeps the cut
  length proportional (and the reverse) unless it is switched off. Saved jobs
  from older files default to locked as well.
- **Sizing fields take inches, millimetres, or a percentage.** Cut width and cut
  length accept `150%` (relative to the artwork's own size in that direction) as
  well as `4in` and `101.6mm`, and the Scale field accepts a width such as `4in`
  or `100mm` as well as a percentage.
- Preflight now leads with the warnings that need a decision and keeps the
  informational open-path notes behind a collapsed **"N open-path note(s)"**
  count, so the list no longer reads as a wall of errors. Nothing is hidden:
  opening the count lists every note.
- The side panels open at a share of the window (17% design, 25% cutter, held
  between their minimum widths and 340/470 points) instead of a fixed 280 and
  390, so a laptop panel and a wide display both open with a sensible split.
- The window opens at 94% of the screen when the screen is smaller than the
  1500 x 950 default, and its minimum size drops to 860 x 560 so it fits a
  1024 x 600 laptop panel.
- The rarely changed **Cutter Setup**, **Print & Cut**, **Saved Jobs** and
  **About** sections of the cutter panel start collapsed, so the panel opens on
  the controls a job actually changes.
- The cutter panel scrolls its stage body instead of the whole panel, so the
  frame and the send button no longer scroll out of reach, and the batch queue
  moved from the Job section to the Send stage beside the preflight.
- Set up no longer carries the job summary or the preflight list; it ends on
  Recent jobs until the Cut stage's history takes them.
- The cutter language reads **CAMM-GL III** in the About facts and on the
  command selector instead of HP-GL, which is what the manuals call the Roland
  instruction system the built-in profiles use.
- `SP` and `!FS` are per-profile capabilities rather than assumptions: the
  built-in CM-12, CM-24 and GX-24 profiles keep sending them unchanged, and a
  CAMM-GL III profile selects its tool with `!ST` (numbered from zero) and
  leaves the force on the machine, with the cutter panel saying so.

- The standalone app sets its own text sizes instead of taking egui's 14 px
  body: body text is 16 px, buttons 15 px, small text 13 px, monospace 14 px,
  and headings 22 px, with the welcome screen's buttons, recent list, hints
  and About facts sized to match. The About facts and the welcome hints no
  longer use the small style, and the cut-order badges and sheet captions on
  the canvas are larger. Row and button padding came down with the text, so a
  panel holds the same number of rows without crowding.
- The top bar wraps its buttons instead of running them off the edge of a
  narrow window, and the status message has a line of its own under them
  instead of being laid over the row from the right.
- With the larger text, both side panels still fit their minimum widths: the
  design panel gives Size and Tracking a row each and shortens the font
  picker, and the cutter panel's port, boolean and action rows wrap instead of
  running past the panel edge. A layout test lays both panels out at their
  minimum width and fails if anything is drawn past it.

## [0.1.6] - 2026-12-06

### Added

- A **Load Image...** button on the standalone welcome screen. It opens a PNG,
  JPEG, or other image as a project of its own, so a photo or scan can be
  traced and cut without filling in the New Project form first, and its file
  dialog also offers the vector formats (SVG, PDF, AI, DXF, EPS, PS) and
  layered documents (PSD, RPSD), which open as projects of their own.
  A loaded image then offers the same trace-or-keep-raster choice as Add
  Artwork, tracing the layer already in the project instead of placing a copy.
- A **Recent files** list on the welcome screen. The six files last opened or
  saved are remembered in `recent-files.txt` beside the autosaves in the
  per-user state directory, newest first, without repeats, and each one opens
  with a click so a project can be picked up again without the file dialog.
  An entry whose file is no longer on disk is left out instead of opening
  nothing, the full path is the hover text, and a failed write only adds a note
  to the status line.
- An About section at the bottom of the CutBear panel. It names the running
  version, the git commit the build came from (marked `-dirty` when tracked
  files were edited), the build time in UTC, the license, whether the panel is
  running standalone or inside ImageBear, the cutter language, the formats it
  imports, and a link to the project, so a bug report can quote the exact build
  without leaving the app. The commit and time are stamped by a `cutbear-ui`
  build script; a missing `.git` shows `unknown`, and `SOURCE_DATE_EPOCH` keeps
  packaged builds reproducible. The standalone welcome screen shows the same
  About details before any project is open (scrolling when the window is
  short), and `cutbear --about` prints them for a terminal, so a copied binary
  can be identified without opening anything.
- A local print-to-CutBear spool. The desktop app watches
  `$XDG_STATE_HOME/cutbear/spool` (or
  `$HOME/.local/state/cutbear/spool`), with `CUTBEAR_SPOOL` as an override.
  It accepts RPSD, SVG, PDF, AI, DXF, EPS, PS, and PSD files, waits until
  the size and modification time are stable, and opens a file only when the
  current project is clean and no dialog or cut is active. Handled files move
  into `processed` or `failed` beside the spool. Raster handoffs remain.
- A local IPP print endpoint. The app serves
  `ipp://127.0.0.1:8631/printers/cutbear` (`CUTBEAR_IPP_ADDR` overrides
  it), answers printer and job attributes, and accepts Print-Job and
  Create-Job plus Send-Document for PDF, PostScript, and SVG. It writes the
  document atomically into the spool, so the existing stability and
  clean-project rules still apply. The endpoint is loopback-only and rejects
  formats CutBear cannot import.
- USB-serial discovery and reconnect. On Linux, `ttyUSB*` and `ttyACM*`
  nodes are identified from sysfs by vendor, product, manufacturer, and
  serial number, and the port list rescans every two seconds. A selected
  port that disappears stays selected instead of switching to another
  cutter, and a worker thread retries it three times before reporting
  failure. The panel stays responsive and shows "Opening", "Waiting", or
  "Reconnected" with the attempt number. A batch sheet that loses its
  port after a flushed path now reopens the captured port and resumes
  from that saved queue checkpoint, up to two times, instead of failing
  the whole sheet; a sheet with no flushed path still fails. Built-in
  CAMM-1 profiles also have a live status query: `ESC.O` reports the buffer
  and pause state, `ESC.E` reports the RS-232C error, and the panel shows
  ready, cutting, or fault. A profile with no documented status command
  reports that clearly instead of guessing. A direct USB bulk transport
  remains hardware-gated.
- Loaded-roll tracking. The CutBear panel records the physical vinyl
  length, the remaining length, and the consumed length. A cut length is
  limited to what is left, an empty roll stops the preview, and a finished
  job deducts its sheet length. A New roll button clears consumption and
  refills the loaded length while keeping the cut area. The roll, its use,
  and the remaining length are saved with the send queue and restored after
  a restart. A stock of separate rolls and offcut inventory are not tracked
  yet.
- Color-separated and explicit multi-tool jobs. The Colors section groups
  visible through-cut layers by fill or stroke colour and builds one
  operator-confirmed job per colour, so changing vinyl waits for a click.
  A mixed score/cut job can also be queued as two steps: score first, then
  wait for the blade or tool change before cutting the outline. An HP-GL
  profile with two or more tool stations instead changes tools inline: the
  score uses station 1 and the outline station 2 in one automatic send, and
  the stream carries `SP1` then `SP2`. A one-station profile keeps the
  confirmed tool change. Custom HP-GL profiles can declare 2–8 stations;
  GP-GL and DMPL stay at one. Each colour can request 1–50 copies and
  shows that colour with its copies in the large preview before the job is
  queued. Colour queues are unavailable while oversized artwork is tiled,
  because one colour cannot fit the media as a single sheet; the tiled
  queue is used instead. Job labels are saved with the queue, and older
  queues without labels still load. Real media and color tests remain
  hardware validation.
- True-shape copy nesting. A "True-shape copies" layout switch places
  copies by their actual cut segments instead of their bounding boxes and
  tries 0/90/180/270 degree rotations. The pass is capped at 100 parts and
  20,000 points and reports a nesting error rather than placing a partial
  job. A part can also sit inside a larger closed hole; even-odd contour
  filling keeps the hole empty while the surrounding material still
  collides. A stock of separate rolls, offcut inventory, and common-line
  cutting remain.
- A declared command dialect for every cutter profile. Built-in cutters and
  the custom cutter default to HP-GL / CAMM-GL, and a machine profile can set
  `protocol = hpgl`, `gpgl`, or `dmpl`. A profile file without the key keeps
  the previous HP-GL output, and an unknown value skips that file with its
  name and line instead of guessing a stream.
- Dialect-aware sending. The app send, score flow, batch, export, and worker
  use the selected profile's dialect, and the CLI keeps `--protocol` as an
  explicit override that reports when it replaced the profile's choice.
- Per-path encoding chunks for GP-GL and DMPL, matching HP-GL's cancel and
  progress behavior; the concatenated chunks stay byte-identical to the
  single-stream encoder.
- A command selector in the custom cutter, the dialect in the Setup readout
  and installed-machine labels, and a caveat when a dialect cannot transmit
  cutting force or speed.
- Recorded cutter sessions. `cutbear-cli capture` writes the profile,
  dialect, force and speed, passes, serial settings, and exact stream to a text
  capture, and `replay` sends those bytes unchanged. Control bytes are
  escaped so GP-GL's ETX survives the round trip.
- A printed-sheet check from a scan. A scan of the printed sheet (PNG, JPEG,
  or TIFF) is decoded, its four registration crosses are detected from the
  greyscale pixels, and the print's own size and shape are compared with the
  artwork by their six mark-to-mark distances, so the reading is blind to
  where the sheet sat in the scanner. A stretched print is called out by its
  worst deviation, and a typed mark gap that disagrees with the print is
  flagged, which catches a mis-jogged mark or a wrong scan resolution.
  Filled artwork, glyphs, and other non-cross shapes are ignored, and a scan
  with missing, out-of-square, or unusable marks is refused. The two typed
  marks remain the machine measurement: a scan's origin and rotation say
  nothing about the cutter bed, so a mounted, calibrated camera is still
  hardware-gated.
- SVG clip paths. A clip now trims the cut geometry to the visible area
  instead of cutting the unclipped shape. Any number of contours, a concave
  shape, and a hole all work: contours are combined by the nonzero winding
  rule, so the artboard rectangle most exports wrap around their artwork, a
  shaped frame, and a letter counter each cut correctly. A path that lies
  wholly inside the clip keeps its Bezier curves. A path a single convex clip
  cuts is trimmed with the half-plane clipper, which stays linear in the point
  count, so a traced bitmap with thousands of points crossing the artboard
  imports as fast as the unclipped file. A concave or multi-contour clip is
  intersected as closed contours through the workspace Boolean, so the cut is
  flattened but correctly topologised, and an open stroke centreline is split
  at the clip's edges. A clip child filled with the even-odd rule is folded to
  the same region under the nonzero rule by exclusive-oring its contours, so a
  counter cuts out of the clip and an overlapping pair cuts only where one
  covers, in both the `clip-rule` attribute and `style` form; a clip whose
  even-odd child cannot be folded is reported and cut unclipped. Nested groups inherit their parent's clip and the
  clip's own transform is applied. A nested clip, more than 1,024 clip
  points, a clip with no closed contour, or one the Boolean has to refuse is
  left unapplied, the unclipped geometry is cut, and the warning says exactly
  what was skipped. A `<symbol>` instance no longer reports a clip it already
  honours. `<use>`, `<style>` rules, pattern, and gradient fills already
  resolved through the parser and now have tests.
- SVG masks. A mask made of fully opaque shapes — the white-on-transparent
  mask most exports use to hide part of a design — now trims the cut the way a
  clip path does, and the mask rectangle is applied with it, so a mask that
  covers only part of the artwork cuts only that part. A luminance mask keeps
  its white shapes and an alpha mask keeps any opaque colour. A mask that
  blends, changes opacity, paints with a gradient or pattern, carries a
  stroke, or is itself masked is reported and cut unmasked, and that warning
  now says so.
- External stylesheets. A document that links one — `<?xml-stylesheet?>`,
  a `<link>` whose `rel` names a stylesheet (including
  `rel="alternate stylesheet"`), or an `@import` rule inside a `<style>` block
  — is reported instead of being cut as though the stylesheet had no say. Resolving one would mean reading a file
  or network resource out of an untrusted document, and honouring it
  faithfully would need a CSS cascade over the mark-up, so it is out of scope
  for a local import and the warning says which shapes may come out unstyled.
  A style block inside the document still resolves as before.
- SVG stroke outlines. A stroke-only path is now cut as the band the artwork
  shows: the stroke is expanded to its own width, caps, joins, and dashes, so
  a thick stroke cuts along both of its edges instead of a single line down
  the middle, and the result is a closed contour rather than an open one. A
  filled path is still cut at its fill, because the fill defines the piece
  even when it also carries a stroke. A stroke that cannot be expanded falls
  back to its centre line and reports that it did.
- Keyboard-first operation and a real job pause. The CutBear panel sends with
  `Ctrl+Enter`, pauses or resumes with `Ctrl+P`, cancels with `Ctrl+.`, and
  recomputes the preview with `Ctrl+R`; the app opens with `Ctrl+O`, saves with
  `Ctrl+S`, and saves to a new file with `Ctrl+Shift+S`, and each button names
  its chord on hover. A paused job stops between paths without dropping the
  connection, says which path it stopped after, keeps the bytes the cutter
  already buffered cutting, and still stops on cancel. The standalone app also
  gains Save and Save As for the open project, which releases that instance's
  recovery snapshot.
- A send queue that is safe on a shared machine. The parked batch records the
  instance slot that confirmed it, so a second window neither restores nor
  clears a batch another open window is still sending, and says whose it is
  instead of cutting the same sheet twice. Saving merges with the queue on
  disk rather than replacing it: another window's batch, ledger entries, and
  roll survive this window's save, and only the window that owns a finished
  batch clears it. The read, merge, and write runs under the same
  operating-system file lock the autosave slots use, so two windows saving at
  the same instant cannot each read the queue before the other's write and
  then drop it, and a save that cannot get the lock in five seconds reports
  that instead of hanging the window. A batch left by a crashed window still restores, and   the window that resumes it claims it.
- One action cuts every colour. **Cut all colours** beside Send queues one job
  per colour group in colour order, waits after each colour, and names the
  colour and its place ("Colour 2 of 2 · Black") in the queue and its Send
  button, so the operator swaps vinyl and confirms instead of previewing each
  colour by hand. Copies per colour still apply, and every colour starts from
  the same origin with the layout and settings captured when the queue started.
- The canvas shows the artwork, not empty sheet. The preview now zooms to the
  cut geometry with a small margin instead of drawing a small design as a speck
  in the middle of a 310 × 510 mm sheet, and every cut layer is painted under
  its cut lines in its own fill colour. A black-and-red design therefore reads
  as black letters and a red heart within one screen, while the blade lines stay
  on top.
- EPS colour separation. Each paint colour in a PostScript file becomes its own
  layer with that colour as its fill, so a black-and-red design arrives as two
  colour groups the cutter panel can preview and send one at a time, or all
  together. Compound paths take the colour set before their `fill` — the way
  Illustrator writes a white background with knocked-out artwork — and a white
  paint that covers the page is recognised as the page background and skipped,
  so it neither cuts nor swallows a trim to the artwork. A file with no
  `%%BoundingBox` falls back to the painted artwork's own extent, so a
  full-bleed background is still recognised without a declared page.
- One-click canvas trim. A project whose artwork sits inside wide margins can
  be cropped around it with **Trim to Artwork**: the button measures the cut
  geometry exactly as a cut flattens it — imported SVG, text glyph outlines,
  layer transforms, stroke expansion — and crops the canvas to whole pixels
  around that rectangle, moving every layer with it. It follows the cutter
  panel's layer roles, so a layer set to Ignore keeps its margins and scored
  layers count as artwork. Blade offset and overcut stay inside the new sheet,
  undo restores the previous canvas, and a project with no artwork to cut says
  so instead of cropping to nothing.

### Changed

- README installation names, the compatibility matrix, the roadmap, and the
  generated release notes now target 0.1.6 and
  `cutbear_0.1.6_amd64.deb`.
- Fail-closed parking is dialect-aware. HP-GL still sends `PU;`, DMPL sends
  its own park sequence, and GP-GL only lifts and flushes, so a stopped GP-GL
  job no longer writes a foreign HP-GL command.
- `make gate` now also covers the dialect migration, the GP-GL and DMPL
  per-path encoders, and the capture corpus. GP-GL and DMPL remain
  experimental until a real capture verifies a machine.
- The capture corpus lives in `compatibility/captures` and holds synthetic
  HP-GL, GP-GL, and DMPL streams plus a two-pass cut and a score-then-cut
  flow. Every capture replays byte-for-byte; the synthetic streams match their
  encoders, the two-pass capture checks the repeated path, and the flow checks
  score settings and score-before-cut composition. Real-machine captures remain
  hardware-gated.
- The app's send panel has Save Capture..., which writes the exact stream the
  Send action would use, including a score-then-cut flow, without opening the
  port. It shares the capture format and corpus, so a saved session can be
  replayed byte-for-byte.
- The send queue is durable. A batch's captured sheets, machine, port, and
  per-sheet completed-path checkpoint are saved to `queue.json`; a restart
  restores the unfinished batch and resumes after the paths already flushed.
  A corrupt queue is quarantined so it cannot block launch.
- Open windows no longer share one autosave file. Each CutBear window claims
  one of four instance slots through an operating-system file lock (`flock` on
  Unix, a zero share mode on Windows) and writes `recovery-<slot>.rpsd`, so a
  second window cannot overwrite the first's crash snapshot. The kernel
  releases the lock when a process exits, is killed, or crashes, so a
  suspended, minimised, or briefly unresponsive window keeps its slot and a
  dead one frees it at once. Recovery restores the newest snapshot that no live
  window owns and consumes it, a corrupt snapshot is quarantined without hiding
  a good one in another slot, and a snapshot left under the old single-instance
  name is still recovered. A window that finds all four slots in use keeps
  working with autosave off and says so.
- Imports have an untrusted-input boundary. An imported file or in-memory
  buffer above 64 MiB is refused before it is read or parsed. DXF, PDF, and
  PostScript stop collecting at 50,000 paths, so a compact file cannot
  allocate millions before rejection. One DXF path is capped at 250,000
  points: declared LWPOLYLINE and SPLINE counts are checked before the
  vertices are collected, and the accumulated points are capped as well,
  including bulge arcs. A compact file that declares millions is rejected
  before the path-count check sees the path. Every importer now caps points
  two ways: 250,000 in one path and 2,000,000 for the whole file, because the
  path ceiling alone still allowed billions of points across 50,000 paths.
  DXF, PDF, PostScript, and the direct SVG cut share a 20-second parser
  deadline checked between chunks of work; the SVG cut also checks the
  document size before it is parsed and counts the contours it collects.
  SVG and PSD have no cooperative hook inside the parser, so importing them
  as artwork runs in a child CutBear process that converts them to native
  RPSD. A 20-second deadline kills and reaps that child, which leaves no
  parser running after the app gives up. The desktop app and the CLI apply
  the file limit to SVG, PSD, raster, and the vector importers; native
  `.rpsd` projects are exempt so a large legitimate project still opens,
  including when one is added as artwork to another project.
- A deterministic malformed-input corpus feeds fixed framing mistakes and
  256 seeded mutations into every vector import entry point: DXF, PDF,
  PostScript, SVG, and PSD. SVG and PSD cases are written to temporary
  files for their loaders. A parser must return a result or an error,
  never panic. The direct SVG cut has its own seeded harness: 1,000
  corrupted and 300 generated documents must return a result or an error,
  stay inside the caps, and finish in bounded time, and hand-built documents
  that exceed one path's points, the contour count, or deep nesting are
  stopped by the cap that owns them.
- The release workflow can sign and notarize the macOS bundle when a
  Developer ID certificate is configured: it assembles the app, signs the app
  and `cutbear-cli` with the hardened runtime and a secure timestamp, submits
  the app to Apple's notary service, staples the ticket, and checks the result
  with Gatekeeper before the archive is written. Releases are unsigned by
  decision, because notarization needs a paid Apple Developer Program
  membership, so the step reports a notice and publishes the bundle as built;
  the README documents the two Gatekeeper overrides and the manifest and
  build provenance a user can check instead. A half-configured secret set
  fails the release, and so does a published macOS archive without a
  signature once a certificate is configured.
- The CutBear panel shows a recent-job ledger of up to 50 finished, failed,
  and cancelled jobs with path counts and messages. The ledger is restored
  with the queue and survives a project switch.

### Fixed

- **The cut area left a blank strip beside the copies.** It was sized from the
  document canvas, so an imported drawing with transparent padding produced a
  22.12 in cut area around 19.4 in of copies. The fit now measures one copy's
  built cut bounds (ink plus any weed margin) and lays the copies out from that,
  so the cut area hugs the artwork while every copy still fits.
- **The Vinyl Layout preview showed only the first row of a busy sheet.** Its
  drawing stopped after 6,000 points, which a 25-copy design reached partway
  through. It now samples each path down to a few dozen points, so every copy is
  drawn even on a dense sheet.
- **Colour preview and the colour queue disagreed.** A colour job defaulted to
  one copy while Simulate showed the layout's whole copy grid. Both now build
  the same colour layout: the layout's grid when the per-colour quantity is left
  alone, or that explicit quantity in one row when it is set, so what Simulate
  shows is what the queue sends.
- **A paged copy grid now says why.** When copies move to another sheet, the
  sheet pager explains the width the copies need and the cutter's cut width. If a
  weeding aid is in the cut it adds the weed margin that would bring them back
  onto one sheet (2.08 mm for six 4 in copies on a CM-24) as a clickable value
  that sets the margin and rebuilds; with weeding off, or when the margin never
  reaches the cut's width (a vertical weed split alone, or a split skipped for
  lack of an empty band), it says to reduce the copies or the gap instead. A
  suggestion is only shown after rebuilding at it fits every copy on one sheet.
- **The last copy was sliced at the sheet edge.** A repeated grid that runs past
  the cut area was tiled like one oversized drawing, so the copy crossing the edge
  was cut through and left half on each sheet. Copies now page whole: as many as
  fit go on a sheet and the rest move to the next one, with no shared band. The
  CM-24's 584 mm (22.99 in) cut width is the limit, so six 4 in copies still need
  two sheets.
- **Weed margin is adjustable where the weeding switches are.** The weeding
  margin is now a field beside the Layout & cut Weed box / Easy-weed switches and
  stays visible in Production for every weeding aid, not only the box and splits.
  Changing it resizes the cut area to match.
- **Weeding belongs to each copy, not the sheet.** The weeding box and easy-weed
  splits are now added to the artwork before its copies are repeated, so every
  copy gets its own box and its own section lines; there is no guesswork about
  which copy a path belongs to. The gap is measured between the weed boxes, and
  the cut area is sized to hold every box, its gap and the origin margins.
- **A tiled job showed an empty sheet.** The Layout & cut sheet only knew how
  to draw the single-sheet preview, so once a job was tiled (or the fit check sent
  it to tiling) the sheet stayed blank and changing Instances appeared to do
  nothing. The sheet now draws the selected tiled sheet, with a "Sheet 1 of N"
  pager above it and the sheet number in the caption.
- **Tiled jobs failed whenever the origin was not zero.** Every sheet was cut at
  the full cut-area width and then shifted by the single-sheet origin, so the last
  tile overflowed and the whole job reported "does not fit" (for example 107 mm on
  a 101.6 mm cut area) even with Tile oversized ticked. Tiling now ignores the
  single-sheet origin, because each tiled sheet is a fresh piece of vinyl, and the
  copies split into sheets instead of erroring.
- **Placement errors were written in millimetres and hid the origin.** A job
  4.02 in wide refused to fit a 4 in cut area with "cut is 107 x 57 mm", even
  though the view was in inches: the error is now written in the display units,
  and when a non-zero origin is what pushes the job off the sheet it says so
  ("it starts at origin 0.197 in across and 0.197 in down"). Changing units
  rebuilds the preview so the message follows the setting, and the hint beside
  the error now includes setting Origin to 0.
- **The sheet's size labels were tiny and clipped.** The vinyl and cut-area
  caption under the sheet was 11 pt and cut off at the sheet's 12 pt painting
  margin, so only part of "24.00 in" showed. The caption is now 14 pt, drawn in
  the panel's own area with room underneath it, and the sheet's own "pins" and
  "spare" labels and the header line above it were enlarged too.
- **Long status text was cut off.** The header shortened every status to 72
  characters, chopping warnings mid-sentence; the status now wraps in full so the
  warning and the file it came from can be read.
- **A job that no longer fits looked like lost artwork.** Shrinking the cut area
  below the job dropped the preview and left a blank sheet with no explanation,
  because the error label was added after the sheet had taken the whole panel.
  The sheet now carries a visible message with the sizes and the three ways out
  (Fit media, a wider cut area, or tiling), and the vinyl and cut-area captions
  sit below the sheet instead of on top of the artwork.
- **Layout & cut stretched any job on wider stock.** The sheet drew the cut area
  across the full vinyl width while the job's millimetres were projected across
  its own narrower cut width, so a 17 in cut area on a 24 in roll was drawn 1.4x
  too wide. The cut area now keeps its real share of the stock, the spare vinyl is
  shown beside it, and its width is labelled.
- The chosen units were reset to millimetres when a new project reset the cutter
  panel, so an inch setting looked like it had not been saved. A document reset now
  keeps the units, and a regression test covers it.
- The artwork fills behind the blade lines were drawn in document pixels
  rather than where the job was placed, so a filled copy of the artwork sat
  mirrored and offset from its own cut lines, and the counters in letters were
  filled solid. The fills now follow the same flip, scale, origin, mirror, and
  copy placement as the job, skip counter contours, and stay off while tiling,
  nesting copies, or print-and-cut alignment moves the geometry. The fills are
  also triangulated now: egui fills a path with a triangle fan that only covers
  a convex outline, so concave letters and the heart's notch came out darker
  where the fan's triangles doubled up. Counters, such as the hole in an A or
  an R, are cut out of the fill through a zero-width bridge instead of being
  left solid.

- The About facts on the welcome screen sat against the left edge of the
  window instead of under the centred title, which pushed the labels and
  values far apart. They now sit in a centred two-column block, and the side
  panel keeps them at its own left edge.

- A one-station send with fold lines but no through cut now sends its score
  job instead of doing nothing. The tool-change queue and its label appear
  only when the artwork has both a score and an outline, and a score-only job
  is labelled "Send Score".

## [0.1.5] - 2026-12-05

### Added

- The branding rollout is complete. The README header now shows the primary
  logo, and the new Branding section documents both the square app icon and the
  primary logo, their intended use, and the native icon formats derived from
  the 1024 px source.
- Every portable archive now carries both `cutbear-logo.svg` and
  `cutbear-icon.svg`. The Linux packaging check fails if either SVG is
  missing, and the Windows and macOS packaging steps copy both files.
- The 1024 px icon remains the single raster source for
  `packaging/cutbear.ico`, the macOS `AppIcon.icns`, and the Debian hicolor
  application icon, so all platform icons stay visually aligned.
- This release finishes the branding work introduced in 0.1.4: the mark is now
  documented, packaged, and present in every download rather than only in the
  application and installer files.

### Changed

- README installation names, the compatibility matrix, the roadmap, and the
  generated release notes now target 0.1.5 and
  `cutbear_0.1.5_amd64.deb`.
- Archive contents documentation now names both SVG branding files instead of
  only the logo.

## [0.1.4] - 2026-12-05

### Added

- New CutBear logo and app icon. The supplied raster artwork was converted
  into layered SVGs for the README and release archives, and the Windows
  installer icon was regenerated from the new 1024 px icon.
- The ImageBear rename. Current documentation, UI copy, source comments,
  engine-update scripts, and the Cargo git source now use
  `github.com/morganlowe/ImageBear`; the upstream crate remains published
  as `photobear-editor-core` for compatibility.
- Fail-closed cutter sending. HP-GL streams start with an explicit pen-up,
  cancellation and transport failures make a best-effort `PU;` plus flush,
  and dropping a running job lifts the blade before the worker exits.
- Byte-exact HP-GL, GP-GL, and DMPL conformance tests covering closed
  paths, passes, coordinate scaling, chunked writes, failure parking, and
  successful-send parking counts.
- TCP read and write timeouts, so a stalled network cutter cannot block a
  worker indefinitely.
- SVG missing-font detection on `<text>`, `<tspan>`, fallback family lists,
  and inline `style="font-family: ..."`, without accepting an unrelated
  fallback face. CSS `<style>` rules and external stylesheets remain
  unsupported.
- Durable autosave writes. Snapshots and source paths are synced before
  rename, stale temporary files are cleaned, and a corrupt snapshot is
  quarantined as `recovery.rpsd.corrupt` instead of blocking startup.
- Reproducible Linux release archives and Debian packages, a post-publish
  verification job that checks both checksum manifests and every archive,
  and Windows/macOS workspace checks in CI.

### Changed

- Release notes now derive the tested platform list from the artifacts that
  were actually built, instead of always claiming Linux, Windows, and macOS.
- The release workflow documents that normal releases use the tag-triggered
  workflow with the protected-tag ruleset enabled; v0.1.3 needed a one-time
  tag retarget after its CI fix.
- README and compatibility docs describe the new branding, ImageBear rename,
  fail-closed sending, and the remaining font-scanner limits.

## [0.1.3] - 2026-12-05

### Changed

- Cutter geometry extraction now lives in CutBear. SVG direct-cut paths and
  text glyph outlines are shaped with `resvg` and `cosmic-text` in
  `cutbear-plotter`, so cutting no longer depends on PhotoBear engine APIs.


### Added

- Autosave and crash recovery for open projects. Changed documents are
  snapshotted as lossless `.rpsd` files under the user state directory, the
  header marks unsaved changes with `*`, and a snapshot left by a crash is
  restored with its original source path on the next launch. A clean shutdown
  removes the recovery files.
- Regression tests for autosave snapshots, launch recovery, the dirty marker,
  and shutdown cleanup.
- SVG and PDF text outlining. Imported text is shaped with the installed
  fonts and becomes true glyph contours before cutting, including rotated
  text. A missing font is reported and only that text is skipped; PDF and AI
  path operators keep importing exactly as before.
- Regression tests for SVG text and PDF text rotations, missing fonts, and
  existing paths that must keep their geometry.
- Subtract, Intersect, and Exclude controls in the Design panel. Each
  operation combines the active closed vector path with a picked layer and
  replaces both inputs with the result, so the canvas has one combined layer.
- A Show cut order option in the cut simulation. The preview numbers each
  path, marks its start point, and draws travel moves between paths so the
  order can be reviewed before sending.
- Adobe Illustrator (`.ai`) files open through the PDF-compatible importer in
  both the app and the CLI, with the same path-only limits and warnings.
- Malformed-input tests for PDF, DXF, and SVG import, so truncated streams,
  bad numbers, and incomplete markup are rejected instead of panicking.
- EPS and PostScript import. Filled and stroked paths keep their exact cubic
  Bezier curves, so a vector file like `ohgeeze.eps` cuts as drawn instead of
  tracing a raster companion. The page comes from the file's bounding box,
  arcs and rounded corners become curves, show text is outlined through its
  findfont font as glyph curves, and images, clipping, and shadings are
  reported and skipped, and `cutbear-cli inspect` reads the same files. A raster file with an `.eps` or
  `.ps` companion offers to import the vector file instead.
- A Design panel in the standalone app with live type and path offsets, so a
  design can be finished without going back to PhotoBear. Type picks from the
  fonts installed on this machine, sets size and tracking in millimetres on the
  vinyl, and keeps editing like any other layer. Convert to outlines replaces
  the type with the font's true glyph paths, and a drag records one undo step.
  Outset and Inset offset the active vector layer into a new layer, leaving the
  original editable; open paths are reported instead of offset.
- Declarative machine profiles. A `key = value` file in the machines
  directory (`~/.config/cutbear/machines/*.ini`, or `CUTBEAR_MACHINES`) adds a
  machine to the Setup menu next to the built-in cutters, with its own limits,
  serial settings, and setup note. One bad file reports its name and line
  instead of hiding the rest, and `packaging/machines/example.ini` is a
  template to copy.
- Manual print-and-cut. Print marks adds registration crosses inside the cut
  artwork and leaves them out of the cut, and Print & Cut turns and scales the
  job to two measured marks, so the cut follows the printed sheet. The
  alignment refuses marks that are too close or a length that is off by more
  than 25%, and reports when the aligned cut would run off the media.
- Cut simulation in the standalone preview. Simulate, Pause, Replay, and Reset
  move a cutter head along the selected sheet at its feed rate, draw the
  completed path in orange, and scrub to any cutter position before sending.
- Per-layer through, score, and ignore roles in the Layers pane. A mixed sign
  can put fold lines on score layers and the outline on through layers; the
  score job runs first and the outline second on one port and one loaded
  media, so the two stay on the same origin. Score force and speed are
  separate from the outline, and the outline keeps the blade offset, overcut,
  and weeding box. `CutFlow` and `spawn_flow` in `cutbear-plotter` build and
  send the two jobs.
- Boolean weld of overlapping closed paths in `cutbear-core`, exposed as
  Weld overlapping paths in the app and `--weld` in the CLI. Subtract,
  intersect, and exclude share the tested operation and now have Design-panel
  controls.
- A calibration pattern of a ruler, nested squares, cross, and scale bar, plus
  `solve_scale`, `solve_origin`, and `correction_notes`; `cutbear-cli
  calibrate` writes it as HP-GL.
- Per-machine scale and origin correction stored with the job preset and
  applied after placement, with Scale X, Scale Y, Origin X, and Origin Y
  controls in the app.
- Object-aware selection cuts: when the mask covers a whole vector layer, its
  true geometry is cut instead of the pixel boundary.
- Preflight measures the gap between non-adjacent segments, so a long thin
  sliver is reported even when every chord is long.

### Changed

- Inches or millimetres can be selected for every measurement: sheet and
  tiled layout sizes, offsets and overlaps, custom cutter limits, preflight
  findings, placement warnings, calibration guidance, and new-project sizes.
  The CLI accepts a global `--units mm|in` and uses it for printed values and
  length options. Stored geometry stays in millimetres.
- Boolean Weld fails closed: if the artwork is above the 8,000 segment
  limit or its kept edges cannot be chained into closed loops, it returns a
  warning and no geometry, and the production pipeline cuts the paths
  unmerged. Regression fixtures cover overlapping lettering, counters,
  shared and coincident edges, corner contacts, and the segment limit.
- Duplicate paths are detected within a tolerance (0.05 mm by default)
  instead of only exactly equal geometry, so near-duplicate imports are
  removed and reported.
- Duplicate detection and self-intersection checks use bucket indexes instead
  of comparing every pair, and the collinear tolerance in segment
  intersection tests is scaled by segment length.
- The CLI prints cut length rather than labelling it as travel.
- The README no longer claims text and raster layers cut directly.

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

[1.0.0]: https://github.com/morganlowe/CutBear/releases/tag/v1.0.0
[0.1.6]: https://github.com/morganlowe/CutBear/releases/tag/v0.1.6
[0.1.5]: https://github.com/morganlowe/CutBear/releases/tag/v0.1.5
[0.1.4]: https://github.com/morganlowe/CutBear/releases/tag/v0.1.4
[0.1.0]: https://github.com/morganlowe/CutBear/releases/tag/v0.1.0
[0.1.2]: https://github.com/morganlowe/CutBear/releases/tag/v0.1.2
[0.1.3]: https://github.com/morganlowe/CutBear/releases/tag/v0.1.3
[0.1.1]: https://github.com/morganlowe/CutBear/releases/tag/v0.1.1
