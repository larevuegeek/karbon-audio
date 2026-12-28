use super::equal;

#[test]
fn compares_bytes() {
    assert!(equal(b"", b""));
    assert!(equal(b"secret", b"secret"));
    assert!(!equal(b"secret", b"secreT"));
    assert!(!equal(b"\x80ecret", b"secret"));
    assert!(!equal(b"secret", b"secre"));
}
