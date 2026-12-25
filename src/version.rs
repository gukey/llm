//! Maintained-edition version, kept in a fork-owned file.
//!
//! `Cargo.toml`'s package version stays equal to the upstream base version
//! (for example `0.7.0`) so an upstream release never conflicts on that line;
//! the enhancement revision lives here and is appended by `--version`
//! (`0.7.0-10`), matching the maintenance revision/tag `llm-yak-v0.7.0-10`
//! when published. The sync automation rewrites this constant together with
//! `.github/upstream-baseline.json`.

pub const ENHANCEMENT_REVISION: &str = "10";

/// The user-facing version: `<upstream base>-<enhancement revision>`.
pub fn full_version() -> String {
    format!("{}-{ENHANCEMENT_REVISION}", env!("CARGO_PKG_VERSION"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reported_version_combines_the_upstream_base_and_revision() {
        assert_eq!(
            full_version(),
            format!("{}-{ENHANCEMENT_REVISION}", env!("CARGO_PKG_VERSION"))
        );
        assert!(ENHANCEMENT_REVISION.parse::<u32>().is_ok());
    }
}
