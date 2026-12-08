# Changelog

All notable changes to **CutBear** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [1.1.1] - 2026-12-08

CutBear 1.1.0 was tagged but not published: the release gate found
[RUSTSEC-2026-0650](https://rustsec.org/advisories/RUSTSEC-2026-0650) in the
locked `serde_json` 1.0.154. This release publishes the same changes with
`serde_json` 1.0.157.

### Changed

- **The editor engine is ImageBear 2.0.0.** CutBear now builds against
  `imagebear-editor-core` 2.0.0, the release that carries non-destructive
  layer styles. The cutting side keeps its own SVG geometry and glyph
  outlines, which 2.0 moved out of the engine, so nothing about cutting
  depends on the new release.

- **The Image workspace follows ImageBear's canvas and rulers.** The canvas
  now fills the workspace with the rulers overlaid on its top and left, and
  the old in-canvas title, hint bar, footer, and floating Fit/100% badge are
  gone; fit uses ImageBear's 36-point pad and the zoom controls moved into
  the status bar. Rulers pick a readable 1/2/5 step at every zoom, draw major
  and minor ticks in the document unit, and mark the pointer in cyan. Drag a
  guide out of either ruler, Alt-drag to move it, drop it back on a ruler to
  delete it, and toggle guides from View > Guides or Ctrl+;. A pixel grid
  appears at 400% and above.
- **Brush presets are picked from painted previews.** The options bar shows
  the current brush's preview, name, and size, and opens a grouped picker
  (General, Calligraphy, Dry Media) whose rows carry a painted tip, name, and
  diameter, with size and hardness at the foot. Editing any brush value
  labels the brush **Custom** instead of leaving a preset name over different
  settings. The duplicate preset list in the dock is gone, and the inspector's
  long explanatory paragraphs were trimmed so the brush controls stay in view.

### Fixed

- **`serde_json` 1.0.157 closes RUSTSEC-2026-0650.** The 1.1.0 tag was never
  published because the advisory check failed on 1.0.154; the lockfile now
  uses the fixed parser.
- **Adding type kept the Image sheet in place and stopped the zoom jump.**
  Choosing Type or dropping a text layer used to swap the white image sheet
  for the cutter's tiled media and then refit the view to the new glyphs, so a
  small text box filled the whole viewport while the status bar still read
  Fit 64%. The Type and vector fallback now draws the document's own sheet and
  visible composite at the same fit, with no cut paths or duplicate text on
  top. A drag shorter than one line or narrower than a couple of glyphs places
  point text instead of a box that clips the words into fragments, and text
  dropped at the pointer stays at that point on the sheet.
- **Ruler labels were double-converted.** An inch ruler read 0.079, 0.157,
  0.236 instead of 2, 4, 6 because the display conversion ran twice; labels
  now come from the document position in millimetres converted once.
- **Guides painted across the inspector.** Guide lines ran the full width of
  the canvas painter, through the side panel and status bar; they are now
  clipped to the sheet.
- **Area-text cuts clip at the box edge, mid glyph.** A text box with a height
  used to drop any line whose baseline sat below the bottom from the cut, so a
  line the canvas showed half-clipped disappeared from the blade entirely. The
  cut now clips the flattened glyph outlines against all four edges of the box,
  the way the canvas clips its copy, so a word too long for the box or a glyph
  whose bearing spills outside it is cut off where the canvas cuts it: each
  crossing contour gets vertices on the line and closes along it, exactly where
  the canvas stops drawing. Dragging a text box out with the **Type**
  tool also draws the rectangle live while the pointer moves, not only on
  release.
- **The Image screen paints when you pick a brush.** The canvas used to switch
  between the pixel editor and the object editor based on which inspector page
  was open and whether the active layer happened to be a raster, so choosing
  the brush with a type or shape layer selected left a canvas where a drag did
  nothing, with no message. The canvas now follows the tool you chose: the
  pixel tools always show the pixel editor, and choosing a pixel tool when a
  vector or type layer is active adds a transparent **Paint** layer above the
  artwork and selects it. A new project also opens with the brush chosen, so
  the first drag on a new sheet paints. The zoom and pan reset when a different
  document opens, so a new canvas cannot inherit the previous file's view and
  leave clicks outside the image.

### Added

- **The Image workspace reads like a sign editor again.** The pixel canvas now
  opens on a white vinyl sheet instead of a transparency checkerboard (View →
  White canvas brings the checkerboard back), with millimetre or inch rulers on
  by default and an optional alignment grid. Right-clicking the canvas opens a
  real menu with Undo/Redo, Select all/Deselect, Fit, 100%, zoom steps, the
  ruler/grid/paper switches, and the floating tool settings. The tool rail adds
  **Hand** and **Zoom** (Z) view tools beside the distinct **Smart fill** icon.
  The Image page lists the engine's twelve brushes in a **Brushes** library
  rather than hiding them in a combo, the colour dock has a labelled **Picker…**
  with the full hue/saturation/alpha picker, and the Layers page replaces its
  two instruction paragraphs with thumbnail rows, an eye toggle, and compact
  **+ Paint**, **Duplicate**, and **Delete** buttons.
- **Smart fill colours line art without flooding the layer.** The new **Smart
  fill** tool (H) reads the visible artwork instead of only the active layer:
  the pixel under the click seeds the fill, pixels that differ from it beyond
  the tolerance are the boundary, and the result is written into the active
  raster layer as one undo step. **Gap** closes hairline breaks in the outlines
  before the fill spreads (a 3 px break in a drawing no longer leaks the colour
  out), and the fill honours the pixel selection. Because the boundary comes
  from the composite, line art sitting on its own layer over an empty paint
  layer now holds the fill exactly where it should.
- **Area text with a real box.** Type can now live in a box with a width and a
  height: long copy wraps to the width and is clipped at the bottom edge, using
  the engine's `box_height`. The Type page's Wrap control is now **Text box**
  with width and height in millimetres, and **Clip** turns the height off again
  for a box that grows downwards. Dragging with the **Type** tool draws the box
  out on the sheet and types into it, while a plain click still places point
  text. The cut follows the box, so copy clipped on the canvas is not cut.
- **Type effects cut as real paths.** The stroke and drop shadow on a type
  layer are no longer canvas-only. The cut grows the letters by an outside
  stroke's full width or a centre stroke's half, so the counters shrink by the
  same amount; an inside stroke leaves the letters' own line where it is. A
  drop shadow adds an offset copy of the letter outlines, so the blade cuts the
  shadow too. Effects are measured in the document's pixels, the way the canvas
  draws them, so the cut matches the preview. A stroke or spread too wide for
  the letters to carry is reported on the cut plan and the plain outlines are
  cut instead of dropping the letters from the job.
- **A right-click on the canvas opens the tool settings** where the pointer
  is: size, hardness, opacity, flow, spacing, blend mode, and colour for the
  brush and eraser, and tolerance, contiguity, opacity, and colour for the
  fill. Escape or the close button puts it away. This is ImageBear's
  right-click brush popup, on the Image canvas.
- **Vectorize and Rasterize in one click.** The Image page traces the active
  image into editable vector layers, one per colour (up to six), for the cut;
  and rasterizes a type, vector, or smart layer into pixels so it can be
  painted on for retouching. Rasterize does not bake layer effects, and the
  button says so.
- **A new project opens landscape.** Signs are wider than tall, so the New
  Project dialog starts on an 18 × 12 in board instead of the stock 12 × 18;
  the presets keep their real trade sizes, and the dialog's Orientation and
  **Match vinyl cut area** controls turn or size the canvas from there.
- **Type gains a real style block.** The Type page now carries a **Fill**
  colour well with the twelve paint swatches, a **Rotation** angle that turns
  the selected layer about its own centre (type used to have to be converted
  to outlines before it could rotate), and a **Wrap** box: give it a width in
  millimetres and long lines wrap inside it, or leave it off for point text
  that runs as wide as the line needs. All three are live on the selected type
  layer, one undo step per edit, and remembered for the next layer. Bold,
  italic, alignment, line height, tracking, and the arc bend are unchanged.
- **Type carries layer effects.** The Type page now has a **Stroke** with a
  width in millimetres and an outside, centre, or inside edge, a **Shadow**
  with an offset and a blur, and a **Glow** with a size, each with its own
  colour. They are the engine's non-destructive layer styles, so the letters
  stay editable, a drag previews live, and the edit undoes as one step. They
  draw on the canvas and now cut with the letters.
- **New documents open on a sign or decal canvas.** **New Project** now leads
  with a canvas preset — decal (4 × 6 in), bumper sticker (3 × 8 in), small
  sign (12 × 18 in), yard sign (18 × 24 in), storefront sign (24 × 36 in), or
  banner (24 × 48 in) — drawn as a live outline at its real proportions, with
  Portrait/Landscape and millimetre or inch entry. Picking a preset also names
  a still-generic canvas after it; editing the size or orientation returns the
  picker to Custom. A **Detail** setting chooses the canvas resolution — Cut
  (1 px/mm), Standard (2), Detail (4, the default), or Photo (8) — so a placed
  photo keeps its detail when it is traced, while the cut size stays exact at
  every setting. The dialog shows the resulting pixel size and megapixels, and
  a canvas that would exceed 24 MP or 16,384 px on an edge disables **Create**
  and says why, so a banner cannot allocate an enormous canvas. The new canvas
  opens on the Image screen with the inspector on Layers.
- **The Image screen now opens like ImageBear and draws vectors.** The
  left rail is an icon-only tool column instead of a row of unexplained
  letters: **Select**, **Pen**, **Rectangle**, **Ellipse**, and **Type** for
  vector work (V/P/R/O/T), then **Marquee**, **Brush**, **Eraser**,
  **Eyedropper**, and **Fill** for pixels (M/B/E/I/G). The right dock leads
  with ImageBear's **Color** block — a live colour well, hex value, Black reset,
  and twelve swatches — above **Layers**, **Object**, **Type**, **Image**,
  **Paths**, and **Print**, with Layers as the default page. The Pen places
  corner points, closes a filled shape when its first point is clicked, and
  double-clicking finishes an open cut line; Rectangle and Ellipse drag out
  filled layers; Type places a live layer at the click. The Type page adds
  bold, italic, left/centre/right alignment, line height, and a live arc bend,
  and its installed-font list now offers up to 160 families. **File > Export
  Artwork SVG...** writes the design itself as editable millimetre-scale
  paths, **Export Cut Job SVG...** writes the laid-out cut outlines, and
  **Export Cutter File...** writes HPGL, GPGL, or DMPL for the machine; no web
  or flattened-image export is offered.
- **The Image page edits pixels, not only cut paths.** Opening an image now
  lands on a dedicated **Image** inspector page and a checkerboard pixel canvas
  instead of only the traced cutter preview. The active raster can be lit and
  coloured with brightness/contrast, exposure, hue/saturation, vibrance, black
  & white, shadows/highlights, threshold, posterize, invert, and desaturate;
  filtered with Gaussian blur, sharpen, unsharp mask, vignette, mosaic, noise,
  emboss, and find edges; scaled, rotated, and flipped in place; and the whole
  sheet can be turned, flipped, or cropped to the image. The pixel canvas has
  fit and 100% views (native pixels up to 24 MP), wheel zoom, Space-drag or
  middle-drag pan, and a drag marquee with Shift-add and Alt-subtract, so
  adjustments and filters can stay inside a selected area. Moving an
  adjustment or filter slider previews the result live on the canvas without
    touching the document; choosing a preset also previews immediately, so even
  slider-free operations such as Invert and Find Edges can be judged before
  Apply. Large full-image drags and large rectangular selections stay
  responsive on a reduced-size preview, then settle on exact full-resolution
  pixels when the slider is released; small or free-form selections preview at
  full resolution so their edges stay exact. The reduced base is kept through the exact settle so the next
  drag starts without rebuilding it. **Apply** commits that preview as one undo
  step, only the matching tool's Apply is enabled while a preview is visible,
  and changing tools or inspector pages cancels it. Saving while a preview is
  visible writes the committed pixels and cancels the preview with a note that
  it was not applied; export waits for Apply or Cancel. Image selections limit
  pixel edits only; they never change the cut source. Every edit is one undo
  step, neutral operations are refused, and the preview refreshes as soon as
  pixels change. The Image menu opens the editor and handles canvas turns,
  flips, and crop; the Filter menu lists every bundled filter by name. The
  File > Load Image flow opens on **Trace each colour to its own layer**, so a
  loaded image arrives in the Image screen as editable vectors, with **Keep as
  a raster layer (edit pixels)** one radio click away.
- **The artwork canvas now draws as well as edits.** The left rail carries
  ImageBear-style **Marquee**, **Brush**, **Eraser**, **Eyedropper**, and
  **Fill** tools, with M/B/E/I/G shortcuts, `[` / `]` sizing, a brush cursor,
  a colour picker, twelve swatches, and an options bar carrying the named brush
  preset, blend mode, size, hardness, opacity, flow, and spacing. The full Draw
  section adds tip shape, smoothing, and scatter; the eraser lifts pixels; the
  eyedropper samples the composite; and the paint bucket honours tolerance,
  contiguous mode, fill opacity, and the active pixel selection. The canvas
  covers the whole sheet rather than the active layer's tight ink bounds, so
  the first dab, painting into transparent margins, and erasing to empty no
  longer re-fit or jump the view. The canvas shows the engine's visible
  composite — raster, vector, text, opacity, blend modes, masks, and adjustment
  layers — while edits target the active raster. **+ Paint layer** in the Layers
  panel adds a transparent raster layer, and the Layers header carries the
  active layer's blend mode and opacity (one undo step per opacity drag). Both
  controls are labelled canvas-composite-only for cutting because raster
  tracing follows the active layer's raw pixels. Compound pixel selections are
  outlined by their true contour instead of a bounding box. The tool-rail colour well opens the same live picker as the options bar.
  Every brush and eraser drag is one undo step, large photos paint through a
  reduced live proxy that settles at native resolution on release, a click
  outside the active pixel selection says so in the status bar, and painting is
  blocked while a throwaway adjustment/filter preview is on screen. The artwork
  options row names the active layer as the cut source before **Send to cut**. The **Send to cut →** button in the options bar deliberately leaves
  the artwork canvas for Cut, where tracing and sending live; it is
  disabled until an adjustment or filter preview is applied or cancelled.
- **The top menus now match the artwork workflow:** File, Edit, Image, Layer,
  Select, Filter, View, and Help. Layer keeps duplicate/reorder/delete and the
  type commands; Select offers Select All Pixels, Deselect, and Crop Canvas to
  Selection; Filter lists every bundled image filter.

### Changed

- **Two screens, Image and Cut, switch with a tab.** The document row now
  carries **Image** and **Cut** tabs instead of the old Design / Layout & cut
  switch, and each tab changes the canvas and the panels beside it: Image
  keeps the tool rail, the inspector dock, and the vector and pixel canvases,
  while Cut keeps the whole vinyl sheet and the cutter stages. The Image
  screen's primary **Send to cut →** button sits in the options row on every
  inspector page, so a finished design reaches the Cut screen in one click;
  **← Image** returns. Loading an image opens in the Image screen and offers
  the colour trace first, so the artwork arrives as one editable vector layer
  per colour. **Export SVG...** on the Image screen (also **File > Export
  Artwork SVG...**) writes the design itself as editable vector paths — one
  copy at its true size, with no copies, rotation, mirroring, tiling, or
  weeding — while **File > Export Cut Job SVG...** keeps the laid-out sheet.
- **The workspace reads like an editor, not a form.** CutBear now has the
  ImageBear-style shell: File, Edit, Image, Layer, Select, Filter, View and Help
  menus; a context row for the current inspector page with Add Artwork, text,
  Fit sheet and Send to cut; a document tab row with the Image and Cut
  tabs; a narrow left rail; the inspector docked on the right; and a status
  strip naming the selected object, its physical size, the sheet count and the
  save state. On the Image page the options row becomes the artwork tool strip,
  ending in **Send to cut →**. The inspector is split into **Layers**, **Object**, **Type**,
  **Image**, **Paths** and **Print** pages instead of one long scroll, and physical rulers
  along the design canvas read in the project's inches or millimetres. The
  Layers list runs top-first, clicking the painted part of a path, type or
  image object on the canvas selects it, and the status strip reports that
  object's own size in Image and the cut job's artwork size in Cut. Image
  and Cut share the loaded sheet, canvas selection also reaches tiled
  sheets, and Fit sheet only reports a fit when the scale actually changes.
  Type commands from the Cut screen return to Image so the inspector they
  open is visible, and type edits rebuild the cut preview immediately.
- **The Set up stage is four tabs.** Job (what to cut, its size, and its copies),
  Cutter (machine, port, force, speed), Material (vinyl, material preset, blade,
  weeding) and More (print & cut, calibration, saved layouts, About) replace one
  long scroll of folded sections, so the controls a job is changed with sit one
  click away. The stage strip above the tabs works like a tab bar instead of a
  numbered stepper.
- **The cutter dialog reads like a cut dialog.** The Send stage leads with the
  job's own size, the colour list quotes each colour's job size, Destination is a
  short machine/port/force/speed/passes grid, and the footer adds a **Total
  size** line beside **Send**, **Done** and **More...**. Paragraph-long
  explanations moved into hover text.
- **What to cut.** The source picker says what the next cut will contain in one
  sentence, and **Add artwork...** now sits next to it.
- **One colour list, one set of controls.** The Send list and the Job tab draw
  the same row: tick, swatch, job label, copies and preview. **Show whole job**
  leaves a colour preview for the shared sheet, and leaving Send clears it, so
  the canvas and the cut-area figures always agree. Each row quotes the job's
  one-copy size, a multi-colour row adds the colour's own sheet, and the Job
  tab names the shared **whole-job cut area** next to the previewed colour's
  sheet.
- **Adding several images at once.** Add artwork accepts a multi-file pick and
  lays the files out across the sheet, up to three across then a new row, so a
  batch of logos lands side by side instead of in one pile. Each image still gets
  its own trace-or-keep choice in turn.
- **Tracing can keep the image's colours.** The trace choice now offers **Trace
  each colour to its own layer** beside the single-colour outline. A colour
  trace groups the image's ink into two to eight colours, gives every colour a
  layer filled with that colour and no stroke, so a two-colour sign traces into
  a black layer and a gold layer that cut as separate colour jobs instead of
  one monochrome outline. White and transparent pixels are treated as the page,
  not as ink, and the soft pixels along an edge are folded into the nearest
  colour instead of cutting as thin grey layers of their own; specks too small
  to be a cut shape are dropped.
- **An imported SVG keeps its colours.** A sign whose paths carry two or more
  solid fill imports as one editable fill layer per colour, including a white
  fill and a single-colour file, each named with that colour and cut as its own
  colour job instead of one SVG layer that the canvas could only draw as black
  outlines. The status line says how many colour layers the import made. Gradients, patterns and
  translucent paints have no single colour, so those artworks stay a live SVG
  layer.
- **The Design panel edits the artwork, not only its type.** A **Layers** list
  shows every layer with its kind, a colour swatch, and its visibility, and
  clicking a row makes it the active layer; a long name keeps its colour at the
  end, and **Delete layer** removes the active one. A **Transform** section
  moves the active layer by signed millimetres and scales or rotates vector
  layers about the document centre, so an imported SVG or a traced colour can
  be nudged, resized and turned on the sheet without leaving CutBear. **All
  visible layers** applies one transform to the whole traced logo so its
  colours stay aligned, recorded as one undo step so undo cannot leave half a
  logo moved; the locked background is never moved. **Undo** and **Redo** sit
  above the list (Ctrl+Z and Ctrl+Shift+Z) so a wrong move, scale or delete is
  one step back. Every one of these edits marks the project unsaved, so it
  reaches the save and close checks.

### Fixed

- **Layer opacity and blend no longer imply a different cut.** The Layers
  header now labels both controls as canvas-composite-only for cutting, and
  the artwork hint and **Send to cut** tooltip say raster tracing uses the
  active layer's raw pixels. Fading or blending a layer still changes the
  canvas composite but leaves the cut outline alone; a regression test locks
  that in.
- **An artwork larger than the sheet says so instead of looking empty.** An
  oversized import is tiled across sheets, and the Design canvas used to show
  only sheet one with nothing to explain the missing rest. It now draws an
  orange banner naming the sheet being shown out of the total and a **Fit to
  sheet** button that scales the artwork down to one piece.
- **A failed import is red and says why.** The status line draws failures in
  the error colour rather than the same muted grey as routine progress, and an
  SVG or PSD whose importer worker fails now quotes the worker's own error
  message instead of only its exit code.
- **A colour's cut area follows that colour.** The colour queue and the colour
  preview now size each job to its own artwork, so the red hearts in a two-colour
  decal get a small piece of vinyl instead of the tall sheet the black lettering
  needs. The Layout screen, the design canvas and the Send summary all draw that
  colour's own cut area. This holds even when the whole job's cut area was sized
  by hand, which turns the automatic fit off: a colour job is one piece of vinyl,
  so it is always fitted to that colour's own artwork. A single-colour job is
  the whole job, so it still follows the cut area like the shared layout does.
  A colour sheet is clamped to the loaded roll and the selected cutter, so a
  colour too wide for the machine is reported instead of silently queued.
- **An unticked colour stays out of the send.** When the artwork holds several
  colours the colour queue leads even if only one colour is ticked, and the
  keyboard chord starts the same job the Send button would, so unticking a colour
  can no longer send the whole decal on one sheet. With nothing ticked, Send does
  nothing instead of falling back to the whole job.
- **Total size is the job's real footprint.** The footer quotes the size the
  preview draws, copies included, for one colour's sheet or the whole job.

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
  `github.com/Aureustaur/ImageBear`; the upstream crate remains published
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

[1.1.1]: https://github.com/Aureustaur/CutBear/releases/tag/v1.1.1
[1.1.0]: https://github.com/Aureustaur/CutBear/releases/tag/v1.1.0
[1.0.0]: https://github.com/Aureustaur/CutBear/releases/tag/v1.0.0
[0.1.6]: https://github.com/Aureustaur/CutBear/releases/tag/v0.1.6
[0.1.5]: https://github.com/Aureustaur/CutBear/releases/tag/v0.1.5
[0.1.4]: https://github.com/Aureustaur/CutBear/releases/tag/v0.1.4
[0.1.0]: https://github.com/Aureustaur/CutBear/releases/tag/v0.1.0
[0.1.2]: https://github.com/Aureustaur/CutBear/releases/tag/v0.1.2
[0.1.3]: https://github.com/Aureustaur/CutBear/releases/tag/v0.1.3
[0.1.1]: https://github.com/Aureustaur/CutBear/releases/tag/v0.1.1
