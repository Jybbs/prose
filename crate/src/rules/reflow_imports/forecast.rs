//! The `align-imports` forecast `reflow-imports` packs against: the
//! block's runs as the later rules seat them, each roster expanded at
//! the column its run settles, and every row's gap read off the
//! aligner's own column math.

use std::ops::Range;

use ruff_python_ast::Stmt;
use ruff_source_file::LineRanges;
use ruff_text_size::{Ranged, TextRange, TextSize};
use rustc_hash::{FxHashMap, FxHashSet};

use super::{Layout, MEMBER_SEPARATOR, Packing, own_line_indent, runs::MergeRuns};
use crate::{
    primitives::{
        aligner,
        comments::{comments_held_by, trailing_width},
        imports::{
            IMPORT_KEYWORD_WIDTH, import_blank_lines, import_group, import_sort_key, is_import,
        },
        inline::display_width,
        layout::pack,
        orderer::any_sibling_shares_line,
        sections::Sections,
    },
    rules::{
        align_imports::{AlignImports, qualify_from},
        alphabetize_siblings::AlphabetizeSiblings,
        band_constants::Carry,
        space_statements::SpaceStatements,
    },
    source::Source,
};

/// The rows a banding moves comments between, read by slot: the rows
/// whose heading leaves them, the rows an own-line comment carried
/// backward lands above, and the rows a comment trails, each with the
/// columns it adds.
struct Carried {
    headed: FxHashSet<usize>,
    trailed: FxHashMap<usize, usize>,
    unheaded: FxHashSet<usize>,
}

impl Carried {
    /// Reads `carries` with each carrier resolved through `seat_of`, the
    /// row a comment lands on where the carrier folds into a merge. A
    /// comment carried backward lands above the carrier's last row,
    /// whereas a heading the sort reseats lands above the band's first
    /// row and marks only the row it leaves.
    fn of(source: &Source, carries: &[Carry], seat_of: impl Fn(usize) -> usize) -> Self {
        let mut carried = Self {
            headed: FxHashSet::default(),
            trailed: FxHashMap::default(),
            unheaded: FxHashSet::default(),
        };
        for carry in carries {
            carried.unheaded.insert(carry.absorbs);
            let carrier = seat_of(carry.carrier);
            if carry.trails {
                *carried.trailed.entry(carrier).or_default() +=
                    trailing_width(source, carry.comment);
            } else if carry.backward {
                carried.headed.insert(carrier);
            }
        }
        carried
    }
}

/// What a seat packs onto its rows.
#[derive(Clone)]
enum Packs {
    /// The display width of each member of the roster the rule packs
    /// to the seat's column.
    Roster(Vec<usize>),
    /// The last row of a packed roster, holding this range of its
    /// members, spilled beneath a carried comment at the width
    /// `Seat::width` names.
    Spilled(Range<usize>),
    /// The row as the source wrote it.
    Written,
}

/// One row of an `align-imports` run as the later rules seat it. `tail`
/// is the columns the seat's last row keeps past its members for a
/// trailing comment, the settled one it holds and any a banding carries
/// onto it. `width` is the width its line reads at where a rule writes
/// it, `None` where it reads as the source wrote it. `splits` marks a
/// roster whose last row a carried own-line comment lands above.
#[derive(Clone)]
struct Seat<'a> {
    member: aligner::Member,
    packs: Packs,
    splits: bool,
    stmt: &'a Stmt,
    tail: usize,
    width: Option<usize>,
}

impl Seat<'_> {
    /// The columns the members of `range` take on one row of this
    /// seat, `widths` measuring the roster in step, with the seat's
    /// tail on the roster's last row.
    fn content(&self, widths: &[usize], range: &Range<usize>) -> usize {
        widths[range.clone()].iter().sum::<usize>()
            + MEMBER_SEPARATOR.len() * (range.len() - 1)
            + if range.end == widths.len() {
                self.tail
            } else {
                0
            }
    }

    /// The width a row of this seat reads at carrying `content` past
    /// `import`, the gap ahead of the keyword read as the source wrote
    /// it.
    fn row_width(&self, source: &Source, content: usize) -> usize {
        self.member.baseline
            + self.member.width
            + display_width(source.slice(self.member.gap))
            + IMPORT_KEYWORD_WIDTH
            + content
    }

    /// The seat of this roster's last row alone, holding the members of
    /// `range` at the width they packed to, opening the run a carried
    /// comment seats beneath the rows above it.
    fn spill(&self, source: &Source, range: Range<usize>) -> Self {
        let Packs::Roster(widths) = &self.packs else {
            unreachable!("invariant: a seat spills a row of its roster");
        };
        let content = self.content(widths, &range);
        Self {
            member: self.member,
            packs: Packs::Spilled(range),
            splits: false,
            stmt: self.stmt,
            tail: 0,
            width: Some(self.row_width(source, content)),
        }
    }
}

impl<'a> Layout<'a> {
    /// The `align-imports` runs of `body` as the later rules seat them,
    /// the merges in `groups` folded into their leads, each section's
    /// run sorted where `alphabetize-siblings` or a band sorts it around
    /// every import a suppression pins against `alphabetize-siblings`, each
    /// comment the banding carries read on the row it lands on, and a
    /// run closing where two rows land apart or change canonical
    /// group. A row held for `align-imports` bridges its run without
    /// seating.
    fn align_runs(
        &self,
        settings: aligner::Settings,
        body: &'a [Stmt],
        outer: TextRange,
        runs: &MergeRuns,
        groups: &[Vec<usize>],
    ) -> Vec<Vec<Seat<'a>>> {
        let source = self.source;
        let rule = self.rule;
        let blocks = runs.blocks(source, body, outer);
        let sections = Sections::of(source, blocks);
        let mut folded = vec![false; body.len()];
        let mut lead_of: FxHashMap<usize, usize> = FxHashMap::default();
        let mut rosters: FxHashMap<usize, Vec<&'a str>> = FxHashMap::default();
        for group in groups {
            for &slot in &group[1..] {
                folded[slot] = true;
                lead_of.insert(slot, group[0]);
            }
            rosters.insert(group[0], self.roster(super::group_aliases(body, group)));
        }
        let carried = Carried::of(source, &runs.carries, |slot| {
            lead_of.get(&slot).copied().unwrap_or(slot)
        });
        let shares_line = any_sibling_shares_line(source, body);
        let suppression = source.suppression_map();
        let pinned = |slot: usize| suppression.pins(blocks[slot], AlphabetizeSiblings::SLUG);
        let mut band_of = if runs.banded {
            vec![None; body.len()]
        } else {
            Vec::new()
        };
        if runs.banded {
            for (band_index, run) in runs.runs.iter().enumerate() {
                for &slot in run {
                    band_of[slot] = Some(band_index);
                }
            }
        }
        let sections_to_seat: Vec<&[usize]> = if runs.banded {
            sections
                .ranges()
                .iter()
                .flat_map(|range| {
                    runs.order[range.clone()]
                        .chunk_by(|&a, &b| is_import(&body[a]) == is_import(&body[b]))
                        .filter(|slice| is_import(&body[slice[0]]))
                })
                .collect()
        } else {
            runs.runs
                .iter()
                .flat_map(|run| run.chunk_by(|_, &next| !sections.is_boundary(next)))
                .collect()
        };
        let mut seated: Vec<Vec<Seat<'a>>> = Vec::new();
        for section in sections_to_seat {
            let mut order: Vec<usize> = section
                .iter()
                .copied()
                .filter(|&slot| !folded[slot])
                .collect();
            let mut survivors = order.clone();
            if runs.banded {
                survivors.sort_unstable();
            }
            if rule.sorts && !shares_line {
                for piece in order.split_mut(|&slot| pinned(slot)) {
                    piece.sort_by_key(|&slot| {
                        import_sort_key(&body[slot], &rule.first_party, rule.group_imports)
                    });
                }
            }
            let mut active = false;
            let mut prev_group = None;
            for (position, &slot) in order.iter().enumerate() {
                let stmt = &body[slot];
                let Some(member) = qualify_from(source, stmt, rule.stranding) else {
                    active = false;
                    prev_group = None;
                    continue;
                };
                let group = rule
                    .divides
                    .then(|| import_group(stmt, &rule.first_party))
                    .flatten();
                if aligner::is_held(source, AlignImports::SLUG, stmt.start()) {
                    prev_group = Some(group);
                    continue;
                }
                let roster = rosters.remove(&slot).or_else(|| {
                    stmt.as_import_from_stmt()
                        .filter(|node| {
                            node.names.len() > 1 && own_line_indent(source, node).is_some()
                        })
                        .map(|node| self.roster(node.names.iter()))
                });
                let headed = carried.headed.contains(&slot);
                let led = (headed && roster.is_none())
                    || (!carried.unheaded.contains(&slot)
                        && blocks[slot].start() != source.text().line_start(stmt.start()));
                let adjacent = position > 0
                    && !led
                    && self.lands_under(
                        body,
                        blocks,
                        runs,
                        [survivors[position - 1], survivors[position]],
                        [order[position - 1], slot],
                        !shares_line
                            && ((rule.sorts && !pinned(order[position - 1]) && !pinned(slot))
                                || (runs.banded
                                    && band_of[order[position - 1]].is_some()
                                    && band_of[order[position - 1]] == band_of[slot])),
                    );
                let divided = position > 0
                    && rule.divides
                    && prev_group != Some(group)
                    && !suppression.suppresses(&body[order[position - 1]], SpaceStatements::SLUG);
                if !active || !adjacent || divided {
                    seated.push(Vec::new());
                }
                active = true;
                prev_group = Some(group);
                let trailed = carried.trailed.get(&slot).copied().unwrap_or(0);
                seated
                    .last_mut()
                    .expect("a run opens before its row seats")
                    .push(self.seat(settings, member, stmt, roster, headed, trailed));
            }
        }
        seated
    }

    /// True when the row of `moved[1]`, opening on its own statement,
    /// lands directly under the row of `moved[0]` once the later rules
    /// lay the block out, the two seated at the run positions `held`
    /// hold as written. A statement `runs` seats between them keeps the
    /// two apart. Same-group rows seat tight where `sorts` holds or
    /// where `band-constants` hoists every statement from between them,
    /// unless a comment outside the hoisted blocks sits between them,
    /// whereas any other pair keeps the gap the source wrote, less the
    /// lines of the folded rows.
    fn lands_under(
        &self,
        body: &[Stmt],
        blocks: &[TextRange],
        runs: &MergeRuns,
        held: [usize; 2],
        moved: [usize; 2],
        sorts: bool,
    ) -> bool {
        let source = self.source;
        let rule = self.rule;
        let [above, below] = held;
        let [prev, this] = moved;
        let hoisted = (above + 1..below).filter(|&slot| !is_import(&body[slot]));
        if hoisted.clone().any(|slot| runs.parts(slot, held)) {
            return false;
        }
        let hoists = hoisted.clone().next().is_some();
        let tight = import_blank_lines(
            &body[prev],
            &body[this],
            &rule.first_party,
            rule.group_imports,
        ) == Some(0);
        if tight && (sorts || hoists) {
            let gap = TextRange::new(blocks[above].end(), blocks[below].start());
            return comments_held_by(source, gap, blocks, hoisted);
        }
        !hoists
            && (above + 1..=below)
                .all(|slot| source.consecutive_lines(blocks[slot - 1].end(), blocks[slot].start()))
    }

    /// One row of an `align-imports` run for `stmt`, packing `roster`
    /// where the rule could split it, `headed` where a banding carries
    /// an own-line comment onto it and `trailed` wide where it carries a
    /// trailing one. A roster alone reads its tail, the comment its last
    /// row keeps, so a written row measures none.
    fn seat(
        &self,
        settings: aligner::Settings,
        member: aligner::Member,
        stmt: &'a Stmt,
        roster: Option<Vec<&'a str>>,
        headed: bool,
        trailed: usize,
    ) -> Seat<'a> {
        let source = self.source;
        let tail = roster.as_ref().map_or(0, |_| {
            aligner::settled_tail(source, member, settings, stmt.end()) + trailed
        });
        Seat {
            member,
            splits: headed && roster.is_some(),
            packs: roster.map_or(Packs::Written, |names| {
                Packs::Roster(names.iter().map(|name| display_width(name)).collect())
            }),
            stmt,
            tail,
            width: (trailed > 0).then(|| {
                display_width(source.slice(source.text().line_range(member.line_start))) + trailed
            }),
        }
    }

    /// The packing of every roster in `seats`, one `align-imports` run
    /// in reading order, each row seated at the column the aligner
    /// settles it to. Each roster first reads at its widest row to
    /// resolve the run's column, and the rows it packs into then seat
    /// one by one, a row fitting a wider column above joining it while
    /// the rows beneath keep their own.
    fn seat_run(&self, settings: aligner::Settings, seats: &[Seat<'a>]) -> Vec<(usize, Packing)> {
        let source = self.source;
        let budget = self.rule.import_line_length;
        let widenings = aligner::Widenings::default();
        let members: Vec<aligner::Member> = seats.iter().map(|seat| seat.member).collect();
        let elastic: Vec<Option<usize>> = seats
            .iter()
            .map(|seat| match &seat.packs {
                Packs::Roster(widths) => {
                    let widest = widths.iter().copied().max().unwrap_or(0);
                    let last = widths.last().copied().unwrap_or(0) + seat.tail;
                    Some(seat.row_width(source, widest.max(last)))
                }
                Packs::Spilled(_) | Packs::Written => seat.width,
            })
            .collect();
        let columns = aligner::operator_columns(source, &members, settings, &widenings, &elastic);
        let mut rows = Vec::new();
        let mut joined = Vec::new();
        let mut packed = Vec::new();
        for (index, ((seat, column), width)) in seats.iter().zip(columns).zip(elastic).enumerate() {
            let first = rows.len();
            match &seat.packs {
                Packs::Roster(widths) => {
                    let ranges = pack(
                        widths,
                        column + IMPORT_KEYWORD_WIDTH,
                        MEMBER_SEPARATOR.len(),
                        budget,
                    );
                    for range in &ranges {
                        rows.push(seat.member);
                        joined.push(Some(seat.row_width(source, seat.content(widths, range))));
                    }
                    packed.push((index, ranges, first..rows.len()));
                }
                Packs::Spilled(range) => {
                    rows.push(seat.member);
                    joined.push(width);
                    packed.push((index, vec![range.clone()], first..rows.len()));
                }
                Packs::Written => {
                    rows.push(seat.member);
                    joined.push(width);
                }
            }
        }
        let columns = aligner::forecast_columns(source, &rows, settings, &widenings, &joined);
        packed
            .into_iter()
            .map(|(index, ranges, at)| {
                let member = seats[index].member;
                let gaps = columns[at]
                    .iter()
                    .map(|column| column - member.baseline - member.settled_width);
                (index, ranges.into_iter().zip(gaps).collect())
            })
            .collect()
    }

    /// The packing of every from-import `reflow-imports` could split in
    /// `body`, each row seated at the column `align-imports` settles it
    /// to, keyed by statement start. A roster a carried comment splits
    /// packs with the rows above it and spills its last row, fixed at
    /// the width it packed to, into the run the comment opens beneath,
    /// or spills whole where it packs into one row.
    pub(super) fn forecast(
        &self,
        settings: aligner::Settings,
        body: &'a [Stmt],
        outer: TextRange,
        runs: &MergeRuns,
        groups: &[Vec<usize>],
    ) -> FxHashMap<TextSize, Packing> {
        let mut packings: FxHashMap<TextSize, Packing> = FxHashMap::default();
        let mut record = |seats: &[Seat<'a>], packed: Vec<(usize, Packing)>| {
            for (index, packing) in packed {
                packings
                    .entry(seats[index].stmt.start())
                    .or_default()
                    .extend(packing);
            }
        };
        for run in self.align_runs(settings, body, outer, runs, groups) {
            let mut at = 0;
            let mut spilled: Option<Seat<'a>> = None;
            while at < run.len() {
                let split = run[at..]
                    .iter()
                    .position(|seat| seat.splits)
                    .map(|found| at + found);
                let end = split.map_or(run.len(), |split| split + 1);
                let mut seats: Vec<Seat<'a>> = spilled
                    .take()
                    .into_iter()
                    .chain(run[at..end].iter().cloned())
                    .collect();
                let mut packed = self.seat_run(settings, &seats);
                if split.is_some() {
                    let (_, mut packing) = packed.pop().expect("a splitting seat packs its roster");
                    let seat = seats.pop().expect("a splitting seat closes its run");
                    if packing.len() == 1 {
                        // The comment lands above the roster's only row,
                        // so the roster opens the run beneath instead.
                        packed = self.seat_run(settings, &seats);
                        spilled = Some(Seat {
                            splits: false,
                            ..seat
                        });
                    } else {
                        let (range, _) = packing.pop().expect("a packed roster holds a row");
                        spilled = Some(seat.spill(self.source, range));
                        seats.push(seat);
                        packed.push((seats.len() - 1, packing));
                    }
                }
                record(&seats, packed);
                at = end;
            }
            if let Some(seat) = spilled {
                let seats = [seat];
                record(&seats, self.seat_run(settings, &seats));
            }
        }
        packings
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use ruff_text_size::TextSize;

    use super::*;
    use crate::{config::Config, pipeline::Pipeline, testing::parse};

    #[test]
    fn carried_reads_each_comment_on_the_row_it_lands_on() {
        let source = parse("# documents os\nimport os\n");
        let comment = TextRange::new(TextSize::new(0), TextSize::new(14));
        let carries = [
            Carry {
                absorbs: 3,
                backward: true,
                carrier: 2,
                comment,
                trails: false,
            },
            Carry {
                absorbs: 4,
                backward: true,
                carrier: 1,
                comment,
                trails: true,
            },
            Carry {
                absorbs: 5,
                backward: false,
                carrier: 6,
                comment,
                trails: false,
            },
        ];
        let carried = Carried::of(&source, &carries, |slot| if slot == 2 { 0 } else { slot });

        // The backward own-line carry heads its carrier through the seat
        // map, the reseated heading leaves its carrier unmarked, the
        // trailing carry charges its carrier the gap and comment width,
        // and every absorbing row reads as unheaded.
        assert!(carried.headed.contains(&0) && !carried.headed.contains(&6));
        assert!([3, 4, 5].iter().all(|slot| carried.unheaded.contains(slot)));
        assert_eq!(carried.trailed.get(&1), Some(&16));
    }

    #[rstest]
    #[case::skip_bridge_across_banded_imports(
        "from xml.sax._exceptions import *\nfrom xml.sax.handler import feature_validation, feature_namespaces\nfrom xml.sax.handler import feature_namespace_prefixes  # prose: skip\nfrom xml.sax.handler import feature_external_ges, feature_external_pes\nfrom xml.sax.handler import feature_string_interning\nfrom xml.sax.handler import property_xml_string, property_interning_dict\n",
        true,
        "from xml.sax._exceptions import *\nfrom xml.sax.handler     import feature_namespaces, feature_validation\nfrom xml.sax.handler import feature_namespace_prefixes  # prose: skip\nfrom xml.sax.handler     import feature_external_ges, feature_external_pes, feature_string_interning\nfrom xml.sax.handler     import property_interning_dict, property_xml_string\n"
    )]
    #[case::skip_bridge_of_another_group_still_bridges_when_spacing_is_held(
        "from xml.sax._exceptions import *\nfrom .local_mod import item  # prose: skip\nfrom xml.sax.handler import feature_external_ges, feature_external_pes\nfrom xml.sax.handler import feature_string_interning\nfrom xml.sax.handler import property_xml_string, property_interning_dict\n",
        true,
        "from xml.sax._exceptions import *\n\nfrom .local_mod import item  # prose: skip\nfrom xml.sax.handler     import feature_external_ges, feature_external_pes, feature_string_interning\nfrom xml.sax.handler     import property_interning_dict, property_xml_string\n"
    )]
    #[case::align_only_skip_of_another_group_breaks_when_spacing_divides(
        "from xml.sax._exceptions import *\nfrom .local_mod import item  # prose: skip[align-imports, band-constants, group-imports, alphabetize-siblings]\nfrom xml.sax.handler import feature_external_ges, feature_external_pes\nfrom xml.sax.handler import feature_string_interning\nfrom xml.sax.handler import property_xml_string, property_interning_dict\n",
        true,
        "from xml.sax._exceptions import *\n\nfrom .local_mod import item  # prose: skip[align-imports, band-constants, group-imports, alphabetize-siblings]\n\nfrom xml.sax.handler import feature_external_ges, feature_external_pes, feature_string_interning\nfrom xml.sax.handler import property_interning_dict, property_xml_string\n"
    )]
    #[case::band_only_skip_still_aligns_without_sorting(
        "from xml.sax._exceptions import *\nfrom xml.sax.handler import feature_namespace_prefixes  # prose: skip[band-constants]\nfrom xml.sax.handler import feature_external_ges, feature_external_pes\nfrom xml.sax.handler import feature_string_interning\nfrom xml.sax.handler import property_xml_string, property_interning_dict\n",
        false,
        "from xml.sax._exceptions import *\nfrom xml.sax.handler     import feature_namespace_prefixes  # prose: skip[band-constants]\nfrom xml.sax.handler     import feature_external_ges, feature_external_pes, feature_string_interning\nfrom xml.sax.handler     import property_xml_string, property_interning_dict\n"
    )]
    #[case::stdlib_to_local_skip_to_local_merges_and_bridges_in_one_trip(
        "from xml.sax._exceptions import *\nfrom .local_a import item_a  # prose: skip\nfrom .local_b import alpha_feature_name, beta_feature_names\nfrom .local_b import delta_feature_name, gamma_feature_name\nfrom .local_b import theta_feature_name\n",
        true,
        "from xml.sax._exceptions import *\n\nfrom .local_a import item_a  # prose: skip\nfrom .local_b            import alpha_feature_name, beta_feature_names, delta_feature_name, gamma_feature_name\nfrom .local_b            import theta_feature_name\n"
    )]
    #[case::stdlib_to_stdlib_skip_to_local_merges_and_bridges_in_one_trip(
        "from xml.sax._exceptions import *\nfrom xml.sax.handler import item_a  # prose: skip\nfrom .local_b import alpha_feature_name, beta_feature_names\nfrom .local_b import delta_feature_name, gamma_feature_name\nfrom .local_b import theta_feature_name\n",
        true,
        "from xml.sax._exceptions import *\nfrom xml.sax.handler import item_a  # prose: skip\nfrom .local_b            import alpha_feature_name, beta_feature_names, delta_feature_name, gamma_feature_name\nfrom .local_b            import theta_feature_name\n"
    )]
    #[case::stdlib_to_local_partial_skip_to_local_merges_and_bridges_in_one_trip(
        "from xml.sax._exceptions import *\nfrom .local_a import item_a  # prose: skip[align-imports, band-constants, group-imports, alphabetize-siblings]\nfrom .local_b import alpha_feature_name, beta_feature_names\nfrom .local_b import delta_feature_name, gamma_feature_name\nfrom .local_b import theta_feature_name\n",
        true,
        "from xml.sax._exceptions import *\n\nfrom .local_a import item_a  # prose: skip[align-imports, band-constants, group-imports, alphabetize-siblings]\nfrom .local_b            import alpha_feature_name, beta_feature_names, delta_feature_name, gamma_feature_name\nfrom .local_b            import theta_feature_name\n"
    )]
    fn forecast_bridges_pinned_imports_across_bands_in_one_trip(
        #[case] src: &str,
        #[case] sorts: bool,
        #[case] expected: &str,
    ) {
        let mut config = Config::default();
        config.rules.alphabetize_siblings.enabled = sorts;
        let pipeline = Pipeline::with_defaults(&config).trips(1);

        let (formatted, _, _) = pipeline.run(parse(src)).expect("the trip succeeds");

        assert_eq!(formatted.text(), expected);
        assert!(
            pipeline.unsettled(&formatted).is_empty(),
            "settled in one trip: {:?}",
            pipeline.unsettled(&formatted),
        );
    }
}
