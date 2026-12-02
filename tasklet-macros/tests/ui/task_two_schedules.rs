#[tasklet::task("0 * * * * *", every_minutes = 5)]
fn job() -> tasklet::Pipeline {
    tasklet::Pipeline::new()
}

fn main() {}
