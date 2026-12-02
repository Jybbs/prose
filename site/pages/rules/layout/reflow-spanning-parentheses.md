---
caption : "Opens a grouping pair that still stands across rows once the layout rules have run, onto the row of its statement."
related : [reflow-parentheses, reflow-calls, reflow-collections, stack-adjacent-strings, stack-method-chains]
layout  : doc
---

# reflow-spanning-parentheses

<RuleLayout rule="reflow_spanning_parentheses">

`reflow-spanning-parentheses` judges each pair [[reflow-parentheses]] left standing across rows after [[reflow-calls]], [[reflow-collections]], and [[stack-adjacent-strings]] have laid out the interior. A pair holding the whole value of a `return` or an assignment comes off once that value is one bracketed construct landing across rows, and the construct's opening bracket then lands on the statement's row, as in `value = {`, its rows hanging one indent step past the statement.

The interior is printed in the same trip, through the printer the layout rules share, so the rows it opens carry the text those rules leave rather than the text the pair held. A chain whose receiver joins the statement's row, or whose pair comes off, is stacked in that trip too.

<Fixture rule="reflow_parentheses" case="spanning_pair_opens_after_the_layout_rules" />

The pair stays under the conditions [[reflow-parentheses]] names: where the statement's row would run past `code-line-length`, and where the construct's own rows could not hang one step past the statement. Each decision the source settles on its own (a pair holding one row, a pair shed inside a bracket, a fold that cannot fit) stays with [[reflow-parentheses]].

</RuleLayout>
