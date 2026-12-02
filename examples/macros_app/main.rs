//! A small application in the layout the attribute macros are made for: reusable steps
//! in one module, task definitions in another, and a short `main`.
//!
//! Run with `cargo run --example macros_app --features macros`. It stops on Ctrl-C, or
//! after 20 seconds.

mod steps;
mod tasks;

use simple_logger::SimpleLogger;
use tasklet::prelude::*;

#[tasklet::main]
async fn main() -> std::io::Result<()> {
    SimpleLogger::new()
        .with_level(log::LevelFilter::Info)
        .init()
        .unwrap();

    let scheduler = Scheduler::new()
        .add(tasks::export_orders)
        .add(tasks::report)
        // One shared "database" for every step that asks for `Shared<Database>`.
        .resource(steps::Database::with_orders(&[120, 80, 45]))
        .max_concurrent_runs(4)
        .grace_period(Duration::from_secs(5));

    // Stop on our own after a while, so the example ends without Ctrl-C too.
    let handle = scheduler.handle();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(20)).await;
        handle.shutdown();
    });

    // Checks every task (inputs, resources, names) before starting, then runs until
    // Ctrl-C or the shutdown above. A `TaskError` converts into `std::io::Error`.
    scheduler.run_until_ctrl_c().await?;
    Ok(())
}
