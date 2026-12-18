//! Random hotspot password for the first run, so no password ships in the source.


/// No look-alike characters (0/O, 1/l/I) and no vowels-plus-digits oddities: easy to read out and type
/// on a phone. 31 characters.
const ALPHABET: &[u8] = b"23456789abcdefghjkmnpqrstuvwxyz";
const GROUPS: usize = 3;
const GROUP_LEN: usize = 4;

/// Builds `xxxx-xxxx-xxxx` from random bytes. Bytes that would bias the choice are skipped
/// (248 = 31 * 8, the largest multiple of the alphabet size that fits in a byte). Returns `None`
/// if the bytes ran out before the password was complete.
pub fn from_bytes(bytes: &[u8]) -> Option<String> {
    let mut chars = bytes.iter().filter(|b| **b < 248).map(|b| ALPHABET[(*b as usize) % ALPHABET.len()] as char);
    let mut out = String::with_capacity(GROUPS * (GROUP_LEN + 1));
    for g in 0..GROUPS {
        if g > 0 {
            out.push('-');
        }
        for _ in 0..GROUP_LEN {
            out.push(chars.next()?);
        }
    }
    Some(out)
}

/// A new random password from the system's randomness. `None` only if that can't be read.
#[cfg(unix)]
pub fn generate() -> Option<String> {
    use std::{fs::File, io::Read};
    let mut buf = [0u8; 64]; // plenty: ~3% of bytes are skipped, 12 are needed
    File::open("/dev/urandom").ok()?.read_exact(&mut buf).ok()?;
    from_bytes(&buf)
}

#[cfg(windows)]
pub fn generate() -> Option<String> {
    let mut buf = [0u8; 64];
    getrandom::getrandom(&mut buf).ok()?;
    from_bytes(&buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_and_alphabet() {
        let p = from_bytes(&(0u8..64).collect::<Vec<_>>()).unwrap();
        assert_eq!(p.len(), 14);
        assert_eq!(p.matches('-').count(), 2);
        assert!(p.chars().all(|c| c == '-' || ALPHABET.contains(&(c as u8))));
    }

    #[test]
    fn biased_bytes_are_skipped_and_short_input_is_refused() {
        // bytes >= 248 are dropped, so these produce nothing usable
        assert_eq!(from_bytes(&[255; 64]), None);
        assert_eq!(from_bytes(&[1, 2, 3]), None);
        // deterministic mapping: byte 0 -> '2', byte 30 -> 'z', byte 31 -> '2' again
        let p = from_bytes(&[0, 30, 31, 0, 0, 0, 0, 0, 0, 0, 0, 0]).unwrap();
        assert!(p.starts_with("2z22"), "{p}");
    }

    #[test]
    fn generated_passwords_are_valid_wpa_passphrases_and_differ() {
        let (a, b) = (generate().unwrap(), generate().unwrap());
        assert_ne!(a, b);
        assert!((8..=63).contains(&a.len()) && a.bytes().all(|c| (0x20..=0x7e).contains(&c)));
    }
}
