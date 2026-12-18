use taskpacifist_api::Config;
use taskpacifist_cli::client::ApiClient;
use taskpacifist_cli::parse::{extract_rc_overrides, parse_args_with_config};

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(err) = run(args).await {
        eprintln!("taskpacifist: {err}");
        std::process::exit(1);
    }
}

async fn run(args: Vec<String>) -> Result<(), taskpacifist_cli::CliError> {
    let client = ApiClient::from_env()?;
    let (_, overrides) = extract_rc_overrides(args.clone());
    let rc: Vec<(&str, String)> = overrides
        .iter()
        .map(|(key, value)| ("rc", format!("{key}={value}")))
        .collect();
    let config = client
        .request_json::<Config>("GET", "/config", &rc, None, &[])
        .await
        .ok()
        .map(|(config, _)| config.values);
    let parsed =
        parse_args_with_config(args, config.as_ref()).map_err(taskpacifist_cli::CliError::new)?;
    taskpacifist_cli::commands::run(&client, parsed).await
}
