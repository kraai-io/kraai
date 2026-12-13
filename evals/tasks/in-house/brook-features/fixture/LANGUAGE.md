# Brook

Brook is a small dynamically typed scripting language. `brook::run(source)` runs a script and returns everything it printed, or the first error. `cargo run -- script.brook` does the same from the command line.

```
fn fib(n) {
    if n < 2 { return n; }
    return fib(n - 1) + fib(n - 2);
}

let results = [];
let i = 0;
while i < 10 {
    push(results, fib(i));
    i = i + 1;
}
print("fib:", results);
```

## Values

| Type | Examples | Notes |
|---|---|---|
| `nil` | `nil` | |
| `bool` | `true`, `false` | |
| `int` | `0`, `42` | 64-bit signed. Overflow is an error. |
| `str` | `"hi\n"` | Escapes: `\n`, `\t`, `\"`, `\\`. Indexing and `len` count characters. |
| `list` | `[1, "a", [2]]` | Mutable and shared by reference. |
| `fn` | `print`, `fib` | Builtins and user functions. |

`print` and `str` show strings as-is at the top level and quoted inside lists: `print("a", ["a"])` prints `a ["a"]`. Functions print as `<fn name>` and builtins as `<builtin name>`.

## Statements

- `let name = expr;` declares a variable in the current scope. Redeclaring a name in the same scope replaces it.
- `name = expr;` and `list[i] = expr;` assign. Assigning to an undeclared variable is an error.
- `if cond { ... } else if cond { ... } else { ... }` and `while cond { ... }`. Conditions must be bools. Every block gets its own scope.
- `fn name(a, b) { ... }` declares a function in the current scope. `return expr;` or `return;` leaves it, and falling off the end returns `nil`. `return` outside a function is a syntax error.
- Any expression followed by `;`.
- `#` starts a comment that runs to the end of the line.

Functions are called with exactly as many arguments as they have parameters. A call runs in a new scope whose parent is the global scope, so a function sees globals and its own parameters, nothing else. Calls nest at most 200 deep.

## Expressions

From lowest to highest precedence:

| Operators | Operands |
|---|---|
| `\|\|` | bools, short-circuits |
| `&&` | bools, short-circuits |
| `==` `!=` | anything. Lists compare by contents, functions by identity, different types are never equal |
| `<` `<=` `>` `>=` | two ints or two strs |
| `+` `-` | ints. `+` also concatenates two strs or two lists into a new one |
| `*` `/` `%` | ints. `/` truncates toward zero. Dividing by zero is an error |
| `-` `!` (prefix) | int, bool |
| `f(args)` `x[i]` | calls and indexing. Indexes must be ints from 0 to `len - 1` |

## Builtins

| Builtin | |
|---|---|
| `print(...)` | prints its arguments separated by spaces, then a newline |
| `len(x)` | length of a list or str |
| `push(list, x)`, `pop(list)` | append, and remove and return the last item |
| `str(x)` | the text `print` would show |
| `int(x)` | an int, or a str parsed as one |
| `type(x)` | `"nil"`, `"bool"`, `"int"`, `"str"`, `"list"`, or `"fn"` |
| `range(end)`, `range(start, end)` | list of ints from `start` (default 0) up to but not including `end` |
| `join(list, sep)`, `split(str, sep)` | |
| `contains(x, item)` | list membership, or substring for strs |
| `sort(list)` | sorts a list of ints or a list of strs in place |
| `abs(n)`, `min(...)`, `max(...)` | ints only |
| `assert(cond)`, `assert(cond, message)` | errors when `cond` is false |

## Errors

Errors display as `syntax error at LINE:COLUMN: message` or `runtime error at LINE:COLUMN: message`. Lines and columns start at 1 and count characters. A runtime error points at the operator for unary and binary operations, the `(` of a call, the `[` of an index, the name of an undefined variable, and the `if` or `while` keyword for a bad condition. Output printed before an error is discarded.

## Not implemented yet

These are designed but not built.

### Maps

`{"a": 1, "b": [2]}` is a map literal and `{}` is an empty map. Keys are always strs. A non-str key is a runtime error, `map keys must be strs, found int`, at the key in a literal or at the `[` when indexing. Later duplicate keys in a literal overwrite earlier ones. Maps are mutable and shared by reference, like lists.

- `m["k"]` reads a key. A missing key is a runtime error at the `[`: `key "k" not found`.
- `m["k"] = v;` inserts or replaces.
- `len(m)` counts entries, `contains(m, "k")` checks for a key, and `keys(m)` returns a new list of the keys in sorted order.
- `type(m)` is `"map"`. Maps are equal when they have the same keys with equal values.
- Maps print with their keys sorted, like `{"a": 1, "b": [2]}`, and `{}` when empty.

### For loops, break, and continue

`for name in expr { ... }` loops over a list's items, a str's characters, or a map's keys in sorted order. It loops over a snapshot taken when the loop starts, so changing the list or map inside the loop doesn't change which items it visits. Each iteration runs in a new scope where `name` holds the current item. Anything else is a runtime error at `for`: `cannot iterate over int`.

`break;` leaves the innermost `while` or `for` loop and `continue;` skips to its next iteration. Using either outside a loop is a syntax error at the keyword: `break outside loop` or `continue outside loop`. A function body is not inside a loop, even when the function is declared in one.

### Closures

`fn (a, b) { ... }` is a function expression. Functions, both declared and anonymous, capture the scope they're created in, so they can read and assign the variables around them, and those variables live as long as the function does. A function expression prints as `<fn>`. Calling a function with the wrong number of arguments still reports its name, or `<fn>` for a function expression: `` `<fn>` expects 1 argument, got 2 ``.

A statement that starts with `fn` followed by a name is a declaration. Otherwise it's an expression statement.

### Compound assignment

`x += e;` works like `x = x + e;`, and likewise `-=`, `*=`, `/=`, and `%=`. They work on variables and on list and map indexes. The target's parts are evaluated once: in `items[next()] += 1;`, `next` is called once. Errors from the operator point at the compound operator. `m["k"] += 1;` on a missing key is the usual missing-key error.
