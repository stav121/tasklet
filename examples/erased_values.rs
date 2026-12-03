//! Type-erased run values: move a value from one task's run into another task's run
//! without naming its type, as an orchestrator does when it hands one node's output to
//! the next node.
//!
//! Run with `cargo run --example erased_values`.

use std::borrow::Cow;
use tasklet::step::{RunValue, Step, StepSignature, TypeRef};
use tasklet::task::{StepFuture, TaskContext, TaskStepStatusOk};
use tasklet::testing::TestRun;

struct Rows(Vec<u32>);

/// Produces `Rows`.
struct Extract;

impl Step for Extract {
    fn name(&self) -> Cow<'static, str> {
        "extract".into()
    }
    fn signature(&self) -> Option<StepSignature> {
        Some(StepSignature::new().writes::<Rows>())
    }
    fn call(&mut self, ctx: TaskContext) -> StepFuture {
        Box::pin(async move {
            ctx.set_value(Rows(vec![3, 1, 2]));
            Ok(TaskStepStatusOk::Success)
        })
    }
}

/// Reads `Rows`.
struct Load;

impl Step for Load {
    fn name(&self) -> Cow<'static, str> {
        "load".into()
    }
    fn signature(&self) -> Option<StepSignature> {
        Some(StepSignature::new().reads::<Rows>())
    }
    fn call(&mut self, ctx: TaskContext) -> StepFuture {
        Box::pin(async move {
            let count = ctx.with_value(|rows: &Rows| rows.0.len()).unwrap_or(0);
            println!("load: writing {count} rows");
            Ok(TaskStepStatusOk::Success)
        })
    }
}

#[tokio::main]
async fn main() {
    // The orchestrator only knows the step signatures, not the types themselves.
    let outputs = Extract.signature().unwrap().output();
    let first = TestRun::new().run_step(Extract).await.unwrap();

    // Collect the producer's outputs type-erased.
    let carried: Vec<RunValue> = outputs
        .iter()
        .filter_map(|ty: &TypeRef| first.erased_value(ty))
        .collect();
    println!("carrying {:?}", carried);

    // Seed them into the consumer's run; `Load` reads them by type.
    let mut run = TestRun::new();
    for value in carried {
        run = run.erased_value(value);
    }
    let second = run.run_step(Load).await.unwrap();
    println!("load: {:?}", second.outcome());
}
