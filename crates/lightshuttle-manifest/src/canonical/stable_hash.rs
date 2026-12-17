//! Platform-independent 32-bit hash.

/// FNV-1a, 32 bit.
///
/// Written out rather than taken from `DefaultHasher`, whose output is not
/// stable across Rust releases. A normalised name has to be identical on every
/// machine and every toolchain, otherwise the same manifest yields different
/// identifiers depending on who ran the export.
#[must_use]
pub fn stable_hash_32(bytes: &[u8]) -> u32 {
    const OFFSET_BASIS: u32 = 0x811c_9dc5;
    const PRIME: u32 = 0x0100_0193;

    let mut hash = OFFSET_BASIS;
    for &byte in bytes {
        hash ^= u32::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::stable_hash_32;
    use crate::canonical::DnsName;

    #[test]
    fn stable_hash_32_matches_the_reference_vectors() {
        assert_eq!(stable_hash_32(b""), 0x811c_9dc5);
        assert_eq!(stable_hash_32(b"a"), 0xe40c_292c);
        assert_eq!(stable_hash_32(b"foobar"), 0xbf9c_f968);
    }

    #[test]
    fn stable_hash_32_keeps_every_existing_hashed_dns_name() {
        let name = DnsName::from_manifest_name("shop.k").expect("name should normalise");
        assert_eq!(name.as_str(), "shop-k-7a8a12aa");
        assert_eq!(
            format!("{:08x}", stable_hash_32(b"shop.k")),
            "7a8a12aa",
            "the suffix of a hashed name is the stable hash of the original name"
        );
    }
}
