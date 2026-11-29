#[tokio::main]
async fn main() {
    if !subhub_server::run_server().await {
        std::process::exit(0);
    }
}
