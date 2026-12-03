//! A `parallel` task: steps that only read the same value run at the same time, and a
//! step that changes the value waits for them.
//!
//! Run with `cargo run --example parallel_steps --features macros`.

use std::time::{Duration, Instant};
use tasklet::prelude::*;
use tasklet::testing::TestRun;

#[derive(Clone, Debug)]
struct Orders(Vec<u32>);

#[derive(Debug, Clone, PartialEq)]
struct Revenue(u32);

#[derive(Debug, Clone, PartialEq)]
struct Largest(u32);

#[tasklet::step]
async fn load() -> StepResult<Orders> {
    println!("  load: reading orders");
    Ok(Orders(vec![120, 80, 45, 300]))
}

/// Reads `Orders`. Runs at the same time as `largest`.
#[tasklet::step]
async fn revenue(orders: &Orders) -> StepResult<Revenue> {
    println!("  revenue: started");
    tokio::time::sleep(Duration::from_millis(300)).await;
    println!("  revenue: done");
    Ok(Revenue(orders.0.iter().sum()))
}

/// Also only reads `Orders`.
#[tasklet::step]
async fn largest(orders: &Orders) -> StepResult<Largest> {
    println!("  largest: started");
    tokio::time::sleep(Duration::from_millis(300)).await;
    println!("  largest: done");
    Ok(Largest(orders.0.iter().copied().max().unwrap_or(0)))
}

/// Changes `Orders`, so it waits until both readers have finished.
#[tasklet::step]
async fn archive(orders: &mut Orders) {
    println!("  archive: clearing {} orders", orders.0.len());
    orders.0.clear();
}

#[tasklet::task(every_minutes = 15, parallel)]
fn order_stats() -> Pipeline {
    Pipeline::new()
        .step(load)
        .step(revenue)
        .step(largest)
        .step(archive)
}

#[tasklet::main]
async fn main() {
    // `TestRun` runs the task's steps once, without waiting for its schedule.
    let started = Instant::now();
    let report = TestRun::new().run(order_stats).await.expect("valid task");
    println!(
        "outcome {:?} in {} ms (two 300 ms steps ran at the same time)",
        report.outcome(),
        started.elapsed().as_millis()
    );
    println!(
        "revenue {:?}, largest {:?}",
        report.value::<Revenue>(),
        report.value::<Largest>()
    );
    for step in report.steps() {
        println!(
            "  {:<8} {:?} after {:?}",
            step.description.as_deref().unwrap_or("-"),
            step.status,
            step.duration().unwrap_or_default()
        );
    }
}
