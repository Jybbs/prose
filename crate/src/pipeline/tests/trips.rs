//! Trip-surface tests over a run repeating its rules until none edits.

use super::*;

#[test]
fn a_first_trip_editing_nothing_ends_the_run() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let pipeline = Pipeline::from_rules(vec![capturing(&seen, "reads-only", Vec::new())]);

    let (_, _, trips) = pipeline.run(parse("x = 1\n")).expect("the run succeeds");

    assert_eq!(captured(&seen), ["x = 1\n"]);
    assert!(!trips.capped);
    assert!(trips.fired.is_empty());
}

#[test]
fn a_later_trip_opens_at_the_first_rule_past_an_as_written_run() {
    // The diagnose pass finds the second rule editing first, and the
    // first rule edits only what that rule wrote.
    let pipeline = stepping(2);

    let (formatted, diagnostics, trips) = pipeline
        .run_as_written(parse("a = 1\n"))
        .expect("the run succeeds");

    assert_eq!(formatted.text(), "c = 1\n");
    assert_eq!(
        fired_rules(&diagnostics),
        BTreeSet::from([RuleId::from("a-to-b")])
    );
    assert_eq!(
        trips.fired,
        BTreeSet::from(["a-to-b", "b-to-c"].map(RuleId::from))
    );
}

#[test]
fn a_notebook_holds_its_cells_across_trips() {
    let (formatted, _, _) = stepping(3)
        .run(notebook(&["a = 1\n", "y = 2\n"]))
        .expect("the run succeeds");

    assert_eq!(formatted.cell_texts(), ["d = 1\n", "y = 2\n"]);
}

#[test]
fn a_rejected_later_trip_names_its_rule() {
    // The second trip's rewrite demotes the `__future__` import the first
    // trip wrote.
    let pipeline = Pipeline::from_rules(vec![
        Box::new(GuardedRule {
            edit: replacement(
                "import os\nfrom __future__ import annotations\n",
                0,
                FUTURE_LEAD.text_len().into(),
            ),
            guard: "from",
            id: RuleId::from("demotes-the-import"),
        }),
        Box::new(GuardedRule {
            edit: Edit::range_deletion(range(0, 1)),
            guard: "\n",
            id: RuleId::from("strips-the-lead"),
        }),
    ]);

    assert_matches!(
        pipeline.run(parse(&format!("\n{FUTURE_LEAD}"))),
        Err(PipelineError::Compile { rule, .. }) if rule.as_str() == "demotes-the-import"
    );
}

#[test]
fn a_run_collects_every_trips_diagnostics() {
    let (_, diagnostics, _) = stepping(3).run(parse("a = 1\n")).expect("the run succeeds");

    assert_eq!(
        diagnostics.iter().map(|d| d.rule.as_str()).collect_vec(),
        ["a-to-b", "b-to-c", "c-to-d"],
    );
}

#[rstest]
#[case::one_trip_under_the_cap(7, "h = 1\n", false)]
#[case::the_last_trip_allowed(8, "i = 1\n", true)]
#[case::one_trip_past_the_cap(9, "i = 1\n", true)]
fn a_run_takes_eight_editing_trips_at_most(
    #[case] steps: usize,
    #[case] expected: &str,
    #[case] capped: bool,
) {
    let pipeline = stepping(steps);

    let (formatted, _, trips) = pipeline.run(parse("a = 1\n")).expect("the run succeeds");
    let (as_written, _, as_written_trips) = pipeline
        .run_as_written(parse("a = 1\n"))
        .expect("the run succeeds");
    let bare = pipeline.format(parse("a = 1\n")).expect("the run succeeds");

    assert_eq!(formatted.text(), expected);
    assert_eq!(as_written.text(), expected);
    assert_eq!(bare.text(), expected);
    assert_eq!(trips.capped, capped);
    assert_eq!(as_written_trips.capped, capped);
    assert_eq!(pipeline.unsettled(&formatted).is_empty(), steps < 9);
}

#[rstest]
#[case::ordinary("x-to-y", "y-to-x")]
#[case::registered("reflow-calls", "reflow-collections")]
fn a_trip_whose_edits_cancel_ends_the_run(
    #[case] first: &'static str,
    #[case] second: &'static str,
) {
    let pipeline = Pipeline::from_rules(vec![
        Box::new(prefix_rule(first, "x", "y")),
        Box::new(prefix_rule(second, "y", "x")),
    ]);

    let (formatted, diagnostics, trips) = pipeline.run(parse("x = 1\n")).expect("the run succeeds");

    assert_eq!(formatted.text(), "x = 1\n");
    assert_eq!(diagnostics.len(), 2);
    assert_eq!(trips.last_trip_at, 0);
    assert!(!trips.capped);
}

#[test]
fn restoring_an_earlier_pass_input_still_takes_the_confirming_trip() {
    let pipeline = Pipeline::from_rules(vec![
        sentinel("strip-none-return", Vec::new()),
        Box::new(prefix_rule("reflow-calls", "a", "b")),
        Box::new(prefix_rule("reflow-collections", "c", "a")),
        Box::new(prefix_rule("prefer-fstring", "b", "c")),
    ])
    .trips(3);

    let (formatted, diagnostics, trips) = pipeline.run(parse("a = 1\n")).expect("the run succeeds");
    let (as_written, _, as_written_trips) = pipeline
        .run_as_written(parse("a = 1\n"))
        .expect("the run succeeds");
    let bare = pipeline.format(parse("a = 1\n")).expect("the run succeeds");

    assert_eq!(formatted.text(), "c = 1\n");
    assert_eq!(as_written.text(), formatted.text());
    assert_eq!(bare.text(), formatted.text());
    assert_eq!(diagnostics.len(), 5);
    assert_eq!(trips.last_trip_at, 3);
    assert!(trips.capped);
    assert!(as_written_trips.capped);
}

#[test]
fn reruns_spend_the_runs_budget_and_leave_a_full_confirming_trip() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let pipeline = Pipeline::from_rules(vec![
        Box::new(never_settles("prefer-fstring")),
        capturing(&seen, "bare-imports", Vec::new()),
    ])
    .trips(3);

    let (formatted, diagnostics, trips) = pipeline.run(parse("x = 1\n")).expect("the run succeeds");

    assert_eq!(formatted.text(), "yyyy = 1\n");
    assert_eq!(diagnostics.len(), 3);
    assert_eq!(trips.last_trip_at, 2);
    assert!(trips.capped);
    assert_eq!(captured(&seen), ["yy = 1\n", "yyyy = 1\n"]);
}

#[test]
fn the_confirming_trip_can_still_settle_the_run_at_the_limit() {
    let pipeline =
        Pipeline::from_rules(vec![Box::new(prefix_rule("align-comments", "x", "y"))]).trips(2);

    let (formatted, _, trips) = pipeline.run(parse("x = 1\n")).expect("the run succeeds");

    assert_eq!(formatted.text(), "y = 1\n");
    assert_eq!(trips.last_trip_at, 1);
    assert!(!trips.capped);
}

#[test]
fn trips_sets_how_many_a_run_takes() {
    let (formatted, _, trips) = stepping(3)
        .trips(2)
        .run(parse("a = 1\n"))
        .expect("the run succeeds");

    assert_eq!(formatted.text(), "c = 1\n");
    assert!(trips.capped);
}

#[test]
fn zero_trips_leave_the_source_as_written_and_capped() {
    let (formatted, _, trips) = stepping(3)
        .trips(0)
        .run(parse("a = 1\n"))
        .expect("the run succeeds");

    assert_eq!(formatted.text(), "a = 1\n");
    assert!(trips.capped);
    assert!(trips.fired.is_empty());
}

/// Each source settles in the one trip whose late seats judge the row a
/// layout rule joined.
#[rstest]
#[case::a_chain_on_a_joined_comprehension(
    "value = [x.name\n for x in items].a(key).b(alpha).c(beta).d(e).f(g).h(i)\n",
    1
)]
#[case::a_pair_around_a_joined_call("third = (\n    compute(a,\n        b)\n)\n", 1)]
#[case::two_pairs_around_joined_calls(
    "third = (\n    compute(a,\n        b)\n)\n\n\nfourth = (\n    compute(c,\n        d)\n)\n",
    1
)]
#[case::a_pair_ahead_of_a_joined_statement(
    "value = (\n    compute(a,\n        b)\n); other = 1\n",
    1
)]
fn the_default_rules_settle_a_later_join_in_one_run(#[case] src: &str, #[case] editing: usize) {
    let pipeline = Pipeline::with_defaults(&Config::default());

    let (settled, _, trips) = pipeline.run(parse(src)).expect("the run succeeds");

    let mut trip = parse(src);
    for _ in 0..editing {
        let before = trip.text().to_owned();
        trip = pipeline.format_once(trip).expect("the trip succeeds");
        assert_ne!(trip.text(), before, "each trip counted edits");
    }
    assert_eq!(settled.text(), trip.text());
    assert!(pipeline.unsettled(&settled).is_empty());
    assert!(!trips.capped);
}

/// Each way of keeping `reflow-parentheses` from a pair leaves the late
/// seat holding it too.
#[rstest]
#[case::the_rule_off("third = (\n    compute(a,\n        b)\n)\n", true, false)]
#[case::the_rule_ignored("third = (\n    compute(a,\n        b)\n)\n", false, true)]
#[case::a_skip_directive(
    "third = (\n    compute(a,\n        b)\n)  # prose: skip[reflow-parentheses]\n",
    false,
    false
)]
fn the_late_seat_keeps_a_pair_the_first_seat_is_kept_from(
    #[case] src: &str,
    #[case] disabled: bool,
    #[case] ignored: bool,
) {
    let mut config = Config::default();
    config.rules.reflow_parentheses.enabled = !disabled;
    let ignore: Vec<RuleId> = if ignored {
        vec![RuleId::from("reflow-parentheses")]
    } else {
        Vec::new()
    };
    let pipeline = Pipeline::with_filters(&config, &[], &ignore);

    let (formatted, _, _) = pipeline.run(parse(src)).expect("the run succeeds");

    assert!(
        formatted.text().starts_with("third = ("),
        "{}",
        formatted.text()
    );
}

/// Each source main settles in one trip prints as that trip prints it.
#[rstest]
#[case::a_pair_whose_joined_row_runs_past_the_budget(
    "result = compute(alpha, key=(\n    (compute(beta_value, k1=beta_value, **{\"z\": a}) or (\n    a\n))\n))\n",
    62,
    "result = compute(\n    alpha,\n    key = (\n        (compute(\n             beta_value,\n             k1 = beta_value,\n             **{\"z\": a}\n         ) or a)\n    )\n)\n"
)]
#[case::a_stacked_chain_closing_under_its_pair(
    "def f():\n    return (\n        table[alpha, a].run((\n  fetch(gamma_value_name).first(a,\n  a).second(gamma_value_name).third(alpha, k1=\"text\", **{\"z\": alpha}).fourth().fifth(\n    a, alpha, 0)\n).run(\n    [item.name for item in fetch(key)][item.name, beta_value],\n    {gamma_value_name for item in \"text\" if key},\n    (a)\n),\n k1=a, **{\"z\": (fetch(\"text\", k1=key, **{\"z\": beta_value})[\n  gamma_value_name, 0] or [item.name for item in fetch(gamma_value_name)].first(a,\n    k1=gamma_value_name).second(\"text\",\n  beta_value\n ))})\n    )\n",
    76,
    "def f():\n    return table[alpha, a].run(\n        (\n            fetch(gamma_value_name)\n            .first(a, a)\n            .second(gamma_value_name)\n            .third(alpha, k1=\"text\", **{\"z\": alpha})\n            .fourth()\n            .fifth(a, alpha, 0)\n            .run(\n                [item.name for item in fetch(key)][item.name, beta_value],\n                {gamma_value_name for item in \"text\" if key},\n                a\n            )\n        ),\n        k1 = a,\n        **{\n            \"z\": fetch(\n                \"text\",\n                k1 = key,\n                **{\"z\": beta_value}\n            )[gamma_value_name, 0] or (\n                [item.name for item in fetch(gamma_value_name)]\n                .first(a, k1=gamma_value_name)\n                .second(\"text\", beta_value)\n            )\n        }\n    )\n"
)]
fn the_default_rules_print_what_one_trip_settles_as_it_prints_it(
    #[case] src: &str,
    #[case] width: usize,
    #[case] expected: &str,
) {
    let config = Config {
        code_line_length: std::num::NonZeroUsize::new(width),
        ..Config::default()
    };
    let pipeline = Pipeline::with_defaults(&config);

    for newline in ["\n", "\r\n"] {
        let (settled, _, trips) = pipeline
            .run(parse(&src.replace('\n', newline)))
            .expect("the run succeeds");

        assert_eq!(settled.text(), expected.replace('\n', newline));
        assert!(!trips.capped);
    }
}

#[test]
fn non_reopening_self_settling_rules_settle_in_pass_zero_preserving_last_trip_at() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let config = Config::default();
    let pipeline = Pipeline::from_rules(vec![
        capturing(&seen, "reflow-parentheses", Vec::new()),
        Box::new(AlignEquals::from_config(&config)),
    ]);

    let (formatted, diagnostics, trips) = pipeline
        .run(parse("a = 1\nlonger = 2\n"))
        .expect("the run settles");

    assert_eq!(formatted.text(), "a      = 1\nlonger = 2\n");
    assert!(!trips.capped);
    assert_eq!(captured(&seen).len(), 1, "no pass-1 rerun of upstream rule");
    assert_eq!(trips.last_trip_at, diagnostics.len());
}

#[test]
fn reopening_collection_join_still_reruns_reflow_calls_in_one_trip() {
    let config = Config {
        code_line_length: std::num::NonZeroUsize::new(40),
        ..Config::default()
    };
    let pipeline = Pipeline::with_filters(
        &config,
        &[
            RuleId::from("reflow-calls"),
            RuleId::from("reflow-collections"),
        ],
        &[],
    )
    .trips(3);
    let src = "value = [x for x in f(\n)][fetch(\n  \"text\", alpha, k2=beta\n    )]\n";

    let (formatted, _, trips) = pipeline.run(parse(src)).expect("the run settles");

    assert_eq!(
        formatted.text(),
        "value = [x for x in f()][fetch(\n    \"text\",\n    alpha,\n    k2=beta\n)]\n",
    );
    assert!(!trips.capped);
    assert!(pipeline.unsettled(&formatted).is_empty());
}
