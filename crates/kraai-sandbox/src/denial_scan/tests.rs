use super::*;

fn scan(bytes: &[u8], chunk: usize) -> DenialScan {
    let mut scan = DenialScan::default();
    for piece in bytes.chunks(chunk) {
        scan.push(piece);
    }
    scan
}

#[test]
fn carry_covers_the_longest_keyword() {
    let longest = SANDBOX_DENIED_KEYWORDS
        .iter()
        .map(|keyword| keyword.len())
        .max()
        .unwrap_or_default();
    assert_eq!(CARRY, longest - 1);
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
            let denied = scan(&output, chunk);
            let quiet = DenialScan::default();
            assert!(is_likely_sandbox_denied(Some(1), &quiet, &denied));
            assert!(!is_likely_sandbox_denied(Some(0), &quiet, &denied));
        }
    }
}

#[test]
fn unrelated_failures_are_not_denials() {
    for unrelated in [
        &b"cat: /root/secret: Permission denied"[..],
        b"test sandbox::tests::denied ... FAILED",
    ] {
        let scan = scan(unrelated, 3);
        assert!(!is_likely_sandbox_denied(Some(1), &scan, &scan));
    }
}
