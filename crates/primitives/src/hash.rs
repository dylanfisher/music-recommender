//! Stable numbers for seeded draws: a 64-bit mix whose every bit depends on every bit of
//! its input, and a number from 0 to 1 made from one. Written here, a few lines, rather
//! than taken from a crate; std's hashers may change between releases, and a draw has to
//! stay the same from one build to the next.

/// `SplitMix64`'s finalizer: every bit of the result depends on every bit of `z`.
#[must_use]
pub fn mix(z: u64) -> u64 {
    let z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A number from 0 to 1, both left out, from the top 52 bits of `bits`.
#[must_use]
pub fn fraction(bits: u64) -> f64 {
    // The top 52 bits, plus a half, over 2^52: exact in an f64, and never 0 or 1.
    #[expect(clippy::cast_precision_loss, reason = "52 bits fit an f64 exactly")]
    let top = (bits >> 12) as f64;
    (top + 0.5) / 4_503_599_627_370_496.0
}

#[cfg(test)]
mod tests {
    use super::{fraction, mix};

    #[test]
    fn the_mix_and_the_fraction_stay_the_same() {
        assert_eq!(mix(0), 0xE220_A839_7B1D_CDAF);
        assert_eq!(fraction(0), 0.5 / 4_503_599_627_370_496.0);
        assert!(fraction(u64::MAX) < 1.0);
    }
}
