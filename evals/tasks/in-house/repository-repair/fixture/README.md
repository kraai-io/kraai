# repository-repair

Maps request targets like `/docs/guide/?download=1` to files on disk. A `Router` has default `Settings` and a list of `Mount`s, each with a path prefix and optional overrides.

## Resolving a target

`Router::resolve(target, request)` goes through these steps, and the first failure is the error:

1. Split the target at the first `?`. `query` is `None` without a `?` and `Some("")` for a bare `?`. The query is returned byte for byte and never decoded or validated.
2. The path must start with `/` and contain no `#`, or it's `InvalidTarget`.
3. Percent-decode the path once. A malformed escape is `InvalidEscape` and decoded bytes that aren't UTF-8 are `InvalidUtf8`. `%25` becomes `%` and stays that way. `%2F` becomes a real `/`.
4. A decoded NUL, backslash, or `..` segment is `UnsafePath`.
5. Collapse repeated slashes and drop `.` segments.

## Mounts and settings

The mount with the longest prefix that matches the normalized path on a segment boundary wins, so `/docs` matches `/docs` and `/docs/a` but not `/docsets`. `/` matches every path. Between equal prefixes, the one declared first wins. With no match there's no mount and only the defaults apply.

Each setting resolves on its own: the request's value if it set one, else the mount's, else the default. A `cache_seconds` of 0 is a real value.

## Asset path

Remove the mount prefix from the normalized path, then join what's left under the effective root with single slashes. If nothing is left, or the decoded path ended in `/`, append the effective index.

Callers only pass valid configuration: prefixes and roots are normalized absolute paths with no trailing slash (except `/` itself), and the index is a plain file name.
