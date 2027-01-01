use kraai_execution_types::image::ImageBounds;

use super::*;

const LIMITS: ImageLimits = ImageLimits {
    count: 8,
    bytes: 1000,
    each: None,
};

fn message(index: usize, sizes: &[u64]) -> ConversationItem {
    ConversationItem::User {
        content: MessageContent(
            sizes
                .iter()
                .enumerate()
                .map(|(part, bytes)| ContentPart::Image {
                    image: kraai_execution_types::ImageAttachment {
                        id: format!("{:064x}", index * 100 + part),
                        mime_type: "image/png".into(),
                        width: 1,
                        height: 1,
                        byte_length: *bytes,
                    },
                })
                .collect(),
        ),
    }
}

fn limited(messages: &[&[u64]], limits: ImageLimits) -> (ProviderRequest, Vec<usize>) {
    let mut request = ProviderRequest {
        measured: None,
        options: Default::default(),
        messages: messages
            .iter()
            .enumerate()
            .map(|(index, sizes)| message(index, sizes).into())
            .collect(),
        script_tool: None,
    };
    let changed = omit_old_images(&mut request, limits);
    (request, changed)
}

fn images(request: &ProviderRequest) -> Vec<u64> {
    request
        .messages
        .iter()
        .filter_map(|item| image_content(item))
        .flat_map(MessageContent::images)
        .map(|image| image.byte_length)
        .collect()
}

#[test]
fn a_request_at_the_limit_keeps_every_image() {
    let (request, changed) = limited(&[&[1][..]; 8], LIMITS);
    assert_eq!(images(&request).len(), 8);
    assert!(changed.is_empty());
}

#[test]
fn a_growing_request_changes_what_it_already_sent_once_per_batch() {
    let requests: Vec<_> = (1..=40)
        .map(|count| limited(&vec![&[1][..]; count], LIMITS).0)
        .collect();
    let rewritten = requests
        .windows(2)
        .filter(|pair| {
            let [before, after] = pair else {
                return false;
            };
            !after.messages.starts_with(&before.messages)
        })
        .count();
    assert_eq!(rewritten, 8);
    for request in &requests {
        assert!(images(request).len() <= LIMITS.count);
    }
    let last = requests.last().unwrap();
    assert!(last.messages.first().is_some_and(|message| {
        message
            .display_text()
            .contains("kraai-view-image --attachment")
    }));
}

#[test]
fn total_size_is_limited_too() {
    let (request, changed) = limited(&[&[400], &[300], &[200], &[300]], LIMITS);
    assert_eq!(images(&request), [300, 200, 300]);
    assert_eq!(changed, [0]);
    let (request, _) = limited(&[&[400], &[100], &[900]], LIMITS);
    assert_eq!(images(&request), [100, 900]);
}

#[test]
fn a_resized_image_counts_as_the_largest_copy_it_may_become() {
    let within = |side| ImageLimits {
        each: Some(ImageBounds { side, bytes: 400 }),
        ..LIMITS
    };
    let messages = [&[10][..]; 4];
    assert_eq!(images(&limited(&messages, within(1)).0).len(), 4);
    let (request, changed) = limited(&messages, within(0));
    assert_eq!(images(&request).len(), 2);
    assert_eq!(changed, [0, 1]);
}

#[test]
fn an_image_that_never_fits_leaves_the_others_alone() {
    let (request, changed) = limited(&[&[10], &[1001], &[20]], LIMITS);
    assert_eq!(images(&request), [10, 20]);
    assert_eq!(changed, [1]);
}

#[test]
fn a_limit_of_one_shows_the_newest_image() {
    let limits = ImageLimits { count: 1, ..LIMITS };
    let (request, changed) = limited(&[&[1, 2], &[3]], limits);
    assert_eq!(images(&request), [3]);
    assert_eq!(changed, [0]);
}
