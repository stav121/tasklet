//! One-shot tasks with `once()` and `at()`, and cancelling a single run with
//! `SchedulerHandle::cancel` while the task stays scheduled.
//!
//! Run with `cargo run --example once_at_and_cancel`.

use std::time::Duration;
use tasklet::task::TaskStepStatusErr;
use tasklet::task::TaskStepStatusOk::Success;
use tasklet::{RunOutcome, Scheduler, SchedulerEvent, TaskBuilder};

#[tokio::main]
async fn main() {
    let in_one_second = chrono::Utc::now() + chrono::Duration::seconds(1);
    let scheduler = Scheduler::with_timezone(chrono::Utc)
        .grace_period(Duration::from_millis(500))
        // Runs once, right away, then leaves the scheduler.
        .add_task(
            TaskBuilder::new(chrono::Utc)
                .once()
                .name("warm-cache")
                .add_step("load", |_ctx| async {
                    println!("warm-cache: loaded");
                    Ok(Success)
                })
                .build(),
        )
        // Runs once, one second from now.
        .add_task(
            TaskBuilder::new(chrono::Utc)
                .at(in_one_second)
                .name("reminder")
                .add_step("send", |_ctx| async {
                    println!("reminder: sent");
                    Ok(Success)
                })
                .build(),
        )
        // A long export that only runs when triggered; its run is cancelled below.
        .add_task(
            TaskBuilder::new(chrono::Utc)
                .every("0 0 0 1 1 * 2099")
                .name("export")
                .add_step("export", |ctx| async move {
                    println!("export: started, waiting for more data");
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(60)) => Ok(Success),
                        _ = ctx.cancelled() => Err(TaskStepStatusErr::error("export cancelled")),
                    }
                })
                .build(),
        );

    let handle = scheduler.handle();
    let mut events = handle.subscribe();
    let runner = tokio::spawn(scheduler.run());

    let control = handle.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        control.trigger_name("export");
        tokio::time::sleep(Duration::from_millis(300)).await;
        println!(
            "cancelling the export run: {}",
            control.cancel_name("export")
        );
    });

    let mut finished = 0;
    while finished < 3 {
        match events.recv().await {
            Ok(SchedulerEvent::RunFinished { report }) => {
                finished += 1;
                let name = report.task_name.unwrap_or_default();
                println!(
                    "{name}: run {} finished with {:?} ({:?})",
                    report.record.run_id, report.record.outcome, report.record.trigger
                );
                if report.record.outcome == Some(RunOutcome::Cancelled) {
                    println!(
                        "{name} is still scheduled: {}",
                        handle.id_of_name(&name).is_some()
                    );
                }
            }
            Ok(SchedulerEvent::TaskRemoved {
                task_name, reason, ..
            }) => {
                println!("{} left: {reason:?}", task_name.unwrap_or_default());
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }

    handle.shutdown();
    runner.await.unwrap().unwrap();
}
