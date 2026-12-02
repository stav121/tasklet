//! Typed steps, resources, pipelines and the `Scheduler` front end without the
//! attribute macros: a `Step` implemented by hand, and closures.
//!
//! Run with `cargo run --example steps_without_macros`.

use std::borrow::Cow;
use tasklet::prelude::*;
use tasklet::step::StepSignature;
use tasklet::task::StepFuture;

struct Prices(Vec<u32>);

/// A resource: the tax rate in percent.
struct TaxRate(u32);

/// A step written by hand. The signature lets the scheduler check, before starting,
/// that the `TaxRate` resource is registered and that `Prices` is produced earlier.
struct AddTax;

impl Step for AddTax {
    fn name(&self) -> Cow<'static, str> {
        "add tax".into()
    }

    fn signature(&self) -> Option<StepSignature> {
        Some(
            StepSignature::new()
                .reads::<Prices>()
                .uses::<TaxRate>()
                .writes::<u32>(),
        )
    }

    fn call(&mut self, ctx: TaskContext) -> StepFuture {
        Box::pin(async move {
            let rate = ctx.resource::<TaxRate>().map(|r| r.0).unwrap_or(0);
            let net: u32 = ctx
                .with_value(|p: &Prices| p.0.iter().sum())
                .ok_or_else(|| TaskStepStatusErr::error("no prices"))?;
            ctx.set_value(net + net * rate / 100);
            Ok(TaskStepStatusOk::Success)
        })
    }
}

/// A step definition in a plain function, reusable by any task.
struct LoadPrices;

impl Step for LoadPrices {
    fn name(&self) -> Cow<'static, str> {
        "load prices".into()
    }

    fn signature(&self) -> Option<StepSignature> {
        Some(StepSignature::new().writes::<Prices>())
    }

    fn call(&mut self, ctx: TaskContext) -> StepFuture {
        Box::pin(async move {
            ctx.set_value(Prices(vec![100, 250, 50]));
            Ok(TaskStepStatusOk::Success)
        })
    }
}

fn invoicing() -> Pipeline {
    Pipeline::new()
        .step(LoadPrices)
        .step(AddTax)
        // Closures still work next to typed steps.
        .add_step("print", |ctx| async move {
            println!("total with tax: {:?}", ctx.value::<u32>());
            Ok(TaskStepStatusOk::Success)
        })
        .repeat(2)
}

#[tokio::main]
async fn main() -> Result<(), TaskError> {
    let scheduler = Scheduler::new()
        .add_task(
            TaskBuilder::new(chrono::Local)
                .every_seconds(1)
                .name("invoicing")
                .pipeline(invoicing())
                .build(),
        )
        .resource(TaxRate(24));

    let handle = scheduler.handle();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(4)).await;
        handle.shutdown();
    });
    scheduler.run().await
}
