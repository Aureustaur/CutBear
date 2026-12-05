//! Deterministic malformed-input corpus for the import parsers.
//!
//! A parser must return `Ok` or `Err`, never panic, for any bytes a download,
//! a message, or a shared folder can supply. The fixed cases cover the obvious
//! framing mistakes; the seeded mutations act as a small reproducible fuzz
//! corpus without a nightly toolchain.

use cutbear_core::{import_dxf_str, import_eps_str, import_pdf_bytes};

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
