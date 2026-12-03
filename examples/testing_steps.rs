//! `tasklet::testing::TestRun`: run a step, a pipeline or a task once, with the values
//! and resources it needs, and inspect the result. In a real project this code lives in
//! `#[tokio::test]` functions; here it runs from `main` so the output is visible.
//!
//! Run with `cargo run --example testing_steps --features macros`.

use tasklet::prelude::*;
use tasklet::testing::TestRun;
use tasklet::{RunOutcome, TaskError};

struct TaxRate(u32);

#[derive(Clone, Debug, PartialEq)]
struct Net(u32);

#[derive(Clone, Debug, PartialEq)]
struct Gross(u32);

#[tasklet::step]
async fn add_tax(net: &Net, rate: Shared<TaxRate>) -> StepResult<Gross> {
    if net.0 == 0 {
        return Err(StepError::permanent("nothing to tax"));
    }
    Ok(Gross(net.0 + net.0 * rate.0 / 100))
}

#[tasklet::step]
async fn total() -> StepResult<Net> {
    Ok(Net(250))
}

#[tasklet::task(daily_at = "06:00", name = "invoicing")]
fn invoicing() -> Pipeline {
    Pipeline::new().step(total).step(add_tax)
}

#[tasklet::main]
async fn main() {
    // One step, with its input value and resource.
    let report = TestRun::new()
        .value(Net(100))
        .resource(TaxRate(24))
        .run_step(add_tax)
        .await
        .unwrap();
    assert_eq!(report.value::<Gross>(), Some(Gross(124)));
    println!(
        "add_tax: {:?} -> {:?}",
        report.outcome(),
        report.value::<Gross>()
    );

    // A failing step: the report carries the reason, and a permanent error is not
    // retried.
    let report = TestRun::new()
        .value(Net(0))
        .resource(TaxRate(24))
        .run_step(add_tax)
        .await
        .unwrap();
    assert_eq!(report.outcome(), RunOutcome::Failed);
    println!(
        "add_tax with 0: {:?}, error {:?}, attempts {}",
        report.outcome(),
        report.error(),
        report.steps()[0].attempts
    );

    // A whole `#[tasklet::task]`, ignoring its schedule.
    let report = TestRun::new()
        .resource(TaxRate(10))
        .run(invoicing)
        .await
        .unwrap();
    println!(
        "invoicing: {:?} -> {:?}",
        report.outcome(),
        report.value::<Gross>()
    );

    // The start-up checks: the resource is missing.
    let missing = TestRun::new().run(invoicing).await;
    assert!(matches!(missing, Err(TaskError::MissingResource { .. })));
    println!("without the resource: {}", missing.unwrap_err());
}
