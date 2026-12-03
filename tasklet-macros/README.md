# tasklet-macros

Attribute macros for [tasklet](https://crates.io/crates/tasklet): `#[tasklet::step]`,
`#[tasklet::task]` and `#[tasklet::main]`.

Do not depend on this crate directly. Enable tasklet's `macros` feature instead; the
generated code refers to items in `tasklet` that are not part of a stable API on their
own.

```toml
[dependencies]
tasklet = { version = "0.8", features = ["macros"] }
```

Documentation and examples are in the tasklet crate and its
[guide to the attribute macros](https://github.com/stav121/tasklet/blob/main/docs/macros.md).

License: MIT.
