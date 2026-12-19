//! The gate deciding whether `from __future__ import annotations` is
//! inert. It clears when every name every annotation reads is bound ahead of
//! the statement carrying that annotation, since code running during import
//! can read an annotation as soon as that statement has run. Under a target
//! version deferring annotation evaluation per PEP 749, a builtin also
//! resolves and an annotation may sit at module scope, whereas under any
//! other target no module-scope statement may declare one. A module carrying
//! no annotation at all clears with nothing to check.

use ruff_python_ast::{Expr, PythonVersion, Stmt, helpers::any_over_expr};
use ruff_text_size::{Ranged, TextSize};

use super::{
    PruneInertImports,
    inventory::ImportNode,
    reexports::{REEXPORT_CODE, Reexports},
};
use crate::{
    config::Config,
    primitives::{
        binding::{BindingAnalysis, BindingKind},
        comments::noqa_names,
        scope::sub_bodies,
        slots::{slot_holding, slot_positions},
        tiering::Annotations,
        walk::for_each_annotation,
    },
    rules::{alphabetize_siblings::seat_module_definitions, band_constants::BandConstants},
    source::Source,
};

/// The test deciding whether `from __future__ import annotations` is
/// inert under the definition sort and the target a pipeline runs, read
/// by `prune-inert-imports` to drop the directive and by
/// `band-constants` and `alphabetize-siblings` to seat a body the
/// directive stays in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DirectiveGate {
    /// How `alphabetize-siblings` groups module-level functions while
    /// sorting definitions, `None` where definitions keep their order.
    group_methods: Option<bool>,
    /// The target whose builtins a name resolves to.
    target: Option<PythonVersion>,
}

impl DirectiveGate {
    pub(super) fn from_config(config: &Config) -> Self {
        Self {
            group_methods: (config.alphabetize_siblings_enabled()
                && config.rules.alphabetize_siblings.sort_definitions)
                .then_some(config.rules.alphabetize_siblings.group_methods),
            target: config.target_version,
        }
    }

    /// The timing of the annotations of `source`'s module under
    /// `target`. A module whose future import `prune-inert-imports`
    /// would drop once the order seated at the stringified timing
    /// leaves it inert reads at the timing it takes without the import,
    /// keeping the order that holds the import.
    pub(crate) fn annotations(
        directive: Option<Self>,
        source: &Source,
        bands: Option<&BandConstants>,
        target: Option<PythonVersion>,
    ) -> Annotations {
        match Annotations::of(&source.ast().body, target) {
            Annotations::Stringified
                if directive.is_some_and(|gate| {
                    Self::drops_from(source) && gate.clears(source, bands, Annotations::Stringified)
                }) =>
            {
                Annotations::under(target)
            }
            timing => timing,
        }
    }

    /// The gate `prune-inert-imports` drops the directive behind, `None`
    /// where that rule is off or keeps every unreferenced import.
    pub(crate) fn pruning(config: &Config) -> Option<Self> {
        let rule = &config.rules.prune_inert_imports;
        (rule.enabled && rule.drop_unreferenced).then(|| Self::from_config(config))
    }

    /// True when nothing holds the directive the import `node` at `stmt`
    /// carries from the drop, meaning no `noqa` naming `F401` on the
    /// statement, no file-level pragma, `__all__` entry, or self-alias
    /// `reexports` reads, and no suppression directive over it.
    pub(super) fn releases(
        source: &Source,
        reexports: &Reexports<'_>,
        stmt: &Stmt,
        node: &ImportNode<'_>,
    ) -> bool {
        node.future_annotations().is_some_and(|index| {
            let alias = &node.names()[index];
            !noqa_names(source, stmt, REEXPORT_CODE)
                && !reexports.holds(alias, node.bound(alias))
                && !source
                    .suppression_map()
                    .suppresses(stmt, PruneInertImports::SLUG)
        })
    }

    /// True when `source` carries a directive `prune-inert-imports` drops
    /// once the gate clears, per `releases`.
    pub(crate) fn drops_from(source: &Source) -> bool {
        let reexports = Reexports::of(source);
        source.ast().body.iter().any(|stmt| {
            ImportNode::of(stmt).is_some_and(|node| Self::releases(source, &reexports, stmt, &node))
        })
    }

    /// True when removing the directive leaves every annotation in
    /// `source` evaluating without raising, each module-body statement
    /// seated where `bands` places it with annotations read at `timing`.
    /// Every name an annotation reads has to be a builtin the module
    /// never writes or be bound ahead of it, and under a target deferring
    /// evaluation an annotation may run at module scope.
    pub(crate) fn clears(
        &self,
        source: &Source,
        bands: Option<&BandConstants>,
        timing: Annotations,
    ) -> bool {
        (self.target.is_some_and(PythonVersion::defers_annotations)
            || !annotates_module_scope(&source.ast().body))
            && Resolution::of(source, self, bands, timing).holds_every_annotation()
    }
}

/// What settles whether a name is bound ahead of the annotation reading
/// it: the binding table, the gate's definition sort and target, the seat
/// `band-constants` gives each module-body statement at the timing the
/// gate reads, or the source order where that rule is off or declines the
/// body, with the module's definitions reseated in the order
/// `alphabetize-siblings` sorts them. A binding seated ahead of its reader
/// counts as bound whatever its offset, whereas a name a module-level
/// definition binds reads as unbound while that rule sorts definitions.
struct Resolution<'a> {
    analysis: &'a BindingAnalysis,
    body: &'a [Stmt],
    /// The offset every write in the module precedes.
    end: TextSize,
    gate: &'a DirectiveGate,
    seats: Vec<usize>,
    source: &'a Source,
}

impl<'a> Resolution<'a> {
    /// Builds the resolution for `source` under `gate`, seating each
    /// statement where `bands` places it with annotations read at
    /// `timing`, or as written where `bands` is `None` or declines the
    /// body, then each definition where the gate's sort seats it at
    /// `timing`.
    fn of(
        source: &'a Source,
        gate: &'a DirectiveGate,
        bands: Option<&BandConstants>,
        timing: Annotations,
    ) -> Self {
        let body = &source.ast().body;
        let mut order = bands
            .and_then(|band| band.forecast(source, body, source.module_range(), timing))
            .map_or_else(|| (0..body.len()).collect(), |bands| bands.order);
        if let Some(group_methods) = gate.group_methods {
            seat_module_definitions(source, &mut order, timing, group_methods);
        }
        Self {
            analysis: source.binding_analysis(),
            body,
            end: source.module_range().end(),
            gate,
            seats: slot_positions(&order),
            source,
        }
    }

    /// True when `name`, read at `offset` in the statement at `reader`, is a
    /// builtin of the target the module never writes or has an unconditional
    /// module-scope write seated ahead of the reader, or ahead of the read
    /// inside the reader itself. A `del`
    /// of the name or a function's `global` write of it leaves it unresolved,
    /// since the annotation evaluates against the namespace the directive's
    /// removal exposes it to, whatever either has done to it by then.
    fn binds_ahead(&self, name: &str, reader: usize, offset: TextSize) -> bool {
        if self.analysis.is_deleted(name) || self.analysis.is_written_globally(name) {
            return false;
        }
        if self.source.is_builtin(name, self.gate.target)
            && !self.analysis.is_bound_before(name, self.end)
        {
            return true;
        }
        !(self.gate.group_methods.is_some() && binds_a_definition(self.analysis, name))
            && self
                .analysis
                .first_unconditional_write(name)
                .is_some_and(|write| {
                    let seat = self.seats[slot_of(self.body, write)];
                    seat < self.seats[reader] || (seat == self.seats[reader] && write < offset)
                })
    }

    /// True when every annotation in the body loads only names bound ahead
    /// of it.
    fn holds_every_annotation(&self) -> bool {
        let mut resolved = true;
        for_each_annotation(self.body, |annotation| {
            resolved &= self.resolves(annotation);
        });
        resolved
    }

    /// True when every name `annotation` loads is bound ahead of it.
    fn resolves(&self, annotation: &Expr) -> bool {
        let reader = slot_of(self.body, annotation.start());
        !any_over_expr(annotation, &|expr: &Expr| {
            expr.as_name_expr().is_some_and(|name| {
                name.ctx.is_load()
                    && !self.binds_ahead(name.id.as_str(), reader, name.range.start())
            })
        })
    }
}

/// True when removing the `annotations` directive from `source` clears
/// `rule`'s gate, each statement seated where `band-constants` places it
/// once the directive is gone.
pub(super) fn annotations_are_inert(rule: &PruneInertImports, source: &Source) -> bool {
    rule.directive.clears(
        source,
        rule.folds.bands(),
        Annotations::under(rule.directive.target),
    )
}

/// True where a statement running at module scope declares an
/// annotation, walking each compound arm and stopping at a definition,
/// whose annotations land on its own object.
fn annotates_module_scope(body: &[Stmt]) -> bool {
    body.iter().any(|stmt| match stmt {
        Stmt::AnnAssign(_) => true,
        Stmt::ClassDef(_) | Stmt::FunctionDef(_) => false,
        _ => sub_bodies(stmt)
            .iter()
            .any(|(nested, _)| annotates_module_scope(nested)),
    })
}

/// True when a module-level `def` or `class` writes `name`.
fn binds_a_definition(analysis: &BindingAnalysis, name: &str) -> bool {
    analysis
        .module_binding_kinds(name)
        .iter()
        .any(|kind| matches!(kind, BindingKind::ClassDef | BindingKind::FunctionDef))
}

/// The slot of the `body` statement holding `offset`, which sits inside
/// one of them.
fn slot_of(body: &[Stmt], offset: TextSize) -> usize {
    slot_holding(body, offset)
        .expect("an annotation or a module-scope write sits inside a statement")
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::{config::Config, pipeline::Pipeline, rules::RuleId, testing::parse};

    const CLASS_ABOVE_ITS_READER: &str =
        "class Node:\n    pass\n\n\ndef visit(node: Node) -> Node:\n    return node\n";

    /// A function whose annotations name `Alias`, bound by an inert
    /// assignment below it that `band-constants` hoists into the
    /// leading band.
    const CONSTANT_BELOW_ITS_READER: &str =
        "def convert(value: Alias) -> Alias:\n    return value\n\n\nAlias = int\n";

    /// Two functions reading the imports written around them, which
    /// `band-constants` and `alphabetize-siblings` together seat below
    /// the import each reads, whereas the band alone leaves `g` above
    /// `Any`.
    const SORT_SEATS_READERS_BELOW_IMPORTS: &str = "def g(value: Any) -> None:\n    print(value)\nfrom optparse import Values\n\nlogger = make()\nfrom typing import Any\ndef f(options: Values) -> None:\n    pass\n";

    #[rstest]
    #[case::no_annotation_anywhere("value = 1\n", None, false, false, true)]
    #[case::builtin_annotation_resolves(
        "def f(x: int) -> int:\n    return x\n",
        None,
        false,
        false,
        true
    )]
    #[case::py313_resolves_a_builtin(
        "def scale(value: int, factor: float) -> float:\n    return value * factor\n",
        Some(PythonVersion::PY313),
        false,
        false,
        true
    )]
    #[case::builtin_the_module_writes_later_stays_unresolved(
        "def f(x: int) -> int:\n    return x\n\n\nint = str\n",
        None,
        false,
        false,
        false
    )]
    #[case::builtin_a_conditional_write_shadows_stays_unresolved(
        "if flag:\n    int = str\n\n\ndef f(x: int) -> int:\n    return x\n",
        Some(PythonVersion::PY313),
        false,
        false,
        false
    )]
    #[case::builtin_a_global_write_shadows_stays_unresolved(
        "def rebind():\n    global int\n    int = str\n\n\ndef f(x: int) -> int:\n    return x\n",
        None,
        false,
        false,
        false
    )]
    #[case::name_a_function_writes_globally_stays_unresolved(
        "def setup():\n    global Alias\n    Alias = int\n\n\ndef f(x: Alias) -> Alias:\n    return x\n",
        None,
        false,
        false,
        false
    )]
    #[case::builtin_written_ahead_resolves_as_a_module_binding(
        "int = str\n\n\ndef f(x: int) -> int:\n    return x\n",
        Some(PythonVersion::PY313),
        false,
        false,
        true
    )]
    #[case::py314_holds_a_builtin_the_module_writes_later(
        "def f(x: int) -> int:\n    return x\n\n\nint = str\n",
        Some(PythonVersion::PY314),
        false,
        false,
        false
    )]
    #[case::py314_defers_evaluation(
        "def f(x: int) -> int:\n    return x\n",
        Some(PythonVersion::PY314),
        false,
        false,
        true
    )]
    #[case::module_scope_name_resolves(CLASS_ABOVE_ITS_READER, None, false, false, true)]
    #[case::sorted_definition_reads_unresolved(CLASS_ABOVE_ITS_READER, None, true, false, false)]
    #[case::import_resolves_under_the_sort(
        "from tree import Node\n\n\ndef visit(node: Node) -> Node:\n    return node\n",
        None,
        true,
        false,
        true
    )]
    #[case::py314_sorted_definition_reads_unresolved(
        CLASS_ABOVE_ITS_READER,
        Some(PythonVersion::PY314),
        true,
        false,
        false
    )]
    #[case::py314_holds_a_name_bound_below_its_reader(
        CONSTANT_BELOW_ITS_READER,
        Some(PythonVersion::PY314),
        false,
        false,
        false
    )]
    #[case::py314_resolves_a_name_the_band_hoists(
        CONSTANT_BELOW_ITS_READER,
        Some(PythonVersion::PY314),
        false,
        true,
        true
    )]
    #[case::py314_holds_a_name_the_band_hoists_above_its_annotations_binding(
        "def convert(value: Alias) -> Alias:\n    return value\n\n\nclass Zed:\n    pass\n\n\nAlias: Zed = int\n",
        Some(PythonVersion::PY314),
        false,
        true,
        false
    )]
    #[case::py314_holds_a_class_a_decorated_reader_names_below_it(
        "import inspect\n\n\ndef deco(f):\n    inspect.signature(f)\n    return f\n\n\n@deco\ndef visit(node: Node) -> Node:\n    return node\n\n\nclass Node:\n    pass\n",
        Some(PythonVersion::PY314),
        false,
        false,
        false
    )]
    #[case::py314_resolves_a_module_scope_annotation(
        "from typing import Final\n\nLIMIT: Final = 3\n",
        Some(PythonVersion::PY314),
        false,
        false,
        true
    )]
    #[case::py314_holds_a_type_checking_import(
        "from typing import TYPE_CHECKING\n\nif TYPE_CHECKING:\n    from typing import IO\n\ntrace: IO[str] | None = None\n",
        Some(PythonVersion::PY314),
        false,
        false,
        false
    )]
    #[case::py314_holds_a_name_never_bound(
        "def f(x: Missing) -> None:\n    return None\n",
        Some(PythonVersion::PY314),
        false,
        false,
        false
    )]
    #[case::py314_holds_a_class_annotation_naming_an_unbound_name(
        "class Point:\n    x: Missing\n",
        Some(PythonVersion::PY314),
        false,
        false,
        false
    )]
    #[case::py314_holds_a_name_only_a_try_binds(
        "try:\n    from fast import Alias\nexcept ImportError:\n    Alias = int\n\n\ndef f(x: Alias) -> Alias:\n    return x\n",
        Some(PythonVersion::PY314),
        false,
        false,
        false
    )]
    #[case::py314_resolves_a_quoted_forward_reference(
        "def f(x: \"Missing\") -> None:\n    return None\n",
        Some(PythonVersion::PY314),
        false,
        false,
        true
    )]
    #[case::py314_holds_a_deleted_name(
        "def f(x: Alias) -> Alias:\n    return x\n\n\nAlias = int\ndel Alias\n",
        Some(PythonVersion::PY314),
        false,
        false,
        false
    )]
    #[case::constant_below_its_reader_unresolved(
        CONSTANT_BELOW_ITS_READER,
        None,
        false,
        false,
        false
    )]
    #[case::hoisted_constant_resolves_under_the_band(
        CONSTANT_BELOW_ITS_READER,
        None,
        false,
        true,
        true
    )]
    #[case::hoisted_import_resolves_under_the_band(
        "def convert(value: Sequence) -> Sequence:\n    return value\n\n\nfrom collections.abc import Sequence\n",
        None,
        false,
        true,
        true
    )]
    #[case::observed_site_an_eager_signature_anchors_stays_unresolved_under_the_band(
        "def f(x: Foo.Bar):\n    pass\n\n\nY = Foo.Bar\n\n\nfrom m import Foo\n",
        None,
        false,
        true,
        false
    )]
    #[case::anchored_constant_stays_unresolved_under_the_band(
        "def convert(value: Alias) -> Alias:\n    return value\n\n\nAlias = build()\n",
        None,
        false,
        true,
        false
    )]
    #[case::conditional_write_stays_unresolved_under_the_band(
        "def convert(value: Alias) -> Alias:\n    return value\n\n\nif flag:\n    Alias = int\n",
        None,
        false,
        true,
        false
    )]
    #[case::definition_below_its_reader_stays_unresolved_under_the_band(
        "def visit(node: Node) -> Node:\n    return node\n\n\nclass Node:\n    pass\n",
        None,
        false,
        true,
        false
    )]
    #[case::sorted_definition_reads_unresolved_under_the_band(
        CLASS_ABOVE_ITS_READER,
        None,
        true,
        true,
        false
    )]
    #[case::declined_band_reads_the_source_order(
        "def convert(value: Alias) -> Alias:\n    return value\n\n\nAlias = int; LIMIT = 2\n",
        None,
        false,
        true,
        false
    )]
    #[case::method_annotation_resolves_under_the_band(
        "class Converter:\n    def convert(self, value: Alias) -> Alias:\n        return value\n\n\nAlias = int\n",
        None,
        false,
        true,
        true
    )]
    #[case::one_unresolved_name_holds_under_the_band(
        "def visit(node: Node, alias: Alias) -> Node:\n    return node\n\n\nAlias = int\n\n\nclass Node:\n    pass\n",
        None,
        false,
        true,
        false
    )]
    #[case::trailing_constant_stays_unresolved_under_the_band(
        "def convert(value: Alias) -> Alias:\n    return value\n\n\nAlias = convert\n",
        None,
        false,
        true,
        false
    )]
    #[case::py315_resolves_imports_the_sort_seats_ahead_of_their_readers(
        SORT_SEATS_READERS_BELOW_IMPORTS,
        Some(PythonVersion::PY315),
        true,
        true,
        true
    )]
    #[case::py315_holds_an_import_below_its_unsorted_reader(
        SORT_SEATS_READERS_BELOW_IMPORTS,
        Some(PythonVersion::PY315),
        false,
        true,
        false
    )]
    #[case::py315_holds_an_import_the_sort_seats_below_its_reader(
        "from typing import Any\n\n\ndef g(value: Any) -> None:\n    print(value)\n\n\nfrom optparse import Values\n\n\ndef f(options: Values) -> None:\n    pass\n",
        Some(PythonVersion::PY315),
        true,
        false,
        false
    )]
    #[case::py315_holds_a_reader_a_trailing_constant_pins_above_its_import(
        "import inspect\n\n\ndef a_first() -> None:\n    pass\nC = a_first\ndef g(value: Any) -> None:\n    print(value)\nlogger = inspect.signature(globals()[\"g\"])\nfrom typing import Any\ndef f(x=C) -> None:\n    pass\n",
        Some(PythonVersion::PY315),
        true,
        true,
        false
    )]
    #[case::py315_resolves_a_reader_a_hoisted_constant_frees(
        "def g(value: Any) -> None:\n    print(value)\nBASE = 1\n\nlogger = make()\nfrom typing import Any\ndef f(x=BASE) -> None:\n    pass\n",
        Some(PythonVersion::PY315),
        true,
        true,
        true
    )]
    #[case::py313_holds_eager_readers_that_cannot_cross_their_imports(
        SORT_SEATS_READERS_BELOW_IMPORTS,
        Some(PythonVersion::PY313),
        true,
        true,
        false
    )]
    #[case::unset_target_holds_eager_readers_that_cannot_cross_their_imports(
        SORT_SEATS_READERS_BELOW_IMPORTS,
        None,
        true,
        true,
        false
    )]
    fn annotations_are_inert_reads_each_branch(
        #[case] src: &str,
        #[case] target: Option<PythonVersion>,
        #[case] sorts_definitions: bool,
        #[case] banded: bool,
        #[case] expected: bool,
    ) {
        let mut config = Config::default();
        config.rules.alphabetize_siblings.sort_definitions = sorts_definitions;
        config.rules.band_constants.enabled = banded;
        config.target_version = target;
        let rule = PruneInertImports::from_config(&config);
        assert_eq!(annotations_are_inert(&rule, &parse(src)), expected);
    }

    #[rstest]
    #[case::py315_trailing_constant_pins_f_and_keeps_directive(
        "from __future__ import annotations\nimport inspect\n\ndef a_first() -> None:\n    pass\nC = a_first\ndef g(value: Any) -> None:\n    print(value)\nlogger = inspect.signature(globals()[\"g\"])\nfrom typing import Any\ndef f(x=C) -> None:\n    pass\n",
        Some(PythonVersion::PY315),
        true
    )]
    #[case::py315_hoisted_constant_frees_f_and_drops_directive_in_one_trip(
        "from __future__ import annotations\n\n\ndef g(value: Any) -> None:\n    print(value)\nBASE = 1\n\nlogger = make()\nfrom typing import Any\ndef f(x=BASE) -> None:\n    pass\n",
        Some(PythonVersion::PY315),
        false
    )]
    #[case::py313_sorted_readers_keep_directive_in_one_trip(
        "from __future__ import annotations\n\n\ndef g(value: Any) -> None:\n    print(value)\nfrom optparse import Values\n\nlogger = make()\nfrom typing import Any\ndef f(options: Values) -> None:\n    pass\n",
        Some(PythonVersion::PY313),
        true
    )]
    #[case::unset_target_sorted_readers_keep_directive_in_one_trip(
        "from __future__ import annotations\n\n\ndef g(value: Any) -> None:\n    print(value)\nfrom optparse import Values\n\nlogger = make()\nfrom typing import Any\ndef f(options: Values) -> None:\n    pass\n",
        None,
        true
    )]
    #[case::py315_based_class_keeps_directive_in_one_trip(
        "from __future__ import annotations\n\n\nclass G(dict):\n    x: Any\n\n\nlogger = make()\nfrom typing import Any\n\n\nclass F:\n    pass\n",
        Some(PythonVersion::PY315),
        true
    )]
    #[case::py313_observer_anchored_constant_keeps_directive_in_one_trip(
        "from __future__ import annotations\n\n\ndef b(t: Y):\n    pass\n\n\ndef z(x: Foo):\n    pass\n\n\nY = Foo.bar\nfrom m import Foo\n\n\ndef a():\n    pass\n",
        Some(PythonVersion::PY313),
        true
    )]
    fn pipeline_settles_directive_and_banding_in_one_trip(
        #[case] src: &str,
        #[case] target: Option<PythonVersion>,
        #[case] keeps_directive: bool,
    ) {
        let config = Config {
            target_version: target,
            ..Config::default()
        };
        let rules = [
            RuleId::from("prune-inert-imports"),
            RuleId::from("band-constants"),
            RuleId::from("alphabetize-siblings"),
        ];
        for pipeline in [
            Pipeline::with_filters(&config, &rules, &[]).trips(1),
            Pipeline::with_defaults(&config).trips(1),
        ] {
            let (first, _, _) = pipeline.run(parse(src)).expect("first trip runs");
            assert_eq!(
                first.text().contains("from __future__ import annotations"),
                keeps_directive,
                "unexpected directive presence in:\n{}",
                first.text()
            );
            let report = pipeline.settle_report(&first);
            assert!(
                report.editing.is_empty() && report.unlanded.is_empty(),
                "expected 1-trip settle, got editing={:?} unlanded={:?} on:\n{}",
                report.editing,
                report.unlanded,
                first.text()
            );
        }
    }
}
