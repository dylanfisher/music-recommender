//! Pure helpers with no project knowledge and no I/O: name folding, title similarity,
//! Discogs dates and durations, and stable numbers for seeded draws.

pub mod date;
pub mod duration;
pub mod fold;
pub mod hash;
pub mod similarity;

#[cfg(test)]
mod tests {
    #[test]
    fn the_test_harness_runs() {}
}
