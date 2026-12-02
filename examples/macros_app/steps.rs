//! Reusable steps. Any task can use any of them.

use std::sync::atomic::{AtomicU32, Ordering};
use tasklet::prelude::*;
use tokio::sync::Mutex;

/// A stand-in for a database pool: shared by all tasks, registered once as a resource.
pub struct Database {
    orders: Mutex<Vec<Order>>,
    next_connection: AtomicU32,
}

#[derive(Debug, Clone)]
pub struct Order {
    pub id: u32,
    pub cents: u64,
    pub exported: bool,
}

impl Database {
    pub fn with_orders(amounts: &[u64]) -> Self {
        let orders = amounts
            .iter()
            .enumerate()
            .map(|(i, cents)| Order {
                id: i as u32 + 1,
                cents: *cents,
                exported: false,
            })
            .collect();
        Database {
            orders: Mutex::new(orders),
            next_connection: AtomicU32::new(1),
        }
    }
}

/// A connection that lives for one run. Later steps borrow it as `&mut Connection`.
pub struct Connection {
    pub id: u32,
    pub queries: u32,
}

/// The orders a run works on. `Clone` so a step can also take it by value.
#[derive(Debug, Clone)]
pub struct NewOrders(pub Vec<Order>);

/// Opens a connection for this run.
#[tasklet::step(timeout = "2s")]
pub async fn open_connection(db: Shared<Database>) -> StepResult<Connection> {
    let id = db.next_connection.fetch_add(1, Ordering::SeqCst);
    log::info!("opened connection {id}");
    Ok(Connection { id, queries: 0 })
}

/// Loads orders that were not exported yet.
#[tasklet::step(retry = RetryPolicy::exponential(3, Duration::from_millis(200), 2))]
pub async fn fetch_new_orders(
    db: Shared<Database>,
    conn: &mut Connection,
) -> StepResult<NewOrders> {
    conn.queries += 1;
    let orders = db.orders.lock().await;
    let fresh: Vec<Order> = orders.iter().filter(|o| !o.exported).cloned().collect();
    log::info!("connection {}: {} new orders", conn.id, fresh.len());
    Ok(NewOrders(fresh))
}

/// Marks the fetched orders as exported.
#[tasklet::step]
pub async fn mark_exported(
    db: Shared<Database>,
    conn: &mut Connection,
    orders: &NewOrders,
) -> StepResult {
    conn.queries += 1;
    let mut all = db.orders.lock().await;
    for order in all.iter_mut() {
        if orders.0.iter().any(|o| o.id == order.id) {
            order.exported = true;
        }
    }
    log::info!("connection {}: exported {} orders", conn.id, orders.0.len());
    Ok(())
}

/// Sends a notification. Fails on every third run to show an optional step.
#[tasklet::step]
pub async fn notify_team(ctx: &Ctx, orders: &NewOrders) -> StepResult {
    if ctx.run_id() % 3 == 2 {
        return Err(StepError::msg("chat service unavailable"));
    }
    log::info!("notified the team about {} orders", orders.0.len());
    Ok(())
}

/// Sums every order, exported or not.
#[tasklet::step]
pub async fn total_revenue(db: Shared<Database>) -> StepResult<u64> {
    Ok(db.orders.lock().await.iter().map(|o| o.cents).sum())
}

/// Logs the total the previous step computed.
#[tasklet::step]
pub async fn log_total(total: &u64, ctx: &Ctx) {
    log::info!("run {}: total revenue {total} cents", ctx.run_id());
}
