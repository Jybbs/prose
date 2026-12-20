//! Strips padding that aligns with nothing. On a colon context with no
//! column to align to it clears the pre-colon gap and collapses the
//! post-colon gap to one space, and it clears the space just inside a
//! bracket delimiter. Runs after the alignment rules in
//! `Pipeline::with_defaults`, reading their output, and the edits it
//! emits are the ones `primitives::padding` lists for a rule measuring
//! a row ahead of it.

use ruff_diagnostics::Edit;

use crate::{
    config::Config,
    primitives::padding::Stranding,
    rules::{Rule, RuleId},
    source::Source,
};

#[derive(Debug)]
pub(crate) struct StripStrandedPadding {
    stranding: Stranding,
}

impl StripStrandedPadding {
    pub(crate) const MESSAGE: &'static str = "remove padding that aligns with nothing";

    pub(crate) const PRESERVES_BINDINGS: bool = true;

    pub(crate) const PRESERVES_TREE: bool = false;

    pub(crate) fn from_config(config: &Config) -> Self {
        Self {
            stranding: config.stranded_padding(),
        }
    }
}

impl Rule for StripStrandedPadding {
    fn apply(&self, source: &Source) -> Vec<Vec<Edit>> {
        if source.has_empty_stranded_padding(self.stranding) {
            return Vec::new();
        }
        self.stranding.groups(source)
    }

    fn id(&self) -> RuleId {
        Self::SLUG
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::parse;

    #[test]
    fn apply_reuses_empty_cached_stranded_padding() {
        let rule = StripStrandedPadding::from_config(&Config::default());
        let clean = parse("x = 1\n");
        assert!(clean.stranded_padding(rule.stranding).is_empty());
        assert!(rule.apply(&clean).is_empty());

        let padded = parse("x = ( 1 )\n");
        assert!(!padded.stranded_padding(rule.stranding).is_empty());
        assert_eq!(rule.apply(&padded).len(), 2);
    }
}
