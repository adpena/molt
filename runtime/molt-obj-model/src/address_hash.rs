//! Hashing for internal allocator-chosen identities.

/// Registry keys are heap addresses that the allocator, not the program,
/// chooses, so the table needs no keyed (HashDoS-resistant) hash. SwissTable
/// takes its bucket from the low hash bits and its control tag from the top
/// seven, and a heap address has zero low bits. The folded 64x64->128-bit
/// multiply (the foldhash and aHash mixing step) spreads every address bit
/// into both ends in one `mul`/`umulh` pair.
#[derive(Default)]
pub struct RegistryAddressHasher(u64);

pub type RegistryAddressHash = std::hash::BuildHasherDefault<RegistryAddressHasher>;

impl std::hash::Hasher for RegistryAddressHasher {
    #[inline(always)]
    fn write_usize(&mut self, address: usize) {
        self.0 = address_word_hash(address as u64);
    }

    fn write(&mut self, _bytes: &[u8]) {
        // Native addresses hash as one `write_usize`.
        unreachable!("native-node keys hash as one address word");
    }

    #[inline(always)]
    fn finish(&self) -> u64 {
        self.0
    }
}

#[inline(always)]
pub fn address_word_hash(word: u64) -> u64 {
    const MULTIPLIER: u64 = 0x9e37_79b9_7f4a_7c15;
    let product = u128::from(word) * u128::from(MULTIPLIER);
    (product as u64) ^ ((product >> 64) as u64)
}
