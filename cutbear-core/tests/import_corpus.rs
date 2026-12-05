//! Deterministic malformed-input corpus for the import parsers.
//!
//! A parser must return `Ok` or `Err`, never panic, for any bytes a download,
//! a message, or a shared folder can supply. The fixed cases cover the obvious
//! framing mistakes; the seeded mutations act as a small reproducible fuzz
//! corpus without a nightly toolchain.

use std::path::PathBuf;

use cutbear_core::{import_dxf_str, import_eps_str, import_pdf_bytes};
use editor_core::{load_psd_file, open_svg_file};

/// A small deterministic generator so a failure can be replayed from its seed.
struct Corpus {
    state: u64,
}

impl Corpus {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next(&mut self) -> u64 {
        self.state = self
            .state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.state
    }

    fn byte(&mut self) -> u8 {
        (self.next() >> 24) as u8
    }

    fn ascii(&mut self, len: usize) -> String {
        const ALPHABET: &[u8] =
            b"0123456789-+./[]()<>{}%\n\r \tABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz*'\"";
        let mut text = String::with_capacity(len);
        for _ in 0..len {
            text.push(ALPHABET[(self.next() as usize) % ALPHABET.len()] as char);
        }
        text
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.byte()).collect()
    }

    fn mutate(&mut self, seed: &[u8]) -> Vec<u8> {
        let mut bytes = seed.to_vec();
        let edits = 1 + (self.next() as usize) % 8;
        for _ in 0..edits {
            let index = (self.next() as usize) % bytes.len();
            bytes[index] = self.byte();
        }
        if self.next().is_multiple_of(4) {
            let keep = (self.next() as usize) % (bytes.len() + 1);
            bytes.truncate(keep);
        }
        bytes
    }
}

/// A temporary case directory that removes itself even if a parser panics.
struct CorpusDir {
    path: PathBuf,
}

impl CorpusDir {
    fn new(label: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("cutbear-{label}-corpus-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create the corpus directory");
        Self { path }
    }

    fn write(&self, index: usize, extension: &str, bytes: &[u8]) -> PathBuf {
        let path = self.path.join(format!("case-{index:03}.{extension}"));
        std::fs::write(&path, bytes).expect("write a corpus case");
        path
    }
}

impl Drop for CorpusDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn dxf(body: &str) -> String {
    format!("0\nSECTION\n2\nENTITIES\n{body}\n0\nENDSEC\n0\nEOF\n")
}

fn pdf(stream: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "%PDF-1.4\n4 0 obj\n<< /Length {} >>\nstream\n",
        stream.len()
    )
    .into_bytes();
    out.extend_from_slice(stream);
    out.extend_from_slice(b"\nendstream\nendobj\n%%EOF\n");
    out
}

fn eps(body: &str) -> String {
    format!("%!PS\n%%BoundingBox: 0 0 100 100\n{body}")
}

fn svg_seed() -> &'static [u8] {
    br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><path d="M0 0 L10 0 L10 10 Z"/></svg>"#
}

fn psd_header(channels: u16, width: u32, height: u32, depth: u16, mode: u16) -> Vec<u8> {
    let mut bytes = b"8BPS".to_vec();
    bytes.extend_from_slice(&1u16.to_be_bytes());
    bytes.extend_from_slice(&[0; 6]);
    bytes.extend_from_slice(&channels.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&depth.to_be_bytes());
    bytes.extend_from_slice(&mode.to_be_bytes());
    bytes
}

fn psd_seed() -> Vec<u8> {
    let mut bytes = psd_header(1, 1, 1, 8, 3);
    bytes.extend_from_slice(&0u32.to_be_bytes());
    bytes.extend_from_slice(&0u32.to_be_bytes());
    bytes.extend_from_slice(&0u32.to_be_bytes());
    bytes
}

fn psd_with_layer_count(count: i16) -> Vec<u8> {
    let mut bytes = psd_header(1, 1, 1, 8, 3);
    bytes.extend_from_slice(&0u32.to_be_bytes());
    bytes.extend_from_slice(&0u32.to_be_bytes());
    bytes.extend_from_slice(&6u32.to_be_bytes());
    bytes.extend_from_slice(&2u32.to_be_bytes());
    bytes.extend_from_slice(&count.to_be_bytes());
    bytes
}

#[test]
fn malformed_dxf_corpus_never_panics() {
    let fixed = [
        "AutoCAD Binary DXF\r\n\u{1a}\0garbage",
        "0\n",
        "0\nSECTION\n2\nENTITIES\n0\nLINE\n10\nNaN\n20\nNaN\n11\ninf\n21\n-inf\n",
        "0\nSECTION\n2\nENTITIES\n0\nLWPOLYLINE\n90\n999999999\n",
        "0\nSECTION\n2\nENTITIES\n0\nSPLINE\n10\n0\n20\n0\n10\n1\n20\n1\n",
        "0\nSECTION\n2\nENTITIES\n0\nPOLYLINE\n0\nVERTEX\n",
        "0\nSECTION\n2\nENTITIES\n0\nCIRCLE\n40\n-1\n0\nENDSEC\n",
        "0\nENDSEC\n0\nEOF\n",
    ];
    for text in fixed {
        let _ = import_dxf_str(text, "fixed.dxf");
    }

    let mut corpus = Corpus::new(0xD0F0_0001);
    for _ in 0..256 {
        let len = (corpus.next() as usize) % 1024;
        let body = corpus.ascii(len);
        let text = dxf(&body);
        let _ = import_dxf_str(&text, "fuzz.dxf");
    }
}

#[test]
fn malformed_pdf_corpus_never_panics() {
    let fixed: &[&[u8]] = &[
        b"%PDF-\n",
        b"%PDF-1.4\nstream\n\nendstream",
        b"%PDF-1.4\n4 0 obj\n<< /Length 999 >>\nstream\n(truncated",
        b"%PDF-1.4\n<< /Filter /FlateDecode >>\nstream\nnot-zlib\nendstream",
        b"%PDF-1.4\n<< /Kids [0 0 R] >>\n",
        b"%PDF-1.4\n0 0 m 1 1 l 2 2 l S\n",
    ];
    for bytes in fixed {
        let _ = import_pdf_bytes(bytes, "fixed.pdf");
    }

    let mut corpus = Corpus::new(0x0D0F_0001);
    for _ in 0..256 {
        let len = (corpus.next() as usize) % 1024;
        let stream = corpus.bytes(len);
        let _ = import_pdf_bytes(&pdf(&stream), "fuzz.pdf");
    }
}

#[test]
fn malformed_postscript_corpus_never_panics() {
    let fixed = [
        "%!PS\n",
        "%!PS\n((((",
        "%!PS\n<<<<",
        "%!PS\n0 0 moveto 1 1 lineto",
        "%!PS\n1e999 1e999 moveto -1e999 -1e999 lineto stroke",
        "%!PS\n/F1 /DefinitelyMissingFont findfont 12 scalefont setfont (text) show",
        "%!PS\n0 0 10 360 arc fill",
    ];
    for text in fixed {
        let _ = import_eps_str(text, "fixed.eps");
    }

    let mut corpus = Corpus::new(0xE0F0_0001);
    for _ in 0..256 {
        let len = (corpus.next() as usize) % 1024;
        let body = corpus.ascii(len);
        let text = eps(&body);
        let _ = import_eps_str(&text, "fuzz.eps");
    }
}

#[test]
fn malformed_svg_corpus_never_panics() {
    let fixed: &[&[u8]] = &[
        b"",
        b"<svg",
        b"<svg xmlns=\"http://www.w3.org/2000/svg\"",
        b"<svg><path d=\"M0 0 L",
        b"<svg><path d=\"M0 0 C1 1\"/></svg>",
        b"<svg><path d=\"M0 0 L1e999 1e999\"/></svg>",
        b"<svg><use href=\"#missing\"/></svg>",
        b"<?xml version=\"1.0\"?><svg><![CDATA[",
    ];
    let dir = CorpusDir::new("svg");
    for (index, bytes) in fixed.iter().enumerate() {
        let path = dir.write(index, "svg", bytes);
        let _ = open_svg_file(&path);
    }

    let seed = svg_seed();
    let mut corpus = Corpus::new(0x5A60_0001);
    for index in 0..256 {
        let bytes = corpus.mutate(seed);
        let path = dir.write(fixed.len() + index, "svg", &bytes);
        let _ = open_svg_file(&path);
    }
}

#[test]
fn malformed_psd_corpus_never_panics() {
    let mut color_length = psd_header(1, 1, 1, 8, 3);
    color_length.extend_from_slice(&u32::MAX.to_be_bytes());
    let mut resource_length = psd_header(1, 1, 1, 8, 3);
    resource_length.extend_from_slice(&0u32.to_be_bytes());
    resource_length.extend_from_slice(&u32::MAX.to_be_bytes());

    let fixed = [
        b"8BPS".to_vec(),
        b"8BPS\x00".to_vec(),
        b"8BPS\x00\x02".to_vec(),
        psd_header(0, 1, 1, 8, 3),
        psd_header(1, 0, 0, 8, 3),
        psd_header(1, 1, 1, 8, 1),
        psd_header(1, 1, 1, 32, 3),
        color_length,
        resource_length,
        psd_with_layer_count(128),
    ];
    let dir = CorpusDir::new("psd");
    for (index, bytes) in fixed.iter().enumerate() {
        let path = dir.write(index, "psd", bytes);
        let _ = load_psd_file(&path);
    }

    let seed = psd_seed();
    let mut corpus = Corpus::new(0x9D50_0001);
    for index in 0..256 {
        let bytes = corpus.mutate(&seed);
        let path = dir.write(fixed.len() + index, "psd", &bytes);
        let _ = load_psd_file(&path);
    }
}
