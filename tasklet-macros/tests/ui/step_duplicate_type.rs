struct Conn;

#[tasklet::step]
async fn twice(a: &Conn, b: &mut Conn) {}

fn main() {}
