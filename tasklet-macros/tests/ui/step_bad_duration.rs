#[tasklet::step(timeout = "5 parsecs")]
async fn slow() {}

fn main() {}
