use std::io::Write;

use flate2::{Compression, write::GzEncoder};

use super::*;

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(bytes).unwrap();
    encoder.finish().unwrap()
}

#[test]
fn plain_and_empty_bodies_pass_through() {
    for body in [b"{\"openai\":{}}".as_slice(), b"", b"\x1f"] {
        assert_eq!(decode(body.to_vec(), 64).unwrap(), body);
    }
}

#[test]
fn the_limit_applies_to_the_decompressed_size() {
    let body = gzip(&[b' '; 4096]);
    assert!(body.len() < 100);
    assert_eq!(decode(body.clone(), 4096).unwrap(), [b' '; 4096]);
    assert!(decode(body, 4095).is_err());
}

#[test]
fn every_member_of_a_multi_member_body_is_decoded() {
    let body = [gzip(b"{\"openai\""), gzip(b":{}}")].concat();
    assert_eq!(decode(body, 64).unwrap(), b"{\"openai\":{}}");
}

#[test]
fn every_truncation_and_any_checksum_mismatch_is_an_error() {
    let body = gzip(b"{\"openai\":{\"models\":{}}}");
    for length in 2..body.len() {
        assert!(decode(body[..length].to_vec(), 64).is_err(), "{length}");
    }
    let mut corrupt = body;
    let checksum = corrupt.len() - 8;
    corrupt[checksum] ^= 1;
    assert!(decode(corrupt, 64).is_err());
}
