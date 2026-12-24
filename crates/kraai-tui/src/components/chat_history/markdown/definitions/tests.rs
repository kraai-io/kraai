use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use comrak::{Arena, Options, parse_document};

use super::*;

#[test]
fn a_definition_is_not_copied_past_comraks_limit() {
    let definition = Definition {
        url: "u".repeat(30_000),
        title: String::new(),
    };
    let definitions = Definitions::from([(Label::Link("a".into()), definition)]);
    let known = [&definitions];
    let known = Known(&known);
    let looked_up = Mutex::default();
    let copies = AtomicUsize::new(0);
    let resolve = |reference: BrokenLinkReference<'_>| {
        let link = known.resolve(&reference, &looked_up);
        copies.fetch_add(usize::from(link.is_some()), Ordering::Relaxed);
        link
    };
    let mut options = Options::default();
    options.parse.broken_link_callback = Some(Arc::new(resolve));
    let arena = Arena::new();

    parse_document(&arena, &"[a] ".repeat(20), &options);

    assert_eq!(copies.load(Ordering::Relaxed), 3);
}
