# Code style

Most style is enforced mechanically by the common tools: rustfmt (see
`rustfmt.toml`), clippy with the `[workspace.lints]` table in `Cargo.toml`,
cargo-deny, and cargo-machete, all run as part of `cargo xtask ci`. If a
style rule can be automated, it belongs in those configurations, not in this
document.

The conventions below are the ones the tools cannot enforce. Examples are
marked ✅ for the convention and ❌ for what to avoid.

## Naming

### Function names

A name says which of four kinds of thing the function is, so a reader knows
what to expect from a call site without opening it.

**Something that does work is a verb phrase**, in the same imperative as its
doc summary: `route`, `resolve_sink`, `format_rerun_hint`, `clean_cargo_env`.
A noun phrase like `desired_links` or `coverage_report` reads as though it
hands back something that already exists, which is the accessor promise
below.

**A predicate is an assertion about its subject**, phrased so the call reads
as a yes/no question: `is_sink()`, `has_ports()`, `may_destroy()`,
`link_exists()`. Not imperative, and never prefixed `check_` or `get_`.

**An accessor is named for the field**: `field_name()` to read and
`set_field_name()` to write, with no `get_`. This is the one case where a
bare noun is right, because nothing is computed.

**Constructors and conversions keep Rust's own conventions**: `new`,
`from_x`, `with_x` to build; `as_x` for a cheap borrow, `to_x` for a copy,
`into_x` to consume.

```rust
fn resolve_channels(rule: &Rule, …) -> Mapping   // ✅ does work
fn may_destroy(…) -> bool                        // ✅ predicate
fn media_class(&self) -> Option<&str>            // ✅ accessor
fn from_props(id: u32, …) -> Option<Self>        // ✅ constructor
```

```rust
fn desired_links(rule: &Rule, …) -> Mapping      // ❌ noun, but does work
fn check_sink(…) -> bool                         // ❌ predicates assert
fn get_media_class(&self) -> Option<&str>        // ❌ `get_` prefix
```

### Abbreviations

Shorten a name by truncating it, never by squeezing the vowels out of it. A
vowel-dropped name cannot be said out loud and hands the reader a puzzle in
exchange for a character or two, while the truncation that keeps a vowel
costs nothing and still reads as a word. This holds for locals and
parameters as much as for the items everyone sees.

```rust
fn write(dest: &mut BytesMut)          // ✅ truncated, still pronounceable
let mesg = queue.pop();                // ✅
let count = frames.len();              // ✅
```

```rust
fn write(dst: &mut BytesMut)           // ❌ vowels squeezed out
let msg = queue.pop();                 // ❌
let cnt = frames.len();                // ❌
```

Two kinds of short name are not this, and both are fine.

A shortening nobody expands when reading has become the word itself: `id`,
`len`, `min`, `max`, and a domain's own terms such as `db` for decibels.

And where a word has no truncation that keeps a vowel, the conventional
short form stays, even though its vowels are gone: `src` and `hdr` are what
everyone writes, and `sou` and `hea` would be worse.

## Comments

A comment is a high-level summary of what the code accomplishes, not a
detailed description of exactly what it does.

```rust
// ✅
// Tear down links no rule wants anymore.
for link in stale {
    ...
}
```

```rust
// Loop over the stale links and destroy each one.   // ❌ restates the code
```

When the code's function is obvious from reading it, a comment is probably
not needed. A comment that adds nothing still has to be read, and drifts
out of date as the code changes.

Write comments in plain English. Avoid jargon and abbreviations that the
code itself does not force on the reader.

### Doc comments

A rustdoc comment starts with a one-line summary, followed by a blank
line, followed by whatever a caller needs to use the API: arguments and
return values that need explanation, preconditions, error cases. Describe
how to **use** the item, not how it is implemented.

```rust
// ✅
/// Plan the link changes needed to satisfy the routing rules.
///
/// Call this after every graph change. Returns the links to create and
/// the links to destroy, either of which may be empty.
pub fn plan(&self, graph: &Graph) -> Changes {
```

```rust
/// Plan the link changes by building a HashMap of desired links and
/// diffing it against the current set.                // ❌ implementation
```

### Summary lines

A summary line matches the kind of thing its function is, in the same four
kinds the naming rules use above. The name and the summary agree, so a
verb-named function never opens with a noun.

**A function that does work takes an instruction**, not a description of
what it does to someone else: "Plan the changes…", not "Plans the changes…".

```rust
// ✅
/// Remove the global with this id, along with the objects that depend on
/// it.
pub fn remove(&mut self, id: u32) -> bool {
```

```rust
/// Removes the global with this id, …          // ❌ third person
```

**Constructors and conversions take an instruction too.** `new`, `from_x`,
`as_x`, `to_x`, and `into_x` are verbs, so their summaries read as verbs.
Describe the act of building or converting, not the value handed back — the
return type already says what that is.

```rust
// ✅
/// Build the message type these two bytes name.
pub fn from_bytes(bytes: [u8; 2]) -> Self

/// Convert this type to the two bytes that go on the wire.
pub fn to_bytes(self) -> [u8; 2]
```

```rust
/// The message type these two bytes name.  // ❌ noun, the name is a verb
/// The two bytes naming this type.         // ❌ noun, the name is a verb
```

**Accessors and predicates keep their noun phrases**, because their names
do. An accessor reads "The node's `media.class`." and a predicate reads
"Whether this is a sink device."

```rust
// ✅
/// The node's `media.class`, when it declares one.
fn media_class(&self) -> Option<&str>

/// Whether this is a sink device.
fn is_sink(&self) -> bool
```

## Vertical spacing

### Function bodies

Separate the logical blocks of a function body with blank lines, so that
parse, validate, transform, and return each read as a distinct step:

```rust
// ✅
pub fn parse(text: &str) -> Result<Vec<Rule>, ConfigError> {
    let table = DeTable::parse(text)?;

    let mut routes = None;
    for (key, value) in table.get_ref() {
        ...
    }

    let Some(routes) = routes else {
        return Err(ConfigError::NoRoutes);
    };

    ...

    Ok(rules)
}
```

### Items

Within a struct or enum, separate fields or variants with blank lines
whenever they carry doc comments or attributes; bare fields may be packed
together.

```rust
// ✅
enum ConfigError {
    /// The config file could not be read.
    #[error("failed to read {path}: {source}")]
    Io { ... },

    #[error("config contains no routes")]
    NoRoutes,
}
```

## Avoiding unnecessary nesting

### Early returns

Handle the failing or special case first with an early return and keep the
main path at the top indentation level, rather than nesting the interesting
code inside a success-branch `if`/`match` arm. `let … else` is the natural
form for "destructure or bail":

```rust
// ✅
let Some(routes) = routes else {
    return Err(ConfigError::NoRoutes);
};
let DeValue::Array(entries) = routes.get_ref() else {
    return Err(ConfigError::RoutesType { at });
};
// main path continues unindented with `routes` and `entries` in scope
```

```rust
if let Some(routes) = routes {                 // ❌ success-path nesting
    if let DeValue::Array(entries) = routes.get_ref() {
        // main path is now two levels deep
    }
}
```

### Extracting helper functions

When nesting accumulates anyway, as with a match inside a loop inside a
match, break the inner levels out into helper functions with focused names
(`compile_selector` → `compile_match` → `compile_channel_targets`), so each
function reads at one or two indentation levels and the nesting lives in
the call graph instead of the code layout.

### Free functions over local closures

When a helper is named, meaning it is bound to a `let` and called by name,
write it as a free function and pass what it needs as arguments, rather
than letting a closure capture it from the enclosing scope. A signature
states the helper's inputs and its return type, can carry a doc comment,
and can be tested on its own:

```rust
// ✅
/// Read one of a link's endpoint ids.
fn endpoint(props: &HashMap<String, String>, key: &str) -> Option<u32> {
    props.get(key)?.parse().ok()
}

output_node: endpoint(props, "link.output.node")?,
```

```rust
// ❌ `props` is captured invisibly, and the return type needs a turbofish
let endpoint = |key: &str| props.get(key)?.parse::<u32>().ok();
```

This is about named helpers only. Closures passed directly as arguments to
`filter`, `map`, `retain`, and friends are the idiomatic form and stay as
they are.

## Modules

### Module contents

Code lives in leaf modules. A module that has submodules — `protocol.rs`
beside a `protocol/` directory, or the crate root — carries only its own
documentation, the `mod` declarations, and the `pub use` re-exports that
shape the public API. No types, no functions, no constants, no tests.

Re-exporting is what a parent module is for. It lets a caller write
`protocol::UcnetFrame` while the code stays in a file named for what it does,
so the file layout can change without moving anyone's imports. Declare
submodules privately and re-export what the outside world may touch. A
submodule is itself `pub` only when its name is meant to be part of the
public path, as `resonus::protocol::` is, and a parent with nothing to offer
publicly just declares what it contains.

```rust
// ✅
//! The UCNET wire protocol, with no transport attached.

mod frame;
mod message;

pub use crate::protocol::frame::{UcnetCodec, UcnetFrame};
pub use crate::protocol::message::MessageType;
```

```rust
//! The UCNET wire protocol, with no transport attached.

mod frame;
mod message;

/// How much of an over-long body an error quotes back.
const ERROR_PREVIEW_LEN: usize = 16;      // ❌ a constant in a parent module

pub fn parse(bytes: &[u8]) -> Result<UcnetFrame> {   // ❌ belongs in a leaf
    ...
}
```

### File layout

A module with submodules lives in `modulename.rs` beside its `modulename/`
directory, never in `modulename/mod.rs`. The file is then named for the
module it is, so opening `protocol` by file name finds it, and an editor's
tabs do not fill up with entries that all read `mod.rs`.

```text
✅
src/
├── lib.rs
├── protocol.rs          # the `protocol` module
└── protocol/
    ├── frame.rs
    └── message.rs
```

```text
❌
src/
├── lib.rs
└── protocol/
    ├── mod.rs           # every parent module has the same file name
    ├── frame.rs
    └── message.rs
```

A helper module shared by integration tests is the one exception. Cargo
compiles every `tests/*.rs` into its own test binary, so a helper written as
`tests/mock_device.rs` would be built and run as an empty test target of its
own. Shared helpers stay at `tests/mock_device/mod.rs`, which cargo does not
pick up.

## Visibility

Give every item the narrowest visibility that compiles: private first,
`pub(crate)` when another module needs it, `pub` only for what the crate
offers the outside world. Visibility is a claim about who may depend on
something, so widening it invites dependencies that then have to be kept.

```rust
// ✅
struct PendingLinks(HashSet<(u32, u32)>);   // one module owns it
pub(crate) fn build_link_properties(…)      // the shim calls it
pub enum Event                              // the crate's own interface
```

Never widen visibility to silence a warning.

- **not yet used**: Land this item with the code that uses it.
- **there to serve tests**: move it behind `#[cfg(test)]`, usually into the
  test module itself.

## Imports

### Types

Import types by name and use them unqualified.

```rust
// ✅
use std::path::PathBuf;

fn workspace_root() -> PathBuf { ... }
```

When two imported types would collide, resolve the conflict with an import
alias rather than qualifying one of them at the use site:

```rust
// ✅
use std::fmt::Result as FmtResult;
use std::io::Result;
```

### Functions

Qualify function calls by their module name. Import the module, not the
function, and do not spell out the full path at the call site:

```rust
use std::fs;

let config = fs::read_to_string(path)?;   // ✅
```

```rust
let config = std::fs::read_to_string(path)?;   // ❌ full path at call site

use std::fs::read_to_string;
let config = read_to_string(path)?;            // ❌ bare function import
```
