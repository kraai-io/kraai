use super::*;
use kraai_persistence::{CacheObservation, RequestLayout};
use kraai_provider_core::ProviderRequest;
use kraai_types::{ConversationItem, TokenRates, TokenUsage, Usd};

use ContextEntryState::{Current, Notice, Superseded, Withdrawal};

fn file(path: &str, state: ContextEntryState, anchor: Option<&str>) -> ContextEntry {
    ContextEntry {
        id: None,
        anchor: anchor.map(MessageId::new),
        source: ContextSource::File {
            path: path.into(),
            opened_event: "open".into(),
        },
        state,
        text: format!("{path} {state:?}"),
        changes: 0,
        changed_at: 0,
        added: false,
    }
}

fn section(key: &str, state: ContextEntryState, anchor: Option<&str>) -> ContextEntry {
    ContextEntry {
        id: None,
        anchor: anchor.map(MessageId::new),
        source: ContextSource::Instruction {
            key: key.into(),
            label: key.into(),
        },
        state,
        text: format!("{key} {state:?}"),
        changes: 0,
        changed_at: 0,
        added: false,
    }
}

/// Item `index` of a request whose slots map the listed items to entries.
fn slots(len: usize, entries: &[(usize, usize)]) -> Vec<Option<usize>> {
    let mut slots = vec![None; len];
    for (position, entry) in entries {
        if let Some(slot) = slots.get_mut(*position) {
            *slot = Some(*entry);
        }
    }
    slots
}

fn rates(input: f64, output: f64, cache_read: Option<f64>, cache_write: Option<f64>) -> TokenRates {
    let usd = |value: f64| Usd::from_dollars(value).unwrap();
    TokenRates {
        input: usd(input),
        output: usd(output),
        cache_read: cache_read.map(usd),
        cache_write: cache_write.map(usd),
        reasoning: None,
    }
}

fn economics<'a>(price: Option<PriceFn<'a>>) -> Economics<'a> {
    Economics::new(price, None, false, 0, 1)
}

struct Case {
    tokens: Vec<usize>,
    slots: Vec<Option<usize>>,
    entries: Vec<ContextEntry>,
    reusable: usize,
    opaque_reasoning: Option<usize>,
    drops: Vec<usize>,
}

impl Case {
    fn candidate(&self) -> Candidate<'_> {
        Candidate {
            tokens: &self.tokens,
            slots: &self.slots,
            entries: &self.entries,
            reusable: self.reusable,
            opaque_reasoning: self.opaque_reasoning,
            drops: &self.drops,
        }
    }

    fn cleanups(&self) -> Vec<(usize, usize, usize)> {
        cleanups(&self.candidate(), self.reusable)
            .into_iter()
            .map(|option| (option.cut, option.removed, option.added))
            .collect()
    }

    fn plan(&self, economics: &Economics<'_>) -> Plan {
        plan(&self.candidate(), economics, None, None)
    }
}

/// System prompt, an outdated snapshot, a message, a second outdated snapshot, a message, then
/// the current snapshot that follows the newest message.
fn two_stale(first: usize, second: usize, between: usize, reusable: usize) -> Case {
    Case {
        tokens: vec![100, first, between, second, between, 100],
        slots: slots(6, &[(1, 0), (3, 1), (5, 2)]),
        entries: vec![
            file("a", Superseded, Some("m1")),
            file("a", Superseded, Some("m2")),
            file("a", Current, Some("m3")),
        ],
        reusable,
        opaque_reasoning: None,
        drops: Vec::new(),
    }
}

#[test]
fn without_prices_the_sent_prefix_stays_and_only_the_unsent_suffix_is_rebuilt() {
    let case = two_stale(5_000, 5_000, 100, 5);
    assert_eq!(
        case.plan(&economics(None)),
        Plan {
            cut: 5,
            compact: false
        }
    );
    let broken = two_stale(5_000, 5_000, 100, 2);
    assert_eq!(broken.plan(&economics(None)).cut, 2);
}

#[test]
fn prices_decide_whether_dropping_outdated_snapshots_beats_reading_them_from_cache() {
    let rates = rates(1.0, 4.0, Some(0.1), None);
    let price = |usage: &TokenUsage| rates.estimate(usage);
    let priced = economics(Some(&price));
    assert_eq!(two_stale(1_000, 1_000, 5_000, 5).plan(&priced).cut, 5);
    assert_eq!(two_stale(5_000, 5_000, 400, 5).plan(&priced).cut, 1);
    assert_eq!(two_stale(1_000, 5_000, 400, 5).plan(&priced).cut, 3);
}

#[test]
fn a_cleanup_can_pay_for_itself_over_the_expected_requests() {
    let rates = rates(1.0, 4.0, Some(0.1), Some(1.25));
    let price = |usage: &TokenUsage| rates.estimate(usage);
    let case = two_stale(50_000, 50_000, 50_000, 5);
    for (requests, cut) in [(1, 5), (5, 5), (40, 1)] {
        let economics = Economics::new(Some(&price), None, false, 0, requests);
        assert_eq!(case.plan(&economics).cut, cut, "{requests}");
    }
}

#[test]
fn an_expired_cache_makes_the_fullest_cleanup_the_cheapest() {
    let rates = rates(1.0, 4.0, Some(0.1), None);
    let price = |usage: &TokenUsage| rates.estimate(usage);
    let case = two_stale(1_000, 1_000, 5_000, 5);
    for price in [None, Some(&price as PriceFn<'_>)] {
        assert_eq!(case.plan(&Economics::new(price, None, false, 0, 1)).cut, 5);
        assert_eq!(case.plan(&Economics::new(price, None, true, 0, 1)).cut, 1);
    }
    let after_reasoning = Case {
        opaque_reasoning: Some(2),
        ..case
    };
    assert_eq!(
        after_reasoning
            .plan(&Economics::new(Some(&price), None, true, 0, 1))
            .cut,
        3
    );
}

#[test]
fn cleanups_never_change_what_precedes_opaque_reasoning() {
    let rates = rates(1.0, 4.0, Some(0.1), None);
    let price = |usage: &TokenUsage| rates.estimate(usage);
    let priced = economics(Some(&price));
    let after = |reasoning| Case {
        opaque_reasoning: Some(reasoning),
        ..two_stale(5_000, 5_000, 400, 5)
    };
    assert_eq!(after(2).plan(&priced).cut, 3);
    assert_eq!(after(4).plan(&priced).cut, 5);
    assert_eq!(after(5).plan(&priced).cut, 5);
    let compacted = pressured(
        &after(5),
        &priced,
        10_000,
        CompactionEstimate {
            kept_tokens: 100,
            result_tokens: 20_000,
            summary_tokens: 1_000,
        },
    );
    assert!(compacted.compact && compacted.cut == 5);
}

#[test]
fn equal_costs_prefer_the_cleaner_request() {
    let price = |_: &TokenUsage| Some(Usd(7));
    assert_eq!(
        two_stale(5_000, 5_000, 100, 5)
            .plan(&economics(Some(&price)))
            .cut,
        1
    );
}

#[test]
fn incomplete_prices_fall_back_to_keeping_the_cache() {
    let rates = rates(1.0, 4.0, None, None);
    let price = |usage: &TokenUsage| rates.estimate(usage);
    assert_eq!(
        two_stale(5_000, 5_000, 400, 5)
            .plan(&economics(Some(&price)))
            .cut,
        5
    );
}

#[test]
fn a_context_tier_can_make_a_cleanup_worth_it() {
    let base = rates(1.0, 4.0, Some(0.1), None);
    let long = rates(2.0, 8.0, Some(0.2), None);
    let price = |usage: &TokenUsage| {
        let prompt = usage.input_tokens + usage.cache_read_tokens + usage.cache_write_tokens;
        (if prompt > 10_000 { &long } else { &base }).estimate(usage)
    };
    let case = Case {
        tokens: vec![100, 3_000, 7_000],
        slots: slots(3, &[(1, 0)]),
        entries: vec![file("a", Superseded, Some("m1"))],
        reusable: 3,
        opaque_reasoning: None,
        drops: Vec::new(),
    };
    let mut economics = economics(Some(&price));
    assert_eq!(case.plan(&economics).cut, 3);
    economics.output_tokens = 2_000;
    assert_eq!(case.plan(&economics).cut, 1);
}

#[test]
fn reported_cache_writes_price_uncached_input_once_as_writes() {
    let rates = rates(1.0, 4.0, Some(0.1), Some(1.25));
    let price = |usage: &TokenUsage| rates.estimate(usage);
    let mut economics = economics(Some(&price));
    assert_eq!(economics.request_cost(2_000, 1_000, 0), Some(1_100_000));
    economics.writes = true;
    assert_eq!(economics.request_cost(2_000, 1_000, 0), Some(1_350_000));
    economics.tokens_permille = 2_000;
    assert_eq!(economics.request_cost(2_000, 1_000, 0), Some(2_700_000));
}

fn pressured(
    case: &Case,
    economics: &Economics<'_>,
    point: usize,
    compaction: CompactionEstimate,
) -> Plan {
    plan(
        &case.candidate(),
        economics,
        Some(&Pressure {
            compaction_point: point,
            projected: 0,
        }),
        Some(&compaction),
    )
}

#[test]
fn under_pressure_cleanups_compete_with_compaction() {
    let rates = rates(1.0, 4.0, Some(0.1), None);
    let price = |usage: &TokenUsage| rates.estimate(usage);
    let priced = economics(Some(&price));
    let case = two_stale(5_000, 5_000, 1_000, 5);
    let cheap = || CompactionEstimate {
        kept_tokens: 100,
        result_tokens: 200,
        summary_tokens: 0,
    };
    let costly = || CompactionEstimate {
        kept_tokens: 100,
        result_tokens: 20_000,
        summary_tokens: 1_000,
    };
    assert_eq!(
        pressured(&case, &priced, 20_000, cheap()),
        case.plan(&priced)
    );
    assert_eq!(
        pressured(&case, &priced, 10_000, costly()),
        Plan {
            cut: 3,
            compact: false
        }
    );
    assert!(pressured(&case, &priced, 10_000, cheap()).compact);
    let compacted = pressured(&case, &priced, 1_000, costly());
    assert!(compacted.compact && compacted.cut == 5);
    let unpriced = economics(None);
    assert_eq!(pressured(&case, &unpriced, 10_000, cheap()).cut, 3);
    assert_eq!(pressured(&case, &unpriced, 6_000, cheap()).cut, 1);
    assert!(pressured(&case, &unpriced, 1_000, cheap()).compact);
}

#[test]
fn reported_usage_minus_dropped_tokens_decides_pressure() {
    let case = two_stale(5_000, 5_000, 1_000, 5);
    let economics = economics(None);
    let estimate = CompactionEstimate {
        kept_tokens: 100,
        result_tokens: 200,
        summary_tokens: 0,
    };
    let planned = |projected| {
        plan(
            &case.candidate(),
            &economics,
            Some(&Pressure {
                compaction_point: 15_000,
                projected,
            }),
            Some(&estimate),
        )
    };
    assert_eq!(planned(0).cut, 5);
    assert_eq!(planned(16_000).cut, 3);
    assert!(planned(30_000).compact);
}

#[test]
fn withdrawals_go_with_the_last_snapshot_they_withdraw() {
    let case = Case {
        tokens: vec![100, 1_000, 100, 1_000, 100, 10],
        slots: slots(6, &[(1, 0), (3, 1), (5, 2)]),
        entries: vec![
            file("a", Superseded, Some("m1")),
            file("a", Superseded, Some("m2")),
            file("a", Withdrawal, Some("m3")),
        ],
        reusable: 6,
        opaque_reasoning: None,
        drops: Vec::new(),
    };
    assert_eq!(case.cleanups(), [(1, 2_010, 0), (3, 1_000, 0), (6, 0, 0)]);
}

fn rebuild_with(
    entries: Vec<ContextEntry>,
    slots: &[Option<usize>],
    cut: usize,
    reusable: usize,
) -> Vec<ContextEntry> {
    let original = entries.clone();
    let (rebuilt, changed) = rebuild(
        entries,
        cut,
        &Rebuild {
            slots,
            leading: 1,
            reusable,
            latest: Some(&MessageId::new("latest")),
            sequence: 3,
            instruction_order: &["first", "second"],
        },
    );
    assert_eq!(changed, original != rebuilt);
    rebuilt
}

#[test]
fn a_partial_rebuild_keeps_the_prefix_and_moves_current_sections_then_files_to_the_end() {
    let entries = vec![
        file("a", Superseded, Some("m1")),
        file("b", Current, Some("m1")),
        file("c", Superseded, Some("m2")),
        section("first", Superseded, Some("m2")),
        file("a", Withdrawal, Some("m3")),
        file("c", Withdrawal, Some("m3")),
        section("first", Current, Some("m3")),
        file("d", Notice, Some("m3")),
        file("c", Current, Some("m3")),
    ];
    let slots = slots(
        13,
        &[
            (2, 0),
            (3, 1),
            (5, 2),
            (6, 3),
            (8, 4),
            (9, 5),
            (10, 6),
            (11, 7),
            (12, 8),
        ],
    );
    let anchored = |entry: ContextEntry, anchor: &str| ContextEntry {
        anchor: Some(MessageId::new(anchor)),
        ..entry
    };
    assert_eq!(
        rebuild_with(entries, &slots, 5, 12),
        [
            file("a", Superseded, Some("m1")),
            file("b", Current, Some("m1")),
            file("a", Withdrawal, Some("m3")),
            file("d", Notice, Some("m3")),
            anchored(section("first", Current, Some("m3")), "latest"),
            anchored(file("c", Current, Some("m3")), "latest"),
        ]
    );
}

#[test]
fn relocated_sections_keep_precedence_order_and_only_the_notices_that_still_hold() {
    let added = |entry: ContextEntry| ContextEntry {
        added: true,
        ..entry
    };
    let entries = vec![
        section("second", Current, None),
        section("first", Superseded, None),
        file("a", Superseded, Some("m1")),
        added(section("added", Current, Some("m2"))),
        section("first", Current, Some("m2")),
        file("a", Current, Some("m3")),
        added(section("fresh", Current, Some("latest"))),
    ];
    let slots = slots(
        12,
        &[(1, 0), (2, 1), (4, 2), (6, 3), (7, 4), (9, 5), (11, 6)],
    );
    let latest = |entry: ContextEntry| ContextEntry {
        anchor: Some(MessageId::new("latest")),
        ..entry
    };
    let rebuilt = rebuild_with(entries, &slots, 4, 11);
    assert_eq!(
        rebuilt,
        [
            section("second", Current, None),
            section("first", Superseded, None),
            latest(section("first", Current, Some("m2"))),
            latest(section("added", Current, Some("m2"))),
            added(section("fresh", Current, Some("latest"))),
            latest(file("a", Current, Some("m3"))),
        ]
    );
    let rendered: Vec<_> = crate::context_state::render_entries(&rebuilt)
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(
        rendered[2..5],
        [
            "first changed; this version replaces the earlier one.\n\nfirst Current",
            "added Current",
            "fresh was added.\n\nfresh Current",
        ]
    );
}

#[test]
fn a_full_rebuild_keeps_only_current_entries_with_instructions_first() {
    let entries = vec![
        section("second", Current, None),
        section("first", Superseded, None),
        file("a", Superseded, Some("m1")),
        file("b", Current, Some("m1")),
        section("first", Current, Some("m2")),
        file("a", Withdrawal, Some("m2")),
        file("old notice", Notice, Some("m2")),
        file("new notice", Notice, Some("m3")),
    ];
    let slots = slots(
        11,
        &[
            (1, 0),
            (2, 1),
            (4, 2),
            (5, 3),
            (7, 4),
            (8, 5),
            (9, 6),
            (10, 7),
        ],
    );
    let top = |entry: ContextEntry| ContextEntry {
        anchor: None,
        ..entry
    };
    assert_eq!(
        rebuild_with(entries, &slots, 0, 10),
        [
            top(section("first", Current, Some("m2"))),
            top(section("second", Current, None)),
            file("new notice", Notice, Some("m3")),
            ContextEntry {
                anchor: Some(MessageId::new("latest")),
                ..file("b", Current, Some("m1"))
            },
        ]
    );
}

#[test]
fn files_that_change_least_per_token_come_first() {
    let with = |path: &str, changes, changed_at, size: usize| ContextEntry {
        changes,
        changed_at,
        text: "x".repeat(size),
        ..file(path, Current, None)
    };
    let files = [
        with("busy", 5, 9, 400),
        with("small stable", 0, 0, 40),
        with("large stable", 0, 0, 4_000),
        with("old churn", 5, 0, 400),
    ];
    let mut files: Vec<_> = files.into_iter().enumerate().collect();
    order_by_stability(&mut files, 10);
    let order: Vec<_> = files
        .iter()
        .map(|(_, entry)| match &entry.source {
            ContextSource::File { path, .. } => path.display().to_string(),
            ContextSource::Instruction { key, .. } => key.clone(),
            ContextSource::Usage => "usage".into(),
        })
        .collect();
    assert_eq!(order, ["large stable", "old churn", "small stable", "busy"]);
}

fn request(items: &[&str], tool: bool) -> ProviderRequest {
    ProviderRequest {
        messages: items
            .iter()
            .map(|text| {
                ConversationItem::FileContext {
                    text: (*text).into(),
                }
                .into()
            })
            .collect(),
        script_tool: tool.then(kraai_provider_core::ScriptToolDefinition::nushell),
        options: Default::default(),
        measured: None,
    }
}

#[test]
fn reuse_ends_at_the_first_changed_item_or_anything_sent_before_the_messages() {
    let sent_request = request(&["a", "b", "c"], true);
    let sent = request_layout(
        &sent_request,
        request_hashes(&sent_request),
        MessageId::new("m"),
        0,
    );
    let reuse =
        |items: &[&str], tool| reusable_items(&request_hashes(&request(items, tool)), Some(&sent));
    assert_eq!(reuse(&["a", "b", "c", "d"], true), 3);
    assert_eq!(reuse(&["a", "x", "c"], true), 1);
    assert_eq!(reuse(&["a", "b", "c"], false), 0);
    assert_eq!(
        reusable_items(&request_hashes(&request(&["a"], true)), None),
        0
    );
    assert_eq!(
        request_hashes(&request(&["a"], true)),
        request_hashes(&request(&["a"], true))
    );
}

fn layout(estimated_tokens: usize) -> RequestLayout {
    RequestLayout {
        latest: MessageId::new("m"),
        items: Vec::new(),
        estimated_tokens,
        observed: false,
        sent_at: None,
    }
}

fn usage(input: usize, cache_read: usize, cache_write: usize) -> TokenUsage {
    TokenUsage {
        input_tokens: input,
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
        ..TokenUsage::default()
    }
}

#[test]
fn misses_and_missing_reports_never_stop_the_sent_prefix_from_counting_as_cached() {
    let rates = rates(1.0, 4.0, Some(0.1), None);
    let price = |usage: &TokenUsage| rates.estimate(usage);
    let case = two_stale(1_000, 1_000, 5_000, 5);
    let cut = |observation: &CacheObservation| {
        (
            case.plan(&Economics::new(
                Some(&price),
                Some(observation),
                false,
                0,
                1,
            ))
            .cut,
            case.plan(&Economics::new(None, Some(observation), false, 0, 1))
                .cut,
        )
    };
    let mut observation = CacheObservation::default();
    for _ in 0..5 {
        observation.record(&layout(12_000), &usage(12_000, 0, 0));
        observation.record(&layout(12_000), &TokenUsage::default());
        assert_eq!(cut(&observation), (5, 5));
    }
    observation.record(&layout(12_000), &usage(2_000, 10_000, 0));
    assert_eq!(cut(&observation), (5, 5));
    assert_eq!(
        observation,
        CacheObservation {
            writes: false,
            tokens_permille: Some(1_000),
            lifetime_secs: None,
        }
    );
}

#[test]
fn observations_learn_cache_writes_and_the_token_ratio() {
    let mut observation = CacheObservation::default();
    observation.record(&layout(10_000), &usage(5_000, 5_000, 4_000));
    assert_eq!(observation.tokens_permille, Some(1_400));
    assert!(observation.writes);
}

#[test]
fn a_request_digest_matches_the_prefix_digest_where_the_request_ended_and_fits_javascript() {
    let hashes = [u64::MAX, 1, u64::MAX - 1, 3];
    let prefixes = prefix_digests(&hashes);
    assert_eq!(prefixes.last(), Some(&request_digest(&hashes)));
    assert_eq!(prefixes.get(1), Some(&request_digest(&hashes[..2])));
    assert_ne!(prefixes.get(1), prefixes.get(2));
    assert!(prefixes.iter().all(|digest| *digest < 1 << 53));
}

#[test]
fn an_edited_file_is_shown_again_only_when_the_cut_removes_its_last_snapshot() {
    let edited = ContextEntryState::Edited;
    let case = Case {
        tokens: vec![100, 100, 1_000, 100, 100, 1_000, 100],
        slots: slots(7, &[(2, 0), (5, 2)]),
        entries: vec![
            file("a", Superseded, Some("m1")),
            file("a", edited, Some("m2")),
            file("b", Superseded, Some("m2")),
            file("b", edited, Some("m3")),
        ],
        reusable: 7,
        opaque_reasoning: None,
        drops: vec![0, 0, 0, 0, 10],
    };
    let a = estimate_text_tokens("a Edited") + ITEM_OVERHEAD_TOKENS;
    let b = estimate_text_tokens("b Edited") + ITEM_OVERHEAD_TOKENS;
    assert_eq!(
        case.cleanups(),
        [(2, 2_010, a + b), (4, 1_010, b), (5, 1_000, b), (7, 0, 0)]
    );
    assert_eq!(
        rebuild_with(case.entries, &case.slots, 4, 7),
        [
            file("a", Superseded, Some("m1")),
            file("a", edited, Some("m2")),
            ContextEntry {
                state: Current,
                anchor: Some(MessageId::new("latest")),
                ..file("b", edited, Some("m3"))
            },
        ]
    );
}

#[test]
fn an_edited_file_is_shown_again_when_the_cut_keeps_only_an_older_snapshot() {
    let edited = ContextEntryState::Edited;
    let case = Case {
        tokens: vec![100, 1_000, 100, 100, 100, 1_000, 100],
        slots: slots(7, &[(1, 0), (5, 1)]),
        entries: vec![
            file("a", Superseded, Some("m1")),
            file("a", Superseded, Some("m2")),
            file("a", edited, Some("m3")),
        ],
        reusable: 4,
        opaque_reasoning: None,
        drops: Vec::new(),
    };
    let plain = estimate_text_tokens("a Edited") + ITEM_OVERHEAD_TOKENS;
    let marked = estimate_text_tokens(&format!("a Edited\n{FILE_REPLACED}")) + ITEM_OVERHEAD_TOKENS;
    assert_eq!(case.cleanups(), [(1, 2_000, plain), (4, 1_000, marked)]);
    assert_eq!(
        rebuild_with(case.entries, &case.slots, 4, 4),
        [
            file("a", Superseded, Some("m1")),
            ContextEntry {
                state: Current,
                anchor: Some(MessageId::new("latest")),
                ..file("a", edited, Some("m3"))
            },
        ]
    );
}

#[test]
fn compaction_shows_edited_files_as_current() {
    let entries = [
        file("a", Superseded, Some("m1")),
        file("a", ContextEntryState::Edited, Some("m2")),
    ];
    assert_eq!(
        compacted(entries, &|_| false, &HashSet::new(), &[], 1),
        [ContextEntry {
            state: Current,
            anchor: None,
            ..file("a", ContextEntryState::Edited, Some("m2"))
        }]
    );
}

fn read_of_open_file(read: usize, dropped: usize, after: usize) -> Case {
    Case {
        tokens: vec![100, read, after],
        slots: slots(3, &[]),
        entries: Vec::new(),
        reusable: 3,
        opaque_reasoning: None,
        drops: vec![0, dropped, 0],
    }
}

#[test]
fn dropping_a_read_of_an_open_file_is_a_cleanup_priced_like_the_others() {
    let rates = rates(1.0, 4.0, Some(0.1), None);
    let price = |usage: &TokenUsage| rates.estimate(usage);
    let priced = economics(Some(&price));
    assert_eq!(read_of_open_file(20_000, 19_000, 100).plan(&priced).cut, 1);
    assert_eq!(
        read_of_open_file(20_000, 19_000, 20_000).plan(&priced).cut,
        3
    );
    let before_reasoning = Case {
        opaque_reasoning: Some(1),
        ..read_of_open_file(20_000, 19_000, 100)
    };
    assert_eq!(before_reasoning.plan(&priced).cut, 3);
}

#[test]
fn dropping_unsent_reads_of_open_files_can_avoid_compaction() {
    let rates = rates(1.0, 4.0, Some(0.1), None);
    let price = |usage: &TokenUsage| rates.estimate(usage);
    let priced = economics(Some(&price));
    let estimate = || CompactionEstimate {
        kept_tokens: 100,
        result_tokens: 1_000,
        summary_tokens: 500,
    };
    let unsent = |dropped| Case {
        reusable: 2,
        drops: vec![0, 0, dropped],
        ..read_of_open_file(1_000, 0, 10_000)
    };
    assert_eq!(
        pressured(&unsent(9_000), &priced, 5_000, estimate()),
        Plan {
            cut: 2,
            compact: false
        }
    );
    assert!(pressured(&unsent(0), &priced, 5_000, estimate()).compact);
}

#[test]
fn a_cleanup_never_runs_only_to_remove_context_usage() {
    let rates = rates(1.0, 4.0, Some(0.1), None);
    let price = |usage: &TokenUsage| rates.estimate(usage);
    let priced = economics(Some(&price));
    let usage = |anchor| ContextEntry {
        source: ContextSource::Usage,
        ..file("usage", Superseded, Some(anchor))
    };
    let case = Case {
        tokens: vec![100, 5_000, 20, 400, 20, 400],
        slots: slots(6, &[(2, 0), (4, 1)]),
        entries: vec![usage("m1"), usage("m2")],
        reusable: 5,
        opaque_reasoning: None,
        drops: Vec::new(),
    };
    assert_eq!(case.plan(&priced).cut, 5);

    let with_stale_file = Case {
        slots: slots(6, &[(1, 0), (2, 1), (4, 2)]),
        entries: vec![file("a", Superseded, Some("m0")), usage("m1"), usage("m2")],
        ..case
    };
    assert_eq!(with_stale_file.cleanups(), [(1, 5_040, 0), (5, 0, 0)]);
    assert_eq!(with_stale_file.plan(&priced).cut, 1);
}
