#[tasklet::task("0 * * * * *")]
async fn job() -> tasklet::Pipeline {
    tasklet::Pipeline::new()
}

fn main() {}
