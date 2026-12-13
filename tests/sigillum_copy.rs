//! The embedded Sigillum core (`src/sigillum_core.rs`) is a released copy,
//! unedited, and meets Sigillum's conformance vectors. See Sigillum's
//! docs/EMBEDDING.md; `tests/sigillum/` holds the two files copied from the
//! same release.

use coordinationhub::json::{self, Value};
use coordinationhub::sigillum_core::sha256::{digest, hex};
use coordinationhub::sigillum_core::{canonicalise, hash, verify, CanonError, Scheme, Stamp};

#[test]
fn copy_is_a_released_sigillum_core() {
    let core = include_str!("../src/sigillum_core.rs");
    let stamp = hash(core.as_bytes(), Scheme::C1).unwrap().to_string();
    let listed = include_str!("sigillum/core-stamps.txt")
        .lines()
        .filter(|l| !l.starts_with('#'))
        .any(|l| l.split_whitespace().nth(1) == Some(stamp.as_str()));
    assert!(
        listed,
        "src/sigillum_core.rs is not a released copy: {stamp}"
    );
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

#[test]
fn conformance_vectors() {
    let doc = json::parse(include_str!("sigillum/vectors.json")).unwrap();
    let cases = doc.get("cases").and_then(Value::as_array).unwrap();
    assert!(cases.len() >= 30, "only {} cases", cases.len());
    let field = |c: &Value, k: &str| c.get(k).and_then(Value::as_str).map(str::to_string);
    for c in cases {
        let name = field(c, "name").unwrap();
        let scheme = Scheme::from_name(&field(c, "scheme").unwrap()).unwrap();
        let input = match (field(c, "input"), field(c, "input_hex")) {
            (Some(text), None) => text.into_bytes(),
            (None, Some(h)) => unhex(&h),
            _ => panic!("{name}: input or input_hex"),
        };
        if let Some(err) = field(c, "error") {
            assert_eq!(err, "not-utf8", "{name}");
            assert!(
                matches!(
                    canonicalise(&input, scheme),
                    Err(CanonError::NotUtf8 { .. })
                ),
                "{name}"
            );
            continue;
        }
        if let Some(canonical) = field(c, "canonical") {
            assert_eq!(
                canonicalise(&input, scheme).unwrap(),
                canonical.as_bytes(),
                "{name}"
            );
        }
        let want = field(c, "stamp").unwrap();
        let stamp = Stamp::parse(&want).unwrap();
        assert_eq!(hash(&input, scheme).unwrap(), stamp, "{name}");
        assert_eq!(hash(&input, scheme).unwrap().to_string(), want, "{name}");
        assert!(verify(&input, &stamp).unwrap().matches, "{name}");
    }
}

#[test]
fn plain_sha256_matches_nist() {
    assert_eq!(
        hex(&digest(b"abc")),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        hex(&digest(b"")),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
}
