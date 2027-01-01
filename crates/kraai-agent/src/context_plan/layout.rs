use kraai_persistence::RequestLayout;
use kraai_provider_core::{ProviderRequest, RequestItem};
use kraai_types::MessageId;

/// FNV-1a, so hashes stored by one build still match those of the next.
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn bytes(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 ^= u64::from(*byte);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }

    fn value(&mut self, value: &impl serde::Serialize) -> bool {
        serde_json::to_writer(&mut *self, value).is_ok()
    }
}

impl std::io::Write for Fnv {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.bytes(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The first hash covers what precedes the messages on the wire; one hash follows per message.
pub(crate) fn request_hashes(request: &ProviderRequest) -> Vec<u64> {
    let mut header = Fnv::new();
    let serialized = match &request.script_tool {
        Some(tool) => {
            header.bytes(&[1]);
            header.value(&(&tool.name, &tool.description))
        }
        None => true,
    } && header.value(&request.options);
    let mut hashes = Vec::with_capacity(request.messages.len().saturating_add(1));
    hashes.push(unmatched_unless(serialized, header.0));
    hashes.extend(request.messages.iter().map(item_hash));
    hashes
}

pub(crate) fn item_hash(item: &RequestItem) -> u64 {
    item.hash_once(|item| {
        let mut hash = Fnv::new();
        let serialized = hash.value(item);
        unmatched_unless(serialized, hash.0)
    })
}

fn unmatched_unless(serialized: bool, hash: u64) -> u64 {
    if serialized {
        hash
    } else {
        ulid::Ulid::generate().random() as u64
    }
}

/// Messages carry digests to clients that read them as JavaScript numbers.
const SAFE_INTEGER: u64 = (1 << 53) - 1;

/// The digest at `n` identifies what precedes the messages and the first `n` messages, so it
/// matches the [`request_digest`] of a request that ended there.
pub(crate) fn prefix_digests(hashes: &[u64]) -> Vec<u64> {
    let mut digest = Fnv::new();
    hashes
        .iter()
        .map(|hash| {
            digest.bytes(&hash.to_le_bytes());
            digest.0 & SAFE_INTEGER
        })
        .collect()
}

pub(crate) fn request_digest(hashes: &[u64]) -> u64 {
    let mut digest = Fnv::new();
    for hash in hashes {
        digest.bytes(&hash.to_le_bytes());
    }
    digest.0 & SAFE_INTEGER
}

pub(crate) fn request_layout(
    request: &ProviderRequest,
    items: Vec<u64>,
    latest: MessageId,
    sent_at: u64,
) -> RequestLayout {
    RequestLayout {
        latest,
        items,
        estimated_tokens: request
            .messages
            .iter()
            .map(RequestItem::estimated_tokens)
            .fold(0, usize::saturating_add),
        observed: false,
        sent_at: Some(sent_at),
    }
}

/// How many leading messages match the earlier request, or none when anything sent before
/// them changed.
pub(crate) fn reusable_items(hashes: &[u64], previous: Option<&RequestLayout>) -> usize {
    previous.map_or(0, |previous| {
        hashes
            .iter()
            .zip(&previous.items)
            .take_while(|(current, previous)| current == previous)
            .count()
            .saturating_sub(1)
    })
}
