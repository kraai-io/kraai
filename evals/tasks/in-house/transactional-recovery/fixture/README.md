# transactional-recovery

An append-only key-value journal with optimistic transactions, idempotent retries, and checkpoints. The on-disk format is whatever `encode_transaction` writes, and it must stay byte-compatible.

## Versions

There's one global revision, starting at 0. A successful transaction bumps it by exactly one and sets the version of every key it writes to the new revision. A delete writes a tombstone, so a deleted key (even one that never existed) still has a version. `get` and `snapshot` only show present values. `version` includes tombstones, and `None` means the key was never written.

Keys and values can be any string, empty ones included.

## Commit

`commit` handles retries before anything else. If a transaction with the same ID has already committed, including one that came from a checkpoint:

- An identical transaction (same checks and writes, in the same order) returns the original revision with `applied: false` and changes nothing.
- Anything else returns `IdConflict(id)`, even if its checks would fail.

A new ID checks its preconditions in order against the state before any of its writes. A `Check` passes when the key's `version` equals the expected one, and the first mismatch is `Stale { key, expected, actual }`. Then the writes apply in order, so the last write to a key wins. Transactions with no writes, or nothing at all, still bump the revision and reserve their ID. A failed transaction changes nothing, including the bytes, and doesn't reserve its ID.

Each new commit appends exactly one frame. Retries and errors append nothing.

## Checkpoints and reopening

`checkpoint` captures everything needed to carry on exactly as before: tombstone versions and every committed ID with its transaction and revision. It doesn't change the journal. A checkpoint can be reused to start several independent journals.

`Journal::open(checkpoint, tail)` starts from the checkpoint, or from empty, and replays the frames in `tail` with the same rules as `commit`. Stale checks and ID conflicts in the tail are errors. Identical retries are kept in `bytes()` but don't apply again. `bytes()` only covers the tail passed to `open` plus later commits, never what came before the checkpoint.

A tail can end in an interrupted write: a partial length header, or a frame whose payload runs past the end. That frame is dropped entirely, from both state and `bytes()`, even if some of its operations are complete, so later appends still read back correctly. A complete frame that doesn't decode is `InvalidRecord { offset }`, with the frame's start offset in the tail. That covers unknown tags, bad UTF-8, missing fields, impossible lengths, and leftover payload bytes. A bad complete frame is always an error, even if a partial frame follows it. A frame is fully decoded before any of it applies.
