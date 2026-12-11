---
caption : "Judges a grouping pair that still stands across rows once the layout rules have run, as the next trip through the rules would."
related : [reflow-parentheses, reflow-calls, reflow-collections, stack-adjacent-strings, stack-method-chains]
layout  : doc
---

# reflow-spanning-parentheses

<RuleLayout rule="reflow_spanning_parentheses">

`reflow-spanning-parentheses` judges each pair [[reflow-parentheses]] left standing across rows after [[reflow-calls]], [[reflow-collections]], and [[stack-adjacent-strings]] have laid out the interior, and makes the decision [[reflow-parentheses]] makes on that text. A pair around a call that [[reflow-calls]] joined onto one row folds, as in `third = compute(alpha, beta)`, and a pair around a construct landing across rows comes off, the construct opening on the statement's row.

The interior is printed in the same trip, through the printer the layout rules share, so the rows a decision changes carry the text those rules leave. A chain whose receiver joined one row, or whose pair came off, is stacked in that trip too.

<Fixture rule="reflow_parentheses" case="fractured_call_pair_folds_after_the_layout_rules" />

[[reflow-parentheses]] keeps every decision it makes at its own seat, and the pair stays wherever that rule is off or a `# prose: skip[reflow-parentheses]` directive holds it.

</RuleLayout>
