use taskpacifist_cli::client::ApiClient;
use taskpacifist_cli::parse::parse_args;

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(err) = run(args).await {
        eprintln!("taskpacifist: {err}");
        std::process::exit(1);
    }
}

async fn run(args: Vec<String>) -> Result<(), taskpacifist_cli::CliError> {
    let parsed = parse_args(args).map_err(taskpacifist_cli::CliError::new)?;
    let client = ApiClient::from_env()?;
    taskpacifist_cli::commands::run(&client, parsed).await
}
