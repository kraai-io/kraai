use super::*;

fn scan(bytes: &[u8], chunk: usize) -> DenialScan {
    let mut scan = DenialScan::default();
    for piece in bytes.chunks(chunk) {
        scan.push(piece).unwrap();
    }
    scan
}

#[test]
fn matches_ignore_ascii_case_at_every_split_and_stay_matched() {
    for keyword in SANDBOX_DENIED_KEYWORDS {
        let upper = keyword.to_ascii_uppercase();
        for split in 0..=upper.len() {
            let (first, second) = upper.split_at(split);
            let mut scan = DenialScan::default();
            scan.push(b"\xff").unwrap();
            scan.push(first).unwrap();
            scan.push(second).unwrap();
            scan.push(b"other output").unwrap();
            assert!(scan.found());
        }
    }
}

#[test]
fn sandbox_denial_keywords_are_detected_across_chunks() {
    for denial in [
        &b"fatal: Unable to create 'index.lock': Read-only file system"[..],
        b"Read-only filesystem or storage medium",
        b"Operation not permitted",
        b"Access is denied.",
        b"Network unreachable",
    ] {
        let mut output = vec![b'x'; 100_000];
        output.extend_from_slice(denial);
        output.extend(vec![b'y'; 100_000]);
        for chunk in [1, 7, 4096, output.len()] {
            assert!(scan(&output, chunk).found());
        }
    }
}

#[test]
fn denial_crosses_the_deferred_scan_boundary() {
    let mut output = vec![b'x'; DEFERRED_BYTES - 8];
    output.extend_from_slice(b"Network is unreachable");
    for chunk in [1, DEFERRED_BYTES, output.len()] {
        assert!(scan(&output, chunk).found());
    }
    assert!(!scan(&vec![b'x'; DEFERRED_BYTES + 1], 1).found());
}

#[test]
fn unrelated_failures_are_not_denials() {
    for unrelated in [
        &b"cat: /root/secret: Permission denied"[..],
        b"test sandbox::tests::denied ... FAILED",
    ] {
        let scan = scan(unrelated, 3);
        assert!(!scan.found());
    }
}
