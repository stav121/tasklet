#[tasklet::task(name = "job")]
fn job() -> tasklet::Pipeline {
    tasklet::Pipeline::new()
}

fn main() {}
