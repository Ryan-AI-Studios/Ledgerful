//! Line counts and binary status for prepared change evidence.

#[cfg(test)]
mod tests {
    use gix::diff::blob::{Algorithm, Diff, InternedInput};

    #[test]
    fn gix_myers_counts_added_and_removed_lines_for_byte_slices() {
        let old: &[u8] = b"a\nb\nc\n";
        let new: &[u8] = b"a\nx\nc\nd\n";
        let input = InternedInput::new(old, new);
        let diff = Diff::compute(Algorithm::Myers, &input);
        assert_eq!(u64::from(diff.count_additions()), 2);
        assert_eq!(u64::from(diff.count_removals()), 1);
    }
}
