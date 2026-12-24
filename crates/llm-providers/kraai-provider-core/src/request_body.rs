use bytes::Bytes;
use color_eyre::eyre::Result;
use serde::{Serialize, Serializer, ser::SerializeMap};
use serde_json::{Map, Value};

struct RequestBody<'a, T> {
    body: &'a Map<String, Value>,
    field: &'a str,
    items: &'a T,
}

impl<T: Serialize> Serialize for RequestBody<'_, T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.body.len()))?;
        for (key, value) in self.body {
            if key == self.field {
                map.serialize_entry(key, self.items)?;
            } else {
                map.serialize_entry(key, value)?;
            }
        }
        map.end()
    }
}

/// Writes `items` in place of `field`, so a long history never becomes a [`Value`].
pub fn encode_request_body(
    body: &Map<String, Value>,
    field: &str,
    items: &impl Serialize,
) -> Result<Bytes> {
    Ok(serde_json::to_vec(&RequestBody { body, field, items })?.into())
}

#[cfg(test)]
mod tests;
