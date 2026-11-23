//! `inet` and `cidr` read back as the text PostgreSQL itself prints for them.
//!
//! The binary payload is the address family, the netmask length, a `cidr`
//! flag, the address length and the address bytes. sqlx decodes it only into
//! third-party network types, whose spelling differs from the server's (an
//! `inet` host always carries `/32`, an IPv4-compatible IPv6 address loses its
//! dotted quad), so the text is rebuilt here following `network_out`.

use std::fmt::Write as _;
use std::net::Ipv4Addr;

use sqlx::error::BoxDynError;
use sqlx::postgres::{PgTypeInfo, PgValueFormat, PgValueRef};
use sqlx::{Decode, Postgres, Type};

const PGSQL_AF_INET: u8 = 2;
const PGSQL_AF_INET6: u8 = 3;

pub(super) struct PgInet(pub(super) String);

impl Type<Postgres> for PgInet {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::with_name("inet")
    }
}

impl<'r> Decode<'r, Postgres> for PgInet {
    fn decode(value: PgValueRef<'r>) -> std::result::Result<Self, BoxDynError> {
        decode_inet(value.as_bytes()?, value.format()).map(Self)
    }
}

pub(super) fn decode_inet(
    bytes: &[u8],
    format: PgValueFormat,
) -> std::result::Result<String, BoxDynError> {
    if format == PgValueFormat::Text {
        return Ok(std::str::from_utf8(bytes)?.to_owned());
    }
    let [family, bits, is_cidr, length, address @ ..] = bytes else {
        return Err("INET binary value is shorter than its header".into());
    };
    let (max_bits, mut text) = match (*family, address) {
        (PGSQL_AF_INET, [a, b, c, d]) => (32, Ipv4Addr::new(*a, *b, *c, *d).to_string()),
        (PGSQL_AF_INET6, address) if address.len() == 16 => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(address);
            (128, format_ipv6(&octets))
        }
        _ => {
            return Err(format!(
                "Unsupported INET binary value: family {family}, {length} address bytes"
            )
            .into());
        }
    };
    if usize::from(*length) != address.len() || *bits > max_bits {
        return Err("Malformed INET binary value".into());
    }
    if *is_cidr != 0 || *bits != max_bits {
        write!(text, "/{bits}")?;
    }
    Ok(text)
}

/// An IPv6 address as PostgreSQL's `inet_net_ntop` writes it: lowercase hex
/// groups, the longest run of two or more zero groups (the first, on a tie)
/// written as `::`, and a dotted quad for an IPv4-mapped or IPv4-compatible
/// address.
fn format_ipv6(octets: &[u8; 16]) -> String {
    let words: [u16; 8] =
        std::array::from_fn(|i| u16::from_be_bytes([octets[2 * i], octets[2 * i + 1]]));

    let (mut best_base, mut best_len) = (None, 0);
    let mut run: Option<(usize, usize)> = None;
    for (i, word) in words.iter().enumerate() {
        if *word == 0 {
            let (base, len) = run.map_or((i, 1), |(base, len)| (base, len + 1));
            run = Some((base, len));
            if len > best_len {
                (best_base, best_len) = (Some(base), len);
            }
        } else {
            run = None;
        }
    }
    if best_len < 2 {
        best_base = None;
    }

    let in_best_run = |i: usize| best_base.is_some_and(|base| i >= base && i < base + best_len);
    let mut out = String::with_capacity(39);
    for (i, word) in words.iter().enumerate() {
        if in_best_run(i) {
            if best_base == Some(i) {
                out.push(':');
            }
            continue;
        }
        if i != 0 {
            out.push(':');
        }
        let embeds_ipv4 = i == 6
            && best_base == Some(0)
            && (best_len == 6 || (best_len == 5 && words[5] == 0xffff));
        if embeds_ipv4 {
            let quad = Ipv4Addr::new(octets[12], octets[13], octets[14], octets[15]);
            let _ = write!(out, "{quad}");
            return out;
        }
        let _ = write!(out, "{word:x}");
    }
    if best_base.is_some_and(|base| base + best_len == 8) {
        out.push(':');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binary(family: u8, bits: u8, is_cidr: bool, address: &[u8]) -> Vec<u8> {
        let mut bytes = vec![family, bits, u8::from(is_cidr), address.len() as u8];
        bytes.extend_from_slice(address);
        bytes
    }

    fn v6(text: &str) -> [u8; 16] {
        text.parse::<std::net::Ipv6Addr>().unwrap().octets()
    }

    #[test]
    fn ipv4_hosts_omit_a_full_mask_and_networks_always_show_it() {
        let host = [192, 168, 1, 5];
        let cases = [
            (binary(PGSQL_AF_INET, 32, false, &host), "192.168.1.5"),
            (binary(PGSQL_AF_INET, 24, false, &host), "192.168.1.5/24"),
            (binary(PGSQL_AF_INET, 8, true, &[10, 0, 0, 0]), "10.0.0.0/8"),
            (binary(PGSQL_AF_INET, 32, true, &host), "192.168.1.5/32"),
        ];
        for (bytes, text) in cases {
            assert_eq!(decode_inet(&bytes, PgValueFormat::Binary).unwrap(), text);
        }
    }

    #[test]
    fn ipv6_text_follows_inet_net_ntop() {
        let cases = [
            ("2001:db8::1", "2001:db8::1"),
            ("::", "::"),
            ("::1", "::1"),
            ("1::", "1::"),
            ("2001:db8:0:1:1:1:1:1", "2001:db8:0:1:1:1:1:1"),
            ("2001:0:0:1:0:0:0:1", "2001:0:0:1::1"),
            ("2001:db8:0:0:1:0:0:1", "2001:db8::1:0:0:1"),
            ("::ffff:1.2.3.4", "::ffff:1.2.3.4"),
            ("::1.2.3.4", "::1.2.3.4"),
            ("fe80::1:2:3:4", "fe80::1:2:3:4"),
        ];
        for (input, text) in cases {
            assert_eq!(format_ipv6(&v6(input)), text, "{input}");
        }
        assert_eq!(
            decode_inet(
                &binary(PGSQL_AF_INET6, 64, false, &v6("2001:db8::")),
                PgValueFormat::Binary
            )
            .unwrap(),
            "2001:db8::/64"
        );
        assert_eq!(
            decode_inet(
                &binary(PGSQL_AF_INET6, 128, false, &v6("::1")),
                PgValueFormat::Binary
            )
            .unwrap(),
            "::1"
        );
    }

    #[test]
    fn text_values_are_kept_and_malformed_binary_is_an_error() {
        assert_eq!(
            decode_inet(b"10.0.0.1/8", PgValueFormat::Text).unwrap(),
            "10.0.0.1/8"
        );
        for bytes in [
            vec![],
            vec![PGSQL_AF_INET, 32, 0],
            binary(PGSQL_AF_INET, 33, false, &[1, 2, 3, 4]),
            binary(PGSQL_AF_INET, 32, false, &[1, 2, 3]),
            binary(9, 32, false, &[1, 2, 3, 4]),
            vec![PGSQL_AF_INET, 32, 0, 16, 1, 2, 3, 4],
        ] {
            assert!(
                decode_inet(&bytes, PgValueFormat::Binary).is_err(),
                "{bytes:?}"
            );
        }
    }
}
