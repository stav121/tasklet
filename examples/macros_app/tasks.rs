//! Task definitions: a schedule and a list of steps each.

use crate::steps::{
    fetch_new_orders, log_total, mark_exported, notify_team, open_connection, total_revenue,
    NewOrders,
};
use tasklet::prelude::*;

/// Every five seconds: export new orders, and tell the team when there were any.
#[tasklet::task("*/5 * * * * *")]
pub fn export_orders() -> Pipeline {
    Pipeline::new()
        .step(open_connection)
        .step(fetch_new_orders)
        // Only touch the database when there is something to export.
        .step_if(
            |ctx| {
                ctx.with_value(|o: &NewOrders| !o.0.is_empty())
                    .unwrap_or(false)
            },
            mark_exported,
        )
        // A failed notification does not fail the export.
        .optional(notify_team)
        .overlap(OverlapPolicy::Skip)
        .on_success(|report| async move {
            log::info!(
                "export run {} finished: {:?}",
                report.record.run_id,
                report.record.outcome
            );
        })
}

/// Every seven seconds, under a custom name.
#[tasklet::task(every_seconds = 7, name = "revenue-report")]
pub fn report() -> Pipeline {
    Pipeline::new().step(total_revenue).step(log_total)
}
