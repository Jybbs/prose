//! Settle-surface tests over what a completed run still leaves behind.

use super::*;

#[test]
fn run_opens_the_last_trips_diagnostics_after_every_earlier_trips() {
    let (_, diagnostics, trips) = stepping(2).run(parse("a = 1\n")).expect("the run settles");

    assert!(!trips.capped);
    assert_eq!(diagnostics.len(), 2);
    assert_eq!(trips.last_trip_at, 2);
}

#[test]
fn run_ends_uncapped_once_a_trip_with_registered_rules_settles() {
    let pipeline = Pipeline::with_defaults(&Config::default()).trips(3);
    let text = "import sys, os\nx   = 1\nlonger = 2\n";

    let (source, _, trips) = pipeline.run(parse(text)).expect("the run settles");

    assert!(!trips.capped);
    assert_ne!(source.text(), text);
    let (again, _, trips) = pipeline.run(source.clone()).expect("the rerun settles");
    assert!(!trips.capped);
    assert_eq!(again.text(), source.text());
}

#[rstest]
#[case::ordinary("a-to-x", "x-to-y", "y-to-x")]
#[case::registered("reflow-calls", "reflow-collections", "prefer-fstring")]
fn run_opens_a_last_trip_that_restores_its_text_after_the_earlier_trips(
    #[case] first: &'static str,
    #[case] second: &'static str,
    #[case] third: &'static str,
) {
    let pipeline = Pipeline::from_rules(vec![
        Box::new(prefix_rule(first, "a", "x")),
        Box::new(prefix_rule(second, "x", "y")),
        Box::new(prefix_rule(third, "y", "x")),
    ]);

    let (source, diagnostics, trips) = pipeline.run(parse("a = 1\n")).expect("the run settles");

    assert_eq!(source.text(), "x = 1\n");
    assert!(!trips.capped);
    assert_eq!(diagnostics.len(), 5);
    assert_eq!(trips.last_trip_at, 3);
}

#[test]
fn settle_report_holds_the_first_editing_rule_as_its_witness() {
    let pipeline = Pipeline::from_rules(vec![
        Box::new(never_settles("first")),
        Box::new(never_settles("second")),
    ]);
    let source = parse("x = 1\n");

    let report = pipeline.settle_report(&source);

    assert_eq!(
        report.editing,
        vec![RuleId::from("first"), RuleId::from("second")]
    );
    assert_matches!(report.witness, Some((id, _)) if id == RuleId::from("first"));
}

#[test]
fn settle_report_names_a_rule_whose_fix_never_lands() {
    let overlapping = self_overlapping();
    let overlapping_id = overlapping.id();
    let pipeline = Pipeline::from_rules(vec![
        Box::new(overlapping),
        sentinel("rewrite-x-to-x", vec![replacement("x", 0, 1)]),
    ]);
    let source = parse("x = 1\n");

    let report = pipeline.settle_report(&source);

    assert!(report.editing.is_empty());
    assert_eq!(
        report.unlanded,
        vec![overlapping_id, RuleId::from("rewrite-x-to-x")]
    );
    assert!(report.witness.is_none());
}

#[test]
fn settle_report_names_the_editing_rule_and_the_text_it_weaves() {
    let pipeline = Pipeline::from_rules(vec![Box::new(never_settles("widener"))]);
    let source = parse("x = 1\n");

    let report = pipeline.settle_report(&source);

    assert_eq!(report.editing, vec![RuleId::from("widener")]);
    assert!(report.unlanded.is_empty());
    assert_matches!(
        report.witness,
        Some((id, text)) if id == RuleId::from("widener") && text == "yy = 1\n"
    );
}

#[test]
fn unsettled_among_answers_empty_where_no_rule_fired() {
    let pipeline = Pipeline::from_rules(vec![Box::new(never_settles("widener"))]);
    let source = parse("x = 1\n");

    let trips = Trips {
        capped: true,
        fired: BTreeSet::new(),
        ..Trips::default()
    };

    assert!(pipeline.unsettled_among(&source, &trips).is_empty());
}

#[test]
fn unsettled_among_answers_empty_where_the_last_trip_edited_nothing() {
    let pipeline = Pipeline::from_rules(vec![Box::new(never_settles("widener"))]);
    let source = parse("x = 1\n");
    let trips = Trips {
        capped: false,
        fired: BTreeSet::from([RuleId::from("widener")]),
        ..Trips::default()
    };

    assert!(pipeline.unsettled_among(&source, &trips).is_empty());
}

#[test]
fn unsettled_among_reapplies_only_the_rules_that_fired() {
    let pipeline = Pipeline::from_rules(vec![
        Box::new(never_settles("widener")),
        Box::new(never_settles("other-widener")),
    ]);
    let source = parse("x = 1\n");
    let trips = Trips {
        capped: true,
        fired: BTreeSet::from([RuleId::from("other-widener")]),
        ..Trips::default()
    };

    assert_eq!(
        pipeline.unsettled_among(&source, &trips),
        vec![RuleId::from("other-widener")],
    );
}

#[test]
fn unsettled_answers_empty_under_a_file_level_suppression() {
    let pipeline = Pipeline::from_rules(vec![Box::new(never_settles("widener"))]);
    let source = parse("# prose: off\nx = 1\n");

    assert!(pipeline.unsettled(&source).is_empty());
}

#[test]
fn unsettled_names_a_rule_still_editing_a_notebook() {
    let pipeline = Pipeline::from_rules(vec![Box::new(never_settles("widener"))]);
    let source = notebook(&["x = 1\n", "y = 2\n"]);

    assert_eq!(pipeline.unsettled(&source), vec![RuleId::from("widener")]);
}

#[test]
fn unsettled_names_only_the_rules_whose_edits_would_rewrite() {
    let pipeline = Pipeline::from_rules(vec![
        Box::new(never_settles("widener")),
        Box::new(GroupSentinelRule {
            groups: Vec::new(),
            id: RuleId::from("emits-nothing"),
        }),
        Box::new(self_overlapping()),
    ]);
    let source = parse("x = 1\n");

    assert_eq!(
        pipeline.unsettled(&source),
        vec![RuleId::from("widener")],
        "an empty group and an unspliceable one both leave the source settled",
    );
}

#[test]
fn unsettled_reads_the_subset_the_pipeline_carries() {
    let source = parse("x = 1\n");
    let carried = Pipeline::from_rules(vec![Box::new(never_settles("widener"))]);
    let bare = Pipeline::empty();

    assert_eq!(carried.unsettled(&source), vec![RuleId::from("widener")]);
    assert!(bare.unsettled(&source).is_empty());
}

#[test]
fn unsettled_skips_a_rule_whose_edits_fall_in_a_suppressed_block() {
    let pipeline = Pipeline::from_rules(vec![Box::new(never_settles("widener"))]);
    let source = parse("# prose: off\nx = 1\n# prose: on\n");

    assert!(pipeline.unsettled(&source).is_empty());
}

#[test]
fn unsettled_skips_a_rule_whose_edits_splice_back_to_the_same_text() {
    let pipeline = Pipeline::from_rules(vec![sentinel(
        "rewrite-x-to-x",
        vec![replacement("x", 0, 1)],
    )]);
    let source = parse("x = 1\n");

    assert!(pipeline.unsettled(&source).is_empty());
}

#[test]
fn settle_report_keeps_registration_order_across_many_rules() {
    let slugs = ["a", "b", "c", "d", "e", "f", "g", "h"];
    let pipeline = Pipeline::from_rules(
        slugs
            .iter()
            .map(|slug| Box::new(never_settles(slug)) as Box<dyn Rule>)
            .collect(),
    );
    let source = parse("x = 1\n");

    let report = pipeline.settle_report(&source);

    assert_eq!(report.editing, slugs.map(RuleId::from));
    assert_matches!(report.witness, Some((id, _)) if id == RuleId::from("a"));
}
