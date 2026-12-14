// `sqlx::migrate!` embeds the migrations at compile time, and cargo doesn't know
// to rebuild when one is added. Without this an incremental build can ship a
// binary that is missing the newest migration.
fn main() {
    println!("cargo:rerun-if-changed=migrations");
}
