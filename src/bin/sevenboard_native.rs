#[path = "../fabric.rs"]
#[allow(dead_code)] // wired by the XBoard adapter when active
mod fabric;
#[path = "../flash.rs"]
#[allow(dead_code)] // wired by the XBoard adapter when active
mod flash;
#[path = "../native_app.rs"]
mod native_app;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    native_app::run().await
}
