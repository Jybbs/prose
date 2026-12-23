//! Run-surface tests over the fold, its reparse, and its compile gate.

use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

#[test]
fn compile_failure_surfaces_rule_id() {
    let pipeline = Pipeline::from_rules(vec![Box::new(breaks_compile())]);
    let source = parse(FUTURE_LEAD);

    let err = pipeline.run(source).expect_err("compile check should fail");

    assert_matches!(err, PipelineError::Compile { rule, .. } if rule.as_str() == "breaks-compile");
}

#[test]
fn empty_pipeline_returns_identical_source() {
    let pipeline = Pipeline::from_rules(Vec::new());
    let source = parse("x = 1\n");

    let (result, diagnostics, _) = pipeline.run(source).expect("identity run succeeds");

    assert_eq!(result.text(), "x = 1\n");
    assert!(diagnostics.is_empty());
}

#[test]
fn reparse_failure_surfaces_rule_id() {
    let pipeline = Pipeline::from_rules(vec![Box::new(breaks_parse())]);
    let source = parse("x = 1\n");

    assert_matches!(
        pipeline.run(source),
        Err(PipelineError::Reparse { rule, .. }) if rule.as_str() == "breaks-parse"
    );
}

#[test]
fn rules_run_in_registration_order() {
    let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let pipeline = Pipeline::from_rules(vec![
        Box::new(SentinelRule {
            id: RuleId::from("first"),
            log: log.clone(),
        }),
        Box::new(SentinelRule {
            id: RuleId::from("second"),
            log: log.clone(),
        }),
        Box::new(SentinelRule {
            id: RuleId::from("third"),
            log: log.clone(),
        }),
    ]);
    let source = parse("x = 1\n");

    pipeline.run(source).expect("all rules succeed");

    assert_eq!(
        *log.lock().expect("log mutex"),
        ["first", "second", "third"]
    );
}

#[test]
fn run_accepts_a_module_whose_later_batch_repairs_an_earlier_compile_error() {
    let pipeline = Pipeline::from_rules(vec![Box::new(breaks_compile()), repairs_compile()]);

    let (result, _, _) = pipeline
        .run(parse(FUTURE_LEAD))
        .expect("the text the last batch leaves compiles");

    assert_eq!(result.text(), FUTURE_LEAD);
}

#[test]
fn run_applies_a_reordering_rule_on_a_notebook() {
    // A sibling reorder runs cell-aware on a notebook, so its
    // rewrite lands inside the cell that holds the members.
    let pipeline = one_trip(vec![sentinel(
        "rewrite-x-to-y",
        vec![replacement("y", 0, 1)],
    )]);
    let source = notebook(&["x = 1"]);

    let (result, diagnostics, _) = pipeline.run(source).expect("notebook run succeeds");

    assert_eq!(result.text(), "y = 1\n");
    assert_eq!(diagnostics.len(), 1);
}

#[test]
fn run_declines_an_overlapping_group_as_a_no_op() {
    let pipeline = Pipeline::from_rules(vec![Box::new(self_overlapping())]);
    let source = parse("x = 1\n");

    let (result, diagnostics, _) = pipeline
        .run(source)
        .expect("overlap degrades, run continues");

    assert_eq!(result.text(), "x = 1\n");
    assert!(diagnostics.is_empty());
}

#[test]
fn run_drops_a_whole_group_holding_one_suppressed_edit() {
    // Source: "# fmt: off\nx = 1\n# fmt: on\nz = 9\n"
    //         |0--------|11----|17--------|27----|33
    // The group bundles an edit at 11..16 (inside the suppressed
    // [0..17) span) with one at 27..32. The group drops as a unit,
    // so the unsuppressed edit never applies alone.
    let pipeline = Pipeline::from_rules(vec![sentinel(
        "rewrite-x-and-z",
        vec![replacement("y", 11, 16), replacement("Z", 27, 32)],
    )]);
    let source = parse("# fmt: off\nx = 1\n# fmt: on\nz = 9\n");

    let (result, diagnostics, trips) = pipeline.run(source).expect("filtered run succeeds");

    assert_eq!(result.text(), "# fmt: off\nx = 1\n# fmt: on\nz = 9\n");
    assert!(diagnostics.is_empty());
    assert!(trips.fired.is_empty());
}

#[test]
fn run_drops_edits_whose_range_overlaps_a_suppressed_span() {
    // Source: "# fmt: off\nx = 1\n# fmt: on\nz = 9\n"
    //         |0--------|11----|17--------|27----|33
    // Edit at 11..16 (`x = 1`) sits inside the suppressed
    // [0..17) span and must be dropped, leaving the unsuppressed
    // edit at 27..32 (`z = 9`) in its own group to apply.
    let pipeline = one_trip(vec![Box::new(GroupSentinelRule {
        groups: singleton_groups(vec![replacement("y", 11, 16), replacement("Z", 27, 32)]),
        id: RuleId::from("rewrite-x-and-z"),
    })]);
    let source = parse("# fmt: off\nx = 1\n# fmt: on\nz = 9\n");

    let (result, diagnostics, _) = pipeline.run(source).expect("filtered run succeeds");

    assert_eq!(result.text(), "# fmt: off\nx = 1\n# fmt: on\nZ\n");
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].rule.as_str(), "rewrite-x-and-z");
}

#[test]
fn run_emits_lint_diagnostic_without_fix_per_lint_range() {
    let pipeline = Pipeline::from_rules(vec![Box::new(LintSentinelRule {
        id: RuleId::from("flag-stuff"),
        ranges: vec![range(0, 5), range(6, 11)],
    })]);
    let source = parse("x = 1\ny = 2\n");

    let (result, diagnostics, trips) = pipeline.run(source).expect("lint-only run succeeds");

    assert_eq!(result.text(), "x = 1\ny = 2\n");
    assert_eq!(diagnostics.len(), 2);
    assert!(trips.fired.is_empty());
    for diagnostic in &diagnostics {
        assert_eq!(diagnostic.severity, Severity::Lint);
        assert!(diagnostic.fix.is_none());
        assert_eq!(diagnostic.rule.as_str(), "flag-stuff");
        assert_eq!(diagnostic.message, "lint test rule");
    }
}

#[test]
fn run_emits_one_diagnostic_per_group_carrying_every_edit() {
    let pipeline = one_trip(vec![sentinel(
        "rewrite-x-and-1",
        vec![replacement("Y", 0, 1), replacement("Z", 4, 5)],
    )]);
    let source = parse("x = 1\n");

    let (result, diagnostics, _) = pipeline.run(source).expect("grouped rewrite succeeds");

    assert_eq!(result.text(), "Y = Z\n");
    assert_eq!(diagnostics.len(), 1);
    let fix = diagnostics[0]
        .fix
        .as_ref()
        .expect("format diagnostic carries a fix");
    assert_eq!(fix.edits().len(), 2);
    assert_eq!(diagnostics[0].range, range(0, 5));
}

#[test]
fn run_emits_one_diagnostic_per_surviving_edit() {
    let pipeline = one_trip(vec![sentinel(
        "rewrite-x-to-y",
        vec![replacement("y", 0, 1)],
    )]);
    let source = parse("x = 1\n");

    let (result, diagnostics, _) = pipeline.run(source).expect("rewrite succeeds");

    assert_eq!(result.text(), "y = 1\n");
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].rule.as_str(), "rewrite-x-to-y");
    assert_eq!(diagnostics[0].severity, Severity::Format);
    assert!(diagnostics[0].fix.is_some());
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "emitted a duplicate edit")]
fn run_flags_a_byte_identical_duplicate_edit() {
    let edit = replacement("y", 0, 1);
    let rule = GroupSentinelRule {
        groups: vec![vec![edit.clone()], vec![edit]],
        id: RuleId::from("duplicating"),
    };
    let pipeline = Pipeline::from_rules(vec![Box::new(rule)]);
    let _ = pipeline.run(parse("x = 1\n"));
}

#[test]
fn run_keeps_the_check_after_every_batch_in_a_notebook() {
    let pipeline = Pipeline::from_rules(vec![Box::new(breaks_compile()), repairs_compile()]);

    assert_matches!(
        pipeline.run(notebook(&[FUTURE_LEAD])),
        Err(PipelineError::Compile { rule, .. }) if rule.as_str() == "breaks-compile"
    );
}

#[test]
fn run_keeps_one_diagnostic_where_the_per_batch_rerun_replaces_the_first_fold() {
    let pipeline = Pipeline::from_rules(vec![Box::new(BreaksOnce(AtomicBool::new(false)))]);
    let source = parse(FUTURE_LEAD);

    let (result, diagnostics, _) = pipeline.run(source).expect("the rerun's edit compiles");

    assert_eq!(
        result.text(),
        "from __future__ import annotations\nimport sys\n"
    );
    assert_eq!(diagnostics.len(), 1);
}

#[test]
fn run_names_the_breaking_rule_where_a_later_batch_leaves_the_error_standing() {
    let pipeline = Pipeline::from_rules(vec![
        Box::new(breaks_compile()),
        sentinel(
            "appends-line",
            vec![Edit::insertion(
                "\nx = 1".to_owned(),
                FUTURE_LEAD.trim_end().text_len(),
            )],
        ),
    ]);

    assert_matches!(
        pipeline.run(parse(FUTURE_LEAD)),
        Err(PipelineError::Compile { rule, .. }) if rule.as_str() == "breaks-compile"
    );
}

#[test]
fn run_names_the_compile_error_ahead_of_a_later_parse_failure() {
    let pipeline = Pipeline::from_rules(vec![
        Box::new(breaks_compile()),
        Box::new(GroupSentinelRule {
            groups: vec![vec![replacement("def foo(", 0, 5)]],
            id: RuleId::from("breaks-parse"),
        }),
    ]);

    assert_matches!(
        pipeline.run(parse(FUTURE_LEAD)),
        Err(PipelineError::Compile { rule, .. }) if rule.as_str() == "breaks-compile"
    );
}

#[test]
fn run_rejects_output_that_breaks_a_nested_scope() {
    let pipeline = Pipeline::from_rules(vec![sentinel(
        "breaks-a-loop",
        vec![replacement("break", 13, 17)],
    )]);
    let source = parse("def f():\n    pass\n");

    assert_matches!(
        pipeline.run(source),
        Err(PipelineError::Compile { rule, .. }) if rule.as_str() == "breaks-a-loop"
    );
}

#[test]
fn run_resolves_a_lint_range_against_the_settled_source() {
    // The lint rule registers ahead of the rewriting rule, which
    // inserts a line above the ignored statement. Collecting lints
    // after the rewrites settle keeps the lint's range on the row
    // carrying the directive, so the ignore still matches.
    let pipeline = one_trip(vec![
        Box::new(NeedleLintRule {
            id: RuleId::from("inlinable-bindings"),
            needle: "y = 2",
        }),
        sentinel(
            "prepend-a",
            vec![Edit::insertion("a = 0\n".to_owned(), TextSize::new(0))],
        ),
    ]);
    let source = parse("x = 1\ny = 2  # prose: ignore[inlinable-bindings]\n");

    let (result, diagnostics, _) = pipeline.run(source).expect("prepend run succeeds");

    assert_eq!(
        result.text(),
        "a = 0\nx = 1\ny = 2  # prose: ignore[inlinable-bindings]\n",
    );
    assert!(diagnostics.iter().all(|d| !d.severity.is_lint()));
}

#[test]
fn run_short_circuits_when_file_is_suppressed() {
    let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let pipeline = Pipeline::from_rules(vec![Box::new(SentinelRule {
        id: RuleId::from("never-called"),
        log: log.clone(),
    })]);
    let source = parse("# prose: off\nx = 1\n");

    let (result, diagnostics, trips) = pipeline.run(source).expect("short-circuit run");

    assert_eq!(result.text(), "# prose: off\nx = 1\n");
    assert!(diagnostics.is_empty());
    assert!(trips.fired.is_empty());
    assert!(log.lock().expect("log mutex").is_empty());
}

#[test]
fn run_skips_empty_group_without_emitting_a_diagnostic() {
    let pipeline = Pipeline::from_rules(vec![Box::new(GroupSentinelRule {
        groups: vec![Vec::new()],
        id: RuleId::from("emits-empty-group"),
    })]);
    let source = parse("x = 1\n");

    let (result, diagnostics, _) = pipeline.run(source).expect("empty-group run succeeds");

    assert_eq!(result.text(), "x = 1\n");
    assert!(diagnostics.is_empty());
}

#[test]
fn run_skips_reparse_when_every_edit_is_suppressed() {
    let pipeline = Pipeline::from_rules(vec![sentinel(
        "rewrite-x-to-y",
        vec![replacement("y", 11, 16)],
    )]);
    let source = parse("# fmt: off\nx = 1\n# fmt: on\n");

    let (result, diagnostics, _) = pipeline.run(source).expect("filtered run succeeds");

    assert_eq!(result.text(), "# fmt: off\nx = 1\n# fmt: on\n");
    assert!(diagnostics.is_empty());
}

#[test]
fn run_skips_the_compile_gate_when_the_input_does_not_compile() {
    // The demoted `__future__` import arrives in the source, so the
    // rewrite of `os` to `sys` leaves the module exactly as
    // uncompilable as it was found and the run carries it through.
    let pipeline = one_trip(vec![sentinel(
        "rewrite-os-to-sys",
        vec![replacement("sys", 7, 9)],
    )]);
    let source = parse("import os\nfrom __future__ import annotations\n");

    let (result, _, _) = pipeline
        .run(source)
        .expect("disarmed gate lets the run pass");

    assert_eq!(
        result.text(),
        "import sys\nfrom __future__ import annotations\n"
    );
}

/// Returns a rule that rewrites the leading `import os` and `__future__`
/// lines back to [`FUTURE_LEAD`]'s order, the repair of [`breaks_compile`].
fn repairs_compile() -> Box<dyn Rule> {
    sentinel(
        "repairs-compile",
        vec![Edit::range_replacement(
            "from __future__ import annotations\nimport os".to_owned(),
            TextRange::up_to(FUTURE_LEAD.trim_end().text_len()),
        )],
    )
}

/// A rule whose first fold breaks the compile and whose rerun emits an
/// edit that compiles.
#[derive(Debug)]
struct BreaksOnce(AtomicBool);

impl Rule for BreaksOnce {
    fn apply(&self, source: &Source) -> Vec<Vec<Edit>> {
        let trimmed = source.text().trim_end();
        let text = if self.0.swap(true, Ordering::SeqCst) {
            "from __future__ import annotations\nimport sys"
        } else {
            "import os\nfrom __future__ import annotations"
        };
        if trimmed == text {
            return Vec::new();
        }
        let range = TextRange::up_to(trimmed.text_len());
        vec![vec![Edit::range_replacement(text.to_owned(), range)]]
    }

    fn id(&self) -> RuleId {
        RuleId::from("breaks-once")
    }

    fn message(&self) -> &'static str {
        "breaks-once test rule"
    }

    fn preserves_bindings(&self) -> bool {
        false
    }
}
