# event-stream

An incremental `text/event-stream` decoder. It follows the parsing rules in the HTML Living Standard's server-sent events section: line endings, the BOM, comments, field parsing, data joining, and the `message` default all work the way the standard describes. Fields other than `data`, `event`, and `id` are ignored, `retry` included.

## API

`Decoder::feed` takes chunks of any size, including empty chunks and chunks that split a UTF-8 character or a CRLF, and returns the events completed during that call.

`last_event_id` is the stream's last event ID, initially `None`. It changes as soon as an `id` line ends, even in a block that never dispatches. An empty `id` sets it to `Some("")`, and an `id` containing NUL is ignored. Each event carries the last event ID at the moment it was dispatched.

`finish` ends the stream. It drops any unfinished line and block without dispatching them, but still checks the unfinished line's UTF-8. After `finish`, both `feed` and `finish` return `DecodeError::Finished`.

## Invalid UTF-8

A completed line that isn't valid UTF-8 makes `feed` return `InvalidUtf8`, and events completed earlier in that same call are dropped. A character split across chunks is fine. The error is permanent: every later `feed` or `finish` returns `InvalidUtf8`.
