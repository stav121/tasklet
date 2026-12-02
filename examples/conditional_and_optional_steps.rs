//! Conditional steps (`step_if`) and optional steps (`optional`), and what they look
//! like in the run history.
//!
//! Run with `cargo run --example conditional_and_optional_steps --features macros`.

use tasklet::prelude::*;
use tasklet::{RunOutcome, StepStatus};

#[derive(Clone, Debug)]
struct Reading(u32);

/// Produces 10, 20, 30, ... on successive runs.
#[tasklet::step]
async fn measure(ctx: &Ctx) -> StepResult<Reading> {
    Ok(Reading(10 * (ctx.run_id() as u32 + 1)))
}

/// Only runs for high readings.
#[tasklet::step]
async fn raise_alarm(reading: &Reading) {
    println!("    alarm: reading {} is high", reading.0);
}

/// A best-effort step that always fails; marked optional, it does not fail the run.
#[tasklet::step]
async fn upload_metrics() -> StepResult {
    Err(StepError::msg("metrics endpoint unreachable"))
}

#[tasklet::step]
async fn archive(reading: Reading) {
    println!("    archived reading {}", reading.0);
}

#[tasklet::task(every_seconds = 1, name = "monitor")]
fn monitor() -> Pipeline {
    Pipeline::new()
        .step(measure)
        .step_if(
            |ctx| ctx.with_value(|r: &Reading| r.0 >= 30).unwrap_or(false),
            raise_alarm,
        )
        .optional(upload_metrics)
        .step(archive)
        .repeat(4)
}

#[tasklet::main]
async fn main() -> std::io::Result<()> {
    let scheduler = Scheduler::new().add(monitor);
    let handle = scheduler.handle();
    let mut events = handle.subscribe();

    tokio::spawn(async move {
        while let Ok(event) = events.recv().await {
            match event {
                tasklet::SchedulerEvent::RunFinished { report } => {
                    let outcome = report.record.outcome.clone().unwrap();
                    println!("run {} finished: {:?}", report.record.run_id, outcome);
                    for step in &report.steps {
                        let note = match &step.status {
                            StepStatus::Skipped => " (condition did not hold)".to_string(),
                            StepStatus::HadErrors => format!(" ({})", step.error.clone().unwrap()),
                            _ => String::new(),
                        };
                        println!(
                            "  {:<15} {:?}{note}",
                            step.description.clone().unwrap_or_default(),
                            step.status
                        );
                    }
                    // The optional step's failure makes every run `HadErrors`, not `Failed`.
                    assert_eq!(outcome, RunOutcome::HadErrors);
                }
                tasklet::SchedulerEvent::TaskRemoved { .. } => handle.shutdown(),
                _ => {}
            }
        }
    });

    scheduler.run().await?;
    Ok(())
}
