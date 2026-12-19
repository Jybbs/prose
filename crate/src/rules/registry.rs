//! The registry tying each rule struct to the pipeline: the [`Rule`]
//! trait, the `register_rules!` table that emits [`KNOWN_IDS`],
//! [`RuleConfigs`], and the `Pipeline` constructors, and the
//! dependency reads over that table.

use std::{borrow::Cow, fmt, str::FromStr};

use itertools::Itertools;
use ruff_diagnostics::Edit;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};
use serde_json::Map;

use crate::{
    config::{
        AlignColonsConfig, AlignmentConfig, AlphabetizeSiblingsConfig, BandConstantsConfig,
        BareImportsConfig, Config, InlinableBindingsConfig, LineOverflowConfig,
        MiscasedConstantsConfig, ModernizeAnnotationsConfig, NormalizeComparisonsConfig,
        NormalizeLiteralsConfig, PreferFstringConfig, PruneInertImportsConfig,
        ReassignedConstantsConfig, ReflowCallsConfig, ReflowCollectionsConfig, ReflowImportsConfig,
        ReflowSignaturesConfig, StackMethodChainsConfig, ToggleOnly, rule_schema,
    },
    diagnostics::Diagnostic,
    pipeline::{Held, Pipeline},
    rules::{
        align_colons::AlignColons,
        align_comments::AlignComments,
        align_comparisons::AlignComparisons,
        align_equals::AlignEquals,
        align_imports::AlignImports,
        align_match_case::AlignMatchCase,
        alphabetize_siblings::AlphabetizeSiblings,
        band_constants::BandConstants,
        bare_imports::BareImports,
        expand_docstrings::ExpandDocstrings,
        frame_docstrings::FrameDocstrings,
        group_imports::GroupImports,
        inert_directives::InertDirectives,
        inlinable_bindings::InlinableBindings,
        line_overflow::LineOverflow,
        miscased_constants::MiscasedConstants,
        modernize_annotations::ModernizeAnnotations,
        normalize_comment_spacing::NormalizeCommentSpacing,
        normalize_comparisons::NormalizeComparisons,
        normalize_literals::NormalizeLiterals,
        prefer_fstring::PreferFstring,
        prune_inert_imports::PruneInertImports,
        reassigned_constants::ReassignedConstants,
        reflow_calls::ReflowCalls,
        reflow_collections::ReflowCollections,
        reflow_imports::ReflowImports,
        reflow_parentheses::{ReflowParentheses, ReflowSpanningParentheses},
        reflow_signatures::ReflowSignatures,
        restated_types::RestatedTypes,
        shed_backslash_continuations::ShedBackslashContinuations,
        shed_redundant_base::ShedRedundantBase,
        shed_super_args::ShedSuperArgs,
        signature_annotations::SignatureAnnotations,
        simplify_comprehensions::SimplifyComprehensions,
        space_statements::SpaceStatements,
        stack_adjacent_strings::StackAdjacentStrings,
        stack_method_chains::StackMethodChains,
        step_narration::StepNarration,
        strip_none_return::StripNoneReturn,
        strip_stranded_padding::StripStrandedPadding,
        strip_trailing_commas::StripTrailingCommas,
        unsorted_positionals::UnsortedPositionals,
        wrap_docstrings::WrapDocstrings,
    },
    source::Source,
};

use super::id::{RuleId, is_valid_slug};

/// Every rule in Prose implements this trait and nothing more.
///
/// Implementations inspect `source` and return the edits that would
/// bring it into conformance, partitioned into fix groups, the
/// `Severity::Lint` diagnostics they surface without an edit, or both.
/// An empty outer `Vec` from `apply` skips the reparse for that rule.
///
/// Rules are `Send + Sync`, shared by reference across the workers
/// that run files in parallel.
pub(crate) trait Rule: fmt::Debug + Send + Sync {
    /// Computes the edits this rule would apply to `source`,
    /// partitioned into fix groups. Each inner `Vec` is one fix that
    /// the pipeline maps to a single diagnostic, and the edits across
    /// all groups must not overlap after sorting. The pipeline's
    /// applicator skips an overlapping group.
    fn apply(&self, _source: &Source) -> Vec<Vec<Edit>> {
        Vec::new()
    }

    /// The fix groups the report over the source as written lists in
    /// place of `apply`'s, `None` where they are the same. A rule whose
    /// edit rests on text a later rule writes in the same run reports
    /// what it would edit without it, while its edit still folds in.
    fn as_written(&self, _source: &Source) -> Option<Vec<Vec<Edit>>> {
        None
    }

    /// Reports what the run's suppression directives held out of it,
    /// read off `held` once every rule's lint diagnostics have passed
    /// the suppression filter. The pipeline adds the returned
    /// diagnostics as they stand, so the method applies whatever
    /// suppression its own findings take. The default returns no
    /// diagnostics.
    fn audit(&self, _held: &Held<'_>) -> Vec<Diagnostic> {
        Vec::new()
    }

    /// Stable, kebab-case identifier matching the rule's
    /// `[tool.prose.rules]` key. Surfaces in `--select`,
    /// `# prose: ignore`, and diagnostic output.
    fn id(&self) -> RuleId;

    /// False where this rule's findings over the source as written stay
    /// out of the report, a rule that only settles what the rules ahead
    /// of it leave. Its edits still fold into the run.
    fn reports_as_written(&self) -> bool {
        true
    }

    /// Lint-only side channel emitting `Severity::Lint` diagnostics
    /// the pipeline cannot derive from an edit. The default returns
    /// no diagnostics.
    fn lint(&self, _source: &Source) -> Vec<Diagnostic> {
        Vec::new()
    }

    /// One-line imperative carried as `Diagnostic.message`. Defaults
    /// to the `MESSAGE` const on the rule registered under `self.id()`.
    fn message(&self) -> &'static str {
        self.id().message()
    }

    /// True where this rule's edits leave every binding its name, its
    /// scope, and the order of its writes and reads, and every
    /// assignment value its extent, letting the `Source` built after
    /// them inherit the binding table. Defaults to the
    /// `PRESERVES_BINDINGS` const on the rule registered under
    /// `self.id()`.
    fn preserves_bindings(&self) -> bool {
        preserves_bindings_for_id(self.id())
    }
}

/// Generates [`KNOWN_IDS`], [`RuleConfigs`] with its bool-or-table
/// `JsonSchema` impl, [`RuleId::message`], [`preserves_bindings_for_id`],
/// [`Pipeline::for_rule`], [`Pipeline::with_defaults`], and
/// [`Pipeline::with_filters`] from a registry table. Each row leads
/// with the rule's kebab-case slug, then its `[tool.prose.rules]`
/// field name, config sub-table type, rule struct, the slugs it must
/// run behind, the subset of those dependencies its edits can reopen,
/// whether the rule settles its own output in one pass, and the slugs
/// it shares a splice with. The slug is the single source consumed by
/// `RuleId::from_str`, the `[tool.prose.rules.<slug>]` section name,
/// the `# prose: ignore[<slug>]` directive, and `--select` / `--ignore`.
/// Each rule's type declares its one-line imperative as `MESSAGE`,
/// whether its edits leave every binding standing as
/// `PRESERVES_BINDINGS`, and whether its output parses to the tree its
/// input does as `PRESERVES_TREE`. [`RuleId::message`],
/// [`preserves_bindings_for_id`], and [`preserves_tree`] read each one
/// back per slug.
///
/// Row order is pipeline order.
///
/// The macro asserts at compile time that each slug is kebab-case and
/// unique across rows, that every dependency and shared splice names a
/// rule seated earlier, and that every reopening edge names an entry in
/// the rule's own dependency column, and emits a `pub(crate) const
/// SLUG: RuleId` on each rule type, which `id()` returns as
/// `Self::SLUG`.
macro_rules! register_rules {
    ($($slug:literal: $field:ident: $config:ty => $ty:ident
        => [$($after:literal),*]
        => [$($reopens:literal),*]
        => $settles_alone:literal
        => [$($shares:literal),*]),* $(,)?) => {
        pub(crate) const KNOWN_IDS: &[RuleId] = &[
            $(RuleId($slug)),*
        ];

        /// Each rule's one-line imperative, indexed alongside [`KNOWN_IDS`].
        const MESSAGES: &[&str] = &[$($ty::MESSAGE),*];

        /// The slugs each rule runs behind, indexed alongside [`KNOWN_IDS`].
        pub(super) const PIPELINE_DEPENDENCIES: &[&[&str]] = &[$(&[$($after),*]),*];

        /// Whether each rule's edits leave every binding standing,
        /// indexed alongside [`KNOWN_IDS`].
        const PRESERVES_BINDINGS: &[bool] = &[$($ty::PRESERVES_BINDINGS),*];

        /// Whether each rule's output parses to the tree its input does,
        /// indexed alongside [`KNOWN_IDS`].
        const PRESERVES_TREE: &[bool] = &[$($ty::PRESERVES_TREE),*];

        /// The earlier dependencies each rule's edits can reopen,
        /// indexed alongside [`KNOWN_IDS`].
        const REOPENS: &[&[&str]] = &[$(&[$($reopens),*]),*];

        /// Whether each rule settles its own output in a single pass,
        /// indexed alongside [`KNOWN_IDS`].
        const SETTLES_ALONE: &[bool] = &[$($settles_alone),*];

        /// The slugs each rule shares a splice and a parse with,
        /// indexed alongside [`KNOWN_IDS`].
        const SHARES: &[&[&str]] = &[$(&[$($shares),*]),*];

        // Asserts each declared dependency names a rule seated earlier.
        $($(const _: () = assert!(
            precedes($after, $slug),
            concat!("`", $after, "` must be registered before `", $slug, "`"),
        );)*)*

        // Asserts each declared reopening edge appears in the rule's
        // own dependency column.
        $($(const _: () = assert!(
            reopens_cleanly($slug, $reopens),
            concat!(
                "`", $slug, "` cannot reopen `", $reopens,
                "`, which must appear in its dependency column",
            ),
        );)*)*

        // Asserts each shared splice names a rule seated earlier and
        // outside the later rule's dependency column.
        $($(const _: () = assert!(
            shares_cleanly($slug, $shares),
            concat!(
                "`", $slug, "` cannot share a splice with `", $shares,
                "`, which must be registered ahead of it and outside its dependency column",
            ),
        );)*)*

        /// Per-rule configuration under `[tool.prose.rules]`.
        ///
        /// Each field accepts a bare bool, where `false` disables the
        /// rule and `true` keeps its defaults, or a sub-table whose
        /// keys carry that rule's knobs. An absent field defaults to
        /// enabled.
        #[derive(Clone, Debug, Default, Deserialize, Serialize)]
        #[serde(default, rename_all = "kebab-case")]
        pub struct RuleConfigs {
            $(
                #[serde(deserialize_with = "crate::config::deserialize_rule")]
                pub $field: $config,
            )*
        }

        impl RuleConfigs {
            /// True where the rule registered under `id` is on.
            pub(crate) fn enabled(&self, id: RuleId) -> bool {
                [$(self.$field.enabled),*][registered_index(id)]
            }
        }

        impl JsonSchema for RuleConfigs {
            fn schema_name() -> Cow<'static, str> {
                Cow::Borrowed("RuleConfigs")
            }

            fn json_schema(generator: &mut SchemaGenerator) -> Schema {
                let properties = Map::from_iter([$(
                    ($slug.to_owned(), rule_schema::<$config>(generator).to_value()),
                )*]);
                json_schema!({
                    "type": "object",
                    "description": "Per-rule configuration under `[tool.prose.rules]`.",
                    "properties": properties,
                })
            }
        }

        // Routes a missing-`Default` error to the offending `$config`
        // row instead of the macro-emitted derive site.
        $(const _: fn() -> $config = <$config as Default>::default;)*

        // Exposes each rule's slug as an inherent associated const.
        $(
            impl $ty {
                pub(crate) const SLUG: RuleId = RuleId($slug);
            }
        )*

        // Asserts each slug is valid kebab-case at compile time.
        $(const _: () = assert!(is_valid_slug($slug.as_bytes()));)*

        // Asserts cross-row slug uniqueness at compile time.
        const _: () = {
            let mut i = 0;
            while i < KNOWN_IDS.len() {
                let mut j = i + 1;
                while j < KNOWN_IDS.len() {
                    assert!(
                        !slug_bytes_equal(
                            KNOWN_IDS[i].as_str().as_bytes(),
                            KNOWN_IDS[j].as_str().as_bytes(),
                        ),
                        "duplicate rule slug in register_rules!",
                    );
                    j += 1;
                }
                i += 1;
            }
        };

        impl RuleId {
            /// Returns the `MESSAGE` const on the rule registered under
            /// this slug, the default backing for [`Rule::message`].
            pub(crate) fn message(self) -> &'static str {
                MESSAGES[registered_index(self)]
            }
        }

        /// Default backing for [`Rule::preserves_bindings`], the
        /// `PRESERVES_BINDINGS` const on the rule registered under `id`.
        fn preserves_bindings_for_id(id: RuleId) -> bool {
            PRESERVES_BINDINGS[registered_index(id)]
        }

        impl Pipeline {
            /// Builds a pipeline registering exactly one rule by name.
            ///
            /// Returns `None` when `name` matches no registered rule,
            /// [`Pipeline::known_ids`] listing the full set. Bypasses
            /// each rule's `enabled` flag and normalizes snake-case
            /// input to the canonical kebab form.
            pub fn for_rule(name: &str, config: &Config) -> Option<Self> {
                let id = RuleId::from_str(&name.replace('_', "-")).ok()?;
                Some(Self::with_filters(config, &[id], &[]))
            }

            /// Builds a pipeline from every rule whose `enabled`
            /// flag is set in `config`.
            pub fn with_defaults(config: &Config) -> Self {
                Self::with_filters(config, &[], &[])
            }

            /// Builds a pipeline applying `select` and `ignore`
            /// against `config`'s rule toggles.
            ///
            /// A non-empty `select` replaces the configured-enabled
            /// set, whereas an empty `select` falls back to it.
            /// `ignore` then subtracts from the base, yielding
            /// `select - ignore`.
            ///
            /// Each rule is built from a config whose `enabled` flags
            /// carry the resolved set.
            pub fn with_filters(
                config: &Config,
                select: &[RuleId],
                ignore: &[RuleId],
            ) -> Self {
                let mut resolved = config.clone();
                $({
                    let id = RuleId($slug);
                    let included = if select.is_empty() {
                        config.rules.$field.enabled
                    } else {
                        select.contains(&id)
                    };
                    resolved.rules.$field.enabled = included && !ignore.contains(&id);
                })*
                let mut rules: Vec<Box<dyn Rule>> = Vec::new();
                $({
                    if resolved.rules.$field.enabled {
                        rules.push(Box::new($ty::from_config(&resolved)));
                    }
                })*
                Self::from_rules(rules).targeting(resolved.target_version)
            }
        }
    };
}

register_rules! {
    "shed-backslash-continuations": shed_backslash_continuations: ToggleOnly                 => ShedBackslashContinuations => [] => [] => true => [],
    "normalize-literals":           normalize_literals:           NormalizeLiteralsConfig    => NormalizeLiterals          => [] => [] => true => ["shed-backslash-continuations"],
    "prune-inert-imports":          prune_inert_imports:          PruneInertImportsConfig    => PruneInertImports          => ["shed-backslash-continuations", "normalize-literals"] => [] => true => [],
    "strip-none-return":            strip_none_return:            ToggleOnly                 => StripNoneReturn            => [] => [] => true => ["shed-backslash-continuations", "normalize-literals", "prune-inert-imports"],
    "modernize-annotations":        modernize_annotations:        ModernizeAnnotationsConfig => ModernizeAnnotations       => [] => [] => true => ["strip-none-return"],
    "strip-trailing-commas":        strip_trailing_commas:        ToggleOnly                 => StripTrailingCommas        => [] => [] => true => ["shed-backslash-continuations", "normalize-literals", "prune-inert-imports", "strip-none-return", "modernize-annotations"],
    "normalize-comparisons":        normalize_comparisons:        NormalizeComparisonsConfig => NormalizeComparisons       => [] => [] => true => ["shed-backslash-continuations", "normalize-literals", "prune-inert-imports", "strip-none-return", "strip-trailing-commas"],
    "reflow-parentheses":           reflow_parentheses:           ToggleOnly                 => ReflowParentheses          => ["shed-backslash-continuations", "normalize-literals", "modernize-annotations", "strip-trailing-commas", "normalize-comparisons"] => [] => true => ["prune-inert-imports", "strip-none-return"],
    "shed-redundant-base":          shed_redundant_base:          ToggleOnly                 => ShedRedundantBase          => [] => [] => true => ["shed-backslash-continuations", "normalize-literals", "prune-inert-imports", "strip-none-return", "strip-trailing-commas", "normalize-comparisons", "reflow-parentheses"],
    "simplify-comprehensions":      simplify_comprehensions:      ToggleOnly                 => SimplifyComprehensions     => ["reflow-parentheses"] => [] => false => ["strip-none-return", "shed-redundant-base"],
    "frame-docstrings":             frame_docstrings:             ToggleOnly                 => FrameDocstrings            => [] => [] => true => ["shed-backslash-continuations", "normalize-literals", "prune-inert-imports", "strip-none-return", "modernize-annotations", "strip-trailing-commas", "normalize-comparisons", "reflow-parentheses", "shed-redundant-base", "simplify-comprehensions"],
    "expand-docstrings":            expand_docstrings:            ToggleOnly                 => ExpandDocstrings           => ["frame-docstrings"] => [] => true => ["shed-backslash-continuations", "normalize-literals", "prune-inert-imports", "strip-none-return", "modernize-annotations", "strip-trailing-commas", "normalize-comparisons", "reflow-parentheses", "shed-redundant-base", "simplify-comprehensions"],
    "group-imports":                group_imports:                ToggleOnly                 => GroupImports               => [] => [] => true => ["shed-backslash-continuations", "normalize-literals", "strip-none-return", "strip-trailing-commas", "normalize-comparisons", "reflow-parentheses", "shed-redundant-base", "simplify-comprehensions", "frame-docstrings", "expand-docstrings"],
    "shed-super-args":              shed_super_args:              ToggleOnly                 => ShedSuperArgs              => [] => [] => true => ["normalize-literals", "reflow-parentheses", "shed-redundant-base", "frame-docstrings", "expand-docstrings", "group-imports"],
    "stack-method-chains":          stack_method_chains:          StackMethodChainsConfig    => StackMethodChains          => ["reflow-parentheses"] => [] => true => ["prune-inert-imports", "frame-docstrings", "expand-docstrings", "group-imports"],
    "reflow-calls":                 reflow_calls:                 ReflowCallsConfig          => ReflowCalls                => ["shed-backslash-continuations", "modernize-annotations", "reflow-parentheses", "simplify-comprehensions", "shed-super-args", "stack-method-chains"] => [] => true => ["prune-inert-imports", "strip-none-return", "shed-redundant-base", "frame-docstrings", "expand-docstrings", "group-imports"],
    "reflow-signatures":            reflow_signatures:            ReflowSignaturesConfig     => ReflowSignatures           => ["strip-none-return", "modernize-annotations", "reflow-parentheses"] => [] => true => ["prune-inert-imports", "shed-redundant-base", "simplify-comprehensions", "frame-docstrings", "expand-docstrings", "group-imports", "shed-super-args", "stack-method-chains", "reflow-calls"],
    "reflow-collections":           reflow_collections:           ReflowCollectionsConfig    => ReflowCollections          => ["modernize-annotations", "simplify-comprehensions", "stack-method-chains", "reflow-calls", "reflow-signatures"] => ["stack-method-chains", "reflow-calls", "reflow-signatures"] => true => ["prune-inert-imports", "shed-redundant-base", "frame-docstrings", "expand-docstrings", "group-imports"],
    "prefer-fstring":               prefer_fstring:               PreferFstringConfig        => PreferFstring              => ["normalize-literals", "reflow-collections"] => ["normalize-literals", "reflow-collections"] => false => ["shed-redundant-base", "frame-docstrings", "expand-docstrings", "group-imports"],
    "stack-adjacent-strings":       stack_adjacent_strings:       ToggleOnly                 => StackAdjacentStrings       => ["stack-method-chains", "reflow-collections", "reflow-calls", "reflow-signatures"] => ["stack-method-chains", "reflow-collections", "reflow-calls", "reflow-signatures"] => true => ["frame-docstrings", "expand-docstrings"],
    "reflow-spanning-parentheses":  reflow_spanning_parentheses:  ToggleOnly                 => ReflowSpanningParentheses  => ["reflow-parentheses", "stack-adjacent-strings"] => ["reflow-parentheses", "stack-adjacent-strings"] => true => [],
    "align-match-case":             align_match_case:             AlignmentConfig            => AlignMatchCase             => ["strip-trailing-commas", "reflow-parentheses", "reflow-spanning-parentheses"] => [] => true => ["shed-redundant-base", "frame-docstrings", "expand-docstrings", "group-imports"],
    "reflow-imports":               reflow_imports:               ReflowImportsConfig        => ReflowImports              => ["shed-backslash-continuations", "prune-inert-imports", "modernize-annotations", "group-imports"] => [] => true => ["strip-none-return", "strip-trailing-commas", "normalize-comparisons", "reflow-parentheses", "shed-redundant-base", "simplify-comprehensions", "frame-docstrings", "expand-docstrings", "shed-super-args", "stack-method-chains", "reflow-calls", "reflow-signatures", "reflow-collections", "prefer-fstring"],
    "band-constants":               band_constants:               BandConstantsConfig        => BandConstants              => ["simplify-comprehensions", "prefer-fstring", "reflow-imports"] => [] => true => ["shed-redundant-base", "frame-docstrings", "expand-docstrings", "align-match-case"],
    "alphabetize-siblings":         alphabetize_siblings:         AlphabetizeSiblingsConfig  => AlphabetizeSiblings        => ["normalize-literals", "strip-trailing-commas", "reflow-parentheses", "reflow-spanning-parentheses", "frame-docstrings", "expand-docstrings", "stack-method-chains", "reflow-collections", "reflow-calls", "reflow-signatures", "reflow-imports", "band-constants"] => [] => true => ["shed-redundant-base", "align-match-case"],
    "space-statements":             space_statements:             ToggleOnly                 => SpaceStatements            => ["prune-inert-imports", "modernize-annotations", "group-imports", "alphabetize-siblings", "band-constants"] => [] => true => ["shed-redundant-base", "align-match-case"],
    "align-imports":                align_imports:                AlignmentConfig            => AlignImports               => ["modernize-annotations", "reflow-imports", "alphabetize-siblings", "band-constants", "space-statements"] => [] => true => ["shed-redundant-base", "align-match-case"],
    "align-colons":                 align_colons:                 AlignColonsConfig          => AlignColons                => ["modernize-annotations", "strip-trailing-commas", "reflow-parentheses", "reflow-spanning-parentheses", "reflow-collections", "reflow-signatures", "stack-adjacent-strings", "alphabetize-siblings", "band-constants"] => [] => true => ["shed-redundant-base", "space-statements", "align-imports"],
    "wrap-docstrings":              wrap_docstrings:              ToggleOnly                 => WrapDocstrings             => ["frame-docstrings", "expand-docstrings", "align-colons"] => [] => true => ["shed-redundant-base", "align-match-case", "space-statements", "align-imports"],
    "align-equals":                 align_equals:                 AlignmentConfig            => AlignEquals                => ["modernize-annotations", "strip-trailing-commas", "reflow-parentheses", "reflow-spanning-parentheses", "reflow-collections", "prefer-fstring", "alphabetize-siblings", "band-constants", "align-colons"] => [] => true => ["shed-redundant-base", "align-match-case", "space-statements", "align-imports", "wrap-docstrings"],
    "align-comparisons":            align_comparisons:            AlignmentConfig            => AlignComparisons           => ["reflow-parentheses", "reflow-spanning-parentheses", "normalize-comparisons", "reflow-calls", "reflow-collections"] => [] => true => ["prune-inert-imports", "shed-redundant-base", "frame-docstrings", "expand-docstrings", "group-imports", "prefer-fstring", "reflow-imports", "band-constants", "alphabetize-siblings", "space-statements", "align-imports", "align-colons", "wrap-docstrings", "align-equals"],
    "strip-stranded-padding":       strip_stranded_padding:       ToggleOnly                 => StripStrandedPadding       => ["reflow-parentheses", "reflow-spanning-parentheses", "align-match-case", "align-imports", "align-colons", "align-equals", "align-comparisons"] => [] => true => ["shed-redundant-base", "wrap-docstrings"],
    "normalize-comment-spacing":    normalize_comment_spacing:    ToggleOnly                 => NormalizeCommentSpacing    => [] => [] => true => ["shed-backslash-continuations", "normalize-literals", "prune-inert-imports", "strip-none-return", "strip-trailing-commas", "normalize-comparisons", "reflow-parentheses", "shed-redundant-base", "simplify-comprehensions", "frame-docstrings", "expand-docstrings", "group-imports", "shed-super-args", "stack-method-chains", "reflow-calls", "reflow-signatures", "reflow-collections", "prefer-fstring", "align-match-case", "reflow-imports", "band-constants", "alphabetize-siblings", "space-statements", "align-imports", "align-colons", "wrap-docstrings", "align-equals", "align-comparisons", "strip-stranded-padding"],
    "align-comments":               align_comments:               AlignmentConfig            => AlignComments              => ["strip-trailing-commas", "strip-stranded-padding", "normalize-comment-spacing"] => [] => true => ["shed-redundant-base", "wrap-docstrings"],
    "bare-imports":                 bare_imports:                 BareImportsConfig          => BareImports                => [] => [] => true => [],
    "miscased-constants":           miscased_constants:           MiscasedConstantsConfig    => MiscasedConstants          => [] => [] => true => [],
    "reassigned-constants":         reassigned_constants:         ReassignedConstantsConfig  => ReassignedConstants        => [] => [] => true => [],
    "step-narration":               step_narration:               ToggleOnly                 => StepNarration              => [] => [] => true => [],
    "inlinable-bindings":           inlinable_bindings:           InlinableBindingsConfig    => InlinableBindings          => [] => [] => true => [],
    "unsorted-positionals":         unsorted_positionals:         ToggleOnly                 => UnsortedPositionals        => [] => [] => true => [],
    "signature-annotations":        signature_annotations:        ToggleOnly                 => SignatureAnnotations       => [] => [] => true => [],
    "restated-types":               restated_types:               ToggleOnly                 => RestatedTypes              => ["frame-docstrings", "expand-docstrings", "wrap-docstrings"] => [] => true => [],
    "line-overflow":                line_overflow:                LineOverflowConfig         => LineOverflow               => ["strip-stranded-padding", "normalize-comment-spacing", "align-comments"] => [] => true => [],
    "inert-directives":             inert_directives:             ToggleOnly                 => InertDirectives            => [] => [] => true => [],
}

/// The slugs the rule named `slug` must run behind, empty for a rule
/// that settles wherever it sits and for an unknown slug.
pub fn dependencies_of(slug: &str) -> &'static [&'static str] {
    slug_index(slug).map_or(&[], |i| PIPELINE_DEPENDENCIES[i])
}

/// Whether `later` shares a splice and a parse with `earlier`, so the
/// two fold into one buffer and parse once. `false` for an unknown slug
/// on either side.
pub fn independent(later: &str, earlier: &str) -> bool {
    slug_index(later).is_some_and(|seat| SHARES[seat].contains(&earlier))
}

/// [`independent`] for every pair of registry seats, the later seat
/// first, read off [`SHARES`] at compile time.
const INDEPENDENT: [[bool; KNOWN_IDS.len()]; KNOWN_IDS.len()] = {
    let mut table = [[false; KNOWN_IDS.len()]; KNOWN_IDS.len()];
    let mut later = 0;
    while later < KNOWN_IDS.len() {
        let mut share = 0;
        while share < SHARES[later].len() {
            if let Some(earlier) = slug_index(SHARES[later][share]) {
                table[later][earlier] = true;
            }
            share += 1;
        }
        later += 1;
    }
    table
};

/// Each seat reaches its direct dependencies and every seat they
/// reach. The registry requires dependencies to precede their readers,
/// so each dependency's row is complete when a reader inherits it.
const REACHES: [[bool; KNOWN_IDS.len()]; KNOWN_IDS.len()] = {
    let mut table = [[false; KNOWN_IDS.len()]; KNOWN_IDS.len()];
    let mut reader = 0;
    while reader < KNOWN_IDS.len() {
        let column = PIPELINE_DEPENDENCIES[reader];
        let mut index = 0;
        while index < column.len() {
            if let Some(writer) = slug_index(column[index]) {
                table[reader][writer] = true;
                let mut earlier = 0;
                while earlier < writer {
                    table[reader][earlier] |= table[writer][earlier];
                    earlier += 1;
                }
            }
            index += 1;
        }
        reader += 1;
    }
    table
};

/// For each of `ids` in order, the earlier positions in `ids` whose
/// rule it declares [`independent`], an id outside the registry
/// sharing with none.
pub(crate) fn shares_of(ids: &[RuleId]) -> Vec<Vec<usize>> {
    let seats: Vec<Option<usize>> = ids.iter().map(|id| slug_index(id.as_str())).collect();
    seats
        .iter()
        .enumerate()
        .map(|(position, later)| {
            seats[..position]
                .iter()
                .positions(|earlier| {
                    later
                        .zip(*earlier)
                        .is_some_and(|(later, earlier)| INDEPENDENT[later][earlier])
                })
                .collect()
        })
        .collect()
}

/// For each of `ids` in order, the positions in `ids` that read again
/// once its rule lands edits: its own where the rule does not settle
/// alone, each whose dependency column [reaches](runs_behind) it, and
/// each its reopening column names. `None` where an id sits outside
/// the registry, which has no column to read.
pub fn reruns_of(ids: &[RuleId]) -> Option<Vec<Vec<usize>>> {
    let seats = ids
        .iter()
        .map(|id| slug_index(id.as_str()))
        .collect::<Option<Vec<_>>>()?;
    Some(
        seats
            .iter()
            .enumerate()
            .map(|(writer, &seat)| {
                ids.iter()
                    .enumerate()
                    .positions(|(reader, id)| {
                        (reader == writer && !SETTLES_ALONE[seat])
                            || REACHES[seats[reader]][seat]
                            || REOPENS[seat].contains(&id.as_str())
                    })
                    .collect()
            })
            .collect(),
    )
}

/// Returns `true` when `earlier` is registered before `later`, and
/// `false` when either is absent from the registry. Reads the
/// registry's own order rather than the declared column [`runs_behind`]
/// walks, and takes its pair in the opposite order.
pub(super) const fn precedes(earlier: &str, later: &str) -> bool {
    match (slug_index(earlier), slug_index(later)) {
        (Some(a), Some(b)) => a < b,
        _ => false,
    }
}

/// Reports whether the rule named `slug` declares that its output parses
/// to a body equal to its input's statement by statement under
/// `ComparableStmt`, a form that ignores positions, parentheses, comments,
/// and implicit string concatenation. `false` for an unknown slug.
pub fn preserves_tree(slug: &str) -> bool {
    slug_index(slug).is_some_and(|seat| PRESERVES_TREE[seat])
}

/// Whether `later`'s dependency column reaches `earlier`, directly or
/// through the column of a rule it already names. `false` for an
/// unknown slug on either side. Takes its pair in the opposite order
/// from `precedes`, which reads registration order rather than the
/// declared column.
pub fn runs_behind(later: &str, earlier: &str) -> bool {
    slug_index(later).is_some_and(|seat| reaches(seat, earlier))
}

/// Whether `later` may declare a reopening edge on `earlier`: `later`
/// is registered and `earlier` appears in `later`'s dependency column.
pub(super) const fn reopens_cleanly(later: &str, earlier: &str) -> bool {
    let Some(seat) = slug_index(later) else {
        return false;
    };
    let column = PIPELINE_DEPENDENCIES[seat];
    let mut i = 0;
    while i < column.len() {
        if slug_bytes_equal(column[i].as_bytes(), earlier.as_bytes()) {
            return true;
        }
        i += 1;
    }
    false
}

/// Whether `later` may declare a shared splice with `earlier`: both
/// registered, `earlier` seated ahead, and `later` reaching it through
/// no dependency column, its own or one a column it names carries.
pub(super) const fn shares_cleanly(later: &str, earlier: &str) -> bool {
    match slug_index(later) {
        Some(seat) => precedes(earlier, later) && !reaches(seat, earlier),
        None => false,
    }
}

/// Byte-wise equality on `&[u8]` usable from const contexts.
pub(super) const fn slug_bytes_equal(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// The registry index of `slug`, or `None` when it is absent.
pub(super) const fn slug_index(slug: &str) -> Option<usize> {
    let mut i = 0;
    while i < KNOWN_IDS.len() {
        if slug_bytes_equal(KNOWN_IDS[i].as_str().as_bytes(), slug.as_bytes()) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Whether the rule at `seat` reaches `slug` through its dependency
/// column, directly or through the column of a rule that column names.
/// The const counterpart of [`runs_behind`].
const fn reaches(seat: usize, slug: &str) -> bool {
    match slug_index(slug) {
        Some(earlier) => REACHES[seat][earlier],
        None => false,
    }
}

/// The registry index of `id`, which every id outside a test carries.
fn registered_index(id: RuleId) -> usize {
    slug_index(id.as_str()).unwrap_or_else(|| unreachable!("rule id must be registered"))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    fn dependencies_of_returns_empty_for_a_rule_without_predecessors(
        #[values("strip-none-return", "shed-super-args", "not-a-rule")] slug: &str,
    ) {
        assert!(dependencies_of(slug).is_empty());
    }

    #[test]
    fn dependencies_of_returns_the_declared_predecessors() {
        assert_eq!(
            dependencies_of("align-equals"),
            [
                "modernize-annotations",
                "strip-trailing-commas",
                "reflow-parentheses",
                "reflow-spanning-parentheses",
                "reflow-collections",
                "prefer-fstring",
                "alphabetize-siblings",
                "band-constants",
                "align-colons",
            ],
        );
    }

    #[test]
    fn shares_of_reads_independent_for_every_pair_in_either_order() {
        let reversed = KNOWN_IDS.iter().rev().copied().collect_vec();
        for ids in [KNOWN_IDS, reversed.as_slice()] {
            let expected: Vec<Vec<usize>> = ids
                .iter()
                .enumerate()
                .map(|(position, later)| {
                    ids[..position]
                        .iter()
                        .positions(|earlier| independent(later.as_str(), earlier.as_str()))
                        .collect()
                })
                .collect();
            assert_eq!(shares_of(ids), expected);
        }
    }

    #[test]
    fn shares_of_gives_an_id_outside_the_registry_no_seat_to_share() {
        let ids = [
            RuleId::from("normalize-literals"),
            RuleId::from("outside-the-registry"),
            RuleId::from("strip-trailing-commas"),
        ];
        assert_eq!(shares_of(&ids), vec![vec![], vec![], vec![0]]);
    }

    #[rstest]
    #[case("strip-trailing-commas", "normalize-literals", true)]
    #[case("strip-trailing-commas", "modernize-annotations", true)]
    #[case("modernize-annotations", "strip-trailing-commas", false)]
    #[case("normalize-literals", "strip-trailing-commas", false)]
    #[case("align-equals", "align-colons", false)]
    #[case("align-equals", "not-a-rule", false)]
    fn independent_reads_the_pair_in_registry_order(
        #[case] later: &str,
        #[case] earlier: &str,
        #[case] expected: bool,
    ) {
        assert_eq!(independent(later, earlier), expected);
    }

    #[rstest]
    #[case("reflow-collections", "align-equals", true)]
    #[case("align-equals", "reflow-collections", false)]
    #[case("align-equals", "not-a-rule", false)]
    #[case("not-a-rule", "align-equals", false)]
    fn precedes_orders_registered_slugs(
        #[case] earlier: &str,
        #[case] later: &str,
        #[case] expected: bool,
    ) {
        assert_eq!(precedes(earlier, later), expected);
    }

    #[rstest]
    #[case("align-equals", true)]
    #[case("line-overflow", true)]
    #[case("reflow-imports", false)]
    #[case("strip-none-return", false)]
    #[case("not-a-rule", false)]
    fn preserves_tree_reads_each_rules_declaration(#[case] slug: &str, #[case] expected: bool) {
        assert_eq!(preserves_tree(slug), expected);
    }

    #[rstest]
    #[case("reflow-collections", "reflow-calls", true)]
    #[case("reflow-collections", "align-equals", false)]
    #[case("align-equals", "reflow-collections", true)]
    #[case("not-a-rule", "reflow-calls", false)]
    fn reopens_cleanly_checks_the_dependency_column(
        #[case] later: &str,
        #[case] earlier: &str,
        #[case] expected: bool,
    ) {
        assert_eq!(reopens_cleanly(later, earlier), expected);
    }

    #[test]
    fn reruns_of_follows_each_reopening_column_in_pipeline_order() {
        let ids = KNOWN_IDS.iter().rev().copied().collect_vec();
        let reruns = reruns_of(&ids).expect("every id is registered");
        for (writer, readers) in ids.iter().zip(reruns) {
            let seat = slug_index(writer.as_str()).expect("writer is registered");
            let expected = ids
                .iter()
                .positions(|reader| {
                    (reader == writer && !SETTLES_ALONE[seat])
                        || REOPENS[seat].contains(&reader.as_str())
                        || dependencies_of(reader.as_str()).iter().any(|&parent| {
                            parent == writer.as_str() || runs_behind(parent, writer.as_str())
                        })
                })
                .collect_vec();
            assert_eq!(readers, expected, "reruns after {writer}");
        }
    }

    #[test]
    fn reruns_of_reaches_a_reader_transitively_and_a_reopened_dependency_directly() {
        let transitive = [
            RuleId::from("reflow-parentheses"),
            RuleId::from("align-comments"),
        ];
        assert!(
            !dependencies_of("align-comments").contains(&"reflow-parentheses"),
            "the direct column does not name it",
        );
        assert_eq!(reruns_of(&transitive), Some(vec![vec![1], vec![]]));

        let reopened = [
            RuleId::from("reflow-calls"),
            RuleId::from("reflow-collections"),
            RuleId::from("prefer-fstring"),
        ];
        assert_eq!(
            reruns_of(&reopened),
            Some(vec![vec![1, 2], vec![0, 2], vec![1, 2]])
        );
    }

    #[test]
    fn reruns_of_reads_nothing_for_an_id_outside_the_registry() {
        let ids = [
            RuleId::from("align-comments"),
            RuleId::from("outside-the-registry"),
        ];
        assert_eq!(reruns_of(&ids), None);
    }

    #[test]
    fn runs_behind_reaches_a_dependency_through_another_rules_column() {
        assert!(
            !dependencies_of("align-comments").contains(&"align-colons"),
            "the direct column does not name it",
        );
        assert!(runs_behind("align-comments", "align-colons"));
    }

    #[rstest]
    #[case("bare-imports", "align-colons")]
    #[case("reflow-parentheses", "align-comments")]
    #[case("not-a-rule", "align-colons")]
    #[case("align-colons", "not-a-rule")]
    fn runs_behind_rejects_a_slug_no_column_reaches(#[case] later: &str, #[case] earlier: &str) {
        assert!(!runs_behind(later, earlier));
    }

    #[test]
    fn slug_bytes_equal_matches_only_identical_slices() {
        assert!(slug_bytes_equal(b"foo", b"foo"));
        assert!(!slug_bytes_equal(b"foo", b"food"));
        assert!(!slug_bytes_equal(b"foo", b"bar"));
    }
}
