# tasklet documentation

These guides describe `tasklet` 0.8.0. The [API reference on docs.rs](https://docs.rs/tasklet)
documents every type and method; the guides explain how the parts work together.

| Guide | Covers |
|---|---|
| [Writing tasks with the attribute macros](macros.md) | `#[tasklet::step]`, `#[tasklet::task]` and `#[tasklet::main]`, typed values between steps, resources, conditional and optional steps, the `Scheduler` front end and the checks it runs at start-up. Start here for new projects |
| [Tasks and steps](tasks-and-steps.md) | Building tasks, writing async steps, step results and error reasons, the step context, blackboards, typed and type-erased values, timeouts, retries, parallel steps, lifecycle callbacks |
| [Scheduling and concurrency](scheduling.md) | Cron expressions and helpers, one-shot tasks (`once`, `at`), timezones, the scheduler loop, overlapping and late runs, concurrency limits and pools, adding tasks before and during a run |
| [Control and shutdown](control-and-shutdown.md) | The scheduler handle, pause, resume, trigger, cancel and remove, cooperative cancellation, the grace period, graceful shutdown |
| [Observability](observability.md) | Task snapshots, run history and timing, live step states, the event stream, serde support, logging, tracing spans, metrics |
| [Testing](testing.md) | Running a step, a pipeline or a task once in a test with `tasklet::testing::TestRun` |
| [Migration guide](MIGRATION.md) | Code changes for each breaking release, starting with 0.7.x to 0.8.0 |

Runnable programs are in the [`examples`](../examples) folder. Run one with
`cargo run --example <name>`, for example `cargo run --example simple_example`. The
examples that use the attribute macros need the feature:
`cargo run --example macros_app --features macros`.
