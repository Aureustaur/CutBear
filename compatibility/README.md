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
