use taskpacifist_server::server::{ServerOptions, run_server};

#[tokio::main]
async fn main() {
    if let Err(err) = run_server(ServerOptions::from_env()).await {
        tracing::error!(error = %err, "server failed");
        std::process::exit(1);
    }
}
