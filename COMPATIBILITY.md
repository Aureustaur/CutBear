# Compatibility

CutBear uses ImageBear's `editor-core` document engine (ImageBear was renamed
from PhotoBear; the upstream package keeps its historical
`photobear-editor-core` name). The engine is versioned
separately from the ImageBear application so cutter releases do not silently
change document behavior.

## Engine contract

- `editor-core` releases use annotated tags named `editor-core-vX.Y.Z`.
- ImageBear application releases use `vX.Y.Z`.
- CutBear pins one engine tag in its workspace `Cargo.toml`.
- Moving an engine tag is never allowed. Fixes ship as a new engine tag.
- A CutBear release must pass the compatibility fixture suite against the
  engine tag it pins.

## Release matrix

| CutBear | `editor-core` | ImageBear | Notes |
| :--- | :--- | :--- | :--- |
| 0.1.0 | `v1.1.0` | 1.1.0 | Initial split; ImageBear 1.1.0 (then PhotoBear) bundled both apps |
| 0.1.2 | `editor-core-v1.2.2` | 1.2.2 | First published split release; shared fixture suite |
| 0.1.3 | `editor-core-v1.2.2` | 1.2.2 | Boolean controls, Illustrator import, cut-order preview |
| 0.1.4 | `editor-core-v1.2.2` | 1.2.2 | SVG branding, ImageBear rename, fail-closed sending, release hardening |
| 0.1.5 | `editor-core-v1.2.2` | 1.2.2 | Completed branding docs and both SVG assets in every archive |
| 0.1.6 | `editor-core-v1.2.2` | 1.2.2 | Artwork fill preview with open counters, Recent files, build identity in About, declared cutter dialects |
| 1.0.0 | `editor-core-v1.2.2` | 1.2.2 | First stable release: Layout & cut screen, artwork-sized cut area, saved layouts, one colour grid for preview and queue, CAMM-GL III PNC-900 profile, Settings and Send stage |
| 1.1.1 | `editor-core-v2.0.0` | 2.0.x | ImageBear canvas, rulers and guides, brush preview picker, type placement on the image sheet |
| `main` | `editor-core-v2.0.0` | 2.0.x | Unreleased work after 1.1.1; cutter geometry lives in CutBear |

`editor-core-v1.2.1` was published as an engine contract, but no ImageBear 1.2.1
or CutBear 0.1.1 desktop archive was published. Versions 1.2.2 and 0.1.2
supersede them with identical engine code.

## Fixtures

`compatibility/fixtures` is mirrored in both repositories. The suite contains
the same SVG, PDF, DXF, PSD, and RPSD artwork. `SHA256SUMS` verifies that both
copies stay byte-identical.

EPS and PostScript import is CutBear-only, so it is not part of the shared
suite: `cutbear-core` reads the path operators, exact cubic curves, and
findfont-backed show text itself, and the mirrored fixtures keep no EPS file,
so both copies still hash the same.

The fixture contract covers:

- SVG paths, holes, and fill rules.
- PDF path operators and coordinate transforms.
- DXF line, circle, arc, and polyline entities.
- Layered PSD and RPSD documents written by `editor-core`.
- Vector and raster layers that CutBear can turn into cut paths.

When a fixture changes, update both repositories in the same release cycle and
record the change in both changelogs.

## Verifying a download

Each release publishes per-asset `SHA256SUMS-*.txt` manifests and, from 1.2.2
and 0.1.2 onward, a combined `SHA256SUMS.txt`. Verify an archive with:

```bash
sha256sum -c SHA256SUMS.txt
```

Release archives from 1.2.2 and 0.1.2 onward also have GitHub build provenance.
Verify an archive with:

```bash
gh attestation verify cutbear-linux-x86_64.tar.gz --repo Aureustaur/CutBear
gh attestation verify imagebear-linux-x86_64.tar.gz --repo Aureustaur/ImageBear
```

## Updating CutBear's engine

1. Confirm the new `editor-core-vX.Y.Z` tag exists and its source checks pass.
2. Change the tag in CutBear's workspace `Cargo.toml`.
3. Run `cargo update -p photobear-editor-core` if Cargo has not refreshed the
   git source, then run `cargo fmt --all -- --check` and `make gate`.
4. Run the compatibility fixture tests.
5. Record the new row in the release matrix and in `CHANGELOG.md`.
