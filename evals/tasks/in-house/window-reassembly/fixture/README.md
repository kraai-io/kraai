# window-reassembly

Puts out-of-order packets back in sequence. Sequence numbers are `u16` and wrap, so a packet's position is its distance ahead of the next expected number, mod 65536.

`Reassembler::new(first, window)` expects `first` next. `window` must be 1 through 32768, anything else is `InvalidWindow(window)`.

`push(seq, payload)` depends on the distance:

- 0: delivers the packet, then every buffered packet that's now in sequence, and advances past all of them.
- 1 to `window - 1`: buffers it and returns nothing. If that number is already buffered, the first payload wins.
- `window` to 32767: `OutsideWindow(seq)`.
- 32768 and up: it's behind the stream, a duplicate or a long-lost packet, and is ignored.

Ignored and rejected packets change nothing. `expected` is the next expected number and `buffered` counts distinct waiting packets.
