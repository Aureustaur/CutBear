# Compatibility Fixtures

These files are mirrored byte-for-byte in the ImageBear and CutBear
repositories. They are the shared document contract for the `editor-core`
engine.

| File | Purpose |
| :--- | :--- |
| `artwork.svg` | Closed paths, a hole, and a cubic curve |
| `artwork.pdf` | PDF path operators and a nested closed contour |
| `artwork.dxf` | DXF lines and a circle |
| `artwork.rpsd` | Layered ImageBear document with vector content |
| `artwork.psd` | Layered PSD document written by `editor-core` |

Run `sha256sum -c SHA256SUMS` in this directory before changing a fixture.
When a fixture changes, update both repositories in the same release cycle and
update the compatibility matrix.

## Recorded Cutter Sessions

`captures/` holds text captures of encoded cutter streams. A capture records
the profile, command dialect, force and speed, passes, serial settings, byte
count, and the exact stream; control bytes are escaped so GP-GL's ETX survives.
A `flow = score+cut` capture adds the score job's force and speed and holds the
score stream followed by the outline stream.

The current files are synthetic corpus streams for the ten-to-twenty millimetre
square, a two-pass cut, and a score-then-cut flow—not real-machine recordings.

The test suite replays every capture byte-for-byte, checks the synthetic
streams against the HP-GL, GP-GL, and DMPL encoders, and checks the two-pass
repetition and the score-before-cut composition. Replace them with real
captures only after the same stream has been cut on the machine and verified;
physical acceptance remains hardware-gated.
