//! Compile-fail tests: each file in `tests/ui` must fail with the error recorded next to
//! it. Regenerate the `.stderr` files with `TRYBUILD=overwrite cargo test -p tasklet-macros`
//! after changing a message, and review the diff.

#[test]
fn ui() {
    let cases = trybuild::TestCases::new();
    cases.compile_fail("tests/ui/*.rs");
}
