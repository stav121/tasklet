#[tasklet::task("0 * * * * * *", once)]
fn job() -> tasklet::Pipeline {
    tasklet::Pipeline::new()
}

fn main() {}
