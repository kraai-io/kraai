use super::*;
use kraai_types::MessageContent;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

struct Resolver(AtomicUsize);

#[async_trait::async_trait]
impl ImageResolver for Resolver {
    async fn resolve(&self, _image: &ImageAttachment) -> Result<Vec<u8>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(vec![1, 2, 3])
    }
}

fn image() -> ImageAttachment {
    ImageAttachment {
        id: "a".repeat(64),
        mime_type: "image/png".into(),
        width: 1,
        height: 1,
        byte_length: 3,
    }
}

fn message(images: Vec<ImageAttachment>) -> ConversationItem {
    ConversationItem::User {
        content: MessageContent(
            images
                .into_iter()
                .map(|image| ContentPart::Image { image })
                .collect(),
        ),
    }
}

#[tokio::test]
async fn resolution_requires_resolver_and_preserves_deduplication() {
    let messages = vec![message(vec![image(), image()])];
    assert!(
        ResolvedImages::resolve(&messages, &ProviderRequestContext::default())
            .await
            .is_err()
    );
    let resolver = Arc::new(Resolver(AtomicUsize::new(0)));
    let context = ProviderRequestContext::default().with_image_resolver(resolver.clone());
    let resolved = ResolvedImages::resolve(&messages, &context).await.unwrap();
    assert_eq!(
        resolved.data_url(&image()).unwrap(),
        "data:image/png;base64,AQID"
    );
    assert_eq!(resolver.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn conflicting_metadata_and_request_limits_fail() {
    let resolver = Arc::new(Resolver(AtomicUsize::new(0)));
    let context = ProviderRequestContext::default().with_image_resolver(resolver);
    let mut conflicting = image();
    conflicting.width = 2;
    for images in [vec![image(), conflicting], vec![image(); 33]] {
        assert!(
            ResolvedImages::resolve(&[message(images)], &context)
                .await
                .is_err()
        );
    }
    let mut large = image();
    large.byte_length = MAX_REQUEST_IMAGE_BYTES + 1;
    assert!(
        ResolvedImages::resolve(&[message(vec![large])], &context)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn aggregate_limits_reject_before_loading_any_image() {
    let resolver = Arc::new(Resolver(AtomicUsize::new(0)));
    let context = ProviderRequestContext::default().with_image_resolver(resolver.clone());
    let mut large = image();
    large.byte_length = kraai_execution_types::image::MAX_IMAGE_BYTES as u64;
    assert!(
        ResolvedImages::resolve(&[message(vec![large; 4])], &context)
            .await
            .is_err()
    );
    assert_eq!(resolver.0.load(Ordering::SeqCst), 0);
}

#[test]
fn unsupported_models_reject_images_but_accept_text() {
    let model = ModelId::new("text-only");
    assert!(validate_image_support(&[message(vec![image()])], &model, false).is_err());
    assert!(validate_image_support(&[message(vec![image()])], &model, true).is_ok());
    assert!(
        validate_image_support(
            &[ConversationItem::User {
                content: "hello".into()
            }],
            &model,
            false
        )
        .is_ok()
    );
}

#[derive(Default)]
struct Overlapping {
    active: AtomicUsize,
    most: AtomicUsize,
}

#[async_trait::async_trait]
impl ImageResolver for Overlapping {
    async fn resolve(&self, image: &ImageAttachment) -> Result<Vec<u8>> {
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.most.fetch_max(active, Ordering::SeqCst);
        let index = u8::from_str_radix(&image.id[62..], 16)?;
        for _ in index..32 {
            tokio::task::yield_now().await;
        }
        self.active.fetch_sub(1, Ordering::SeqCst);
        ensure!(image.width == 1, "image {index} failed");
        Ok(vec![index; image.byte_length as usize])
    }
}

fn numbered(count: u8) -> Vec<ImageAttachment> {
    (0..count)
        .map(|index| ImageAttachment {
            id: format!("{index:064x}"),
            byte_length: u64::from(index) + 1,
            ..image()
        })
        .collect()
}

#[tokio::test]
async fn overlapping_reads_are_bounded_and_keep_each_image_with_its_bytes() {
    let resolver = Arc::new(Overlapping::default());
    let context = ProviderRequestContext::default().with_image_resolver(resolver.clone());
    let images = numbered(32);
    let mut reversed = images.clone();
    reversed.reverse();
    let resolved = ResolvedImages::resolve(&[message(reversed)], &context)
        .await
        .unwrap();
    for (index, image) in images.iter().enumerate() {
        let expected = STANDARD.encode(vec![index as u8; index + 1]);
        assert_eq!(
            resolved.data_url(image).unwrap(),
            format!("data:image/png;base64,{expected}")
        );
    }
    assert_eq!(resolver.most.load(Ordering::SeqCst), CONCURRENT_IMAGE_READS);
}

#[tokio::test]
async fn overlapping_failures_report_the_first_image() {
    let context =
        ProviderRequestContext::default().with_image_resolver(Arc::new(Overlapping::default()));
    let mut images = numbered(8);
    for index in [1, 2, 7] {
        images[index].width = 2;
    }
    let error = ResolvedImages::resolve(&[message(images)], &context)
        .await
        .err()
        .unwrap();
    assert_eq!(error.to_string(), "image 1 failed");
}
