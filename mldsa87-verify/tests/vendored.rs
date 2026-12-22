//! The vendored C and the test vectors are exactly the files listed in SHA256SUMS.
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::Path;

fn files(dir: &Path, out: &mut BTreeSet<String>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(&path, out);
        } else {
            out.insert(path.to_str().unwrap().replace('\\', "/"));
        }
    }
}

#[test]
fn vendored_files_are_unchanged() {
    // Cargo runs tests in the package's directory.
    let sums = std::fs::read_to_string("SHA256SUMS").unwrap();
    let mut listed = BTreeSet::new();
    for line in sums.lines() {
        let (sum, path) = line.split_once("  ").unwrap();
        let digest = Sha256::digest(std::fs::read(path).unwrap());
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, sum, "{path}");
        listed.insert(path.to_string());
    }
    let mut present = BTreeSet::new();
    files(Path::new("csrc"), &mut present);
    files(Path::new("tests/vectors"), &mut present);
    assert_eq!(present, listed);
}
