//! Shared document fixtures used by both PhotoBear and CutBear.

use std::path::PathBuf;

use cutbear_core::{load_dxf, load_pdf};
use editor_core::{load_psd_file, load_rpsd_file, open_svg_file};

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../compatibility/fixtures")
}

#[test]
fn opens_the_shared_svg_fixture() {
    let doc = open_svg_file(&fixtures().join("artwork.svg")).expect("open Svg fixture");
    assert_eq!((doc.width, doc.height), (200, 120));
    assert!(doc.layers.iter().any(|layer| layer.as_vector().is_some()));
}

#[test]
fn opens_the_shared_pdf_fixture() {
    let imported = load_pdf(&fixtures().join("artwork.pdf")).expect("open PDF fixture");
    assert!(imported.warnings.is_empty(), "{:?}", imported.warnings);
    assert!(!imported.doc.layers.is_empty());
}

#[test]
fn opens_the_shared_dxf_fixture() {
    let imported = load_dxf(&fixtures().join("artwork.dxf")).expect("open DXF fixture");
    assert!(imported.warnings.is_empty(), "{:?}", imported.warnings);
    assert!(!imported.doc.layers.is_empty());
}

#[test]
fn opens_the_shared_layered_fixtures() {
    for name in ["artwork.rpsd", "artwork.psd"] {
        let doc = if name.ends_with("rpsd") {
            load_rpsd_file(&fixtures().join(name)).expect("open RPSD fixture")
        } else {
            load_psd_file(&fixtures().join(name)).expect("open PSD fixture")
        };
        assert_eq!((doc.width, doc.height), (200, 120), "{name}");
        assert!(!doc.layers.is_empty(), "{name}");
    }
}
