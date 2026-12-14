//! As-written-surface tests over the replay pass, which folds from the
//! first seat a diagnose pass found editing.

use super::*;

#[test]
fn run_as_written_leaves_the_unedited_prefix_to_the_diagnose_pass() {
    // The first rule reads the buffer and edits nothing, so the
    // diagnose pass already covers it and the fold opens at the
    // second. Its capture log holds the one read.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let pipeline = one_trip(vec![
        capturing(&seen, "reads-only", Vec::new()),
        sentinel("rewrite-x-to-y", vec![replacement("y", 0, 1)]),
    ]);

    let (formatted, _, _) = pipeline
        .run_as_written(parse("x = 1\n"))
        .expect("the run succeeds");

    assert_eq!(formatted.text(), "y = 1\n");
    assert_eq!(captured(&seen), ["x = 1\n"]);
}

#[test]
fn run_as_written_reads_the_first_batch_from_the_diagnose_pass() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let pipeline = one_trip(vec![
        capturing(&seen, "rewrite-x-to-y", vec![replacement("y", 0, 1)]),
        capturing(&seen, "rewrite-1-to-2", vec![replacement("2", 4, 5)]),
    ])
    .sharing(Sharing::Always);

    let (formatted, diagnostics, _) = pipeline
        .run_as_written(parse("x = 1\n"))
        .expect("the run succeeds");

    assert_eq!(formatted.text(), "y = 2\n");
    assert_eq!(diagnostics.len(), 2);
    assert_eq!(captured(&seen), ["x = 1\n", "x = 1\n"]);
}

/// Test-only rule the diagnose pass leaves unread once a rule ahead of
/// it holds a fix group, capturing each buffer it reads.
#[derive(Debug)]
struct SettlingRule {
    edits: Vec<Edit>,
    id: RuleId,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Rule for SettlingRule {
    fn apply(&self, source: &Source) -> Vec<Vec<Edit>> {
        self.seen
            .lock()
            .expect("seen mutex")
            .push(source.text().to_owned());
        singleton_groups(self.edits.clone())
    }

    fn id(&self) -> RuleId {
        self.id
    }

    fn message(&self) -> &'static str {
        "test rule"
    }

    fn preserves_bindings(&self) -> bool {
        false
    }

    fn reports_as_written(&self) -> bool {
        false
    }
}

#[test]
fn run_as_written_reads_a_rule_the_diagnose_pass_skipped_from_the_buffer() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let pipeline = one_trip(vec![
        capturing(&seen, "rewrite-x-to-y", vec![replacement("y", 0, 1)]),
        Box::new(SettlingRule {
            edits: vec![replacement("2", 4, 5)],
            id: RuleId::from("rewrite-1-to-2"),
            seen: Arc::clone(&seen),
        }),
    ])
    .sharing(Sharing::Always);

    let (formatted, diagnostics, _) = pipeline
        .run_as_written(parse("x = 1\n"))
        .expect("the run succeeds");

    assert_eq!(formatted.text(), "y = 2\n");
    assert_eq!(diagnostics.len(), 1);
    assert_eq!(captured(&seen), ["x = 1\n", "x = 1\n"]);
}

#[test]
fn run_as_written_reads_a_rule_behind_a_closed_batch_against_the_rewrite() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let pipeline = one_trip(vec![
        sentinel("rewrite-x-to-y", vec![replacement("y", 0, 1)]),
        capturing(&seen, "rewrite-1-to-2", vec![replacement("2", 4, 5)]),
    ])
    .sharing(Sharing::Never);

    let (formatted, _, _) = pipeline
        .run_as_written(parse("x = 1\n"))
        .expect("the run succeeds");

    assert_eq!(formatted.text(), "y = 2\n");
    assert_eq!(captured(&seen), ["x = 1\n", "y = 1\n"]);
}

#[test]
fn run_as_written_names_the_rules_the_fold_fired_rather_than_the_as_written_ones() {
    let rules = || -> Vec<Box<dyn Rule>> {
        vec![
            Box::new(prefix_rule("settles-once", "x", "q")),
            Box::new(prefix_rule("widens-downstream", "q", "qq")),
        ]
    };
    let both = BTreeSet::from([
        RuleId::from("settles-once"),
        RuleId::from("widens-downstream"),
    ]);

    let (formatted, diagnostics, trips) = Pipeline::from_rules(rules())
        .run_as_written(parse("x = 1\n"))
        .expect("the run succeeds");
    let (_, _, run_trips) = Pipeline::from_rules(rules())
        .run(parse("x = 1\n"))
        .expect("the run succeeds");

    assert_eq!(formatted.text(), "qqqqqqqqq = 1\n");
    assert_eq!(
        fired_rules(&diagnostics),
        BTreeSet::from([RuleId::from("settles-once")]),
        "the as-written diagnostics name only the rule that edits the buffer as written",
    );
    assert_eq!(trips.fired, both);
    assert_eq!(run_trips.fired, both);
}

#[test]
fn run_as_written_passes_an_overlapping_group_as_a_no_op() {
    let pipeline = Pipeline::from_rules(vec![Box::new(self_overlapping())]);
    let source = parse("x = 1\n");

    assert!(pipeline.run_as_written(source).is_ok());
}

#[test]
fn run_as_written_passes_when_no_rule_edits() {
    let pipeline = Pipeline::from_rules(vec![Box::new(GroupSentinelRule {
        groups: vec![Vec::new()],
        id: RuleId::from("emits-empty-group"),
    })]);
    let source = parse("x = 1\n");

    assert!(pipeline.run_as_written(source).is_ok());
}

#[test]
fn run_as_written_resolves_a_lint_range_against_the_original_buffer() {
    // `widen-x` moves the `1` one byte right, so the lint range the
    // rewritten buffer carries is 5..6 and the as-written one 4..5.
    let pipeline = one_trip(vec![
        sentinel("widen-x", vec![replacement("yy", 0, 1)]),
        Box::new(NeedleLintRule {
            id: RuleId::from("flag-one"),
            needle: "1",
        }),
    ]);

    let (formatted, diagnostics, _) = pipeline
        .run_as_written(parse("x = 1\n"))
        .expect("the run succeeds");

    assert_eq!(formatted.text(), "yy = 1\n");
    let lint = diagnostics
        .iter()
        .find(|d| d.severity.is_lint())
        .expect("lint finding");
    assert_eq!(lint.range, range(4, 5));
}

#[test]
fn run_as_written_returns_the_diagnostics_it_replayed() {
    let pipeline = one_trip(vec![sentinel(
        "rewrite-x-to-y",
        vec![replacement("y", 0, 1)],
    )]);

    let (_, diagnostics, _) = pipeline
        .run_as_written(parse("x = 1\n"))
        .expect("the run succeeds");

    assert_eq!(diagnostics.len(), 1);
    assert_eq!(diagnostics[0].rule.as_str(), "rewrite-x-to-y");
}

#[test]
fn run_as_written_short_circuits_when_file_is_suppressed() {
    let pipeline = Pipeline::from_rules(vec![sentinel(
        "rewrite-x-to-y",
        vec![replacement("y", 11, 12)],
    )]);
    let source = parse("# prose: off\nx = 1\n");

    let (formatted, diagnostics, trips) =
        pipeline.run_as_written(source).expect("the run succeeds");

    assert_eq!(formatted.text(), "# prose: off\nx = 1\n");
    assert!(diagnostics.is_empty());
    assert!(trips.fired.is_empty());
}

#[test]
fn run_as_written_skips_the_replay_where_no_rule_edits() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let pipeline = Pipeline::from_rules(vec![capturing(&seen, "reads-only", Vec::new())]);

    pipeline
        .run_as_written(parse("x = 1\n"))
        .expect("the run succeeds");

    assert_eq!(captured(&seen), ["x = 1\n"]);
}

#[test]
fn run_as_written_surfaces_uncompilable_rule_output() {
    let pipeline = Pipeline::from_rules(vec![Box::new(breaks_compile())]);
    let source = parse(FUTURE_LEAD);

    assert_matches!(
        pipeline.run_as_written(source),
        Err(PipelineError::Compile { rule, .. }) if rule.as_str() == "breaks-compile"
    );
}

#[test]
fn run_as_written_surfaces_unparseable_rule_output() {
    let pipeline = Pipeline::from_rules(vec![Box::new(breaks_parse())]);
    let source = parse("x = 1\n");

    assert_matches!(
        pipeline.run_as_written(source),
        Err(PipelineError::Reparse { rule, .. }) if rule.as_str() == "breaks-parse"
    );
}
