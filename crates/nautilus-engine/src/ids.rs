//! The identifiers `@default(cuid())`, `cuid(2)`, `nanoid()` and `ulid()`
//! name: no database evaluates them, so the engine fills them in for an insert
//! that leaves the field out, and a Rust client writing without the engine
//! calls the same functions.
//!
//! Every value takes its randomness from the operating system. Like
//! `uuid::Uuid::new_v4`, a generator panics if the system has none to give.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use nautilus_schema::ir::IdGenerator;
use sha3::{Digest, Sha3_512};

const BASE36: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
const CROCKFORD_BASE32: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// The alphabet of Nano ID: 64 URL-safe characters, so 6 random bits pick
/// one without bias.
const NANOID_ALPHABET: &[u8; 64] =
    b"useandom-26T198340PX75pxJACKVERYMINDBUSHWOLF_GQZbfghjklqvwyzrict";

/// A value of `generator`.
pub fn generate(generator: IdGenerator) -> String {
    match generator {
        IdGenerator::Cuid => cuid(),
        IdGenerator::Cuid2 => cuid2(),
        IdGenerator::Nanoid { length } => nanoid(length),
        IdGenerator::Ulid => ulid(),
    }
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    fill_random(&mut bytes);
    bytes
}

fn fill_random(bytes: &mut [u8]) {
    if let Err(error) = getrandom::fill(bytes) {
        panic!("the operating system could not supply random bytes for a generated id: {error}");
    }
}

fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis())
}

/// A uniformly random index below `bound`, drawing bytes until one falls in
/// the largest multiple of `bound` a byte holds.
fn random_below(bound: u8) -> usize {
    let limit = u8::MAX - u8::MAX % bound;
    loop {
        let [byte] = random_bytes::<1>();
        if byte < limit {
            return usize::from(byte % bound);
        }
    }
}

/// `value` in base 36, left-padded with zeros or cut to its last `width`
/// digits.
fn base36_fixed(mut value: u128, width: usize) -> String {
    let mut digits = vec![b'0'; width];
    for slot in digits.iter_mut().rev() {
        *slot = BASE36[(value % 36) as usize];
        value /= 36;
    }
    String::from_utf8(digits).expect("base-36 digits are ASCII")
}

/// A big-endian unsigned integer of any width in base 36, without leading
/// zeros: what JavaScript's `BigInt.prototype.toString(36)` prints.
fn base36_big(bytes: &[u8]) -> String {
    let mut number = bytes.to_vec();
    let mut digits = Vec::with_capacity(bytes.len() * 8 / 5 + 1);
    while number.iter().any(|&byte| byte != 0) {
        let mut remainder = 0u32;
        for byte in &mut number {
            let current = (remainder << 8) | u32::from(*byte);
            *byte = (current / 36) as u8;
            remainder = current % 36;
        }
        digits.push(BASE36[remainder as usize]);
    }
    if digits.is_empty() {
        digits.push(b'0');
    }
    digits.reverse();
    String::from_utf8(digits).expect("base-36 digits are ASCII")
}

/// The values a 4-digit base-36 block holds.
const CUID_BLOCK: u32 = 36 * 36 * 36 * 36;

/// A CUID: `c`, the time in milliseconds (8 base-36 digits), a per-process
/// counter (4), a fingerprint of the process (4) and 8 random digits — 25
/// characters, as Prisma's `cuid()` writes them.
///
/// The fingerprint is the process id and two random digits drawn once per
/// process, where the original took a hash of the host name.
pub fn cuid() -> String {
    static COUNTER: OnceLock<AtomicU32> = OnceLock::new();
    static FINGERPRINT: OnceLock<String> = OnceLock::new();

    let counter = COUNTER
        .get_or_init(|| AtomicU32::new(u32::from_le_bytes(random_bytes::<4>()) % CUID_BLOCK));
    let count = counter.fetch_add(1, Ordering::Relaxed) % CUID_BLOCK;
    let fingerprint = FINGERPRINT.get_or_init(|| {
        let host = u32::from_le_bytes(random_bytes::<4>()) % (36 * 36);
        base36_fixed(u128::from(std::process::id()), 2) + &base36_fixed(u128::from(host), 2)
    });
    let random = u64::from_le_bytes(random_bytes::<8>()) % u64::from(CUID_BLOCK).pow(2);

    let mut id = String::with_capacity(25);
    id.push('c');
    id.push_str(&base36_fixed(unix_millis(), 8));
    id.push_str(&base36_fixed(u128::from(count), 4));
    id.push_str(fingerprint);
    id.push_str(&base36_fixed(u128::from(random), 8));
    id
}

/// `length` random base-36 digits.
fn cuid2_entropy(length: usize) -> String {
    (0..length)
        .map(|_| BASE36[random_below(36)] as char)
        .collect()
}

/// The SHA3-512 of `input` in base 36, its first digit dropped because it
/// leans towards small values.
fn cuid2_hash(input: &str) -> String {
    let digest = Sha3_512::digest(input.as_bytes());
    let mut digits = base36_big(&digest);
    digits.remove(0);
    digits
}

const CUID2_LENGTH: usize = 24;

/// A CUID2: a random lowercase letter, then 23 base-36 digits of a SHA3-512
/// over the time, a random salt, a per-process counter and a per-process
/// fingerprint — the algorithm of the reference `@paralleldrive/cuid2`.
pub fn cuid2() -> String {
    /// The reference draws the counter's start below this.
    const INITIAL_COUNT_MAX: u64 = 476_782_367;
    static COUNTER: OnceLock<AtomicU64> = OnceLock::new();
    static FINGERPRINT: OnceLock<String> = OnceLock::new();

    let counter = COUNTER.get_or_init(|| {
        AtomicU64::new(u64::from_le_bytes(random_bytes::<8>()) % INITIAL_COUNT_MAX)
    });
    let count = counter.fetch_add(1, Ordering::Relaxed);
    let fingerprint = FINGERPRINT.get_or_init(|| {
        let mut digits = cuid2_hash(&cuid2_entropy(32));
        digits.truncate(32);
        digits
    });

    let first = (b'a' + random_below(26) as u8) as char;
    let input = format!(
        "{}{}{}{}",
        base36_big(&unix_millis().to_be_bytes()),
        cuid2_entropy(CUID2_LENGTH),
        base36_big(&count.to_be_bytes()),
        fingerprint
    );
    let hash = cuid2_hash(&input);

    let mut id = String::with_capacity(CUID2_LENGTH);
    id.push(first);
    id.push_str(&hash[1..CUID2_LENGTH]);
    id
}

/// A Nano ID of `length` characters from its 64-character URL-safe
/// alphabet.
pub fn nanoid(length: usize) -> String {
    let mut bytes = vec![0u8; length];
    fill_random(&mut bytes);
    bytes
        .into_iter()
        .map(|byte| NANOID_ALPHABET[usize::from(byte & 63)] as char)
        .collect()
}

/// A ULID: 48 bits of milliseconds since the Unix epoch and 80 random bits,
/// in 26 Crockford base-32 characters, so values sort by the time they were
/// made (but not within one millisecond).
pub fn ulid() -> String {
    let millis = unix_millis() & ((1 << 48) - 1);
    let mut random = [0u8; 16];
    fill_random(&mut random[6..]);
    let mut value = (millis << 80) | u128::from_be_bytes(random);

    let mut id = [b'0'; 26];
    for slot in id.iter_mut().rev() {
        *slot = CROCKFORD_BASE32[(value & 31) as usize];
        value >>= 5;
    }
    String::from_utf8(id.to_vec()).expect("base-32 digits are ASCII")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn all_in(id: &str, alphabet: &[u8]) -> bool {
        id.bytes().all(|byte| alphabet.contains(&byte))
    }

    #[test]
    fn base36_big_matches_javascript_bigint_to_string() {
        assert_eq!(base36_big(&[0]), "0");
        assert_eq!(base36_big(&[0, 0, 35]), "z");
        assert_eq!(base36_big(&[0, 36]), "10");
        assert_eq!(base36_big(&u64::MAX.to_be_bytes()), "3w5e11264sgsf");
        assert_eq!(
            base36_big(&u128::MAX.to_be_bytes()),
            "f5lxx1zz5pnorynqglhzmsp33"
        );
    }

    #[test]
    fn sha3_512_hashes_as_the_reference_does() {
        let hex: String = Sha3_512::digest(b"abc")
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(
            hex,
            "b751850b1a57168a5693cd924b6b096e08f621827444f70d884f5d0240d2712e10e116e9192af3c91a7ec57647e3934057340b4cf408d5a56592f8274eec53f0"
        );
    }

    #[test]
    fn cuids_have_their_layout_and_count_up() {
        let a = cuid();
        let b = cuid();
        for id in [&a, &b] {
            assert_eq!(id.len(), 25, "{id}");
            assert!(id.starts_with('c'), "{id}");
            assert!(all_in(id, BASE36), "{id}");
        }
        assert_eq!(a[13..17], b[13..17], "fingerprint: {a} {b}");
        let count = |id: &str| u32::from_str_radix(&id[9..13], 36).unwrap();
        // Other tests draw cuids at the same time, so `b` need not be next.
        let step = (count(&b) + CUID_BLOCK - count(&a)) % CUID_BLOCK;
        assert!((1..=100_000).contains(&step), "{a} {b}");
        let millis = u128::from_str_radix(&a[1..9], 36).unwrap();
        assert!(unix_millis() - millis < 60_000, "{a}");
    }

    #[test]
    fn cuid2s_start_with_a_letter_and_hold_23_more_digits() {
        for _ in 0..200 {
            let id = cuid2();
            assert_eq!(id.len(), 24, "{id}");
            assert!(id.as_bytes()[0].is_ascii_lowercase(), "{id}");
            assert!(all_in(&id, BASE36), "{id}");
        }
    }

    #[test]
    fn nanoids_take_the_length_asked_for() {
        for length in [2, 21, 255] {
            let id = nanoid(length);
            assert_eq!(id.len(), length);
            assert!(all_in(&id, NANOID_ALPHABET), "{id}");
        }
    }

    #[test]
    fn ulids_encode_the_time_they_were_made() {
        let before = unix_millis();
        let id = ulid();
        let after = unix_millis();
        assert_eq!(id.len(), 26, "{id}");
        assert!(all_in(&id, CROCKFORD_BASE32), "{id}");
        let millis = id[..10].bytes().fold(0u128, |value, byte| {
            let digit = CROCKFORD_BASE32.iter().position(|&c| c == byte).unwrap();
            (value << 5) | digit as u128
        });
        assert!((before..=after).contains(&millis), "{id}");
    }

    #[test]
    fn no_generator_repeats_itself() {
        for generator in [
            IdGenerator::Cuid,
            IdGenerator::Cuid2,
            IdGenerator::Nanoid { length: 21 },
            IdGenerator::Ulid,
        ] {
            let ids: HashSet<String> = (0..10_000).map(|_| generate(generator)).collect();
            assert_eq!(ids.len(), 10_000, "{generator:?}");
            assert!(ids.iter().all(|id| id.len() == generator.length()));
        }
    }
}
